//! Link controller: one per connection that carries video (host → each
//! viewer, and a presenting participant → host).
//!
//! It watches how long each frame takes to be acknowledged. When the link
//! congests it first lowers the main encode's bitrate (same resolution and
//! frame rate), down to a floor set by the stream's profile; only below that
//! does the connection move to the `Lite` encode (reduced size, 30 fps),
//! whose bitrate then follows the link (AIMD). Clean links probe back up to
//! `Main` with exponential backoff.

use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

use orbit_core::{StreamProfile, Tier};

pub const LITE_MIN_KBPS: u32 = 600;
/// Upper bound of the light encode (the quality profile allows more).
pub const LITE_MAX_KBPS: u32 = 12_000;
const BASE_WINDOW: Duration = Duration::from_secs(10);
/// Congestion right after a switch is the old tier still draining out of
/// the network's buffers (up to ~2 s on bloated links).
const SWITCH_GRACE: Duration = Duration::from_secs(4);
/// Minimum spacing between bitrate cuts: a queue takes a moment to drain,
/// and cutting again before it does overshoots downward.
const CUT_COOLDOWN: Duration = Duration::from_secs(2);
/// After a cut, the queue built before it still has to drain: while the
/// delay is falling, congestion signals are not acted on.
const DRAIN_GRACE: Duration = Duration::from_secs(4);
/// A remembered congestion ceiling is forgotten after this long clean.
const CEILING_MEMORY: u32 = 30;
const LITE_START_MIN: u32 = 1500;
/// Delivery delay this close to the baseline means the link has headroom.
const HEADROOM_EXTRA: Duration = Duration::from_millis(60);
/// A presenter's own upload keeps the main encode down to this (or 15% of
/// the configured rate): everybody watches that one upload, and a full-size
/// picture at fewer bits beats the light encode for all of them.
const UPLINK_FLOOR_KBPS: u32 = 2_500;
const PROBE_FIRST: Duration = Duration::from_secs(20);
const PROBE_MAX: Duration = Duration::from_secs(300);
/// A probe that survives this long is considered successful.
const PROBE_CONFIRM: Duration = Duration::from_secs(30);

/// Thresholds derived from the stream profile.
#[derive(Debug, Clone, Copy)]
struct Tuning {
    /// Delay a frame may accumulate beyond the path's baseline before newer
    /// frames are skipped (bounds the queue regardless of bitrate).
    queue_budget: Duration,
    /// Beyond this, everything queued is abandoned (QUIC streams reset).
    hard_budget: Duration,
    /// Average delivery delay above baseline that counts as congestion.
    congested_extra: Duration,
    /// Lowest main bitrate, in percent of the configured one, before the
    /// link falls back to the light encode.
    main_floor_pct: u32,
    lite_max_kbps: u32,
    /// Average delay this far above baseline means the queue is building:
    /// the rate eases off before frames (and the audio next to them) lag.
    rising_extra: Duration,
}

impl Tuning {
    fn of(profile: StreamProfile) -> Self {
        let ms = Duration::from_millis;
        match profile {
            StreamProfile::Balanced => Self {
                queue_budget: ms(350),
                hard_budget: ms(800),
                congested_extra: ms(200),
                main_floor_pct: 50,
                lite_max_kbps: 8_000,
                rising_extra: ms(90),
            },
            StreamProfile::Quality => Self {
                queue_budget: ms(500),
                hard_budget: ms(1100),
                congested_extra: ms(300),
                main_floor_pct: 30,
                lite_max_kbps: LITE_MAX_KBPS,
                rising_extra: ms(110),
            },
            StreamProfile::Smooth => Self {
                queue_budget: ms(250),
                hard_budget: ms(600),
                congested_extra: ms(150),
                main_floor_pct: 50,
                lite_max_kbps: 8_000,
                rising_extra: ms(70),
            },
        }
    }
}

/// AIMD bitrate state of one encode as seen by this link.
#[derive(Debug, Clone, Copy)]
struct Rate {
    kbps: u32,
    floor: u32,
    cap: u32,
    /// Bitrate at which the link last congested.
    ceiling: Option<u32>,
    last_cut: Instant,
    clean_secs: u32,
    clean_total: u32,
}

impl Rate {
    fn new(floor: u32, cap: u32, now: Instant) -> Self {
        Self { kbps: cap, floor, cap, ceiling: None, last_cut: now, clean_secs: 0, clean_total: 0 }
    }

    fn set_bounds(&mut self, floor: u32, cap: u32) {
        self.cap = cap.max(floor);
        self.floor = floor;
        self.kbps = self.kbps.clamp(self.floor, self.cap);
    }

    fn at_floor(&self) -> bool {
        self.kbps <= self.floor
    }

    fn at_cap(&self) -> bool {
        self.kbps >= self.cap
    }

    /// While the queue is backed up, acked throughput is the link's
    /// capacity: settle just below it.
    fn cut(&mut self, throughput: u32, now: Instant) -> bool {
        self.clean_secs = 0;
        self.clean_total = 0;
        if now.duration_since(self.last_cut) < CUT_COOLDOWN {
            return false;
        }
        self.ceiling = Some(self.kbps);
        let mut k = self.kbps * 85 / 100;
        if throughput > 0 {
            k = k.min(throughput * 85 / 100).max(self.kbps / 2);
        }
        self.kbps = k.clamp(self.floor, self.cap);
        self.last_cut = now;
        true
    }

    /// One clean second: grow toward the cap when the encoder actually uses
    /// its budget (a static scene must not inflate it, or the next burst of
    /// motion overshoots the link). Fast far below the last congestion
    /// point, careful near it.
    fn clean(&mut self, avg: Option<Duration>, base: Duration, rising: Duration, throughput: u32) {
        self.clean_secs += 1;
        self.clean_total += 1;
        if self.clean_total >= CEILING_MEMORY {
            self.ceiling = None;
        }
        if self.at_cap() {
            return;
        }
        if avg.is_some_and(|a| a > base + rising) {
            // Delay creeping up: ease off before it becomes congestion.
            self.kbps = (self.kbps * 95 / 100).max(self.floor);
            self.clean_secs = 0;
            return;
        }
        if throughput * 10 < self.kbps * 7 {
            return;
        }
        let headroom = avg.is_some_and(|a| a <= base + HEADROOM_EXTRA);
        // Passing the old ceiling cleanly means the link improved.
        if self.ceiling.is_some_and(|c| self.kbps > c) {
            self.ceiling = None;
        }
        let far = self.ceiling.is_none_or(|c| self.kbps < c * 85 / 100);
        if headroom && far && self.clean_secs >= 2 {
            let mut k = self.kbps * 125 / 100 + 100;
            if let Some(c) = self.ceiling {
                k = k.min(c * 85 / 100);
            }
            self.kbps = k.clamp(self.floor, self.cap);
            self.clean_secs = 0;
        } else if headroom && self.clean_secs >= 3 {
            self.kbps = (self.kbps * 105 / 100 + 50).min(self.cap);
            self.clean_secs = 0;
        }
    }
}

pub struct Link {
    tier: Tier,
    tuning: Tuning,
    /// A presenter's own upload (lower main floor).
    uplink: bool,
    /// Configured bitrate of the main encode this link carries (0 = none).
    main_configured: u32,
    main: Rate,
    lite: Rate,
    inflight: BTreeMap<u64, (Instant, usize)>,
    // Per-second accumulators.
    acked_bytes: u64,
    delay_sum: Duration,
    delay_n: u32,
    skipped: u32,
    // Baseline delivery delay: minimum over the last two windows.
    base_cur: Duration,
    base_prev: Duration,
    base_at: Instant,
    congested: VecDeque<bool>,
    throughput: VecDeque<u32>,
    probe_wait: Duration,
    upgraded_at: Option<Instant>,
    last_switch: Instant,
    last_cut: Instant,
    prev_avg: Option<Duration>,
}

/// Outcome of one evaluation, for logging and the UI.
#[derive(Debug, Clone, Copy)]
pub struct LinkTick {
    pub switched: Option<Tier>,
    pub throughput_kbps: u32,
    pub delay_ms: u32,
}

impl Link {
    pub fn new(now: Instant) -> Self {
        let tuning = Tuning::of(StreamProfile::default());
        Self {
            tier: Tier::Main,
            tuning,
            uplink: false,
            main_configured: 0,
            main: Rate::new(0, u32::MAX, now),
            lite: Rate::new(LITE_MIN_KBPS, tuning.lite_max_kbps, now),
            inflight: BTreeMap::new(),
            acked_bytes: 0,
            delay_sum: Duration::ZERO,
            delay_n: 0,
            skipped: 0,
            base_cur: Duration::MAX,
            base_prev: Duration::MAX,
            base_at: now,
            congested: VecDeque::with_capacity(4),
            throughput: VecDeque::with_capacity(6),
            probe_wait: PROBE_FIRST,
            upgraded_at: None,
            // Nothing to drain at the start.
            last_switch: now.checked_sub(SWITCH_GRACE).unwrap_or(now),
            last_cut: now.checked_sub(DRAIN_GRACE).unwrap_or(now),
            prev_avg: None,
        }
    }

    /// Controller for a presenter's own upload.
    pub fn uplink(now: Instant) -> Self {
        Self { uplink: true, ..Self::new(now) }
    }

    pub fn tier(&self) -> Tier {
        self.tier
    }

    pub fn lite_kbps(&self) -> u32 {
        self.lite.kbps
    }

    /// Main bitrate this link carries right now (`None`: no main stream set).
    pub fn main_kbps(&self) -> Option<u32> {
        (self.main_configured > 0).then_some(self.main.kbps)
    }

    /// `configured` scaled by how far this link lowered its main stream.
    pub fn scaled_main(&self, configured: u32) -> u32 {
        if self.main_configured == 0 {
            return configured;
        }
        (u64::from(configured) * u64::from(self.main.kbps) / u64::from(self.main_configured)) as u32
    }

    /// The main stream this link carries: its configured bitrate and profile.
    /// Lite never exceeds 60% of it.
    pub fn set_main(&mut self, kbps: u32, profile: StreamProfile) {
        if kbps == 0 {
            return;
        }
        self.tuning = Tuning::of(profile);
        if kbps != self.main_configured {
            // A different stream: start from the shared fraction of the old one.
            let ratio = if self.main_configured > 0 {
                u64::from(self.main.kbps) * 1000 / u64::from(self.main_configured)
            } else {
                1000
            };
            self.main_configured = kbps;
            self.main.kbps = (u64::from(kbps) * ratio / 1000) as u32;
        }
        let floor = if self.uplink {
            UPLINK_FLOOR_KBPS.max(kbps * 15 / 100).min(kbps)
        } else {
            kbps * self.tuning.main_floor_pct / 100
        };
        self.main.set_bounds(floor, kbps);
        let lite_cap = self.tuning.lite_max_kbps.min(kbps * 6 / 10).max(LITE_MIN_KBPS);
        self.lite.set_bounds(LITE_MIN_KBPS, lite_cap);
    }

    pub fn sent(&mut self, seq: u64, bytes: usize, now: Instant) {
        self.inflight.insert(seq, (now, bytes));
    }

    pub fn acked(&mut self, seq: u64, now: Instant) {
        let Some((at, bytes)) = self.inflight.remove(&seq) else { return };
        let d = now.saturating_duration_since(at);
        self.acked_bytes += bytes as u64;
        self.delay_sum += d;
        self.delay_n += 1;
        self.base_cur = self.base_cur.min(d);
    }

    pub fn skipped(&mut self) {
        self.skipped += 1;
    }

    /// Forgets frames that will never be acknowledged (epoch change).
    pub fn reset_inflight(&mut self) {
        self.inflight.clear();
    }

    fn base(&self) -> Duration {
        let b = self.base_cur.min(self.base_prev);
        if b == Duration::MAX { Duration::from_millis(50) } else { b.min(Duration::from_millis(500)) }
    }

    fn oldest_waited(&self, now: Instant, budget: Duration) -> bool {
        self.inflight.values().next().is_some_and(|(at, _)| now.saturating_duration_since(*at) > budget + self.base())
    }

    /// True when the oldest unacknowledged frame waited longer than the
    /// queue budget: newer non-key frames must be skipped.
    pub fn over_budget(&self, now: Instant) -> bool {
        self.oldest_waited(now, self.tuning.queue_budget)
    }

    pub fn over_hard_budget(&self, now: Instant) -> bool {
        self.oldest_waited(now, self.tuning.hard_budget)
    }

    /// Called once per second.
    pub fn tick(&mut self, now: Instant) -> LinkTick {
        if now.duration_since(self.base_at) >= BASE_WINDOW {
            self.base_prev = self.base_cur;
            self.base_cur = Duration::MAX;
            self.base_at = now;
        }
        let base = self.base();
        let throughput = (self.acked_bytes * 8 / 1000) as u32;
        let avg = (self.delay_n > 0).then(|| self.delay_sum / self.delay_n);
        let stuck = self.delay_n == 0 && self.oldest_waited(now, Duration::from_secs(1));
        let raw = self.skipped > 0 || stuck || avg.is_some_and(|a| a > base + self.tuning.congested_extra);
        let delay_ms = avg.unwrap_or_default().as_millis() as u32;
        (self.acked_bytes, self.delay_sum, self.delay_n, self.skipped) = (0, Duration::ZERO, 0, 0);

        push(&mut self.throughput, throughput, 5);
        let draining =
            now.duration_since(self.last_cut) < DRAIN_GRACE && avg.zip(self.prev_avg).is_some_and(|(a, p)| a < p);
        self.prev_avg = avg;
        let in_grace = now.duration_since(self.last_switch) < SWITCH_GRACE || draining;
        let congested = raw && !in_grace;
        push(&mut self.congested, congested, 3);
        let recent = self.congested.iter().filter(|c| **c).count();

        let mut switched = None;
        match self.tier {
            Tier::Main => {
                let probing = self.upgraded_at.is_some_and(|t| now.duration_since(t) < PROBE_CONFIRM);
                let adaptive = self.main_configured > 0;
                if probing && recent >= 1 {
                    // A failed probe returns at once and waits longer next time.
                    self.probe_wait = (self.probe_wait * 2).min(PROBE_MAX);
                    switched = Some(self.switch(Tier::Lite, now));
                } else if congested && adaptive && !self.main.at_floor() {
                    // Same picture, fewer bits: everybody keeps the resolution.
                    if self.main.cut(throughput, now) {
                        self.last_cut = now;
                    }
                } else if congested && recent >= 2 && (!adaptive || self.main.at_floor()) {
                    // Acks arrive in bursts on a congested link, so the
                    // measurement is rough: start no lower than a usable
                    // rate and let the adaptation settle it.
                    let best = self.throughput.iter().copied().max().unwrap_or(0);
                    self.lite.kbps = (best * 8 / 10).clamp(LITE_START_MIN.min(self.lite.cap), self.lite.cap);
                    self.lite.ceiling = None;
                    switched = Some(self.switch(Tier::Lite, now));
                } else if !raw {
                    if adaptive {
                        self.main.clean(avg, base, self.tuning.rising_extra, throughput);
                    }
                    if self.upgraded_at.is_some_and(|t| now.duration_since(t) >= PROBE_CONFIRM) {
                        self.upgraded_at = None;
                        self.probe_wait = PROBE_FIRST;
                    }
                }
            }
            Tier::Lite => {
                if congested {
                    if self.lite.cut(throughput, now) {
                        self.last_cut = now;
                    }
                } else if !raw {
                    self.lite.clean(avg, base, self.tuning.rising_extra, throughput);
                    let ready = self.lite.at_cap() || self.lite.kbps >= self.main.floor;
                    if ready && Duration::from_secs(u64::from(self.lite.clean_secs)) >= self.probe_wait {
                        // Probe gently: back to main at its floor, then grow.
                        self.main.kbps = self.main.floor.max(self.lite.kbps);
                        self.main.ceiling = None;
                        self.main.clean_secs = 0;
                        switched = Some(self.switch(Tier::Main, now));
                        self.upgraded_at = Some(now);
                    }
                }
            }
        }
        LinkTick { switched, throughput_kbps: throughput, delay_ms }
    }

    fn switch(&mut self, tier: Tier, now: Instant) -> Tier {
        self.tier = tier;
        self.last_switch = now;
        self.lite.clean_secs = 0;
        self.congested.clear();
        tier
    }
}

fn push<T>(q: &mut VecDeque<T>, v: T, keep: usize) {
    if q.len() == keep {
        q.pop_front();
    }
    q.push_back(v);
}

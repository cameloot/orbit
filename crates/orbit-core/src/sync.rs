use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Viewer playout clock shared by audio and video.
///
/// When audio is playing it is the master: the audio renderer publishes the
/// presentation time of the sample currently reaching the speakers, and video
/// frames are shown when their timestamp is reached. Without audio (muted,
/// disabled, or silent host) video falls back to a wall-clock mapping with a
/// small jitter allowance. Both modes use the host's capture timestamps, so
/// audio and video stay aligned within a frame.
pub struct PlayoutClock {
    inner: Mutex<Inner>,
    video_delay: Duration,
    /// Extra playout delay (ms) learned from late video while audio is the
    /// master. The audio renderer adds it to its buffer target, which moves
    /// the whole presentation later and gives retransmitted frames time to
    /// arrive. Survives `reset()`: it describes the network, not the stream.
    extra_ms: AtomicU32,
}

struct Inner {
    audio: Option<(i64, Instant)>,
    wall: Option<(i64, Instant)>,
    last_bump: Option<Instant>,
}

/// Step, ceiling and cooldown of the adaptive extra delay.
const EXTRA_STEP_MS: u32 = 20;
pub const EXTRA_MAX_MS: u32 = 300;
const EXTRA_COOLDOWN: Duration = Duration::from_millis(1000);
/// A minute without late frames gives one step back: a passing congestion
/// must not leave the picture (and the sound) late for the rest of the room.
const EXTRA_RELAX_AFTER: Duration = Duration::from_secs(60);

/// Audio updates older than this are ignored (audio stopped or stalled).
const AUDIO_FRESH: Duration = Duration::from_millis(250);
/// Video-only jitter allowance.
pub const VIDEO_ONLY_DELAY: Duration = Duration::from_millis(40);

/// Evaluate a media clock anchored in either the past or the future. A
/// future anchor must report a time *before* its PTS until the delay elapses.
fn mapped_time(pts: i64, at: Instant, now: Instant) -> i64 {
    if let Some(elapsed) = now.checked_duration_since(at) {
        pts.saturating_add(i64::try_from(elapsed.as_micros()).unwrap_or(i64::MAX))
    } else {
        pts.saturating_sub(i64::try_from(at.duration_since(now).as_micros()).unwrap_or(i64::MAX))
    }
}

impl Default for PlayoutClock {
    fn default() -> Self {
        Self::new()
    }
}

impl PlayoutClock {
    pub fn new() -> Self {
        Self::with_video_delay(VIDEO_ONLY_DELAY)
    }

    pub fn with_video_delay(video_delay: Duration) -> Self {
        Self {
            inner: Mutex::new(Inner { audio: None, wall: None, last_bump: None }),
            video_delay,
            extra_ms: AtomicU32::new(0),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn reset(&self) {
        let mut i = self.lock();
        i.audio = None;
        i.wall = None;
    }

    /// Audio renderer: `pts_us` is now audible.
    pub fn publish_audio(&self, pts_us: i64) {
        self.lock().audio = Some((pts_us, Instant::now()));
    }

    /// Current media time in microseconds, or `None` before anything played.
    pub fn now_us(&self) -> Option<i64> {
        let i = self.lock();
        let now = Instant::now();
        if let Some((pts, at)) = i.audio
            && now.duration_since(at) < AUDIO_FRESH
        {
            return Some(mapped_time(pts, at, now));
        }
        i.wall.map(|(pts, at)| mapped_time(pts, at, now))
    }

    /// Video presenter: anchors the wall clock on the first frame (or after a
    /// discontinuity) so `pts_us` plays `VIDEO_ONLY_DELAY` from now.
    pub fn anchor_video(&self, pts_us: i64) {
        self.lock().wall = Some((pts_us, Instant::now() + self.video_delay));
    }

    /// Shifts the wall mapping later when frames keep arriving late
    /// (adapts to network jitter instead of dropping every frame).
    pub fn delay_video(&self, by: Duration) {
        if let Some((_, at)) = self.lock().wall.as_mut() {
            *at += by;
        }
    }

    /// Video presenter: frames arrived after their time while audio is the
    /// master. Grows the shared delay one step (rate limited).
    pub fn bump_extra(&self) -> bool {
        let mut i = self.lock();
        if i.last_bump.is_some_and(|t| t.elapsed() < EXTRA_COOLDOWN) {
            return false;
        }
        let cur = self.extra_ms.load(Ordering::Relaxed);
        if cur >= EXTRA_MAX_MS {
            return false;
        }
        i.last_bump = Some(Instant::now());
        self.extra_ms.store((cur + EXTRA_STEP_MS).min(EXTRA_MAX_MS), Ordering::Relaxed);
        true
    }

    /// Called regularly by the video presenter: gives back one step of
    /// extra delay after a long stretch without late frames.
    pub fn relax_extra(&self) -> bool {
        let mut i = self.lock();
        let cur = self.extra_ms.load(Ordering::Relaxed);
        if cur == 0 || i.last_bump.is_some_and(|t| t.elapsed() < EXTRA_RELAX_AFTER) {
            return false;
        }
        i.last_bump = Some(Instant::now());
        self.extra_ms.store(cur.saturating_sub(EXTRA_STEP_MS), Ordering::Relaxed);
        true
    }

    pub fn extra_ms(&self) -> u32 {
        self.extra_ms.load(Ordering::Relaxed)
    }

    pub fn audio_active(&self) -> bool {
        self.lock().audio.is_some_and(|(_, at)| at.elapsed() < AUDIO_FRESH)
    }
}

/// Size (physical pixels) of the area a video is shown in. Written by the UI
/// on resize; read by presenters to convert at exactly the displayed size.
#[derive(Debug, Default)]
pub struct ViewportSize(AtomicU64);

impl ViewportSize {
    pub fn set(&self, w: u32, h: u32) {
        self.0.store((u64::from(w) << 32) | u64::from(h), Ordering::Relaxed);
    }

    pub fn get(&self) -> (u32, u32) {
        let v = self.0.load(Ordering::Relaxed);
        ((v >> 32) as u32, v as u32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn future_anchor_delays_first_picture() {
        let now = Instant::now();
        let delay = Duration::from_millis(80);
        let anchor = now + delay;
        assert_eq!(mapped_time(1_000_000, anchor, now), 920_000);
        assert_eq!(mapped_time(1_000_000, anchor, anchor), 1_000_000);
        assert_eq!(mapped_time(1_000_000, anchor, anchor + delay), 1_080_000);
    }

    #[test]
    fn clock_arithmetic_saturates_at_limits() {
        let now = Instant::now();
        let later = now + Duration::from_millis(1);
        assert_eq!(mapped_time(i64::MAX, now, later), i64::MAX);
        assert_eq!(mapped_time(i64::MIN, later, now), i64::MIN);
    }

    #[test]
    fn reset_drops_audio_and_video_anchors() {
        let clock = PlayoutClock::new();
        clock.anchor_video(100);
        clock.publish_audio(200);
        assert!(clock.now_us().is_some());
        clock.reset();
        assert_eq!(clock.now_us(), None);
    }
}

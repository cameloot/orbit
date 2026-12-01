use std::collections::HashMap;
use std::net::IpAddr;
use std::time::{Duration, Instant};

/// Per-address admission control for incoming connection attempts.
///
/// - Token bucket: at most `BURST` attempts, refilled at one per `REFILL`.
/// - Repeated authentication failures block the address for `BLOCK_FOR`.
/// - The table is bounded; when full, stale entries are evicted first and
///   unknown addresses are refused rather than growing memory.
pub struct AdmissionLimiter {
    entries: HashMap<IpAddr, Entry>,
}

struct Entry {
    tokens: f32,
    last: Instant,
    failures: u32,
    blocked_until: Option<Instant>,
}

const BURST: f32 = 6.0;
const REFILL: Duration = Duration::from_secs(2);
const MAX_FAILURES: u32 = 5;
const BLOCK_FOR: Duration = Duration::from_secs(120);
const MAX_ENTRIES: usize = 1024;
const STALE_AFTER: Duration = Duration::from_secs(600);

impl Default for AdmissionLimiter {
    fn default() -> Self {
        Self::new()
    }
}

impl AdmissionLimiter {
    pub fn new() -> Self {
        Self { entries: HashMap::new() }
    }

    /// Returns `true` if a new connection attempt from `ip` may proceed.
    pub fn allow(&mut self, ip: IpAddr, now: Instant) -> bool {
        if !self.entries.contains_key(&ip) && self.entries.len() >= MAX_ENTRIES {
            self.entries.retain(|_, e| now.duration_since(e.last) < STALE_AFTER);
            if self.entries.len() >= MAX_ENTRIES {
                return false;
            }
        }
        let e = self.entries.entry(ip).or_insert(Entry { tokens: BURST, last: now, failures: 0, blocked_until: None });
        if let Some(until) = e.blocked_until {
            if now < until {
                return false;
            }
            e.blocked_until = None;
            e.failures = 0;
        }
        let elapsed = now.duration_since(e.last).as_secs_f32();
        e.tokens = (e.tokens + elapsed / REFILL.as_secs_f32()).min(BURST);
        e.last = now;
        if e.tokens >= 1.0 {
            e.tokens -= 1.0;
            true
        } else {
            false
        }
    }

    /// Records a failed authentication (bad secret, malformed hello, timeout).
    pub fn record_failure(&mut self, ip: IpAddr, now: Instant) {
        if let Some(e) = self.entries.get_mut(&ip) {
            e.failures += 1;
            if e.failures >= MAX_FAILURES {
                e.blocked_until = Some(now + BLOCK_FOR);
            }
        }
    }

    /// Blocks an address for the rest of the room (host removed a participant).
    pub fn ban(&mut self, ip: IpAddr, now: Instant, duration: Duration) {
        let e = self.entries.entry(ip).or_insert(Entry { tokens: 0.0, last: now, failures: 0, blocked_until: None });
        e.blocked_until = Some(now + duration);
    }

    pub fn record_success(&mut self, ip: IpAddr) {
        if let Some(e) = self.entries.get_mut(&ip) {
            e.failures = 0;
        }
    }
}

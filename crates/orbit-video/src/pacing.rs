//! Conservative local pacing based on sustained encode pressure, not network
//! throughput. Resolution and bitrate are deliberately untouched.
#[derive(Debug)]
pub(crate) struct AdaptivePacer {
    nominal: u32,
    cap: u32,
    bad: u8,
    good: u8,
}

impl AdaptivePacer {
    pub(crate) fn new(nominal: u32) -> Self {
        let nominal = nominal.max(1);
        Self { nominal, cap: nominal, bad: 0, good: 0 }
    }

    pub(crate) fn limit(&self) -> u32 {
        if self.cap < self.nominal { self.cap } else { 0 }
    }

    /// One sample per second, only with actual activity. A static screen
    /// or a slow source is not evidence of an overloaded GPU.
    pub(crate) fn observe(&mut self, capture_fps: f32, encode_fps: f32, latency_ms: f32, dropped: u32) {
        if !capture_fps.is_finite()
            || !encode_fps.is_finite()
            || !latency_ms.is_finite()
            || capture_fps < self.cap as f32 * 0.75
            || encode_fps <= 0.0
        {
            self.bad = 0;
            self.good = 0;
            return;
        }
        let frame_ms = 1000.0 / self.cap as f32;
        let slow = encode_fps < self.cap as f32 * 0.85;
        let overload = slow && (dropped as f32 > capture_fps * 0.12 || latency_ms > frame_ms * 2.5);
        let healthy = !slow && latency_ms < frame_ms * 1.8 && (dropped as f32) < capture_fps * 0.05;
        self.bad = if overload { self.bad.saturating_add(1) } else { 0 };
        self.good = if healthy { self.good.saturating_add(1) } else { 0 };
        if self.bad >= 3 {
            let next = [60, 30, 24].into_iter().find(|&fps| fps < self.cap).unwrap_or(self.cap);
            self.cap = next.min(self.nominal);
            self.bad = 0;
            self.good = 0;
        } else if self.good >= 12 {
            let next = [24, 30, 60, self.nominal].into_iter().find(|&fps| fps > self.cap).unwrap_or(self.nominal);
            self.cap = next.min(self.nominal);
            self.bad = 0;
            self.good = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sustained_overload_slows_down_and_recovers() {
        let mut p = AdaptivePacer::new(60);
        for _ in 0..2 {
            p.observe(60.0, 28.0, 60.0, 25);
        }
        assert_eq!(p.limit(), 0);
        p.observe(60.0, 28.0, 60.0, 25);
        assert_eq!(p.limit(), 30);
        for _ in 0..11 {
            p.observe(60.0, 30.0, 10.0, 0);
        }
        assert_eq!(p.limit(), 30);
        p.observe(60.0, 30.0, 10.0, 0);
        assert_eq!(p.limit(), 0);
    }

    #[test]
    fn idle_or_slow_source_does_not_lower_quality() {
        let mut p = AdaptivePacer::new(120);
        for _ in 0..30 {
            p.observe(30.0, 30.0, 4.0, 0);
        }
        assert_eq!(p.limit(), 0);
    }
}

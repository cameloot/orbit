//! Timestamp-driven mixing of several capture sources.
//!
//! Each source keeps a FIFO of interleaved stereo samples anchored to the QPC
//! time of its first sample. Output frames are cut on the QPC timeline, so
//! sources that are silent (WASAPI delivers nothing) or start late simply
//! contribute silence, and device clock drift never accumulates.

use std::collections::VecDeque;

pub const RATE: i64 = 48_000;
pub const TICKS_PER_SEC: i64 = 10_000_000; // 100 ns units

pub fn frames_to_ticks(frames: i64) -> i64 {
    frames.saturating_mul(TICKS_PER_SEC) / RATE
}

pub fn ticks_to_frames(ticks: i64) -> i64 {
    ticks.saturating_mul(RATE) / TICKS_PER_SEC
}

const GAP_FILL_TICKS: i64 = 20_000; // 2 ms
const RESET_TICKS: i64 = TICKS_PER_SEC; // 1 s
/// Cap per source (~2 s) so a stalled mixer cannot grow memory.
const MAX_FRAMES: usize = 96_000;

#[derive(Default)]
pub struct SourceFifo {
    samples: VecDeque<f32>,
    head_ticks: i64,
}

impl SourceFifo {
    fn frames(&self) -> i64 {
        (self.samples.len() / 2) as i64
    }

    /// Appends a captured packet whose first frame was captured at `ticks`.
    pub fn push(&mut self, ticks: i64, data: Option<&[f32]>, frames: usize) {
        // A truncated packet cannot be sliced beyond its actual stereo data.
        let frames = data.map_or(frames, |d| frames.min(d.len() / 2));
        if frames == 0 {
            return;
        }
        // Retain the newest samples of an exceptionally large capture packet
        // without appending an unbounded number of samples.
        let kept = frames.min(MAX_FRAMES);
        let skipped = frames - kept;
        let ticks = ticks.saturating_add(frames_to_ticks(i64::try_from(skipped).unwrap_or(i64::MAX)));
        let data = data.map(|d| &d[skipped * 2..frames * 2]);
        let frames = kept;
        if self.samples.is_empty() {
            self.head_ticks = ticks;
        } else {
            let expected = self.head_ticks.saturating_add(frames_to_ticks(self.frames()));
            let gap = ticks.saturating_sub(expected);
            if !(-RESET_TICKS / 20..RESET_TICKS).contains(&gap) {
                self.samples.clear();
                self.head_ticks = ticks;
            } else if gap > GAP_FILL_TICKS {
                let fill = ticks_to_frames(gap) as usize * 2;
                self.samples.extend(std::iter::repeat_n(0.0, fill));
            }
        }
        match data {
            Some(d) => self.samples.extend(&d[..frames * 2]),
            None => self.samples.extend(std::iter::repeat_n(0.0, frames * 2)),
        }
        if self.samples.len() > MAX_FRAMES * 2 {
            let excess = self.samples.len() - MAX_FRAMES * 2;
            let excess = excess - excess % 2;
            self.samples.drain(..excess);
            self.head_ticks = self.head_ticks.saturating_add(frames_to_ticks((excess / 2) as i64));
        }
    }

    /// Adds this source's samples for `[start, start + out.len()/2 frames)` into `out`.
    /// Returns true if any real sample was mixed.
    pub fn mix_into(&mut self, start: i64, out: &mut [f32], gain: f32) -> bool {
        if self.samples.is_empty() {
            return false;
        }
        let want = (out.len() / 2) as i64;
        // Discard samples older than the window.
        let stale = ticks_to_frames(start.saturating_sub(self.head_ticks));
        if stale > 0 {
            let n = (stale.min(self.frames()) * 2) as usize;
            self.samples.drain(..n);
            self.head_ticks = self.head_ticks.saturating_add(frames_to_ticks(n as i64 / 2));
            if self.samples.is_empty() {
                return false;
            }
        }
        let offset = ticks_to_frames(self.head_ticks.saturating_sub(start)).clamp(0, want);
        let take = (want - offset).min(self.frames());
        if take <= 0 {
            return false;
        }
        for (o, s) in out[(offset * 2) as usize..((offset + take) * 2) as usize]
            .iter_mut()
            .zip(self.samples.drain(..(take * 2) as usize))
        {
            *o += s * gain;
        }
        self.head_ticks = self.head_ticks.saturating_add(frames_to_ticks(take));
        true
    }
}

/// Gentle limiter so several loud sources never hard-clip.
pub fn soft_clip(buf: &mut [f32]) -> f32 {
    let mut peak = 0f32;
    for s in buf.iter_mut() {
        if !s.is_finite() {
            *s = 0.0;
            continue;
        }
        let a = s.abs();
        if a > 0.95 {
            *s = s.signum() * (0.95 + (1.0 - (-(a - 0.95) * 20.0).exp()) * 0.05);
        }
        peak = peak.max(s.abs());
    }
    peak
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncated_packet_uses_only_complete_frames() {
        let mut fifo = SourceFifo::default();
        fifo.push(0, Some(&[0.25, 0.5, 0.9]), 50);
        let mut out = [0.0; 4];
        assert!(fifo.mix_into(0, &mut out, 1.0));
        assert_eq!(out, [0.25, 0.5, 0.0, 0.0]);
    }

    #[test]
    fn per_app_gain_is_applied_to_outgoing_mix() {
        let mut fifo = SourceFifo::default();
        fifo.push(0, Some(&[0.5, 0.25]), 1);
        let mut out = [0.0; 2];
        assert!(fifo.mix_into(0, &mut out, 0.5));
        assert_eq!(out, [0.25, 0.125]);
    }

    #[test]
    fn oversized_silent_packet_is_bounded() {
        let mut fifo = SourceFifo::default();
        fifo.push(0, None, MAX_FRAMES * 10);
        assert_eq!(fifo.frames(), MAX_FRAMES as i64);
    }

    #[test]
    fn clip_removes_nonfinite_samples() {
        let mut pcm = [f32::NAN, f32::INFINITY, -2.0, 0.25];
        let peak = soft_clip(&mut pcm);
        assert_eq!(pcm[0], 0.0);
        assert_eq!(pcm[1], 0.0);
        assert!(peak <= 1.0);
        assert_eq!(pcm[3], 0.25);
    }
}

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
    frames * TICKS_PER_SEC / RATE
}

pub fn ticks_to_frames(ticks: i64) -> i64 {
    ticks * RATE / TICKS_PER_SEC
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
        if self.samples.is_empty() {
            self.head_ticks = ticks;
        } else {
            let expected = self.head_ticks + frames_to_ticks(self.frames());
            let gap = ticks - expected;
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
            self.head_ticks += frames_to_ticks((excess / 2) as i64);
        }
    }

    /// Adds this source's samples for `[start, start + out.len()/2 frames)` into `out`.
    /// Returns true if any real sample was mixed.
    pub fn mix_into(&mut self, start: i64, out: &mut [f32]) -> bool {
        if self.samples.is_empty() {
            return false;
        }
        let want = (out.len() / 2) as i64;
        // Discard samples older than the window.
        let stale = ticks_to_frames(start - self.head_ticks);
        if stale > 0 {
            let n = (stale.min(self.frames()) * 2) as usize;
            self.samples.drain(..n);
            self.head_ticks += frames_to_ticks(n as i64 / 2);
            if self.samples.is_empty() {
                return false;
            }
        }
        let offset = ticks_to_frames(self.head_ticks - start).clamp(0, want);
        let take = (want - offset).min(self.frames());
        if take <= 0 {
            return false;
        }
        for (o, s) in out[(offset * 2) as usize..((offset + take) * 2) as usize]
            .iter_mut()
            .zip(self.samples.drain(..(take * 2) as usize))
        {
            *o += s;
        }
        self.head_ticks += frames_to_ticks(take);
        true
    }
}

/// Gentle limiter so several loud sources never hard-clip.
pub fn soft_clip(buf: &mut [f32]) -> f32 {
    let mut peak = 0f32;
    for s in buf.iter_mut() {
        let a = s.abs();
        if a > 0.95 {
            *s = s.signum() * (0.95 + (1.0 - (-(a - 0.95) * 20.0).exp()) * 0.05);
        }
        peak = peak.max(s.abs());
    }
    peak
}

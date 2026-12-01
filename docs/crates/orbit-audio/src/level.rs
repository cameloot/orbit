//! Evens out loudness between screens: each stream is brought slowly
//! toward the same level, so a loud game next to a quiet video doesn't make
//! people ride the volume sliders. Silence never raises the gain, changes
//! are smooth (no pumping), and boosts are limited and soft-clipped.

/// Target short-term level, as mean square (about -20 dBFS RMS).
const TARGET_MS: f32 = 0.01;
/// Below this (about -50 dBFS) a block counts as silence.
const GATE_MS: f32 = 1e-5;
/// Gain limits: at most -12 dB down and +6 dB up.
const MIN_GAIN: f32 = 0.25;
const MAX_GAIN: f32 = 2.0;
/// 10 ms of 48 kHz stereo.
const BLOCK: usize = 960;

#[derive(Debug, Clone)]
pub struct Leveler {
    level: f32,
    primed: bool,
    gain: f32,
}

impl Default for Leveler {
    fn default() -> Self {
        Self { level: TARGET_MS, primed: false, gain: 1.0 }
    }
}

impl Leveler {
    /// Levels interleaved stereo samples in place. Off, it eases back to 1.
    pub fn process(&mut self, pcm: &mut [f32], on: bool) {
        for block in pcm.chunks_mut(BLOCK) {
            let ms = block.iter().map(|s| s * s).sum::<f32>() / block.len().max(1) as f32;
            if on && ms > GATE_MS {
                if self.primed {
                    // Louder: follow in ~0.2 s. Quieter: ease up over ~2.5 s.
                    let rate = if ms > self.level { 0.05 } else { 0.004 };
                    self.level += rate * (ms - self.level);
                } else {
                    self.level = ms;
                    self.primed = true;
                }
            }
            let want = if on && self.primed { (TARGET_MS / self.level).sqrt().clamp(MIN_GAIN, MAX_GAIN) } else { 1.0 };
            let from = self.gain;
            self.gain += 0.07 * (want - self.gain);
            if (from - 1.0).abs() < 1e-4 && (self.gain - 1.0).abs() < 1e-4 {
                continue;
            }
            let step = (self.gain - from) / block.len().max(1) as f32;
            for (i, s) in block.iter_mut().enumerate() {
                *s = soft_limit(*s * (from + step * i as f32));
            }
        }
    }
}

/// Transparent below 0.9, smoothly bounded below 1.0 above it.
fn soft_limit(x: f32) -> f32 {
    let a = x.abs();
    if a <= 0.9 {
        return x;
    }
    let over = a - 0.9;
    x.signum() * (0.9 + 0.1 * over / (over + 0.1))
}

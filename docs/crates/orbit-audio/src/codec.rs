use orbit_core::AudioFormat;

use crate::AudioError;

const FORMAT: AudioFormat = AudioFormat::CONTENT;
/// Largest packet Opus can produce for one frame.
const MAX_PACKET: usize = 1275;

/// Opus encoder tuned for music/film (not speech).
pub struct ContentEncoder {
    enc: opus::Encoder,
    out: Vec<u8>,
}

impl ContentEncoder {
    pub fn new(bitrate_kbps: u32) -> Result<Self, AudioError> {
        let mut enc = opus::Encoder::new(FORMAT.sample_rate, opus::Channels::Stereo, opus::Application::Audio)?;
        enc.set_bitrate(opus::Bitrate::Bits((bitrate_kbps * 1000) as i32))?;
        // Unconstrained VBR gives the best quality per bit for content.
        enc.set_vbr(true)?;
        enc.set_vbr_constraint(false)?;
        // In-band FEC lets viewers reconstruct a lost packet from the next one.
        enc.set_inband_fec(true)?;
        enc.set_packet_loss_perc(5)?;
        Ok(Self { enc, out: vec![0; MAX_PACKET] })
    }

    pub fn samples_per_frame() -> usize {
        FORMAT.samples_per_frame()
    }

    /// `pcm`: interleaved stereo f32, exactly one frame.
    pub fn encode(&mut self, pcm: &[f32]) -> Result<&[u8], AudioError> {
        let n = self.enc.encode_float(pcm, &mut self.out)?;
        Ok(&self.out[..n])
    }
}

pub struct ContentDecoder {
    dec: opus::Decoder,
}

impl ContentDecoder {
    pub fn new() -> Result<Self, AudioError> {
        Ok(Self { dec: opus::Decoder::new(FORMAT.sample_rate, opus::Channels::Stereo)? })
    }

    /// Decodes one packet into `out` (interleaved stereo); returns frames.
    pub fn decode(&mut self, packet: &[u8], out: &mut [f32]) -> Result<usize, AudioError> {
        Ok(self.dec.decode_float(packet, out, false)?)
    }

    /// Reconstructs a lost frame, using FEC data from `next` when available.
    pub fn conceal(&mut self, next: Option<&[u8]>, out: &mut [f32]) -> Result<usize, AudioError> {
        // The output length tells Opus how much audio to synthesize: exactly one frame.
        let out = &mut out[..FORMAT.samples_per_frame() * FORMAT.channels as usize];
        match next {
            Some(p) => Ok(self.dec.decode_float(p, out, true)?),
            None => Ok(self.dec.decode_float(&[], out, false)?),
        }
    }

    pub fn reset(&mut self) {
        let _ = self.dec.reset_state();
    }
}

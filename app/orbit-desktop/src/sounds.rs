//! Short room notification sounds (someone joined, left, started sharing).
//! Played by the system mixer on the default output device; Orbit's own
//! process is never an audio capture source, so they are never transmitted.

#![allow(unsafe_code)]

use std::sync::OnceLock;

#[derive(Debug, Clone, Copy)]
pub enum Sound {
    Join,
    Leave,
    Share,
    Invite,
}

const JOIN: &[u8] = include_bytes!("../assets/sounds/join.wav");
const LEAVE: &[u8] = include_bytes!("../assets/sounds/leave.wav");
const SHARE: &[u8] = include_bytes!("../assets/sounds/share.wav");
const INVITE: &[u8] = include_bytes!("../assets/sounds/invite.wav");

/// Volume steps offered in the settings (percent).
pub const LEVELS: [u8; 3] = [35, 65, 100];

/// Plays `sound` at `level` (an index into [`LEVELS`]) without blocking.
pub fn play(sound: Sound, level: usize) {
    use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};
    let level = level.min(LEVELS.len() - 1);
    // At full volume, use the embedded bytes directly rather than allocating a copy.
    let data = if level == LEVELS.len() - 1 { source(sound).1 } else { scaled(sound, level) };
    // SAFETY: with SND_MEMORY the "name" is a pointer to a complete WAV image;
    // `data` is 'static (built once per level and kept), so it outlives the
    // asynchronous playback.
    unsafe {
        let _ = PlaySoundW(windows::core::PCWSTR(data.as_ptr().cast()), None, SND_MEMORY | SND_ASYNC | SND_NODEFAULT);
    }
}

/// The WAV image with its 16-bit samples scaled to the volume step. Built
/// on first use and kept for the life of the process (a few hundred KB).
fn source(sound: Sound) -> (usize, &'static [u8]) {
    match sound {
        Sound::Join => (0, JOIN),
        Sound::Leave => (1, LEAVE),
        Sound::Share => (2, SHARE),
        Sound::Invite => (3, INVITE),
    }
}

fn scaled(sound: Sound, level: usize) -> &'static [u8] {
    static CACHE: [[OnceLock<Vec<u8>>; 2]; 4] = [const { [const { OnceLock::new() }; 2] }; 4];
    let (i, src) = source(sound);
    CACHE[i][level].get_or_init(|| scale_wav(src, u32::from(LEVELS[level])))
}

/// Scales the `data` chunk of a 16-bit PCM WAV; anything else is returned
/// unchanged.
fn scale_wav(src: &[u8], percent: u32) -> Vec<u8> {
    let mut out = src.to_vec();
    if percent >= 100 || src.len() < 12 || &src[0..4] != b"RIFF" || &src[8..12] != b"WAVE" {
        return out;
    }
    let mut pos = 12;
    let mut bits = 0u16;
    while pos + 8 <= out.len() {
        let id = [out[pos], out[pos + 1], out[pos + 2], out[pos + 3]];
        let len = u32::from_le_bytes([out[pos + 4], out[pos + 5], out[pos + 6], out[pos + 7]]) as usize;
        let body = pos + 8;
        let end = (body + len).min(out.len());
        if &id == b"fmt " && end >= body + 16 {
            bits = u16::from_le_bytes([out[body + 14], out[body + 15]]);
        } else if &id == b"data" && bits == 16 {
            for s in out[body..end].chunks_exact_mut(2) {
                let v = i32::from(i16::from_le_bytes([s[0], s[1]])) * percent as i32 / 100;
                s.copy_from_slice(&(v as i16).to_le_bytes());
            }
            break;
        }
        pos = body + len + (len & 1);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn invitation_sound_is_valid_pcm_wave_at_each_volume() {
        assert_eq!(&INVITE[0..4], b"RIFF");
        assert_eq!(&INVITE[8..12], b"WAVE");
        let quiet = scaled(Sound::Invite, 0);
        let medium = scaled(Sound::Invite, 1);
        assert_eq!(quiet.len(), INVITE.len());
        assert_eq!(medium.len(), INVITE.len());
        assert_ne!(quiet, INVITE);
        assert_ne!(quiet, medium);
    }
}

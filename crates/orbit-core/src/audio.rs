use serde::{Deserialize, Serialize};

use crate::RangeError;

/// Opus bitrate for shared content audio, in kilobits per second.
///
/// Orbit only ever transmits audio from host-selected applications.
/// There is no microphone or voice path anywhere in the product.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "u32", into = "u32")]
pub struct AudioBitrate(u32);

impl AudioBitrate {
    pub const MIN_KBPS: u32 = 64;
    /// Opus upper limit for stereo.
    pub const MAX_KBPS: u32 = 510;
    pub const PRESETS: [AudioBitrate; 4] = [Self(96), Self(128), Self(160), Self(256)];

    pub fn from_kbps(kbps: u32) -> Result<Self, RangeError> {
        if (Self::MIN_KBPS..=Self::MAX_KBPS).contains(&kbps) {
            Ok(Self(kbps))
        } else {
            Err(RangeError { value: kbps, min: Self::MIN_KBPS, max: Self::MAX_KBPS })
        }
    }

    pub fn kbps(self) -> u32 {
        self.0
    }

    pub fn preset_index(self) -> Option<usize> {
        Self::PRESETS.iter().position(|p| *p == self)
    }
}

impl Default for AudioBitrate {
    fn default() -> Self {
        Self::PRESETS[2]
    }
}

impl TryFrom<u32> for AudioBitrate {
    type Error = RangeError;
    fn try_from(value: u32) -> Result<Self, Self::Error> {
        Self::from_kbps(value)
    }
}

impl From<AudioBitrate> for u32 {
    fn from(value: AudioBitrate) -> Self {
        value.0
    }
}

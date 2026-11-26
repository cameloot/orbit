use bytes::Bytes;
use serde::{Deserialize, Serialize};

/// Video codecs Orbit can negotiate. H.264 is the compatibility baseline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VideoCodec {
    /// Annex B byte stream, SPS/PPS repeated before every IDR.
    H264,
    /// HEVC Main (8-bit 4:2:0), Annex B, VPS/SPS/PPS before every IRAP.
    /// Same quality at roughly 30-40% less bitrate; used only when every
    /// participant can decode it.
    Hevc,
}

/// Shared-content audio format (always Opus).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioFormat {
    pub sample_rate: u32,
    pub channels: u8,
    /// Opus frame duration in milliseconds.
    pub frame_ms: u8,
}

impl AudioFormat {
    pub const CONTENT: AudioFormat = AudioFormat { sample_rate: 48_000, channels: 2, frame_ms: 10 };

    pub fn samples_per_frame(self) -> usize {
        (self.sample_rate as usize * self.frame_ms as usize) / 1000
    }
}

/// Parameters of an active broadcast, announced to viewers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamInfo {
    /// Increments every time the host (re)starts the broadcast.
    pub epoch: u32,
    pub codec: VideoCodec,
    pub width: u32,
    pub height: u32,
    /// Nominal frame rate (frames may be skipped when the screen is static).
    pub fps: u32,
    /// Configured bitrate of the main encode (upper bound for adaptation).
    pub kbps: u32,
    pub profile: crate::StreamProfile,
    pub audio: Option<AudioFormat>,
}

/// Encodes the room needs from a shared screen right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Demand {
    /// Main encode bitrate (at most the configured one); `None` = nobody
    /// receives it, so it idles.
    pub main_kbps: Option<u32>,
    /// Light encode bitrate (weakest light receiver).
    pub lite_kbps: Option<u32>,
}

impl Demand {
    pub const NONE: Demand = Demand { main_kbps: None, lite_kbps: None };

    /// True when the change is worth acting on (≥5% or on/off).
    pub fn differs(self, other: Demand) -> bool {
        fn far(a: Option<u32>, b: Option<u32>) -> bool {
            match (a, b) {
                (Some(a), Some(b)) => a.abs_diff(b) * 100 / a.max(1) >= 5,
                (a, b) => a.is_some() != b.is_some(),
            }
        }
        far(self.main_kbps, other.main_kbps) || far(self.lite_kbps, other.lite_kbps)
    }
}

/// One encoded access unit.
#[derive(Debug, Clone)]
pub struct EncodedVideoFrame {
    pub epoch: u32,
    /// Monotonic per epoch; gaps mean frames were dropped.
    pub seq: u64,
    /// Presentation time in microseconds since the start of the epoch.
    pub pts_us: i64,
    pub keyframe: bool,
    /// Set by the host on the first keyframe after it abandoned frames that
    /// were queued toward this viewer: everything numbered before it will
    /// never arrive, so the viewer jumps straight to it.
    pub discontinuity: bool,
    pub data: Bytes,
}

/// Which encode of the shared source a frame belongs to. The host encodes the
/// configured quality (`Main`) and, only while some viewer's connection cannot
/// carry it, a reduced 30 fps copy (`Lite`) whose bitrate follows the weakest
/// such viewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Tier {
    Main,
    Lite,
}

impl Tier {
    pub const fn index(self) -> usize {
        match self {
            Self::Main => 0,
            Self::Lite => 1,
        }
    }
}

/// One Opus packet.
#[derive(Debug, Clone)]
pub struct EncodedAudioPacket {
    pub epoch: u32,
    pub seq: u32,
    pub pts_us: i64,
    pub data: Bytes,
}

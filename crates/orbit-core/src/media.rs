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
    /// AV1 Main (8-bit 4:2:0), low-overhead OBU stream, sequence header
    /// before every keyframe. Better still than HEVC, above all at low
    /// bitrates; needs recent GPUs on both ends.
    Av1,
}

impl VideoCodec {
    pub fn label(self) -> &'static str {
        match self {
            Self::H264 => "H.264",
            Self::Hevc => "HEVC",
            Self::Av1 => "AV1",
        }
    }
}

/// Codecs beyond H.264 (which every participant decodes), as a bit set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CodecSet(pub u8);

impl CodecSet {
    pub const NONE: Self = Self(0);
    const HEVC: u8 = 1;
    const AV1: u8 = 2;

    pub fn of(hevc: bool, av1: bool) -> Self {
        Self((u8::from(hevc) * Self::HEVC) | (u8::from(av1) * Self::AV1))
    }

    pub fn has(self, c: VideoCodec) -> bool {
        match c {
            VideoCodec::H264 => true,
            VideoCodec::Hevc => self.0 & Self::HEVC != 0,
            VideoCodec::Av1 => self.0 & Self::AV1 != 0,
        }
    }

    pub fn and(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    /// The most efficient codec in the set (H.264 when empty).
    pub fn best(self) -> VideoCodec {
        if self.has(VideoCodec::Av1) {
            VideoCodec::Av1
        } else if self.has(VideoCodec::Hevc) {
            VideoCodec::Hevc
        } else {
            VideoCodec::H264
        }
    }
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
    /// Pointer marks are drawn on the presenter's screen and captured with
    /// it (Windows 10 can't keep them out): viewers then skip their own copy.
    pub marks_in_stream: bool,
    /// Others may point at this screen (the presenter can turn it off).
    pub pointing: bool,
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
                (Some(a), Some(b)) => u64::from(a.abs_diff(b)) * 100 / u64::from(a.max(1)) >= 5,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demand_difference_handles_extreme_values() {
        let low = Demand { main_kbps: Some(2000), lite_kbps: None };
        let high = Demand { main_kbps: Some(u32::MAX), lite_kbps: None };
        assert!(low.differs(high));
        assert!(!high.differs(high));
        assert!(low.differs(Demand::NONE));
    }
}

//! Host video pipeline: capture → GPU scale/convert (BGRA → NV12, BT.709) →
//! hardware H.264 encode → encoded frames for the session layer.
//!
//! Frames never leave the GPU before encoding. The pipeline is paced at the
//! configured rate, always encodes the newest captured frame (stale frames are
//! skipped, never queued), and only re-encodes an unchanged screen when a
//! keyframe is needed, so static content costs almost nothing.

#[cfg(any(windows, test))]
mod pacing;

#[cfg(windows)]
#[allow(unsafe_code)]
mod encoder;
#[cfg(windows)]
#[allow(unsafe_code)]
mod mf;
#[cfg(windows)]
#[allow(unsafe_code)]
mod pipeline;

#[cfg(windows)]
pub use encoder::{detect_encoders, encoder_codecs};
#[cfg(windows)]
pub use pipeline::VideoPipeline;

use orbit_capture::SourceId;
use orbit_core::{EncoderPreference, FrameRate, GpuBudget, Resolution, VideoBitrate};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Vendor {
    Nvidia,
    Amd,
    Intel,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncoderInfo {
    pub name: String,
    pub vendor: Vendor,
    pub hardware: bool,
}

impl EncoderInfo {
    pub fn matches(&self, pref: EncoderPreference) -> bool {
        matches!(
            (pref, self.vendor),
            (EncoderPreference::Auto, _)
                | (EncoderPreference::NvidiaNvenc, Vendor::Nvidia)
                | (EncoderPreference::AmdAmf, Vendor::Amd)
                | (EncoderPreference::IntelQuickSync, Vendor::Intel)
        )
    }
}

/// Receives preview frames: called with the size and a `fill` that copies
/// the RGBA8 picture into the caller's buffer (false when none was ready),
/// so the caller can reuse its buffers instead of getting a new one each time.
#[derive(Clone)]
pub struct PreviewSink(pub std::sync::Arc<PreviewFn>);

pub type PreviewFn = dyn Fn(u32, u32, &mut dyn FnMut(&mut [u8]) -> bool) + Send + Sync;

impl std::fmt::Debug for PreviewSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PreviewSink")
    }
}

#[derive(Debug, Clone)]
pub struct VideoPipelineConfig {
    pub gpu_budget: GpuBudget,
    pub source: SourceId,
    pub resolution: Resolution,
    pub frame_rate: FrameRate,
    pub bitrate: VideoBitrate,
    pub encoder: EncoderPreference,
    /// H.264 or HEVC (the caller decides from the room's capabilities).
    pub codec: orbit_core::VideoCodec,
    pub profile: orbit_core::StreamProfile,
    /// Sharp text first: the light encode keeps up to 1080p (at fewer
    /// frames) and the picture is refined after the screen stops changing.
    pub text_mode: bool,
    pub capture_cursor: bool,
    pub epoch: u32,
    /// Shared QPC base (100 ns) so audio and video timestamps align.
    pub clock_base_100ns: i64,
    /// Host-side preview: converted at the on-screen size (never above the
    /// encoded size). `None` disables it.
    pub preview: Option<(std::sync::Arc<orbit_core::ViewportSize>, PreviewSink)>,
    /// Host-side preview rate cap.
    pub preview_fps: u32,
    /// Share only this part of the source.
    pub crop: Option<orbit_core::Crop>,
}

/// What the pipeline actually runs with (after capability negotiation).
#[derive(Debug, Clone)]
pub struct ActiveVideo {
    pub compatibility_fallback: bool,
    pub bitrate_kbps: u32,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub encoder: EncoderInfo,
    pub codec: orbit_core::VideoCodec,
}

/// Real measurements, reported once per second.
#[derive(Debug, Clone, Copy, Default)]
pub struct VideoStats {
    /// Temporary local FPS cap, zero when adaptive pacing is inactive.
    pub local_fps_limit: u32,
    pub capture_fps: f32,
    pub encode_fps: f32,
    pub encode_latency_ms: f32,
    pub bitrate_kbps: u32,
    /// Main encoder target right now (lowered while a receiver's link is congested).
    pub target_kbps: u32,
    /// Captured frames that could not be encoded in time.
    pub dropped_frames: u32,
    pub keyframes: u32,
}

#[derive(Debug, Clone)]
pub enum PipelineEvent {
    Stats(VideoStats),
    /// The captured image has been completely black for a while (typical of
    /// DRM-protected video). `false` when it recovers.
    ProtectedContentSuspected(bool),
    SourceClosed,
    Failed(String),
}

#[derive(Debug, thiserror::Error)]
pub enum VideoError {
    #[error("no hardware H.264 encoder is available on this GPU")]
    NoEncoder,
    #[error("screen capture is not supported on this system")]
    CaptureUnsupported,
    #[error("the selected source is no longer available")]
    SourceGone,
    #[error("video error: {0}")]
    Api(String),
}

#[cfg(windows)]
impl From<windows::core::Error> for VideoError {
    fn from(e: windows::core::Error) -> Self {
        VideoError::Api(format!("{:#010x} {}", e.code().0, e.message()))
    }
}

impl From<orbit_gpu::GpuError> for VideoError {
    fn from(e: orbit_gpu::GpuError) -> Self {
        VideoError::Api(e.to_string())
    }
}

impl From<orbit_capture::CaptureError> for VideoError {
    fn from(e: orbit_capture::CaptureError) -> Self {
        match e {
            orbit_capture::CaptureError::Unsupported => Self::CaptureUnsupported,
            orbit_capture::CaptureError::SourceGone => Self::SourceGone,
            other => Self::Api(other.to_string()),
        }
    }
}

/// Encode dimensions: the source aspect fitted inside the requested box,
/// never upscaled, even-sized (4:2:0).
pub fn encode_size(source: (u32, u32), resolution: Resolution) -> (u32, u32) {
    let (sw, sh) = (source.0.max(2), source.1.max(2));
    fit_within(source, resolution.dimensions().unwrap_or((sw.min(4096), sh.min(2304))))
}

/// Largest even size with the source's aspect ratio inside `bounds` (never upscales).
pub fn fit_within(source: (u32, u32), bounds: (u32, u32)) -> (u32, u32) {
    let (sw, sh) = (source.0.max(2), source.1.max(2));
    let (bw, bh) = bounds;
    let scale = f64::min(1.0, f64::min(bw as f64 / sw as f64, bh as f64 / sh as f64));
    let w = ((sw as f64 * scale).round() as u32).max(2) & !1;
    let h = ((sh as f64 * scale).round() as u32).max(2) & !1;
    (w, h)
}

/// Compatibility attempts after the requested mode, without changing saved
/// preferences or ever increasing the requested resolution/bitrate.
#[cfg(any(windows, test))]
pub(crate) fn compatibility_modes(
    codec: orbit_core::VideoCodec,
    resolution: Resolution,
    fps: FrameRate,
    kbps: u32,
) -> [(orbit_core::VideoCodec, Resolution, FrameRate, u32); 4] {
    use orbit_core::VideoCodec::H264;
    let hd = if resolution == Resolution::Hd720 { Resolution::Hd720 } else { Resolution::FullHd1080 };
    [
        (codec, resolution, fps, kbps),
        (H264, resolution, fps, kbps),
        (H264, hd, FrameRate::Fps30, kbps.min(12_000)),
        (H264, Resolution::Hd720, FrameRate::Fps30, kbps.min(8_000)),
    ]
}

#[cfg(test)]
mod compatibility_tests {
    use super::*;
    use orbit_core::VideoCodec;

    #[test]
    fn requested_mode_first_and_recovery_reduces_load() {
        let modes = compatibility_modes(VideoCodec::Av1, Resolution::Source, FrameRate::Fps60, 35_000);
        assert_eq!(modes[0], (VideoCodec::Av1, Resolution::Source, FrameRate::Fps60, 35_000));
        assert_eq!(modes[1].0, VideoCodec::H264);
        assert_eq!(modes[2], (VideoCodec::H264, Resolution::FullHd1080, FrameRate::Fps30, 12_000));
        assert_eq!(modes[3], (VideoCodec::H264, Resolution::Hd720, FrameRate::Fps30, 8_000));
    }

    #[test]
    fn low_quality_request_is_never_increased() {
        for (_, resolution, fps, kbps) in
            compatibility_modes(VideoCodec::H264, Resolution::Hd720, FrameRate::Fps30, 4_000)
        {
            assert_eq!(resolution, Resolution::Hd720);
            assert_eq!(fps, FrameRate::Fps30);
            assert_eq!(kbps, 4_000);
        }
    }
}

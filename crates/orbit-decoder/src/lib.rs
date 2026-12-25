//! Viewer video path: hardware H.264 decode (DXVA via the Media Foundation
//! H.264 decoder) → GPU color conversion and scaling to the on-screen size →
//! presentation paced by the shared [`orbit_core::PlayoutClock`].
//!
//! The only CPU copy is the final RGBA readback handed to the UI toolkit,
//! performed at the displayed size (never larger than the stream).

#[cfg(windows)]
#[allow(unsafe_code)]
mod decoder;
#[cfg(windows)]
#[allow(unsafe_code)]
mod playback;

#[cfg(windows)]
pub use playback::VideoPlayback;

/// What this PC decodes in hardware besides H.264, plus whether the GPU
/// could decode AV1 if the system decoder were installed. Probed on a
/// helper thread with its own COM apartment.
#[cfg(windows)]
pub fn decoder_codecs(gpu: &orbit_gpu::GpuDevice) -> (orbit_core::CodecSet, bool) {
    let gpu = gpu.clone();
    std::thread::spawn(move || {
        #[allow(unsafe_code)]
        // SAFETY: balanced COM initialization on this short-lived thread.
        unsafe {
            let _ =
                windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
            use windows::Win32::Media::MediaFoundation::{MF_VERSION, MFSTARTUP_LITE, MFShutdown, MFStartup};
            let started = MFStartup(MF_VERSION, MFSTARTUP_LITE).is_ok();
            let hevc = decoder::hevc_supported(&gpu);
            let (av1, av1_gpu) = decoder::av1_supported(&gpu);
            if started {
                let _ = MFShutdown();
            }
            windows::Win32::System::Com::CoUninitialize();
            (orbit_core::CodecSet::of(hevc, av1), av1_gpu)
        }
    })
    .join()
    .unwrap_or((orbit_core::CodecSet::NONE, false))
}

pub use orbit_core::ViewportSize;

/// Real playback measurements, reported once per second.
#[derive(Debug, Clone, Copy, Default)]
pub struct PlaybackStats {
    pub decoded_fps: f32,
    pub presented_fps: f32,
    pub decode_ms: f32,
    /// Frames discarded because they arrived too late to be shown.
    pub late_frames: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone)]
pub enum PlaybackEvent {
    Stats(PlaybackStats),
    /// Decoder initialized; `name` describes the active decoder.
    DecoderReady {
        name: String,
    },
    Failed(String),
}

#[derive(Debug, thiserror::Error)]
pub enum DecodeError {
    #[error("no video decoder available")]
    NoDecoder,
    /// The stream changed shape: this decoder is finished, a new one takes over.
    #[error("video format changed")]
    FormatChanged,
    #[error("decoder error: {0}")]
    Api(String),
}

#[cfg(windows)]
impl From<windows::core::Error> for DecodeError {
    fn from(e: windows::core::Error) -> Self {
        DecodeError::Api(format!("{:#010x} {}", e.code().0, e.message()))
    }
}

impl From<orbit_gpu::GpuError> for DecodeError {
    fn from(e: orbit_gpu::GpuError) -> Self {
        DecodeError::Api(e.to_string())
    }
}

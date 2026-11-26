//! Capture sources and Windows Graphics Capture sessions.
//!
//! Only the single source the host selects is captured. There is no
//! multi-monitor or background capture. Protected (DRM) content is rendered
//! black by Windows; Orbit detects that and tells the user, it never tries to
//! work around it.

#[cfg(windows)]
#[allow(unsafe_code)]
mod win;

#[cfg(windows)]
pub use win::{
    CapturedFrame, Capturer, ContentProbe, capture_target, exclusive_fullscreen_running, init_thread, snapshot,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SourceId {
    /// HMONITOR value.
    Monitor(isize),
    /// HWND value.
    Window(isize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureSourceInfo {
    pub id: SourceId,
    /// Stable identity across launches: monitor device name or window executable.
    pub key: String,
    pub title: String,
    /// e.g. "2560 × 1440 · principal" or the application name.
    pub detail: String,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    #[error("screen capture is not supported on this system")]
    Unsupported,
    #[error("the selected source is no longer available")]
    SourceGone,
    #[error(transparent)]
    Gpu(#[from] orbit_gpu::GpuError),
    #[error("capture error: {0}")]
    Api(String),
}

#[cfg(windows)]
impl From<windows::core::Error> for CaptureError {
    fn from(e: windows::core::Error) -> Self {
        CaptureError::Api(format!("{:#010x} {}", e.code().0, e.message()))
    }
}

/// Monitors first (primary first), then application windows.
pub fn list_sources() -> Vec<CaptureSourceInfo> {
    #[cfg(windows)]
    {
        win::list_sources()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

pub fn is_supported() -> bool {
    #[cfg(windows)]
    {
        win::is_supported()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

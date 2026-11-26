//! Shared Direct3D 11 plumbing.
//!
//! One hardware device is shared by capture, encoding, decoding and preview so
//! frames stay on the GPU end to end. All color conversion and scaling uses the
//! fixed-function D3D11 video processor (high-quality scalers, correct BT.709
//! matrices) instead of hand-written shaders.
//!
//! Unsafe policy: this crate is FFI to COM. Each `unsafe` block documents why
//! the call is sound; pointers passed to the API always outlive the call.

#[cfg(windows)]
#[allow(unsafe_code)]
mod win;

#[cfg(windows)]
pub use win::*;

/// Aspect-preserving destination rectangle of `src` fitted inside `dst`
/// (letterbox / pillarbox), with even coordinates for chroma-subsampled output.
pub fn fit_rect(src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> (u32, u32, u32, u32) {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return (0, 0, dst_w, dst_h);
    }
    let scale = f64::min(dst_w as f64 / src_w as f64, dst_h as f64 / src_h as f64);
    let w = ((src_w as f64 * scale).round() as u32).min(dst_w) & !1;
    let h = ((src_h as f64 * scale).round() as u32).min(dst_h) & !1;
    let x = ((dst_w - w) / 2) & !1;
    let y = ((dst_h - h) / 2) & !1;
    (x, y, w, h)
}

#[derive(Debug, thiserror::Error)]
pub enum GpuError {
    #[error("no hardware Direct3D 11 device with video support")]
    NoDevice,
    #[error("format conversion not supported by this GPU")]
    Unsupported,
    #[error("Direct3D error: {0}")]
    Api(String),
}

#[cfg(windows)]
impl From<windows::core::Error> for GpuError {
    fn from(e: windows::core::Error) -> Self {
        GpuError::Api(format!("{:#010x} {}", e.code().0, e.message()))
    }
}

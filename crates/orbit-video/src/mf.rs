//! Small Media Foundation helpers shared by the encoder.

use windows::Win32::Media::MediaFoundation::*;
use windows::core::{GUID, PWSTR};

/// Reference-counted MFStartup/MFShutdown.
pub struct MfRuntime;

impl MfRuntime {
    pub fn start() -> windows::core::Result<Self> {
        // SAFETY: MFStartup is reference counted and thread-safe.
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE)? };
        Ok(Self)
    }
}

impl Drop for MfRuntime {
    fn drop(&mut self) {
        // SAFETY: balanced with the successful MFStartup above.
        unsafe {
            let _ = MFShutdown();
        }
    }
}

pub fn pack(hi: u32, lo: u32) -> u64 {
    (u64::from(hi) << 32) | u64::from(lo)
}

pub fn string_attr(attrs: &IMFAttributes, key: &GUID) -> Option<String> {
    let mut p = PWSTR::null();
    let mut len = 0u32;
    // SAFETY: on success MF allocates `p` with CoTaskMemAlloc; we free it.
    unsafe {
        attrs.GetAllocatedString(key, &mut p, &mut len).ok()?;
        let s = p.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

pub fn video_type(subtype: &GUID, w: u32, h: u32, fps: u32) -> windows::core::Result<IMFMediaType> {
    // SAFETY: plain attribute setters on a fresh media type.
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, subtype)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, pack(w, h))?;
        t.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1))?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        set_bt709(&t)?;
        Ok(t)
    }
}

/// Tags a type as BT.709 limited range so encoder and decoder agree on colors.
pub fn set_bt709(t: &IMFMediaType) -> windows::core::Result<()> {
    // SAFETY: attribute setters.
    unsafe {
        t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
        t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
    }
    Ok(())
}

/// Copies a sample's payload into a Vec.
pub fn sample_bytes(sample: &IMFSample) -> windows::core::Result<Vec<u8>> {
    // SAFETY: the buffer is locked while we copy exactly `len` bytes from it.
    unsafe {
        let buf = sample.ConvertToContiguousBuffer()?;
        let mut ptr = std::ptr::null_mut();
        let mut len = 0u32;
        buf.Lock(&mut ptr, None, Some(&mut len))?;
        let v = std::slice::from_raw_parts(ptr, len as usize).to_vec();
        buf.Unlock()?;
        Ok(v)
    }
}

/// True if an Annex B stream contains a NAL unit of `nal_type` (H.264
/// type in the low 5 bits; HEVC type in bits 1..7 of the first header byte).
pub fn has_nal(data: &[u8], nal_type: u8, hevc: bool) -> bool {
    let mut i = 0;
    while i + 3 < data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            let b = data[i + 3];
            let t = if hevc { (b >> 1) & 0x3F } else { b & 0x1F };
            if t == nal_type {
                return true;
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    false
}

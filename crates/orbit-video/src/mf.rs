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

fn leb128(data: &[u8], i: &mut usize) -> Option<usize> {
    let mut v: u64 = 0;
    for n in 0..8 {
        let b = *data.get(*i)?;
        *i += 1;
        v |= u64::from(b & 0x7F) << (7 * n);
        if b & 0x80 == 0 {
            return usize::try_from(v).ok();
        }
    }
    None
}

/// Byte ranges of the AV1 OBUs of `obu_type` in a low-overhead stream
/// (sequence header = 1, temporal delimiter = 2).
pub fn av1_obus(data: &[u8], obu_type: u8) -> Vec<std::ops::Range<usize>> {
    let mut found = Vec::new();
    let mut i = 0;
    while i < data.len() {
        let start = i;
        let header = data[i];
        i += 1;
        if header & 0x04 != 0 {
            i += 1;
        }
        let end = if header & 0x02 != 0 {
            match leb128(data, &mut i) {
                Some(size) => i.saturating_add(size),
                None => break,
            }
        } else {
            data.len()
        };
        if end > data.len() {
            break;
        }
        if (header >> 3) & 0x0F == obu_type {
            found.push(start..end);
        }
        i = end;
    }
    found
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

/// Returns the complete Annex B NAL including its start code.
pub fn annexb_nal(data: &[u8], kind: u8, hevc: bool) -> Option<&[u8]> {
    fn start(data: &[u8], at: usize) -> Option<(usize, usize)> {
        (at..data.len().saturating_sub(2)).find_map(|i| {
            if data[i..].starts_with(&[0, 0, 0, 1]) {
                Some((i, i + 4))
            } else if data[i..].starts_with(&[0, 0, 1]) {
                Some((i, i + 3))
            } else {
                None
            }
        })
    }
    let mut at = 0;
    while let Some((begin, header)) = start(data, at) {
        let byte = *data.get(header)?;
        let end = start(data, header + 1).map_or(data.len(), |(i, _)| i);
        let ty = if hevc { (byte >> 1) & 63 } else { byte & 31 };
        if ty == kind {
            return Some(&data[begin..end]);
        }
        at = end;
    }
    None
}

#[cfg(test)]
mod nal_tests {
    use super::*;

    #[test]
    fn annexb_extracts_mixed_start_codes_and_keeps_parameters() {
        let bytes = [0, 0, 0, 1, 0x67, 0x42, 0, 0, 1, 0x68, 0xce, 0, 0, 1, 0x65, 0x12];
        assert_eq!(annexb_nal(&bytes, 7, false), Some(&bytes[..6]));
        assert_eq!(annexb_nal(&bytes, 8, false), Some(&bytes[6..11]));
        assert!(has_nal(&bytes, 5, false));
        assert!(annexb_nal(&[0, 0, 1], 7, false).is_none());
    }

    #[test]
    fn hevc_parameter_types_are_not_h264_types() {
        let bytes = [0, 0, 1, 64, 1, 0, 0, 1, 66, 1, 0, 0, 1, 68, 1];
        assert_eq!(annexb_nal(&bytes, 32, true), Some(&bytes[..5]));
        assert_eq!(annexb_nal(&bytes, 33, true), Some(&bytes[5..10]));
        assert_eq!(annexb_nal(&bytes, 34, true), Some(&bytes[10..]));
    }
}

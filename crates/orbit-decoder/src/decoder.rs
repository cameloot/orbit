use orbit_core::VideoCodec;
use orbit_gpu::GpuDevice;
use windows::Win32::Graphics::Direct3D11::{D3D11_DECODER_PROFILE_HEVC_VLD_MAIN, ID3D11Texture2D};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::Variant::VARIANT;
use windows::core::{GUID, Interface};

/// DXVA profile of AV1 Main (8/10-bit 4:2:0); not in the windows crate.
const D3D11_DECODER_PROFILE_AV1_VLD_PROFILE0: GUID = GUID::from_u128(0xb8be4ccb_cf53_46ba_8d59_d6b8a6da5d2a);

/// The system AV1 decoder (the "AV1 Video Extension", built into recent
/// Windows 11 and free on the Store otherwise). It has no public CLSID, so
/// it is found by what it decodes.
fn av1_decoder() -> Option<IMFTransform> {
    let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_AV1 };
    let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    // SAFETY: MF allocates `list` with `count` entries; each entry is taken
    // out (and released) and the array is freed.
    unsafe {
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_DECODER,
            MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_LOCALMFT | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input),
            None,
            &mut list,
            &mut count,
        )
        .ok()?;
        let all: Vec<IMFActivate> = (0..count as usize).filter_map(|i| std::ptr::read(list.add(i))).collect();
        if !list.is_null() {
            windows::Win32::System::Com::CoTaskMemFree(Some(list as *const _));
        }
        all.iter().find_map(|a| a.ActivateObject::<IMFTransform>().ok())
    }
}

/// Whether the GPU has a DXVA decoding profile.
fn has_profile(gpu: &GpuDevice, profile: GUID) -> bool {
    // SAFETY: D3D11 video-device queries with valid out-pointers.
    unsafe {
        let n = gpu.video_device.GetVideoDecoderProfileCount();
        (0..n).any(|i| gpu.video_device.GetVideoDecoderProfile(i).is_ok_and(|p| p == profile))
    }
}

/// Whether this PC decodes AV1 in hardware: a GPU with the AV1 DXVA
/// profile (RTX 30, RX 6000, Intel Xe and newer) and the system decoder.
/// The first is reported separately so the Store link is offered only
/// when installing the extension would help.
pub fn av1_supported(gpu: &GpuDevice) -> (bool, bool) {
    let gpu_can = has_profile(gpu, D3D11_DECODER_PROFILE_AV1_VLD_PROFILE0);
    (gpu_can && av1_decoder().is_some(), gpu_can)
}

use crate::DecodeError;

/// One decoded picture living in a decoder-owned texture array slice.
pub struct DecodedFrame {
    pub texture: ID3D11Texture2D,
    pub slice: u32,
    /// Visible picture size (coded height may be larger, e.g. 1088).
    pub width: u32,
    pub height: u32,
    pub pts_100ns: i64,
    /// Keeps the decoder surface reserved until this frame is dropped.
    _sample: IMFSample,
}

// SAFETY: D3D11 resources and MF samples are free-threaded; frames move from
// the decode loop to the presenter within the same thread in practice.
unsafe impl Send for DecodedFrame {}

pub struct H264Decoder {
    transform: IMFTransform,
    _manager: IMFDXGIDeviceManager,
    size: (u32, u32),
    /// A picture came out: the output format is settled.
    started: bool,
}

// SAFETY: used from a single playback thread.
unsafe impl Send for H264Decoder {}

/// Whether this PC can decode HEVC in hardware: the Microsoft HEVC decoder
/// (built in on many PCs, otherwise the "HEVC Video Extensions" from the
/// Microsoft Store) and a GPU with an HEVC Main DXVA profile.
pub fn hevc_supported(gpu: &GpuDevice) -> bool {
    // SAFETY: COM creation probe, released on drop.
    let mft: windows::core::Result<IMFTransform> =
        unsafe { CoCreateInstance(&CLSID_MSH265DecoderMFT, None, CLSCTX_INPROC_SERVER) };
    mft.is_ok() && has_profile(gpu, D3D11_DECODER_PROFILE_HEVC_VLD_MAIN)
}

impl H264Decoder {
    pub fn new(gpu: &GpuDevice, codec: VideoCodec) -> Result<Self, DecodeError> {
        // SAFETY: COM calls on owned interfaces; pointers outlive the calls.
        unsafe {
            let (transform, subtype): (IMFTransform, GUID) = match codec {
                VideoCodec::H264 => (
                    CoCreateInstance(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER)
                        .map_err(|_| DecodeError::NoDecoder)?,
                    MFVideoFormat_H264,
                ),
                VideoCodec::Hevc => (
                    CoCreateInstance(&CLSID_MSH265DecoderMFT, None, CLSCTX_INPROC_SERVER)
                        .map_err(|_| DecodeError::NoDecoder)?,
                    MFVideoFormat_HEVC,
                ),
                VideoCodec::Av1 => (av1_decoder().ok_or(DecodeError::NoDecoder)?, MFVideoFormat_AV1),
            };
            let attrs = transform.GetAttributes()?;
            let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
            if let Ok(codec) = transform.cast::<ICodecAPI>() {
                let _ = codec.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(true));
            }

            let mut token = 0u32;
            let mut manager = None;
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager = manager.ok_or(DecodeError::NoDecoder)?;
            manager.ResetDevice(&gpu.device, token)?;
            let hardware = attrs.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) != 0
                && transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize).is_ok();
            if !hardware {
                // A software-decoding fallback would need a different (CPU)
                // presentation path; report it honestly instead.
                return Err(DecodeError::Api("hardware decoding (DXVA) unavailable".into()));
            }

            let input = MFCreateMediaType()?;
            input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            input.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
            input.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            transform.SetInputType(0, &input, 0)?;
            let mut d = Self { transform, _manager: manager, size: (0, 0), started: false };
            d.select_output()?;
            d.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            d.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(d)
        }
    }

    fn select_output(&mut self) -> Result<(), DecodeError> {
        // SAFETY: COM calls; `area` is a POD out-buffer sized to the blob.
        unsafe {
            let mut i = 0;
            while let Ok(t) = self.transform.GetOutputAvailableType(0, i) {
                i += 1;
                if t.GetGUID(&MF_MT_SUBTYPE).ok() != Some(MFVideoFormat_NV12) {
                    continue;
                }
                if self.transform.SetOutputType(0, &t, 0).is_err() {
                    continue;
                }
                let fs = t.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
                let (mut w, mut h) = ((fs >> 32) as u32, fs as u32);
                let mut area = MFVideoArea::default();
                let bytes = std::slice::from_raw_parts_mut(
                    (&mut area as *mut MFVideoArea).cast::<u8>(),
                    std::mem::size_of::<MFVideoArea>(),
                );
                if t.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, bytes, None).is_ok()
                    && area.Area.cx > 0
                    && area.Area.cy > 0
                {
                    w = area.Area.cx as u32;
                    h = area.Area.cy as u32;
                }
                self.size = (w, h);
                return Ok(());
            }
        }
        Err(DecodeError::Api("decoder offers no NV12 output".into()))
    }

    /// Feeds one access unit; appends any pictures that became available.
    /// After `FormatChanged` the caller drops this decoder and feeds the same
    /// unit to a new one. Renegotiating in place allocates another set of
    /// surfaces, and some drivers keep the old set until the decoder is gone.
    pub fn decode(&mut self, data: &[u8], pts_100ns: i64, out: &mut Vec<DecodedFrame>) -> Result<(), DecodeError> {
        // SAFETY: the memory buffer is locked only while copying `data` into it.
        let sample = unsafe {
            let buf = MFCreateMemoryBuffer(data.len() as u32)?;
            let mut ptr = std::ptr::null_mut();
            buf.Lock(&mut ptr, None, None)?;
            std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
            buf.Unlock()?;
            buf.SetCurrentLength(data.len() as u32)?;
            let s = MFCreateSample()?;
            s.AddBuffer(&buf)?;
            s.SetSampleTime(pts_100ns)?;
            s
        };
        // SAFETY: valid sample; on NOTACCEPTING we drain and retry once.
        unsafe {
            match self.transform.ProcessInput(0, &sample, 0) {
                Ok(()) => {}
                Err(e) if e.code() == MF_E_NOTACCEPTING => {
                    self.drain(out)?;
                    self.transform.ProcessInput(0, &sample, 0)?;
                }
                Err(e) => return Err(e.into()),
            }
        }
        self.drain(out)
    }

    fn drain(&mut self, out: &mut Vec<DecodedFrame>) -> Result<(), DecodeError> {
        loop {
            let mut buffers = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: std::mem::ManuallyDrop::new(None),
                dwStatus: 0,
                pEvents: std::mem::ManuallyDrop::new(None),
            }];
            let mut status = 0u32;
            // SAFETY: the decoder provides the sample (D3D mode); we take
            // ownership out of the ManuallyDrop fields exactly once.
            let (r, sample) = unsafe {
                let r = self.transform.ProcessOutput(0, &mut buffers, &mut status);
                let s = std::mem::ManuallyDrop::take(&mut buffers[0].pSample);
                drop(std::mem::ManuallyDrop::take(&mut buffers[0].pEvents));
                (r, s)
            };
            match r {
                Ok(()) => {}
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    if self.started {
                        return Err(DecodeError::FormatChanged);
                    }
                    self.select_output()?;
                    continue;
                }
                Err(e) => return Err(e.into()),
            }
            let Some(sample) = sample else { continue };
            self.started = true;
            // SAFETY: decoder output samples hold one DXGI buffer.
            unsafe {
                let buffer = sample.GetBufferByIndex(0)?;
                let dxgi: IMFDXGIBuffer = buffer.cast()?;
                let mut tex: *mut std::ffi::c_void = std::ptr::null_mut();
                dxgi.GetResource(&ID3D11Texture2D::IID, &mut tex)?;
                let texture = ID3D11Texture2D::from_raw(tex);
                let slice = dxgi.GetSubresourceIndex()?;
                let pts = sample.GetSampleTime().unwrap_or(0);
                out.push(DecodedFrame {
                    texture,
                    slice,
                    width: self.size.0,
                    height: self.size.1,
                    pts_100ns: pts,
                    _sample: sample,
                });
            }
        }
    }
}

impl Drop for H264Decoder {
    fn drop(&mut self) {
        // SAFETY: teardown messages; failures are irrelevant here.
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, 0);
        }
    }
}

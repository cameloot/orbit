use orbit_core::VideoCodec;
use orbit_gpu::GpuDevice;
use windows::Win32::Graphics::Direct3D11::{D3D11_DECODER_PROFILE_HEVC_VLD_MAIN, ID3D11Texture2D};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::Variant::VARIANT;
use windows::core::Interface;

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
}

// SAFETY: used from a single playback thread.
unsafe impl Send for H264Decoder {}

/// Whether this PC can decode HEVC in hardware: the Microsoft HEVC decoder
/// (built in on many PCs, otherwise the "HEVC Video Extensions" from the
/// Microsoft Store) and a GPU with an HEVC Main DXVA profile.
pub fn hevc_supported(gpu: &GpuDevice) -> bool {
    // SAFETY: COM creation probe (released on drop) and D3D11 video-device
    // queries with valid out-pointers.
    unsafe {
        let mft: windows::core::Result<IMFTransform> =
            CoCreateInstance(&CLSID_MSH265DecoderMFT, None, CLSCTX_INPROC_SERVER);
        if mft.is_err() {
            return false;
        }
        let n = gpu.video_device.GetVideoDecoderProfileCount();
        (0..n)
            .any(|i| gpu.video_device.GetVideoDecoderProfile(i).is_ok_and(|p| p == D3D11_DECODER_PROFILE_HEVC_VLD_MAIN))
    }
}

impl H264Decoder {
    pub fn new(gpu: &GpuDevice, codec: VideoCodec) -> Result<Self, DecodeError> {
        let (clsid, subtype) = match codec {
            VideoCodec::H264 => (CLSID_MSH264DecoderMFT, MFVideoFormat_H264),
            VideoCodec::Hevc => (CLSID_MSH265DecoderMFT, MFVideoFormat_HEVC),
        };
        // SAFETY: COM calls on owned interfaces; pointers outlive the calls.
        unsafe {
            let transform: IMFTransform =
                CoCreateInstance(&clsid, None, CLSCTX_INPROC_SERVER).map_err(|_| DecodeError::NoDecoder)?;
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
            let mut d = Self { transform, _manager: manager, size: (0, 0) };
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
                self.transform.SetOutputType(0, &t, 0)?;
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
                    self.select_output()?;
                    continue;
                }
                Err(e) => return Err(e.into()),
            }
            let Some(sample) = sample else { continue };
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

    /// Discards decoder state (e.g. on a new stream epoch).
    pub fn flush(&mut self) {
        // SAFETY: plain COM call.
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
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

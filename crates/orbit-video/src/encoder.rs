//! Hardware H.264 / HEVC / AV1 encoder through a Media Foundation async
//! MFT (NVENC, AMF and Quick Sync expose them on GPUs that have them).

use std::collections::VecDeque;
use std::time::Instant;

use orbit_core::{EncoderPreference, VideoCodec};
use orbit_gpu::GpuDevice;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Variant::VARIANT;
use windows::core::{GUID, Interface};

use crate::mf::{av1_obus, has_nal, sample_bytes, set_bt709, string_attr, video_type};
use crate::{EncoderInfo, Vendor, VideoError};

fn vendor_of(id: &str) -> Vendor {
    let id = id.to_ascii_uppercase();
    if id.contains("VEN_10DE") || id.contains("NVIDIA") || id.contains("NVENC") {
        Vendor::Nvidia
    } else if id.contains("VEN_1002")
        || id.contains("VEN_1022")
        || id.contains("AMD")
        || id.contains("AMF")
        || id.contains("ADVANCED MICRO DEVICES")
    {
        Vendor::Amd
    } else if id.contains("VEN_8086") || id.contains("INTEL") || id.contains("QUICK SYNC") {
        Vendor::Intel
    } else {
        Vendor::Other
    }
}

struct Candidate {
    info: EncoderInfo,
    activate: IMFActivate,
    luid: Option<u64>,
}

fn subtype(codec: VideoCodec) -> GUID {
    match codec {
        VideoCodec::H264 => MFVideoFormat_H264,
        VideoCodec::Hevc => MFVideoFormat_HEVC,
        VideoCodec::Av1 => MFVideoFormat_AV1,
    }
}

fn enumerate(codec: VideoCodec) -> windows::core::Result<Vec<Candidate>> {
    let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 };
    let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: subtype(codec) };
    let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    // SAFETY: MF allocates `list` (CoTaskMemAlloc) with `count` entries; we take
    // ownership of each entry and free the array.
    unsafe {
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input),
            Some(&output),
            &mut list,
            &mut count,
        )?;
        let mut out = Vec::new();
        for i in 0..count as usize {
            if let Some(a) = std::ptr::read(list.add(i)) {
                let name = string_attr(&a, &MFT_FRIENDLY_NAME_Attribute).unwrap_or_else(|| "H.264".into());
                let vendor = string_attr(&a, &MFT_ENUM_HARDWARE_VENDOR_ID_Attribute)
                    .map(|v| vendor_of(&v))
                    .unwrap_or(Vendor::Other);
                let vendor = if vendor == Vendor::Other { vendor_of(&name) } else { vendor };
                let luid = a.GetUINT64(&MFT_ENUM_ADAPTER_LUID).ok();
                out.push(Candidate { info: EncoderInfo { name, vendor, hardware: true }, activate: a, luid });
            }
        }
        if !list.is_null() {
            windows::Win32::System::Com::CoTaskMemFree(Some(list as *const _));
        }
        Ok(out)
    }
}

/// Hardware encoders present on this machine (for Settings).
pub fn detect_encoders() -> Vec<EncoderInfo> {
    let Ok(_mf) = crate::mf::MfRuntime::start() else { return Vec::new() };
    let mut v: Vec<EncoderInfo> =
        enumerate(VideoCodec::H264).map(|v| v.into_iter().map(|c| c.info).collect()).unwrap_or_default();
    for codec in [VideoCodec::Hevc, VideoCodec::Av1] {
        v.extend(enumerate(codec).map(|v| v.into_iter().map(|c| c.info).collect::<Vec<_>>()).unwrap_or_default());
    }
    v
}

/// Codecs besides H.264 with a hardware encoder on the GPU used for capture.
pub fn encoder_codecs(gpu: &GpuDevice) -> orbit_core::CodecSet {
    let Ok(_mf) = crate::mf::MfRuntime::start() else { return orbit_core::CodecSet::NONE };
    let has = |codec| {
        enumerate(codec).map(|v| v.iter().any(|c| c.luid.is_none_or(|l| l == gpu.adapter_luid))).unwrap_or(false)
    };
    orbit_core::CodecSet::of(has(VideoCodec::Hevc), has(VideoCodec::Av1))
}

pub struct EncodedPacket {
    pub data: Vec<u8>,
    pub keyframe: bool,
    pub pts_100ns: i64,
    pub latency_ms: f32,
}

/// Rate control of one encoder.
#[derive(Debug, Clone, Copy)]
pub struct RateControl {
    pub kbps: u32,
    /// Media Foundation quality/speed hint (0 fast .. 100 quality).
    pub quality: u32,
    /// CBR buffer: how long a burst (a keyframe, a detailed scene) may
    /// borrow bits before the rate is enforced.
    pub vbv_ms: u32,
    /// Periodic keyframe interval; keyframes are also forced on demand
    /// (joins, loss recovery), so this can be long.
    pub gop_secs: u32,
}

impl RateControl {
    /// Keyframes every 10 s: each one is a bitrate spike that weak links
    /// feel as a hitch, and joins/loss already force one on demand.
    pub fn standard(kbps: u32) -> Self {
        Self { kbps, quality: 100, vbv_ms: 500, gop_secs: 10 }
    }

    fn buffer_bits(&self, kbps: u32) -> u32 {
        (u64::from(kbps) * u64::from(self.vbv_ms)).min(u64::from(u32::MAX)) as u32
    }
}

pub struct H264Encoder {
    transform: IMFTransform,
    events: IMFMediaEventGenerator,
    codec: ICodecAPI,
    _manager: IMFDXGIDeviceManager,
    pub info: EncoderInfo,
    input_id: u32,
    output_id: u32,
    provides_samples: bool,
    output_size: u32,
    need_input: u32,
    sequence_header: Vec<u8>,
    vcodec: VideoCodec,
    frame_duration: i64,
    submitted: VecDeque<(i64, Instant)>,
    rate: RateControl,
}

// SAFETY: the MFT is free-threaded (async hardware MFT) and used from one
// pipeline thread at a time.
unsafe impl Send for H264Encoder {}

fn set(codec: &ICodecAPI, key: &GUID, value: VARIANT) -> bool {
    // SAFETY: GUID/VARIANT pointers are valid for the call.
    let ok = unsafe { codec.SetValue(key, &value).is_ok() };
    if !ok && *key != CODECAPI_AVEncVideoForceKeyFrame {
        // Drivers differ in what they accept; log once per setting at start.
        tracing::info!(setting = ?key, "encoder ignored setting");
    }
    ok
}

impl H264Encoder {
    pub fn new(
        gpu: &GpuDevice,
        width: u32,
        height: u32,
        fps: u32,
        rate: RateControl,
        preference: EncoderPreference,
        codec: VideoCodec,
    ) -> Result<Self, VideoError> {
        let mut candidates = enumerate(codec)?;
        // Same GPU as our D3D device first, then the user's vendor preference.
        candidates.sort_by_key(|c| {
            (
                match c.luid {
                    Some(l) if l == gpu.adapter_luid => 0,
                    None => 1,
                    _ => 2,
                },
                !c.info.matches(preference),
            )
        });
        let mut last_err = VideoError::NoEncoder;
        for c in candidates {
            match Self::open(gpu, &c, width, height, fps, rate, codec) {
                Ok(e) => return Ok(e),
                Err(e) => {
                    tracing::warn!(error = %e, "encoder candidate rejected");
                    // SAFETY: plain COM call; the transform it created is gone.
                    let _ = unsafe { c.activate.ShutdownObject() };
                    last_err = e;
                }
            }
        }
        Err(last_err)
    }

    #[allow(clippy::too_many_arguments)]
    fn open(
        gpu: &GpuDevice,
        c: &Candidate,
        width: u32,
        height: u32,
        fps: u32,
        rate: RateControl,
        vcodec: VideoCodec,
    ) -> Result<Self, VideoError> {
        // SAFETY: COM calls on interfaces we own; all pointers outlive the calls.
        unsafe {
            let transform: IMFTransform = c.activate.ActivateObject()?;
            let attrs = transform.GetAttributes()?;
            attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
            if attrs.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) == 0 {
                return Err(VideoError::Api("encoder is not D3D11 aware".into()));
            }

            let mut token = 0u32;
            let mut manager = None;
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager = manager.ok_or(VideoError::NoEncoder)?;
            manager.ResetDevice(&gpu.device, token)?;
            transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)?;

            let (mut input_id, mut output_id) = (0u32, 0u32);
            if transform
                .GetStreamIDs(std::slice::from_mut(&mut input_id), std::slice::from_mut(&mut output_id))
                .is_err()
            {
                (input_id, output_id) = (0, 0);
            }

            // Rate control before media types (some encoders lock it afterwards).
            let codec: ICodecAPI = transform.cast()?;
            let bps = rate.kbps.saturating_mul(1000);
            // CBR: peak-constrained VBR was not honoured by AMF (75 Mbps
            // bursts with 35 configured), and bursts are what cause loss on
            // VPN links. CBR with a short VBV keeps the rate flat while still
            // letting keyframes borrow bits.
            set(&codec, &CODECAPI_AVEncCommonRateControlMode, VARIANT::from(eAVEncCommonRateControlMode_CBR.0 as u32));
            set(&codec, &CODECAPI_AVEncCommonMeanBitRate, VARIANT::from(bps));
            set(&codec, &CODECAPI_AVEncCommonBufferSize, VARIANT::from(rate.buffer_bits(rate.kbps)));
            set(&codec, &CODECAPI_AVEncMPVDefaultBPictureCount, VARIANT::from(0u32));
            set(&codec, &CODECAPI_AVEncMPVGOPSize, VARIANT::from(fps.saturating_mul(rate.gop_secs.max(1))));
            // Low-latency mode is left OFF on purpose: on AMF it switches to the
            // ultra-low-latency usage, which caps bits per frame and visibly
            // hurts quality. Without B-frames the added delay is ~1 frame.
            set(&codec, &CODECAPI_AVEncCommonQualityVsSpeed, VARIANT::from(rate.quality.min(100)));

            let out_type = video_type(&subtype(vcodec), width, height, fps)?;
            out_type.SetUINT32(&MF_MT_AVG_BITRATE, bps)?;
            let profile = match vcodec {
                VideoCodec::H264 => eAVEncH264VProfile_High.0 as u32,
                VideoCodec::Hevc => eAVEncH265VProfile_Main_420_8.0 as u32,
                VideoCodec::Av1 => eAVEncAV1VProfile_Main_420_8.0 as u32,
            };
            out_type.SetUINT32(&MF_MT_MPEG2_PROFILE, profile)?;
            if transform.SetOutputType(output_id, &out_type, 0).is_err() {
                // Some drivers refuse explicit profile negotiation but accept
                // a hardware-selected profile for the same format.
                let fallback = video_type(&subtype(vcodec), width, height, fps)?;
                fallback.SetUINT32(&MF_MT_AVG_BITRATE, bps)?;
                transform.SetOutputType(output_id, &fallback, 0)?;
            }

            let mut in_set = false;
            let mut i = 0;
            while let Ok(t) = transform.GetInputAvailableType(input_id, i) {
                i += 1;
                if t.GetGUID(&MF_MT_SUBTYPE).ok() == Some(MFVideoFormat_NV12) {
                    t.SetUINT64(&MF_MT_FRAME_SIZE, crate::mf::pack(width, height))?;
                    t.SetUINT64(&MF_MT_FRAME_RATE, crate::mf::pack(fps, 1))?;
                    t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
                    set_bt709(&t)?;
                    if transform.SetInputType(input_id, &t, 0).is_ok() {
                        in_set = true;
                        break;
                    }
                }
            }
            if !in_set {
                return Err(VideoError::Api("encoder does not accept NV12".into()));
            }

            let info = transform.GetOutputStreamInfo(output_id)?;
            let provides_samples = info.dwFlags
                & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0 as u32)
                != 0;

            let mut sequence_header = Vec::new();
            if let Ok(t) = transform.GetOutputCurrentType(output_id)
                && let Ok(n) = t.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER)
            {
                sequence_header.resize(n as usize, 0);
                if t.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut sequence_header, None).is_err() {
                    sequence_header.clear();
                }
            }

            if vcodec == VideoCodec::Av1 && av1_obus(&sequence_header, 1).first().is_none_or(|r| r.start != 0) {
                // Only a sequence header OBU can go in front of a keyframe.
                sequence_header.clear();
            }

            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            let events: IMFMediaEventGenerator = transform.cast()?;
            tracing::info!(encoder = %c.info.name, codec = ?vcodec, width, height, fps, kbps = rate.kbps, vbv_ms = rate.vbv_ms, gop_secs = rate.gop_secs, "hardware encoder ready");
            Ok(Self {
                transform,
                events,
                codec,
                _manager: manager,
                info: c.info.clone(),
                input_id,
                output_id,
                provides_samples,
                output_size: info.cbSize.max(1 << 20),
                need_input: 0,
                sequence_header,
                vcodec,
                frame_duration: 10_000_000 / i64::from(fps.max(1)),
                submitted: VecDeque::new(),
                rate,
            })
        }
    }

    /// Drains pending encoder events without blocking; returns finished packets.
    pub fn poll(&mut self, out: &mut Vec<EncodedPacket>) -> Result<(), VideoError> {
        loop {
            // SAFETY: non-blocking event query on our MFT.
            let ev = match unsafe { self.events.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                Ok(e) => e,
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => return Ok(()),
                Err(e) => return Err(e.into()),
            };
            // SAFETY: event objects are valid until dropped.
            let kind = unsafe { ev.GetType()? };
            let kind = MF_EVENT_TYPE(kind as i32);
            if kind == METransformNeedInput {
                self.need_input = self.need_input.saturating_add(1);
            } else if kind == METransformHaveOutput {
                self.drain_one(out)?;
            }
        }
    }

    /// Changes the target bitrate while encoding. Returns `false` when the
    /// encoder does not support it (the caller then recreates the encoder).
    pub fn set_bitrate(&mut self, kbps: u32) -> bool {
        let bps = kbps.saturating_mul(1000);
        if !set(&self.codec, &CODECAPI_AVEncCommonMeanBitRate, VARIANT::from(bps)) {
            return false;
        }
        set(&self.codec, &CODECAPI_AVEncCommonBufferSize, VARIANT::from(self.rate.buffer_bits(kbps)));
        true
    }

    pub fn can_accept(&self) -> bool {
        self.need_input > 0 && self.submitted.len() < 3
    }

    pub fn has_inflight(&self) -> bool {
        !self.submitted.is_empty()
    }

    /// Submits one NV12 surface. The surface must not be modified until the
    /// encoder has produced the corresponding packet (the pipeline uses a ring).
    pub fn submit(&mut self, surface: &ID3D11Texture2D, pts_100ns: i64, keyframe: bool) -> Result<(), VideoError> {
        if !self.can_accept() {
            return Err(VideoError::Api("encoder not ready for input".into()));
        }
        // SAFETY: the DXGI buffer references `surface`, which the caller keeps
        // alive in its ring; all other pointers are locals.
        unsafe {
            let buffer = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, surface, 0, false)?;
            if let Ok(b2) = buffer.cast::<IMF2DBuffer>()
                && let Ok(len) = b2.GetContiguousLength()
            {
                let _ = buffer.SetCurrentLength(len);
            }
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(pts_100ns)?;
            sample.SetSampleDuration(self.frame_duration)?;
            if keyframe {
                set(&self.codec, &CODECAPI_AVEncVideoForceKeyFrame, VARIANT::from(1u32));
            }
            self.transform.ProcessInput(self.input_id, &sample, 0)?;
        }
        self.need_input -= 1;
        self.submitted.push_back((pts_100ns, Instant::now()));
        if self.submitted.len() > 64 {
            self.submitted.pop_front();
        }
        Ok(())
    }

    fn drain_one(&mut self, out: &mut Vec<EncodedPacket>) -> Result<(), VideoError> {
        // SAFETY: output buffer struct is fully initialized; any sample placed
        // into it by the MFT is taken out of the ManuallyDrop and released.
        unsafe {
            let own_sample = if self.provides_samples {
                None
            } else {
                let s = MFCreateSample()?;
                s.AddBuffer(&MFCreateMemoryBuffer(self.output_size)?)?;
                Some(s)
            };
            let mut buffers = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: self.output_id,
                pSample: std::mem::ManuallyDrop::new(own_sample),
                dwStatus: 0,
                pEvents: std::mem::ManuallyDrop::new(None),
            }];
            let mut status = 0u32;
            let r = self.transform.ProcessOutput(0, &mut buffers, &mut status);
            let sample = std::mem::ManuallyDrop::take(&mut buffers[0].pSample);
            drop(std::mem::ManuallyDrop::take(&mut buffers[0].pEvents));
            match r {
                Ok(()) => {}
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    let t = self.transform.GetOutputAvailableType(self.output_id, 0)?;
                    self.transform.SetOutputType(self.output_id, &t, 0)?;
                    return Ok(());
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                Err(e) => return Err(e.into()),
            }
            let Some(sample) = sample else { return Ok(()) };
            let mut data = sample_bytes(&sample)?;
            let keyframe = sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0
                || match self.vcodec {
                    VideoCodec::H264 => has_nal(&data, 5, false),
                    VideoCodec::Hevc => (16..=21).any(|t| has_nal(&data, t, true)),
                    VideoCodec::Av1 => false,
                };
            let pts = sample.GetSampleTime().unwrap_or(0);
            self.ensure_headers(&mut data, keyframe);
            let latency_ms = match self.submitted.iter().position(|(p, _)| *p == pts) {
                Some(i) => {
                    let (_, t) = self.submitted[i];
                    self.submitted.drain(..=i);
                    t.elapsed().as_secs_f32() * 1000.0
                }
                None => self.submitted.pop_front().map_or(0.0, |(_, t)| t.elapsed().as_secs_f32() * 1000.0),
            };
            out.push(EncodedPacket { data, keyframe, pts_100ns: pts, latency_ms });
        }
        Ok(())
    }
}

impl H264Encoder {
    /// Parameter sets must precede each keyframe so a viewer can start
    /// there. Some encoders only report them in the media type, or only on
    /// the first keyframe: those are remembered and put back.
    fn ensure_headers(&mut self, data: &mut Vec<u8>, keyframe: bool) {
        match self.vcodec {
            VideoCodec::Av1 => {
                // Sequence header OBU (type 1), after the temporal delimiter (2).
                if let Some(r) = av1_obus(data, 1).first() {
                    self.sequence_header = data[r.clone()].to_vec();
                } else if keyframe && !self.sequence_header.is_empty() {
                    let at = av1_obus(data, 2).first().filter(|r| r.start == 0).map_or(0, |r| r.end);
                    data.splice(at..at, self.sequence_header.iter().copied());
                }
            }
            codec => {
                let hevc = codec == VideoCodec::Hevc;
                let params: &[u8] = if hevc { &[32, 33, 34] } else { &[7, 8] };
                // Keep each individual parameter independently: drivers may
                // emit headers only once, or in separate output samples.
                // Use only Annex B NALs, never prepend an opaque config blob.
                let mut cache = Vec::new();
                let mut missing = false;
                for &kind in params {
                    if let Some(unit) = crate::mf::annexb_nal(data, kind, hevc) {
                        cache.extend_from_slice(unit);
                    } else if let Some(unit) = crate::mf::annexb_nal(&self.sequence_header, kind, hevc) {
                        cache.extend_from_slice(unit);
                        if keyframe {
                            missing = true;
                        }
                    }
                }
                if missing {
                    // Prepend the ordered full set, not only a missing PPS
                    // before its SPS (which some decoders reject).
                    data.splice(0..0, cache.iter().copied());
                }
                if !cache.is_empty() {
                    self.sequence_header = cache;
                }
            }
        }
    }
}

impl Drop for H264Encoder {
    fn drop(&mut self) {
        // SAFETY: plain COM calls; failures during teardown are irrelevant.
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, 0);
            // Asynchronous MFTs hold on to their event queue, session and
            // surfaces until they are shut down explicitly.
            if let Ok(s) = self.transform.cast::<IMFShutdown>() {
                let _ = s.Shutdown();
            }
        }
    }
}

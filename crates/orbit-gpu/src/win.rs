use windows::Win32::Foundation::{HMODULE, RECT};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO,
    IDXGIAdapter3, IDXGIDevice, IDXGIFactory1,
};
use windows::core::Interface;

use crate::GpuError;

/// Hardware D3D11 device shared across the media pipeline.
#[derive(Clone)]
pub struct GpuDevice {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    pub video_device: ID3D11VideoDevice,
    pub video_context: ID3D11VideoContext1,
    pub adapter_name: String,
    /// Adapter LUID packed as `(HighPart << 32) | LowPart`, used to pick the
    /// hardware encoder/decoder that lives on the same GPU.
    pub adapter_luid: u64,
}

// SAFETY: the device is created with multithread protection enabled
// (ID3D11Multithread::SetMultithreadProtected), which serializes immediate
// context access internally. D3D11 devices are free-threaded.
unsafe impl Send for GpuDevice {}
unsafe impl Sync for GpuDevice {}

impl GpuDevice {
    pub fn create() -> Result<Self, GpuError> {
        let mut device = None;
        let mut context = None;
        let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
        // SAFETY: out-pointers reference live locals for the duration of the call.
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .map_err(|_| GpuError::NoDevice)?;
        }
        let device: ID3D11Device = device.ok_or(GpuError::NoDevice)?;
        let context: ID3D11DeviceContext = context.ok_or(GpuError::NoDevice)?;
        let mt: ID3D11Multithread = context.cast()?;
        // SAFETY: plain COM method calls on valid interfaces.
        let (adapter_name, adapter_luid) = unsafe {
            let _ = mt.SetMultithreadProtected(true);
            let dxgi: IDXGIDevice = device.cast()?;
            let desc = dxgi.GetAdapter()?.GetDesc()?;
            let end = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
            let luid = ((desc.AdapterLuid.HighPart as u32 as u64) << 32) | desc.AdapterLuid.LowPart as u64;
            (String::from_utf16_lossy(&desc.Description[..end]), luid)
        };
        let video_device: ID3D11VideoDevice = device.cast().map_err(|_| GpuError::NoDevice)?;
        let video_context: ID3D11VideoContext1 = context.cast().map_err(|_| GpuError::NoDevice)?;
        tracing::info!(adapter = %adapter_name, "D3D11 device ready");
        Ok(Self { device, context, video_device, video_context, adapter_name, adapter_luid })
    }

    pub fn texture(
        &self,
        w: u32,
        h: u32,
        format: DXGI_FORMAT,
        bind: D3D11_BIND_FLAG,
    ) -> Result<ID3D11Texture2D, GpuError> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: bind.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut tex = None;
        // SAFETY: `desc` and `tex` are valid for the call.
        unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut tex))? };
        tex.ok_or(GpuError::Api("CreateTexture2D returned null".into()))
    }

    /// NV12 surface usable as video-processor output and encoder input.
    pub fn encoder_surface(&self, w: u32, h: u32) -> Result<ID3D11Texture2D, GpuError> {
        self.texture(w, h, DXGI_FORMAT_NV12, D3D11_BIND_RENDER_TARGET | D3D11_BIND_VIDEO_ENCODER)
            .or_else(|_| self.texture(w, h, DXGI_FORMAT_NV12, D3D11_BIND_RENDER_TARGET))
    }

    pub fn copy(&self, dst: &ID3D11Texture2D, src: &ID3D11Texture2D) {
        // SAFETY: both resources belong to this device and have identical size/format.
        unsafe { self.context.CopyResource(dst, src) };
    }

    pub fn flush(&self) {
        // SAFETY: plain COM call.
        unsafe { self.context.Flush() };
    }

    /// The driver reset or removed the GPU (a timeout recovery, a driver
    /// update): everything made on this device is dead and must be created
    /// again on a new one.
    pub fn is_lost(&self) -> bool {
        // SAFETY: plain COM call.
        unsafe { self.device.GetDeviceRemovedReason().is_err() }
    }

    /// Video memory this process uses on the device's GPU, and the budget
    /// Windows gives it right now, in bytes.
    pub fn memory_use(&self) -> Option<(u64, u64)> {
        let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        // SAFETY: COM calls on interfaces owned here; `info` outlives the call.
        unsafe {
            let dxgi: IDXGIDevice = self.device.cast().ok()?;
            let adapter: IDXGIAdapter3 = dxgi.GetAdapter().ok()?.cast().ok()?;
            adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info).ok()?;
        }
        Some((info.CurrentUsage, info.Budget))
    }
}

/// A GPU as DXGI lists it.
#[derive(Debug, Clone)]
pub struct AdapterInfo {
    pub name: String,
    /// User-mode driver version, as Device Manager shows it.
    pub driver: String,
    pub dedicated_mb: u64,
    pub shared_mb: u64,
}

/// Hardware GPUs in the system (Microsoft's software renderer left out).
pub fn adapters() -> Vec<AdapterInfo> {
    let mut out = Vec::new();
    // SAFETY: COM calls on interfaces owned here; the GUID outlives the call.
    unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else { return out };
        let mut i = 0;
        while let Ok(adapter) = factory.EnumAdapters1(i) {
            i += 1;
            let Ok(desc) = adapter.GetDesc1() else { continue };
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                continue;
            }
            let end = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
            let driver = adapter.CheckInterfaceSupport(&IDXGIDevice::IID).map_or_else(
                |_| "?".to_owned(),
                |v| {
                    let v = v as u64;
                    format!("{}.{}.{}.{}", v >> 48, (v >> 32) & 0xFFFF, (v >> 16) & 0xFFFF, v & 0xFFFF)
                },
            );
            out.push(AdapterInfo {
                name: String::from_utf16_lossy(&desc.Description[..end]),
                driver,
                dedicated_mb: desc.DedicatedVideoMemory as u64 >> 20,
                shared_mb: desc.SharedSystemMemory as u64 >> 20,
            });
        }
    }
    out
}

pub fn texture_size(tex: &ID3D11Texture2D) -> (u32, u32, DXGI_FORMAT) {
    let mut d = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: `d` is a valid out-pointer.
    unsafe { tex.GetDesc(&mut d) };
    (d.Width, d.Height, d.Format)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorSpace {
    /// sRGB / BT.709 primaries, full range RGB (desktop surfaces).
    Rgb,
    /// BT.709 YCbCr, limited (studio) range: HD video.
    Bt709Limited,
    /// BT.601 YCbCr, limited range: SD video.
    Bt601Limited,
}

impl ColorSpace {
    fn dxgi(self) -> DXGI_COLOR_SPACE_TYPE {
        match self {
            Self::Rgb => DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
            Self::Bt709Limited => DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
            Self::Bt601Limited => DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601,
        }
    }

    fn is_yuv(self) -> bool {
        !matches!(self, Self::Rgb)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

impl Rect {
    pub fn full(w: u32, h: u32) -> Self {
        Self { x: 0, y: 0, w, h }
    }

    pub fn fit(src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> Self {
        let (x, y, w, h) = crate::fit_rect(src_w, src_h, dst_w, dst_h);
        Self { x, y, w, h }
    }

    fn win(self) -> RECT {
        RECT {
            left: self.x as i32,
            top: self.y as i32,
            right: (self.x + self.w) as i32,
            bottom: (self.y + self.h) as i32,
        }
    }
}

/// Scales and converts between surfaces with the D3D11 video processor.
pub struct VideoConverter {
    gpu: GpuDevice,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    in_size: (u32, u32),
    out_size: (u32, u32),
    in_views: Vec<(usize, u32, ID3D11VideoProcessorInputView)>,
    out_views: Vec<(usize, ID3D11VideoProcessorOutputView)>,
}

// SAFETY: see GpuDevice; the converter is used from one thread at a time.
unsafe impl Send for VideoConverter {}

const VIEW_CACHE: usize = 24;

impl VideoConverter {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        gpu: &GpuDevice,
        in_size: (u32, u32),
        in_format: DXGI_FORMAT,
        in_space: ColorSpace,
        out_size: (u32, u32),
        out_format: DXGI_FORMAT,
        out_space: ColorSpace,
        fps: u32,
    ) -> Result<Self, GpuError> {
        let rate = DXGI_RATIONAL { Numerator: fps.max(1), Denominator: 1 };
        let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: in_size.0,
            InputHeight: in_size.1,
            OutputFrameRate: rate,
            OutputWidth: out_size.0,
            OutputHeight: out_size.1,
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_QUALITY,
        };
        // SAFETY: COM calls with valid descriptors; returned interfaces are owned.
        unsafe {
            let enumerator = gpu.video_device.CreateVideoProcessorEnumerator(&content)?;
            if let Ok(e1) = enumerator.cast::<ID3D11VideoProcessorEnumerator1>()
                && !e1
                    .CheckVideoProcessorFormatConversion(in_format, in_space.dxgi(), out_format, out_space.dxgi())
                    .map(|b| b.as_bool())
                    .unwrap_or(true)
            {
                return Err(GpuError::Unsupported);
            }
            let processor = gpu.video_device.CreateVideoProcessor(&enumerator, 0)?;
            let vc = &gpu.video_context;
            vc.VideoProcessorSetStreamFrameFormat(&processor, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
            vc.VideoProcessorSetStreamColorSpace1(&processor, 0, in_space.dxgi());
            vc.VideoProcessorSetOutputColorSpace1(&processor, out_space.dxgi());
            // Disable driver "enhancements" (sharpening, denoise, auto contrast):
            // the goal is faithful reproduction of the source.
            vc.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            let black = if out_space.is_yuv() {
                D3D11_VIDEO_COLOR {
                    Anonymous: D3D11_VIDEO_COLOR_0 {
                        YCbCr: D3D11_VIDEO_COLOR_YCbCrA { Y: 16.0 / 255.0, Cb: 0.5, Cr: 0.5, A: 1.0 },
                    },
                }
            } else {
                D3D11_VIDEO_COLOR {
                    Anonymous: D3D11_VIDEO_COLOR_0 { RGBA: D3D11_VIDEO_COLOR_RGBA { R: 0.0, G: 0.0, B: 0.0, A: 1.0 } },
                }
            };
            vc.VideoProcessorSetOutputBackgroundColor(&processor, out_space.is_yuv(), &black);
            Ok(Self {
                gpu: gpu.clone(),
                enumerator,
                processor,
                in_size,
                out_size,
                in_views: Vec::new(),
                out_views: Vec::new(),
            })
        }
    }

    pub fn input_size(&self) -> (u32, u32) {
        self.in_size
    }

    pub fn output_size(&self) -> (u32, u32) {
        self.out_size
    }

    fn input_view(&mut self, tex: &ID3D11Texture2D, slice: u32) -> Result<ID3D11VideoProcessorInputView, GpuError> {
        let key = tex.as_raw() as usize;
        if let Some((_, _, v)) = self.in_views.iter().find(|(k, s, _)| *k == key && *s == slice) {
            return Ok(v.clone());
        }
        let desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: slice },
            },
        };
        let mut view = None;
        // SAFETY: valid resource/enumerator/desc; out-pointer is a live local.
        unsafe { self.gpu.video_device.CreateVideoProcessorInputView(tex, &self.enumerator, &desc, Some(&mut view))? };
        let view = view.ok_or(GpuError::Api("null input view".into()))?;
        if self.in_views.len() >= VIEW_CACHE {
            self.in_views.clear();
        }
        // The view holds a reference to the texture, so the pointer key stays unique.
        self.in_views.push((key, slice, view.clone()));
        Ok(view)
    }

    fn output_view(&mut self, tex: &ID3D11Texture2D) -> Result<ID3D11VideoProcessorOutputView, GpuError> {
        let key = tex.as_raw() as usize;
        if let Some((_, v)) = self.out_views.iter().find(|(k, _)| *k == key) {
            return Ok(v.clone());
        }
        let desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } },
        };
        let mut view = None;
        // SAFETY: as above.
        unsafe { self.gpu.video_device.CreateVideoProcessorOutputView(tex, &self.enumerator, &desc, Some(&mut view))? };
        let view = view.ok_or(GpuError::Api("null output view".into()))?;
        if self.out_views.len() >= VIEW_CACHE {
            self.out_views.clear();
        }
        self.out_views.push((key, view.clone()));
        Ok(view)
    }

    /// Converts `src_rect` of `src` (array slice `slice`) into `dst_rect` of
    /// `dst`; the rest of `dst` is filled with black.
    pub fn blit(
        &mut self,
        src: &ID3D11Texture2D,
        slice: u32,
        src_rect: Rect,
        dst: &ID3D11Texture2D,
        dst_rect: Rect,
    ) -> Result<(), GpuError> {
        let input = self.input_view(src, slice)?;
        let output = self.output_view(dst)?;
        let vc = &self.gpu.video_context;
        let target = Rect::full(self.out_size.0, self.out_size.1).win();
        let (sr, dr) = (src_rect.win(), dst_rect.win());
        let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: std::mem::ManuallyDrop::new(Some(input)),
            ..Default::default()
        };
        // SAFETY: rects and the stream array outlive the calls; the processor,
        // views and context belong to the same device.
        let result = unsafe {
            vc.VideoProcessorSetOutputTargetRect(&self.processor, true, Some(&target));
            vc.VideoProcessorSetStreamSourceRect(&self.processor, 0, true, Some(&sr));
            vc.VideoProcessorSetStreamDestRect(&self.processor, 0, true, Some(&dr));
            vc.VideoProcessorBlt(&self.processor, &output, 0, std::slice::from_ref(&stream))
        };
        // Release the reference we moved into the ManuallyDrop field.
        // SAFETY: the field was initialized above and is dropped exactly once.
        unsafe { std::mem::ManuallyDrop::drop(&mut stream.pInputSurface) };
        result.map_err(Into::into)
    }
}

/// GPU → CPU copy of an RGBA/BGRA texture into a tightly packed buffer.
pub struct Readback {
    gpu: GpuDevice,
    staging: ID3D11Texture2D,
    size: (u32, u32),
}

// SAFETY: see GpuDevice.
unsafe impl Send for Readback {}

impl Readback {
    pub fn new(gpu: &GpuDevice, w: u32, h: u32, format: DXGI_FORMAT) -> Result<Self, GpuError> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut staging = None;
        // SAFETY: valid descriptor and out-pointer.
        unsafe { gpu.device.CreateTexture2D(&desc, None, Some(&mut staging))? };
        Ok(Self { gpu: gpu.clone(), staging: staging.ok_or(GpuError::NoDevice)?, size: (w, h) })
    }

    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// Copies `src` (same size/format) into `out` (`w*h*4` bytes, row-packed).
    pub fn read(&self, src: &ID3D11Texture2D, out: &mut [u8]) -> Result<(), GpuError> {
        let (w, h) = self.size;
        let row = w as usize * 4;
        if out.len() < row * h as usize {
            return Err(GpuError::Api("readback buffer too small".into()));
        }
        let ctx = &self.gpu.context;
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: staging texture is CPU-readable; while mapped, `pData` is valid
        // for `RowPitch * h` bytes. We copy `row` bytes per row (row <= RowPitch).
        unsafe {
            ctx.CopyResource(&self.staging, src);
            ctx.Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let base = mapped.pData as *const u8;
            let pitch = mapped.RowPitch as usize;
            for y in 0..h as usize {
                let s = std::slice::from_raw_parts(base.add(y * pitch), row);
                out[y * row..(y + 1) * row].copy_from_slice(s);
            }
            ctx.Unmap(&self.staging, 0);
        }
        Ok(())
    }
}

/// Non-blocking GPU → CPU readback through a ring of staging textures.
///
/// `submit` queues a copy; `try_take` returns the oldest finished copy without
/// waiting (D3D11_MAP_FLAG_DO_NOT_WAIT). Unlike a blocking Map, this never
/// stalls the calling thread or the shared device, which matters on the host
/// where the same device captures and encodes.
pub struct AsyncReadback {
    gpu: GpuDevice,
    slots: Vec<ID3D11Texture2D>,
    /// Indices of slots with a copy in flight, oldest first.
    pending: std::collections::VecDeque<usize>,
    next: usize,
    size: (u32, u32),
}

// SAFETY: see GpuDevice.
unsafe impl Send for AsyncReadback {}

impl AsyncReadback {
    pub fn new(gpu: &GpuDevice, w: u32, h: u32, format: DXGI_FORMAT, depth: usize) -> Result<Self, GpuError> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut slots = Vec::new();
        for _ in 0..depth.max(2) {
            let mut t = None;
            // SAFETY: valid descriptor and out-pointer.
            unsafe { gpu.device.CreateTexture2D(&desc, None, Some(&mut t))? };
            slots.push(t.ok_or(GpuError::NoDevice)?);
        }
        Ok(Self { gpu: gpu.clone(), slots, pending: Default::default(), next: 0, size: (w, h) })
    }

    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Queues a copy of `src`. Returns false (and copies nothing) when every
    /// slot is still waiting to be read.
    pub fn submit(&mut self, src: &ID3D11Texture2D) -> bool {
        if self.pending.len() >= self.slots.len() {
            return false;
        }
        let i = self.next;
        self.next = (i + 1) % self.slots.len();
        // SAFETY: same device, identical size/format.
        unsafe { self.gpu.context.CopyResource(&self.slots[i], src) };
        self.pending.push_back(i);
        true
    }

    /// Copies the oldest finished readback into `out` (row-packed RGBA/BGRA)
    /// if the GPU is done with it; never waits.
    pub fn try_take(&mut self, out: &mut [u8]) -> bool {
        let Some(&i) = self.pending.front() else { return false };
        let (w, h) = self.size;
        let row = w as usize * 4;
        if out.len() < row * h as usize {
            return false;
        }
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        let ctx = &self.gpu.context;
        // SAFETY: as in `Readback::read`; DO_NOT_WAIT returns an error instead
        // of blocking while the copy is still in progress.
        unsafe {
            if ctx
                .Map(&self.slots[i], 0, D3D11_MAP_READ, D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32, Some(&mut mapped))
                .is_err()
            {
                return false;
            }
            let base = mapped.pData as *const u8;
            let pitch = mapped.RowPitch as usize;
            for y in 0..h as usize {
                let s = std::slice::from_raw_parts(base.add(y * pitch), row);
                out[y * row..(y + 1) * row].copy_from_slice(s);
            }
            ctx.Unmap(&self.slots[i], 0);
        }
        self.pending.pop_front();
        true
    }
}

/// Current QueryPerformanceCounter time in 100 ns units: the same time base as
/// Windows Graphics Capture frame times and WASAPI QPC positions, which is what
/// keeps audio and video in sync.
pub fn qpc_100ns() -> i64 {
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    let (mut c, mut f) = (0i64, 0i64);
    // SAFETY: valid out-pointers; these calls cannot fail on supported Windows.
    unsafe {
        let _ = QueryPerformanceCounter(&mut c);
        let _ = QueryPerformanceFrequency(&mut f);
    }
    if f == 0 {
        return 0;
    }
    ((c as i128 * 10_000_000) / f as i128) as i64
}

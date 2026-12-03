use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use orbit_gpu::{AsyncReadback, ColorSpace, GpuDevice, Readback, Rect, VideoConverter};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Devices::Display::*;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MONITORINFOEXW,
    MonitorFromWindow,
};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcessId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW, SetEvent, WaitForSingleObject,
};
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::BOOL;
use windows::core::{Interface, PWSTR};

use crate::{CaptureError, CaptureSourceInfo, SourceId};

/// Per-thread WinRT initialization required before capture calls.
pub fn init_thread() {
    // SAFETY: per-thread initialization without pointer arguments; repeated calls are harmless.
    unsafe {
        let _ = windows::Win32::System::WinRT::RoInitialize(windows::Win32::System::WinRT::RO_INIT_MULTITHREADED);
    }
}

pub fn is_supported() -> bool {
    GraphicsCaptureSession::IsSupported().unwrap_or(false)
}

// ---------------------------------------------------------------- sources

pub fn list_sources() -> Vec<CaptureSourceInfo> {
    let mut v = monitors();
    v.extend(windows_list());
    v
}

fn wide_to_string(w: &[u16]) -> String {
    let end = w.iter().position(|&c| c == 0).unwrap_or(w.len());
    String::from_utf16_lossy(&w[..end])
}

/// GDI device name (\\.\DISPLAY1) → monitor model name ("DELL U2720Q").
fn monitor_friendly_names() -> Vec<(String, String)> {
    let mut out = Vec::new();
    let (mut np, mut nm) = (0u32, 0u32);
    // SAFETY: sizes are queried first; buffers are allocated to those sizes and
    // outlive the calls. Device-info structs carry their own size in the header.
    unsafe {
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm).is_err() {
            return out;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
        if QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None)
            .is_err()
        {
            return out;
        }
        for p in paths.iter().take(np as usize) {
            let mut src = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
            src.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
            src.header.size = std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
            src.header.adapterId = p.sourceInfo.adapterId;
            src.header.id = p.sourceInfo.id;
            let mut tgt = DISPLAYCONFIG_TARGET_DEVICE_NAME::default();
            tgt.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME;
            tgt.header.size = std::mem::size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32;
            tgt.header.adapterId = p.targetInfo.adapterId;
            tgt.header.id = p.targetInfo.id;
            if DisplayConfigGetDeviceInfo(&mut src.header) == 0 && DisplayConfigGetDeviceInfo(&mut tgt.header) == 0 {
                let name = wide_to_string(&tgt.monitorFriendlyDeviceName);
                if !name.is_empty() {
                    out.push((wide_to_string(&src.viewGdiDeviceName), name));
                }
            }
        }
    }
    out
}

fn monitors() -> Vec<CaptureSourceInfo> {
    unsafe extern "system" fn cb(m: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        // SAFETY: `data` is the &mut Vec passed below, alive for the enumeration.
        let list = unsafe { &mut *(data.0 as *mut Vec<HMONITOR>) };
        list.push(m);
        true.into()
    }
    let mut handles: Vec<HMONITOR> = Vec::new();
    // SAFETY: callback only touches `handles` through the LPARAM pointer.
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut handles as *mut _ as isize));
    }
    let names = monitor_friendly_names();
    let mut out: Vec<CaptureSourceInfo> = handles
        .into_iter()
        .enumerate()
        .filter_map(|(i, m)| {
            let mut info = MONITORINFOEXW::default();
            info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            // SAFETY: cbSize is set; MONITORINFOEXW starts with MONITORINFO.
            unsafe { GetMonitorInfoW(m, &mut info.monitorInfo).ok().ok()? };
            let r = info.monitorInfo.rcMonitor;
            let (w, h) = ((r.right - r.left) as u32, (r.bottom - r.top) as u32);
            let primary = info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0;
            let gdi = wide_to_string(&info.szDevice);
            let model = names.iter().find(|(g, _)| *g == gdi).map(|(_, n)| n.clone());
            let title = match model {
                Some(n) => format!("Monitor {} · {n}", i + 1),
                None => format!("Monitor {}", i + 1),
            };
            let detail = if primary { format!("{w} × {h} · principal") } else { format!("{w} × {h}") };
            Some(CaptureSourceInfo {
                id: SourceId::Monitor(m.0 as isize),
                key: format!("monitor:{gdi}"),
                title,
                detail,
                width: w,
                height: h,
                primary,
            })
        })
        .collect();
    out.sort_by_key(|s| !s.primary);
    out
}

fn process_name(pid: u32) -> Option<String> {
    // SAFETY: handle is checked and closed by the HANDLE drop guard below;
    // the buffer outlives the call and `len` is in/out.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let r = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = windows::Win32::Foundation::CloseHandle(h);
        r.ok()?;
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        let file = path.rsplit('\\').next()?.to_owned();
        Some(file.trim_end_matches(".exe").trim_end_matches(".EXE").to_owned())
    }
}

fn windows_list() -> Vec<CaptureSourceInfo> {
    unsafe extern "system" fn cb(hwnd: HWND, data: LPARAM) -> BOOL {
        // SAFETY: `data` is the &mut Vec passed below.
        let list = unsafe { &mut *(data.0 as *mut Vec<HWND>) };
        list.push(hwnd);
        true.into()
    }
    let mut handles: Vec<HWND> = Vec::new();
    // SAFETY: as above.
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut handles as *mut _ as isize));
    }
    // SAFETY: trivial call.
    let own_pid = unsafe { GetCurrentProcessId() };
    let mut out = Vec::new();
    for hwnd in handles {
        // SAFETY: all calls take a window handle that may be stale; the APIs
        // tolerate invalid handles by failing, which we treat as "skip".
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() {
                continue;
            }
            // Fullscreen games minimize when the user switches to Orbit to
            // pick them, so minimized windows are listed too.
            let minimized = IsIconic(hwnd).as_bool();
            if GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid()) {
                continue;
            }
            let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            if ex & WS_EX_TOOLWINDOW.0 != 0 {
                continue;
            }
            let mut cloaked = 0u32;
            if DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut _, 4).is_ok() && cloaked != 0 {
                continue;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == own_pid {
                continue;
            }
            let mut title = [0u16; 256];
            let n = GetWindowTextW(hwnd, &mut title);
            if n <= 0 {
                continue;
            }
            let title = String::from_utf16_lossy(&title[..n as usize]);
            let r = if minimized {
                let mut p =
                    WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
                if GetWindowPlacement(hwnd, &mut p).is_err() {
                    continue;
                }
                p.rcNormalPosition
            } else {
                let mut r = RECT::default();
                let _ = DwmGetWindowAttribute(
                    hwnd,
                    DWMWA_EXTENDED_FRAME_BOUNDS,
                    &mut r as *mut _ as *mut _,
                    std::mem::size_of::<RECT>() as u32,
                );
                r
            };
            let (w, h) = ((r.right - r.left).max(0) as u32, (r.bottom - r.top).max(0) as u32);
            if w < 64 || h < 64 {
                continue;
            }
            let app = process_name(pid).unwrap_or_default();
            if matches!(app.to_lowercase().as_str(), "textinputhost" | "applicationframehost" | "shellexperiencehost") {
                continue;
            }
            let mut detail = if app.is_empty() { format!("{w} × {h}") } else { format!("{app} · {w} × {h}") };
            if fullscreen_monitor(hwnd).is_some() {
                detail.push_str(" · tela cheia");
            } else if minimized {
                detail.push_str(" · minimizada");
            }
            out.push(CaptureSourceInfo {
                id: SourceId::Window(hwnd.0 as isize),
                key: format!("window:{}", app.to_lowercase()),
                title,
                detail,
                width: w,
                height: h,
                primary: false,
            });
        }
    }
    out
}

/// The monitor a fullscreen window covers, if `hwnd` is one (a captionless
/// window covering its whole monitor, or minimized from that state). Games in
/// exclusive fullscreen cannot be captured as a window, only as a monitor.
fn fullscreen_monitor(hwnd: HWND) -> Option<HMONITOR> {
    // SAFETY: the handle may be stale; every call fails gracefully then.
    unsafe {
        let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        if style & WS_CAPTION.0 == WS_CAPTION.0 {
            return None;
        }
        let rect = if IsIconic(hwnd).as_bool() {
            let mut p = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
            GetWindowPlacement(hwnd, &mut p).ok()?;
            p.rcNormalPosition
        } else {
            let mut r = RECT::default();
            GetWindowRect(hwnd, &mut r).ok()?;
            r
        };
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return None;
        }
        let m = info.rcMonitor;
        let covers = rect.left <= m.left && rect.top <= m.top && rect.right >= m.right && rect.bottom >= m.bottom;
        covers.then_some(monitor)
    }
}

/// What to actually capture for a source. Windows are captured as windows
/// (only that window is shown, even when the user switches away), including
/// borderless fullscreen games. A fullscreen game that is minimized (it was
/// in exclusive fullscreen and the user switched to Orbit to pick it) cannot
/// be captured as a window: its monitor is captured instead (`true`).
pub fn capture_target(id: SourceId) -> (SourceId, bool) {
    let SourceId::Window(w) = id else { return (id, false) };
    let hwnd = HWND(w as _);
    // SAFETY: a possibly stale handle only makes the call return false.
    let minimized = unsafe { IsIconic(hwnd).as_bool() };
    match fullscreen_monitor(hwnd).filter(|_| minimized) {
        Some(m) => (SourceId::Monitor(m.0 as isize), true),
        None => (id, false),
    }
}

/// True while a Direct3D application runs in exclusive fullscreen. Its
/// picture bypasses the desktop compositor, so no capture method sees it
/// (window capture is black, monitor capture shows the desktop); only the
/// game's own "borderless window" mode fixes that.
pub fn exclusive_fullscreen_running() -> bool {
    use windows::Win32::UI::Shell::{QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState};
    // SAFETY: plain query returning a value.
    unsafe { SHQueryUserNotificationState() }.is_ok_and(|s| s == QUNS_RUNNING_D3D_FULL_SCREEN)
}

// ---------------------------------------------------------------- capture

fn create_item(id: SourceId) -> Result<GraphicsCaptureItem, CaptureError> {
    let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    // SAFETY: handles come from enumeration; the API validates them and fails
    // for stale ones, which we map to SourceGone.
    unsafe {
        match id {
            SourceId::Monitor(m) => interop.CreateForMonitor(HMONITOR(m as _)),
            SourceId::Window(w) => interop.CreateForWindow(HWND(w as _)),
        }
    }
    .map_err(|_| CaptureError::SourceGone)
}

fn winrt_device(gpu: &GpuDevice) -> Result<IDirect3DDevice, CaptureError> {
    let dxgi: IDXGIDevice = gpu.device.cast()?;
    // SAFETY: valid DXGI device interface.
    let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi)? };
    Ok(inspectable.cast()?)
}

/// One frame from the capture pool. Holding it keeps the pool surface alive;
/// drop it as soon as it has been converted.
pub struct CapturedFrame {
    pub texture: ID3D11Texture2D,
    /// Valid content area inside `texture` (window capture can be smaller).
    pub content: (u32, u32),
    /// QPC-based time in 100 ns units.
    pub time_100ns: i64,
    _frame: Direct3D11CaptureFrame,
}

pub struct Capturer {
    device: IDirect3DDevice,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    _item: GraphicsCaptureItem,
    pool_size: SizeInt32,
    closed: Arc<AtomicBool>,
    /// Signaled by the compositor's FrameArrived, so the capture thread
    /// sleeps until a frame exists instead of polling for one.
    arrived: FrameSignal,
    arrived_token: i64,
    pub source_size: (u32, u32),
}

/// Auto-reset Win32 event owned by the capturer.
struct FrameSignal(HANDLE);

// SAFETY: an event handle can be signaled and waited on from any thread.
unsafe impl Send for FrameSignal {}
unsafe impl Sync for FrameSignal {}

impl Drop for FrameSignal {
    fn drop(&mut self) {
        // SAFETY: the handle came from CreateEventW and is closed once.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

// SAFETY: free-threaded frame pool; WinRT capture objects are agile.
unsafe impl Send for Capturer {}

/// Three buffers: one being converted, one ready, one being written by DWM.
const POOL_BUFFERS: i32 = 3;

impl Capturer {
    /// `min_interval_100ns`: WGC's own pacing floor (Windows 11 24H2+). By
    /// default the compositor uses a conservative interval; matching it to the
    /// target rate (or lowering it for "source" rate) avoids missed frames.
    pub fn start(
        gpu: &GpuDevice,
        source: SourceId,
        capture_cursor: bool,
        min_interval_100ns: Option<i64>,
    ) -> Result<Self, CaptureError> {
        if !is_supported() {
            return Err(CaptureError::Unsupported);
        }
        let item = create_item(source)?;
        let size = item.Size()?;
        let device = winrt_device(gpu)?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            POOL_BUFFERS,
            size,
        )?;
        let session = pool.CreateCaptureSession(&item)?;
        // Optional features: ignore failures on older Windows builds.
        let _ = session.SetIsCursorCaptureEnabled(capture_cursor);
        let _ = session.SetIsBorderRequired(false); // no yellow border (Win11)
        let _ = session.SetIncludeSecondaryWindows(true); // menus/popups of the window (24H2)
        if let Some(i) = min_interval_100ns {
            let _ = session.SetMinUpdateInterval(windows::Foundation::TimeSpan { Duration: i });
        }
        let closed = Arc::new(AtomicBool::new(false));
        let flag = closed.clone();
        item.Closed(&TypedEventHandler::new(move |_, _| {
            flag.store(true, Ordering::Relaxed);
            Ok(())
        }))?;
        // SAFETY: plain creation of an unnamed auto-reset event.
        let arrived = FrameSignal(unsafe { CreateEventW(None, false, false, None)? });
        // The handler runs on a system thread; it only signals the event,
        // whose raw value outlives the registration (removed in Drop first).
        let raw = arrived.0.0 as usize;
        let arrived_token = pool.FrameArrived(&TypedEventHandler::new(move |_, _| {
            // SAFETY: the event is still open while the handler is registered.
            unsafe {
                let _ = SetEvent(HANDLE(raw as _));
            }
            Ok(())
        }))?;
        session.StartCapture()?;
        tracing::info!(w = size.Width, h = size.Height, "capture started");
        Ok(Self {
            device,
            pool,
            session,
            _item: item,
            pool_size: size,
            closed,
            arrived,
            arrived_token,
            source_size: (size.Width.max(1) as u32, size.Height.max(1) as u32),
        })
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }

    /// Sleeps until the compositor delivers a frame or `timeout` passes.
    pub fn wait(&self, timeout: std::time::Duration) {
        let ms = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX);
        // SAFETY: the event is open for the capturer's lifetime.
        unsafe {
            let _ = WaitForSingleObject(self.arrived.0, ms);
        }
    }

    /// Newest available frame, discarding older queued ones (never stale).
    pub fn latest(&mut self) -> Result<Option<CapturedFrame>, CaptureError> {
        let mut newest: Option<Direct3D11CaptureFrame> = None;
        while let Ok(f) = self.pool.TryGetNextFrame() {
            newest = Some(f);
        }
        let Some(frame) = newest else { return Ok(None) };
        let content = frame.ContentSize()?;
        if content.Width != self.pool_size.Width || content.Height != self.pool_size.Height {
            // Window was resized: rebuild the pool at the new size. This frame
            // is still valid (its content area is reported separately).
            self.pool_size = content;
            self.source_size = (content.Width.max(1) as u32, content.Height.max(1) as u32);
            self.pool.Recreate(&self.device, DirectXPixelFormat::B8G8R8A8UIntNormalized, POOL_BUFFERS, content)?;
        }
        let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
        // SAFETY: the surface is a D3D11 texture created on our device.
        let texture: ID3D11Texture2D = unsafe { access.GetInterface()? };
        let (tw, th, _) = orbit_gpu::texture_size(&texture);
        Ok(Some(CapturedFrame {
            texture,
            content: ((content.Width.max(1) as u32).min(tw), (content.Height.max(1) as u32).min(th)),
            time_100ns: frame.SystemRelativeTime()?.Duration,
            _frame: frame,
        }))
    }
}

impl Drop for Capturer {
    fn drop(&mut self) {
        let _ = self.pool.RemoveFrameArrived(self.arrived_token);
        let _ = self.session.Close();
        let _ = self.pool.Close();
        tracing::info!("capture stopped");
    }
}

/// Cheap heuristic for protected content: downscales the frame to 32×18 on the
/// GPU and checks whether it is (almost) entirely black.
pub struct ContentProbe {
    converter: Option<VideoConverter>,
    target: ID3D11Texture2D,
    readback: AsyncReadback,
    pixels: Vec<u8>,
    black_streak: u32,
}

// SAFETY: see GpuDevice.
unsafe impl Send for ContentProbe {}

const PROBE_W: u32 = 32;
const PROBE_H: u32 = 18;

impl ContentProbe {
    pub fn new(gpu: &GpuDevice) -> Result<Self, CaptureError> {
        let target = gpu.texture(
            PROBE_W,
            PROBE_H,
            DXGI_FORMAT_R8G8B8A8_UNORM,
            windows::Win32::Graphics::Direct3D11::D3D11_BIND_RENDER_TARGET,
        )?;
        Ok(Self {
            converter: None,
            target,
            readback: AsyncReadback::new(gpu, PROBE_W, PROBE_H, DXGI_FORMAT_R8G8B8A8_UNORM, 2)?,
            pixels: vec![0; (PROBE_W * PROBE_H * 4) as usize],
            black_streak: 0,
        })
    }

    /// Returns true when the last few probes were all black.
    pub fn probe(&mut self, gpu: &GpuDevice, frame: &CapturedFrame) -> Result<bool, CaptureError> {
        let size = frame.content;
        if self.converter.as_ref().is_none_or(|c| c.input_size() != size) {
            self.converter = Some(VideoConverter::new(
                gpu,
                size,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                ColorSpace::Rgb,
                (PROBE_W, PROBE_H),
                DXGI_FORMAT_R8G8B8A8_UNORM,
                ColorSpace::Rgb,
                1,
            )?);
        }
        // Evaluate the previous probe (never waits), then queue this one.
        if self.readback.try_take(&mut self.pixels) {
            let bright = self.pixels.as_chunks::<4>().0.iter().filter(|p| p[0] > 12 || p[1] > 12 || p[2] > 12).count();
            if bright == 0 {
                self.black_streak += 1;
            } else {
                self.black_streak = 0;
            }
        }
        let conv = self.converter.as_mut().expect("set above");
        conv.blit(&frame.texture, 0, Rect::full(size.0, size.1), &self.target, Rect::full(PROBE_W, PROBE_H))?;
        self.readback.submit(&self.target);
        Ok(self.black_streak >= 3)
    }
}

/// One still image of a source, scaled to fit `max` (RGBA8), for the picker.
/// Takes ~30-150 ms; call from a background thread.
pub fn snapshot(gpu: &GpuDevice, source: SourceId, max: (u32, u32)) -> Result<(u32, u32, Vec<u8>), CaptureError> {
    let item = create_item(capture_target(source).0)?;
    let size = item.Size()?;
    let device = winrt_device(gpu)?;
    let pool =
        Direct3D11CaptureFramePool::CreateFreeThreaded(&device, DirectXPixelFormat::B8G8R8A8UIntNormalized, 1, size)?;
    let session = pool.CreateCaptureSession(&item)?;
    let _ = session.SetIsCursorCaptureEnabled(false);
    let _ = session.SetIsBorderRequired(false);
    session.StartCapture()?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(400);
    let frame = loop {
        if let Ok(f) = pool.TryGetNextFrame() {
            break f;
        }
        if std::time::Instant::now() > deadline {
            let _ = session.Close();
            let _ = pool.Close();
            return Err(CaptureError::SourceGone);
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    let content = frame.ContentSize()?;
    let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
    // SAFETY: the surface is a D3D11 texture created on our device.
    let texture: ID3D11Texture2D = unsafe { access.GetInterface()? };
    let (tw, th, _) = orbit_gpu::texture_size(&texture);
    let src = ((content.Width.max(1) as u32).min(tw), (content.Height.max(1) as u32).min(th));
    let fit = Rect::fit(src.0, src.1, max.0, max.1);
    let out = (fit.w.max(2), fit.h.max(2));
    let mut conv = VideoConverter::new(
        gpu,
        src,
        DXGI_FORMAT_B8G8R8A8_UNORM,
        ColorSpace::Rgb,
        out,
        DXGI_FORMAT_R8G8B8A8_UNORM,
        ColorSpace::Rgb,
        1,
    )?;
    let target = gpu.texture(
        out.0,
        out.1,
        DXGI_FORMAT_R8G8B8A8_UNORM,
        windows::Win32::Graphics::Direct3D11::D3D11_BIND_RENDER_TARGET,
    )?;
    conv.blit(&texture, 0, Rect::full(src.0, src.1), &target, Rect::full(out.0, out.1))?;
    let mut rgba = vec![0u8; (out.0 * out.1 * 4) as usize];
    Readback::new(gpu, out.0, out.1, DXGI_FORMAT_R8G8B8A8_UNORM)?.read(&target, &mut rgba)?;
    drop(frame);
    let _ = session.Close();
    let _ = pool.Close();
    Ok((out.0, out.1, rgba))
}

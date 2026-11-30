//! "Apontar": right-click a screen to mark a spot for everyone watching it.
//! The mark shows on that screen's tile for everyone, and on the
//! presenter's real screen in a small overlay. On Windows 11 the overlay is
//! excluded from capture. Windows 10 can't do that (the window reaches the
//! capture as a black shape), so there the overlay goes out in the stream
//! and the tiles skip their own copy of the mark, so it isn't seen twice.
//! It is only a visual hint: nothing is clicked or typed on anyone's PC.

#![allow(unsafe_code)]

use std::time::Duration;

use orbit_capture::SourceId;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

use crate::app::{App, Mode, with_app};
use crate::stage::{SELF_TILE, stage_mut};

/// How long a mark stays up.
const SHOW_FOR: Duration = Duration::from_millis(2_500);
const W: i32 = 260;
const H: i32 = 72;
/// Ring center inside the overlay bitmap.
const C: i32 = 36;

/// Whether marks on a share go out inside its picture: Windows 10, overlay
/// on, and a whole-monitor capture (a window capture leaves other windows,
/// the overlay included, out by itself).
pub fn marks_go_in_stream(overlay_on: bool, monitor: bool) -> bool {
    overlay_on && monitor && !overlay_excluded()
}

fn overlay_excluded() -> bool {
    orbit_audio::windows_build() >= 22000
}

/// Own share whose marks go out in the stream.
fn own_marks_in_stream(app: &mut App) -> bool {
    crate::share::share_mut(app).is_some_and(|s| s.live() && s.marks_in_stream)
}

/// Minimum time between two marks from this PC.
const POINT_COOLDOWN: Duration = Duration::from_secs(1);

/// The user right-clicked tile `id` at (u, v), 0..1 across the picture.
pub fn point_tile(app: &mut App, id: i32, u: f32, v: f32) {
    // A short pause between marks: a burst of right-clicks would only
    // clutter the screen (the host enforces a pause too).
    thread_local! {
        static LAST: std::cell::Cell<Option<std::time::Instant>> = const { std::cell::Cell::new(None) };
    }
    if LAST.get().is_some_and(|t| t.elapsed() < POINT_COOLDOWN) {
        return;
    }
    if let Some(name) = stage_mut(app).and_then(|s| s.pointing_blocked(id).map(str::to_owned)) {
        app.toast(tr!("{} não deixa apontar na tela dele.", name));
        return;
    }
    let (x, y) = (to_u16(u), to_u16(v));
    let me = tr!("Você").to_owned();
    match &app.mode {
        Mode::Host(h) if id >= 0 || id == SELF_TILE => h.room.point(if id == SELF_TILE { 0 } else { id as u32 }, x, y),
        Mode::Viewer(v) if id >= 0 => v.session.point(id as u32, x, y),
        Mode::Viewer(v) if id == SELF_TILE => match v.me {
            Some(me) => v.session.point(me, x, y),
            None => return,
        },
        _ => return,
    }
    LAST.set(Some(std::time::Instant::now()));
    tracing::info!(id, "pointer mark sent");
    let streamed =
        if id == SELF_TILE { own_marks_in_stream(app) } else { stage_mut(app).is_some_and(|s| s.marks_in_stream(id)) };
    if !streamed {
        show_on_tile(app, id, u, v, me);
    }
}

/// Someone else marked a spot on `stream`.
pub fn pointed(app: &mut App, stream: u32, from: u32, x: u16, y: u16) {
    let (u, v) = (f32::from(x) / 65_535.0, f32::from(y) / 65_535.0);
    let (name, mine) = match &app.mode {
        Mode::Host(h) => (name_in(&h.roster, from), stream == 0),
        Mode::Viewer(v) => (name_in(&v.roster, from), v.me == Some(stream)),
        Mode::Idle => return,
    };
    tracing::info!(stream, mine, "pointer mark received");
    if mine {
        let streamed = own_marks_in_stream(app);
        let monitor = crate::share::share_mut(app).is_some_and(|s| s.monitor);
        if !streamed {
            show_on_tile(app, SELF_TILE, u, v, name.clone());
        }
        // On Windows 10 an overlay over a monitor capture goes out in the
        // stream, so it is only drawn when the room was told so at start.
        let overlay = streamed || (app.config.ui.show_pointer_overlay && (overlay_excluded() || !monitor));
        if overlay && !show_on_screen(app, u, v, &name) {
            // No overlay (older Windows): at least say it happened.
            app.toast(if name.is_empty() {
                tr!("Alguém apontou para algo na sua tela.").to_owned()
            } else {
                tr!("{} apontou para algo na sua tela.", name)
            });
        }
    } else if !stage_mut(app).is_some_and(|s| s.marks_in_stream(stream as i32)) {
        show_on_tile(app, stream as i32, u, v, name);
    }
}

fn name_in(roster: &[orbit_session::PeerInfo], id: u32) -> String {
    roster.iter().find(|p| p.id == id).map(|p| p.name.clone()).unwrap_or_default()
}

fn to_u16(f: f32) -> u16 {
    (f.clamp(0.0, 1.0) * 65_535.0).round() as u16
}

fn show_on_tile(app: &mut App, id: i32, u: f32, v: f32, name: String) {
    let Some(stage) = stage_mut(app) else { return };
    let seq = stage.show_ping(id, u, v, name);
    slint::Timer::single_shot(SHOW_FOR, move || {
        with_app(|app| {
            if let Some(stage) = stage_mut(app) {
                stage.clear_ping(id, seq);
            }
        });
    });
}

/// Where the shared picture is on this PC's desktop (physical pixels).
fn shared_rect(app: &mut App) -> Option<(RECT, Option<orbit_core::Crop>)> {
    let choice = crate::share::share_mut(app)?.choice.clone()?;
    let mut r = RECT::default();
    // SAFETY: plain queries with valid out-pointers; stale handles just fail.
    unsafe {
        match choice.source {
            SourceId::Monitor(h) => {
                let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
                GetMonitorInfoW(HMONITOR(h as _), &mut info).ok().ok()?;
                r = info.rcMonitor;
            }
            SourceId::Window(h) => {
                DwmGetWindowAttribute(
                    HWND(h as _),
                    DWMWA_EXTENDED_FRAME_BOUNDS,
                    (&mut r as *mut RECT).cast(),
                    size_of::<RECT>() as u32,
                )
                .ok()?;
            }
        }
    }
    Some((r, choice.crop))
}

/// Returns whether the overlay could be shown.
fn show_on_screen(app: &mut App, u: f32, v: f32, name: &str) -> bool {
    let Some((r, crop)) = shared_rect(app) else { return false };
    let (u, v) = match crop {
        Some(c) => (c.x + u * c.w, c.y + v * c.h),
        None => (u, v),
    };
    let px = r.left + ((r.right - r.left) as f32 * u) as i32;
    let py = r.top + ((r.bottom - r.top) as f32 * v) as i32;
    OVERLAY.with(|o| {
        let mut o = o.borrow_mut();
        if o.is_none() {
            *o = Overlay::create();
            if o.is_none() {
                tracing::info!("pointer overlay unavailable");
            }
        }
        let Some(ov) = o.as_mut() else { return false };
        {
            ov.seq += 1;
            let seq = ov.seq;
            ov.show(px - C, py - C, name);
            slint::Timer::single_shot(SHOW_FOR, move || {
                OVERLAY.with(|o| {
                    if let Some(ov) = o.borrow().as_ref()
                        && ov.seq == seq
                    {
                        ov.hide();
                    }
                });
            });
        }
        true
    })
}

thread_local! {
    static OVERLAY: std::cell::RefCell<Option<Overlay>> = const { std::cell::RefCell::new(None) };
}

thread_local! {
    /// Name drawn by the shaped (non-layered) overlay on WM_PAINT.
    static PAINT_NAME: std::cell::RefCell<Vec<u16>> = const { std::cell::RefCell::new(Vec::new()) };
}

const ACCENT: COLORREF = COLORREF(0x00FF_8C4D); // BGR of #4D8CFF

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: standard window procedure work on our own window; GDI objects
    // created here are released before returning.
    unsafe {
        match msg {
            // Clicks go to whatever is below (the mark is only a hint).
            WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                let accent = CreateSolidBrush(ACCENT);
                let dark = CreateSolidBrush(COLORREF(0x000F_0D0C));
                FillRect(dc, &RECT { left: 0, top: 0, right: W, bottom: H }, accent);
                let name = PAINT_NAME.with(|n| n.borrow().clone());
                if !name.is_empty() {
                    let font = name_font();
                    let old = SelectObject(dc, font.into());
                    let mut size = SIZE::default();
                    let _ = GetTextExtentPoint32W(dc, &name, &mut size);
                    FillRect(dc, &RECT { left: 64, top: 24, right: 84 + size.cx, bottom: 48 }, dark);
                    SetBkMode(dc, TRANSPARENT);
                    SetTextColor(dc, COLORREF(0x00FF_FFFF));
                    let _ = TextOutW(dc, 74, 26, &name);
                    SelectObject(dc, old);
                    let _ = DeleteObject(font.into());
                }
                let _ = DeleteObject(accent.into());
                let _ = DeleteObject(dark.into());
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

/// Segoe UI semibold, as in the app.
unsafe fn name_font() -> HFONT {
    // SAFETY: plain font creation; the caller deletes it.
    unsafe {
        CreateFontW(
            -15,
            0,
            0,
            0,
            FW_SEMIBOLD.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            ANTIALIASED_QUALITY,
            0,
            w!("Segoe UI"),
        )
    }
}

/// Never-focused, capture-excluded window for one mark. Per-pixel alpha
/// (layered) when Windows allows excluding such a window from capture;
/// otherwise (Windows 10) a plain window cut to the ring and the name.
struct Overlay {
    hwnd: HWND,
    seq: u64,
    layered: bool,
}

impl Overlay {
    fn create() -> Option<Self> {
        // SAFETY: standard window creation on the UI thread; the class is
        // registered once (a second registration just fails harmlessly).
        unsafe {
            let instance = windows::Win32::System::LibraryLoader::GetModuleHandleW(None).ok()?;
            let class = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: instance.into(),
                lpszClassName: w!("OrbitPointer"),
                ..Default::default()
            };
            RegisterClassW(&class);
            let make = |ex: WINDOW_EX_STYLE| {
                CreateWindowExW(
                    ex | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                    w!("OrbitPointer"),
                    PCWSTR::null(),
                    WS_POPUP,
                    0,
                    0,
                    W,
                    H,
                    None,
                    None,
                    Some(instance.into()),
                    None,
                )
            };
            // On Windows 10 an excluded window still reaches the screen
            // capture as a black shape: there the mark goes out as it is.
            let excludable = overlay_excluded();
            for layered in [true, false].into_iter().filter(|_| excludable) {
                let ex = if layered { WS_EX_LAYERED | WS_EX_TRANSPARENT } else { WINDOW_EX_STYLE(0) };
                let hwnd = match make(ex) {
                    Ok(h) => h,
                    Err(e) => {
                        tracing::info!(error = %e, layered, "pointer overlay window failed");
                        continue;
                    }
                };
                match SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) {
                    Ok(()) => return Some(Self { hwnd, seq: 0, layered }),
                    Err(e) => {
                        tracing::info!(error = %e, layered, "pointer overlay can't be excluded from capture");
                        let _ = DestroyWindow(hwnd);
                    }
                }
            }
            // No exclusion: the mark also goes out in the stream, at the same
            // spot everyone already sees it, which beats not showing it here.
            let hwnd = make(WS_EX_LAYERED | WS_EX_TRANSPARENT)
                .inspect_err(|e| tracing::info!(error = %e, "pointer overlay window failed"))
                .ok()?;
            tracing::info!(excludable, "pointer overlay without capture exclusion");
            Some(Self { hwnd, seq: 0, layered: true })
        }
    }

    /// Plain window: shape it to the ring and the name pill. The center stays
    /// open so the pointed spot can still be clicked.
    fn show_shaped(&self, x: i32, y: i32, name: &str) {
        let wide: Vec<u16> = name.encode_utf16().take(32).collect();
        // SAFETY: region and GDI calls on our own window; the combined region
        // is handed to the system by SetWindowRgn, the parts are deleted.
        unsafe {
            let mut text_w = 0;
            if !wide.is_empty() {
                let dc = GetDC(Some(self.hwnd));
                let font = name_font();
                let old = SelectObject(dc, font.into());
                let mut size = SIZE::default();
                let _ = GetTextExtentPoint32W(dc, &wide, &mut size);
                text_w = size.cx.min(W - 84);
                SelectObject(dc, old);
                let _ = DeleteObject(font.into());
                ReleaseDC(Some(self.hwnd), dc);
            }
            PAINT_NAME.with(|n| *n.borrow_mut() = wide);
            let shape = CreateEllipticRgn(C - 24, C - 24, C + 25, C + 25);
            let hole = CreateEllipticRgn(C - 20, C - 20, C + 21, C + 21);
            CombineRgn(Some(shape), Some(shape), Some(hole), RGN_DIFF);
            if text_w > 0 {
                let pill = CreateRoundRectRgn(64, 24, 85 + text_w, 49, 22, 22);
                CombineRgn(Some(shape), Some(shape), Some(pill), RGN_OR);
                let _ = DeleteObject(pill.into());
            }
            let _ = DeleteObject(hole.into());
            SetWindowRgn(self.hwnd, Some(shape), true);
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), x, y, W, H, SWP_NOACTIVATE);
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            let _ = InvalidateRect(Some(self.hwnd), None, true);
        }
    }

    fn show(&self, x: i32, y: i32, name: &str) {
        if !self.layered {
            return self.show_shaped(x, y, name);
        }
        let pixels = render(name);
        // SAFETY: a top-down 32-bit DIB of W×H filled from `pixels`; every
        // GDI object created here is released before returning.
        unsafe {
            let screen = GetDC(None);
            let mem = CreateCompatibleDC(Some(screen));
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: W,
                    biHeight: -H,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let Ok(bmp) = CreateDIBSection(Some(mem), &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
                let _ = DeleteDC(mem);
                ReleaseDC(None, screen);
                return;
            };
            std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits.cast::<u32>(), pixels.len());
            let old = SelectObject(mem, bmp.into());
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let _ = UpdateLayeredWindow(
                self.hwnd,
                Some(screen),
                Some(&POINT { x, y }),
                Some(&SIZE { cx: W, cy: H }),
                Some(mem),
                Some(&POINT { x: 0, y: 0 }),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            SelectObject(mem, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(mem);
            ReleaseDC(None, screen);
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
        }
    }

    fn hide(&self) {
        // SAFETY: our own window.
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }
}

/// The mark as premultiplied BGRA: a ring with a dot, and the name on a
/// dark pill to its right.
fn render(name: &str) -> Vec<u32> {
    let text = text_mask(name);
    let mut px = vec![0u32; (W * H) as usize];
    let blend = |dst: u32, (r, g, b): (f32, f32, f32), a: f32| -> u32 {
        let da = ((dst >> 24) & 0xFF) as f32 / 255.0;
        let ch = |shift: u32, c: f32| ((dst >> shift) & 0xFF) as f32 * (1.0 - a) + c * 255.0 * a;
        let out_a = a + da * (1.0 - a);
        ((out_a * 255.0) as u32) << 24 | (ch(16, r) as u32) << 16 | (ch(8, g) as u32) << 8 | ch(0, b) as u32
    };
    let accent = (0.30, 0.55, 1.0);
    let text_w = text.1;
    for y in 0..H {
        for x in 0..W {
            let i = (y * W + x) as usize;
            // Ring and dot, anti-aliased by distance.
            let d = (((x - C) * (x - C) + (y - C) * (y - C)) as f32).sqrt();
            let ring = (1.0 - ((d - 22.0).abs() - 2.5).clamp(0.0, 1.0)).max(1.0 - (d - 5.0).clamp(0.0, 1.0));
            let shadow = (1.0 - ((d - 22.0).abs() - 4.5).clamp(0.0, 1.0)) * 0.35;
            px[i] = blend(px[i], (0.0, 0.0, 0.0), shadow);
            px[i] = blend(px[i], accent, ring);
            // Name pill.
            let (pl, pt, pr, pb) = (64, 24, 64 + text_w + 20, 48);
            if text_w > 0 && x >= pl && x < pr.min(W) && y >= pt && y < pb {
                px[i] = blend(px[i], (0.05, 0.05, 0.06), 0.85);
                let t = text.0[i];
                if t > 0.0 {
                    px[i] = blend(px[i], (1.0, 1.0, 1.0), t);
                }
            }
        }
    }
    px
}

/// Text coverage (0..1 per pixel of the overlay) and its width.
fn text_mask(name: &str) -> (Vec<f32>, i32) {
    let mut mask = vec![0.0f32; (W * H) as usize];
    if name.is_empty() {
        return (mask, 0);
    }
    // SAFETY: GDI drawing into our own DIB; objects released below.
    unsafe {
        let mem = CreateCompatibleDC(None);
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: W,
                biHeight: -H,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let Ok(bmp) = CreateDIBSection(Some(mem), &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(mem);
            return (mask, 0);
        };
        let old = SelectObject(mem, bmp.into());
        let font = name_font();
        let old_font = SelectObject(mem, font.into());
        SetBkMode(mem, TRANSPARENT);
        SetTextColor(mem, COLORREF(0x00FF_FFFF));
        let wide: Vec<u16> = name.encode_utf16().take(32).collect();
        let mut size = SIZE::default();
        let _ = GetTextExtentPoint32W(mem, &wide, &mut size);
        let _ = TextOutW(mem, 74, 26, &wide);
        let data = std::slice::from_raw_parts(bits.cast::<u32>(), (W * H) as usize);
        for (m, p) in mask.iter_mut().zip(data) {
            let c = (p & 0xFF).max((p >> 8) & 0xFF).max((p >> 16) & 0xFF);
            *m = c as f32 / 255.0;
        }
        SelectObject(mem, old_font);
        let _ = DeleteObject(font.into());
        SelectObject(mem, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        (mask, size.cx.min(W - 84))
    }
}

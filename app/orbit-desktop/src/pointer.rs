//! "Apontar": right-click a screen to mark a spot for everyone watching it.
//! The mark shows on that screen's tile for everyone, and on the
//! presenter's real screen in a small overlay that is excluded from
//! capture (so it never ends up in the stream). It is only a visual hint:
//! nothing is clicked or typed on anyone's PC.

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

/// The user right-clicked tile `id` at (u, v), 0..1 across the picture.
pub fn point_tile(app: &mut App, id: i32, u: f32, v: f32) {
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
    tracing::info!(id, "pointer mark sent");
    show_on_tile(app, id, u, v, me);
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
        show_on_tile(app, SELF_TILE, u, v, name.clone());
        if app.config.ui.show_pointer_overlay && !show_on_screen(app, u, v, &name) {
            // No overlay (older Windows): at least say it happened.
            app.toast(if name.is_empty() {
                tr!("Alguém apontou para algo na sua tela.").to_owned()
            } else {
                tr!("{} apontou para algo na sua tela.", name)
            });
        }
    } else {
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
                tracing::info!("pointer overlay unavailable (no capture exclusion on this Windows)");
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

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: forwards the arguments Windows gave us.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// Click-through, never-focused, capture-excluded window for one mark.
struct Overlay {
    hwnd: HWND,
    seq: u64,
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
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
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
            .ok()?;
            // Without capture exclusion the mark would be streamed back to
            // everyone: better not to show it at all.
            if SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE).is_err() {
                let _ = DestroyWindow(hwnd);
                return None;
            }
            Some(Self { hwnd, seq: 0 })
        }
    }

    fn show(&self, x: i32, y: i32, name: &str) {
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
        let font = CreateFontW(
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
        );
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

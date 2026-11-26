//! Floating window (picture-in-picture): small, placed in a corner, resized
//! only in the picture's proportion and within limits, and frozen while a
//! fullscreen program (a game) is in front.

#![allow(unsafe_code)]

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetForegroundWindow, GetWindowPlacement, GetWindowRect, HWND_TOPMOST, IsZoomed, SW_RESTORE,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SetWindowPlacement, SetWindowPos, ShowWindow, WINDOWPLACEMENT, WM_SIZING,
    WMSZ_BOTTOM, WMSZ_BOTTOMLEFT, WMSZ_LEFT, WMSZ_TOP, WMSZ_TOPLEFT, WMSZ_TOPRIGHT,
};

const SUBCLASS_ID: usize = 0x4f52_4254; // "ORBT"
/// Default width: a quarter of the screen, within these (at 100%).
const DEFAULT_MIN: f32 = 360.0;
const DEFAULT_MAX: f32 = 640.0;
/// Resizing limits (at 100%) and share of the screen it may cover.
const MIN_WIDTH: f32 = 280.0;
const MAX_SHARE_W: f32 = 0.5;
const MAX_SHARE_H: f32 = 0.6;
const MARGIN: f32 = 24.0;

/// Picture proportion (width / height) kept while resizing.
static RATIO: AtomicU32 = AtomicU32::new(0x3fe3_8e39); // 16/9
static LOCKED: AtomicBool = AtomicBool::new(false);

fn ratio() -> f32 {
    f32::from_bits(RATIO.load(Ordering::Relaxed)).clamp(0.3, 4.0)
}

/// Window placement to restore when the floating window closes.
pub struct Saved(WINDOWPLACEMENT);

fn hwnd(ui: &crate::AppWindow) -> Option<HWND> {
    crate::shell::main_hwnd(ui)
}

fn scale(h: HWND) -> f32 {
    // SAFETY: `h` is the live main window.
    let dpi = unsafe { GetDpiForWindow(h) };
    if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 }
}

fn monitor_rects(h: HWND) -> Option<(RECT, RECT)> {
    // SAFETY: plain queries on a live window; `info` is sized correctly.
    unsafe {
        let mon = MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        GetMonitorInfoW(mon, &mut info).as_bool().then_some((info.rcMonitor, info.rcWork))
    }
}

/// Largest size allowed on the window's screen (physical pixels).
fn max_size(h: HWND) -> (f32, f32) {
    monitor_rects(h).map_or((1280.0, 720.0), |(_, w)| {
        ((w.right - w.left) as f32 * MAX_SHARE_W, (w.bottom - w.top) as f32 * MAX_SHARE_H)
    })
}

/// Width/height for `width` wanted, kept in proportion and in limits.
fn fit(h: HWND, width: f32) -> (i32, i32) {
    let r = ratio();
    let (max_w, max_h) = max_size(h);
    let max_w = max_w.min(max_h * r);
    let w = width.clamp(MIN_WIDTH * scale(h), max_w.max(MIN_WIDTH * scale(h)));
    (w.round() as i32, (w / r).round() as i32)
}

/// Shrinks the window into a floating one in the screen's bottom-right
/// corner. Returns the placement to restore.
pub fn enter(ui: &crate::AppWindow, picture_ratio: f32) -> Option<Saved> {
    let h = hwnd(ui)?;
    RATIO.store(picture_ratio.to_bits(), Ordering::Relaxed);
    let mut wp = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
    // SAFETY: live window owned by this (UI) thread; `wp` is sized; the
    // subclass procedure is a plain function valid for the program's life.
    unsafe {
        let _ = GetWindowPlacement(h, &mut wp);
        if IsZoomed(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }
        let s = scale(h);
        let work = monitor_rects(h).map(|(_, w)| w);
        let (w, ht) = match work {
            Some(work) => fit(h, ((work.right - work.left) as f32 * 0.26).clamp(DEFAULT_MIN * s, DEFAULT_MAX * s)),
            None => fit(h, 480.0 * s),
        };
        let (x, y) = work
            .map_or((40, 40), |work| (work.right - w - (MARGIN * s) as i32, work.bottom - ht - (MARGIN * s) as i32));
        let _ = SetWindowPos(h, Some(HWND_TOPMOST), x, y, w, ht, SWP_NOACTIVATE);
        let _ = SetWindowSubclass(h, Some(subclass), SUBCLASS_ID, 0);
    }
    Some(Saved(wp))
}

/// Back to the normal window, where and as it was (maximized included).
pub fn leave(ui: &crate::AppWindow, saved: Option<Saved>) {
    let Some(h) = hwnd(ui) else { return };
    set_locked(ui, false);
    // SAFETY: live window owned by this thread; the placement came from
    // GetWindowPlacement on it.
    unsafe {
        let _ = RemoveWindowSubclass(h, Some(subclass), SUBCLASS_ID);
        if let Some(Saved(wp)) = saved {
            let _ = SetWindowPlacement(h, &wp);
        }
    }
}

/// The shown screen changed proportion: keep the width, follow the height.
pub fn set_ratio(ui: &crate::AppWindow, picture_ratio: f32) {
    if (picture_ratio - ratio()).abs() < 0.01 {
        return;
    }
    RATIO.store(picture_ratio.to_bits(), Ordering::Relaxed);
    let Some(h) = hwnd(ui) else { return };
    let mut r = RECT::default();
    // SAFETY: live window; size change only (no move, no z-order change).
    unsafe {
        if GetWindowRect(h, &mut r).is_ok() {
            let (w, ht) = fit(h, (r.right - r.left) as f32);
            let _ = SetWindowPos(h, None, 0, 0, w, ht, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }
}

/// A fullscreen program (game, video player) is in front, on the floating
/// window's screen.
pub fn fullscreen_in_front(ui: &crate::AppWindow) -> bool {
    let Some(own) = hwnd(ui) else { return false };
    // SAFETY: read-only queries; a stale foreground handle only makes them fail.
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() || fg == own {
            return false;
        }
        let mut class = [0u16; 32];
        let n = GetClassNameW(fg, &mut class) as usize;
        let class = String::from_utf16_lossy(&class[..n.min(class.len())]);
        // The desktop and the taskbar cover the screen too.
        if matches!(class.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd") {
            return false;
        }
        let (Some((mon, _)), Some((own_mon, _))) = (monitor_rects(fg), monitor_rects(own)) else { return false };
        if mon != own_mon {
            return false;
        }
        let mut r = RECT::default();
        GetWindowRect(fg, &mut r).is_ok()
            && r.left <= mon.left
            && r.top <= mon.top
            && r.right >= mon.right
            && r.bottom >= mon.bottom
    }
}

/// Frozen: no clicks, no moving or resizing (and no stealing focus from
/// the game). Returns whether the state changed.
pub fn set_locked(ui: &crate::AppWindow, on: bool) -> bool {
    if LOCKED.swap(on, Ordering::Relaxed) == on {
        return false;
    }
    if let Some(h) = hwnd(ui) {
        // SAFETY: live window owned by this thread.
        unsafe {
            let _ = EnableWindow(h, !on);
        }
    }
    true
}

/// Keeps the proportion and the limits while the user drags an edge.
unsafe extern "system" fn subclass(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _: usize, _: usize) -> LRESULT {
    if msg == WM_SIZING && lp.0 != 0 {
        // SAFETY: for WM_SIZING, lParam points to the proposed window RECT,
        // writable for the duration of the message.
        let rect = unsafe { &mut *(lp.0 as *mut RECT) };
        let edge = wp.0 as u32;
        let r = ratio();
        let (w, ht) = if edge == WMSZ_TOP || edge == WMSZ_BOTTOM {
            fit(h, (rect.bottom - rect.top) as f32 * r)
        } else {
            fit(h, (rect.right - rect.left) as f32)
        };
        // Grow from the dragged side, keep the opposite one in place.
        if edge == WMSZ_LEFT || edge == WMSZ_TOPLEFT || edge == WMSZ_BOTTOMLEFT {
            rect.left = rect.right - w;
        } else {
            rect.right = rect.left + w;
        }
        if edge == WMSZ_TOP || edge == WMSZ_TOPLEFT || edge == WMSZ_TOPRIGHT {
            rect.top = rect.bottom - ht;
        } else {
            rect.bottom = rect.top + ht;
        }
        return LRESULT(1);
    }
    // SAFETY: forwarding the untouched message to the next procedure.
    unsafe { DefSubclassProc(h, msg, wp, lp) }
}

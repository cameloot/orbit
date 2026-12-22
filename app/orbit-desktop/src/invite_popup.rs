//! Native, on-demand invite notifications on the existing shell message thread.
//! Theme-matched GDI painting with compact pointer targets.
//! No second GPU renderer, worker, polling loop or persistent popup window.
#![allow(unsafe_code)]

use std::{
    cell::RefCell,
    mem::size_of_val,
    time::{Duration, Instant},
};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey, ReleaseCapture, SetCapture, UnregisterHotKey,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

const CLASS: PCWSTR = w!("OrbitInvitePopup");
const TIMER: usize = 1;
pub const EXPIRY_TIMER: usize = 0x0B19;

/// Data copied from the UI thread, never an invitation URL or contact fingerprint.
pub struct Request {
    pub id: u64,
    pub sender: String,
    pub main: isize,
    pub position: u8,
    pub hotkeys: bool,
    pub shortcuts: [String; 2],
    pub size: u8,
    pub palette: Palette,
    pub preview: bool,
    pub quiet_fullscreen: bool,
    pub private: bool,
}

/// Snapshot of the selected theme; no Slint runtime is accessed by this thread.
#[derive(Clone, Copy)]
pub struct Palette {
    pub surface: COLORREF,
    pub secondary: COLORREF,
    pub secondary_text: COLORREF,
    pub secondary_border: COLORREF,
    pub border: COLORREF,
    pub text: COLORREF,
    pub muted: COLORREF,
    pub accent: COLORREF,
    pub on_accent: COLORREF,
    pub logo_core: COLORREF,
    pub logo_ring: COLORREF,
    pub logo_satellite: COLORREF,
}

impl Palette {
    pub fn from_ui(ui: &crate::AppWindow) -> Self {
        use slint::ComponentHandle;
        let t = ui.global::<crate::Theme>();
        let color =
            |c: slint::Color| COLORREF(u32::from(c.red()) | (u32::from(c.green()) << 8) | (u32::from(c.blue()) << 16));
        Self {
            surface: color(t.get_surface()),
            secondary: color(t.get_secondary()),
            secondary_text: color(t.get_secondary_text()),
            secondary_border: color(t.get_secondary_border()),
            border: color(t.get_border_strong()),
            text: color(t.get_text()),
            muted: color(t.get_text_muted()),
            accent: color(t.get_accent()),
            on_accent: color(t.get_on_accent()),
            logo_core: color(t.get_logo_core_start()),
            logo_ring: color(t.get_logo_ring()),
            logo_satellite: color(t.get_logo_satellite()),
        }
    }
}

struct Popup {
    hwnd: HWND,
    fonts: [HFONT; 3],
    width: i32,
    height: i32,
    dpi: i32,
    palette: Palette,
    sender: String,
    labels: [String; 2],
    hints: [String; 2],
    header: String,
    subtitle: String,
    pressed: Option<bool>,
}

impl Popup {
    fn px(&self, n: i32) -> i32 {
        n * self.dpi / 96
    }

    fn buttons(&self) -> [RECT; 2] {
        let pad = self.px(14);
        let gap = self.px(8);
        let mid = self.width / 2;
        let bottom = self.height - pad;
        let top = bottom - self.px(42);
        [
            RECT { left: mid + gap / 2, top, right: self.width - pad, bottom },
            RECT { left: pad, top, right: mid - gap / 2, bottom },
        ]
    }

    fn hit(&self, lp: LPARAM) -> Option<bool> {
        let x = (lp.0 & 0xffff) as i16 as i32;
        let y = ((lp.0 >> 16) & 0xffff) as i16 as i32;
        self.buttons().iter().position(|r| x >= r.left && x < r.right && y >= r.top && y < r.bottom).map(|i| i == 0)
    }
}

impl Drop for Popup {
    fn drop(&mut self) {
        // SAFETY: all these handles are created and destroyed on the shell thread.
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER);
            let _ = DestroyWindow(self.hwnd);
            for font in self.fonts {
                if !font.is_invalid() {
                    let _ = DeleteObject(font.into());
                }
            }
        }
    }
}

struct Active {
    id: u64,
    main: HWND,
    shell: HWND,
    since: Instant,
    ttl: Duration,
    preview: bool,
    hotkeys: [Option<i32>; 2],
    popup: Option<Popup>,
}

thread_local! {
    static ACTIVE: RefCell<Option<Active>> = const { RefCell::new(None) };
}

impl Drop for Active {
    fn drop(&mut self) {
        // SAFETY: registered on the same shell thread. No keys remain captured
        // when the invitation expires, is declined or a room is entered.
        unsafe {
            let _ = KillTimer(Some(self.shell), EXPIRY_TIMER);
        }
        for id in self.hotkeys.into_iter().flatten() {
            unsafe {
                let _ = UnregisterHotKey(Some(self.shell), id);
            }
        }
    }
}

/// Show a single alert. Bits 0 and 1 report successfully registered hotkeys.
/// The short registration lives only for this pending invite, not at idle.
pub fn present(shell: HWND, request: Request) -> u8 {
    dismiss();
    let main = HWND(request.main as *mut _);
    let mut hotkeys = [None; 2];
    let mut bits = 0;
    if request.hotkeys && !request.preview {
        // Use different registration IDs for consecutive invites: an old queued
        // WM_HOTKEY must not confirm a newer invite.
        let base = 0x4000 + ((request.id % 8192) as i32) * 2;
        for (i, combo) in request.shortcuts.iter().enumerate() {
            let Some((mods, key)) = crate::shortcuts::parse_invite(combo) else { continue };
            let Some(vk) = crate::shortcuts::virtual_key(&key) else { continue };
            let mut flags = MOD_NOREPEAT;
            if mods & crate::shortcuts::CTRL != 0 {
                flags |= MOD_CONTROL;
            }
            if mods & crate::shortcuts::ALT != 0 {
                flags |= MOD_ALT;
            }
            if mods & crate::shortcuts::SHIFT != 0 {
                flags |= MOD_SHIFT;
            }
            let id = base + i as i32;
            // SAFETY: called on the shell window's own message thread.
            if unsafe { RegisterHotKey(Some(shell), id, flags, vk) }.is_ok() {
                hotkeys[i] = Some(id);
                bits |= 1 << i;
            }
        }
    }
    let popup = if request.position != 0 { create_popup(&request, main, bits) } else { None };
    let hwnd = popup.as_ref().map(|p| p.hwnd);
    let ttl = Duration::from_secs(if request.preview { 7 } else { 60 });
    ACTIVE.with(|cell| {
        *cell.borrow_mut() = Some(Active {
            id: request.id,
            main,
            shell,
            since: Instant::now(),
            ttl,
            preview: request.preview,
            hotkeys,
            popup,
        })
    });
    // One deadline timer, even with the popup disabled. This releases global
    // shortcuts if the UI thread happens to be busy at expiration.
    unsafe {
        if let Some(hwnd) = hwnd {
            if (!request.preview && main_is_open(main))
                || SetWindowPos(
                    hwnd,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                )
                .is_err()
            {
                hide_popup();
            } else if !request.preview {
                // Only while a desktop notification exists; no idle polling.
                let _ = SetTimer(Some(hwnd), TIMER, 250, None);
            }
        }
        let _ = SetTimer(Some(shell), EXPIRY_TIMER, ttl.as_millis() as u32, None);
    }
    bits
}

pub fn dismiss() {
    // Release the RefCell before DestroyWindow sends synchronous messages.
    let old = ACTIVE.with(|cell| cell.borrow_mut().take());
    drop(old);
}

pub fn expire() {
    let expired = ACTIVE.with(|cell| cell.borrow().as_ref().is_some_and(|a| a.since.elapsed() >= a.ttl));
    if expired {
        answer(false);
    }
}

pub fn hotkey(id: i32) -> bool {
    let action = ACTIVE.with(|cell| {
        let a = cell.borrow();
        let active = a.as_ref()?;
        active.hotkeys.iter().position(|&key| key == Some(id)).map(|i| i == 0)
    });
    if let Some(accept) = action {
        answer(accept);
        true
    } else {
        false
    }
}

fn answer(accept: bool) {
    let action =
        ACTIVE.with(|cell| cell.borrow().as_ref().map(|a| (a.id, accept && a.since.elapsed() < a.ttl, a.preview)));
    dismiss();
    if let Some((id, accepted, false)) = action {
        crate::shell::invite_answer(id, accepted);
    }
}

fn hide_popup() {
    let popup = ACTIVE.with(|cell| cell.borrow_mut().as_mut().and_then(|a| a.popup.take()));
    drop(popup);
}

fn position(work: RECT, width: i32, height: i32, placement: u8, gap: i32) -> (i32, i32) {
    let x = if placement >= 4 { work.left + gap } else { work.right - width - gap };
    let y = match placement.saturating_sub(1) % 3 {
        0 => work.top + gap,
        1 => work.top + (work.bottom - work.top - height) / 2,
        _ => work.bottom - height - gap,
    };
    (x.clamp(work.left, (work.right - width).max(work.left)), y.clamp(work.top, (work.bottom - height).max(work.top)))
}

/// Use native visibility as a second guard, including restoration via the
/// taskbar before Slint has received the window-state change.
fn main_is_open(main: HWND) -> bool {
    // SAFETY: read-only Win32 window state queries; an invalid handle is
    // treated as not open.
    !main.is_invalid() && unsafe { IsWindowVisible(main).as_bool() && !IsIconic(main).as_bool() }
}

fn create_popup(request: &Request, main: HWND, bits: u8) -> Option<Popup> {
    // SAFETY: called only on the shell thread; monitor bounds and DPI are
    // queried from live HWNDs. The parent and fonts are RAII-owned on success.
    unsafe {
        let fg = GetForegroundWindow();
        if !request.preview && main_is_open(main) {
            return None;
        }
        let reference = if fg.is_invalid() { main } else { fg };
        let monitor = MonitorFromWindow(reference, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return None;
        }
        if request.quiet_fullscreen && !request.preview && !fg.is_invalid() {
            let mut class = [0u16; 64];
            let n = GetClassNameW(fg, &mut class).max(0) as usize;
            let desktop = matches!(String::from_utf16_lossy(&class[..n]).as_str(), "Progman" | "WorkerW");
            let mut rect = RECT::default();
            let m = info.rcMonitor;
            if !desktop
                && GetWindowRect(fg, &mut rect).is_ok()
                && rect.left <= m.left
                && rect.top <= m.top
                && rect.right >= m.right
                && rect.bottom >= m.bottom
            {
                return None;
            }
        }
        let dpi = GetDpiForWindow(reference).clamp(96, 384) as i32;
        let px = |n: i32| n * dpi / 96;
        let work = info.rcWork;
        let (w, h) = match request.size {
            0 => (320, 144),
            2 => (424, 160),
            _ => (368, 148),
        };
        let width = px(w).min(work.right - work.left);
        let height = px(h).min(work.bottom - work.top);
        if width < px(280) || height < px(144) {
            return None;
        }
        let (x, y) = position(work, width, height, request.position, px(16));
        let module = GetModuleHandleW(None).ok()?;
        let wc = WNDCLASSW {
            lpfnWndProc: Some(popup_proc),
            hInstance: module.into(),
            lpszClassName: CLASS,
            hbrBackground: HBRUSH::default(),
            ..Default::default()
        };
        // Subsequent registrations harmlessly fail because the class exists.
        let _ = RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            CLASS,
            w!("Orbit Connect"),
            WS_POPUP,
            x,
            y,
            width,
            height,
            None,
            None,
            Some(module.into()),
            None,
        )
        .ok()?;
        let font = |size, weight| {
            CreateFontW(
                -px(size),
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                DEFAULT_QUALITY,
                0,
                w!("Segoe UI"),
            )
        };
        let popup = Popup {
            hwnd,
            fonts: [font(12, 400), font(20, 700), font(13, 600)],
            width,
            height,
            dpi,
            palette: request.palette,
            sender: request.sender.clone(),
            labels: [tr!("Aceitar").into(), tr!("Recusar").into()],
            hints: std::array::from_fn(|i| {
                if bits & (1 << i) != 0 || (request.preview && request.hotkeys) {
                    crate::shortcuts::display_key(&request.shortcuts[i])
                } else {
                    String::new()
                }
            }),
            header: if request.preview { tr!("ORBIT CONNECT · PRÉVIA").into() } else { "ORBIT CONNECT".into() },
            subtitle: tr!("Convidou você para uma sala.").into(),
            pressed: None,
        };
        if request.private {
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        }
        use windows::Win32::Graphics::Dwm::{DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DwmSetWindowAttribute};
        let pref = DWMWCP_DONOTROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &pref as *const _ as *const _,
            size_of_val(&pref) as u32,
        );
        Some(popup)
    }
}

// Only paint on invalidation. No rendering loop, textures, GPU context or
// per-frame work. All GDI objects are released before returning.
fn paint(p: &Popup, dc: HDC) {
    unsafe {
        let rect = |x, y, r, b| RECT { left: x, top: y, right: r, bottom: b };
        let fill = |bounds: RECT, color: COLORREF| {
            let brush = CreateSolidBrush(color);
            if !brush.is_invalid() {
                FillRect(dc, &bounds, brush);
                let _ = DeleteObject(brush.into());
            }
        };
        let text = |value: &str, font: usize, color: COLORREF, bounds: RECT, center: bool| {
            // Measure before drawing; truncate by whole Unicode scalar, never
            // split UTF-16 surrogate pairs. Contact labels cannot overlap buttons.
            let old = SelectObject(dc, p.fonts[font].into());
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, color);
            let mut chars: Vec<char> = value.chars().collect();
            let mut wide: Vec<u16> = value.encode_utf16().collect();
            let mut size = SIZE::default();
            let max = (bounds.right - bounds.left).max(0);
            let _ = GetTextExtentPoint32W(dc, &wide, &mut size);
            while size.cx > max && !chars.is_empty() {
                chars.pop();
                wide = chars.iter().collect::<String>().encode_utf16().chain(std::iter::once(0x2026)).collect();
                let _ = GetTextExtentPoint32W(dc, &wide, &mut size);
            }
            if size.cx <= max {
                let x = if center { bounds.left + (max - size.cx) / 2 } else { bounds.left };
                let y = bounds.top + ((bounds.bottom - bounds.top - size.cy) / 2).max(0);
                let _ = TextOutW(dc, x, y, &wide);
            }
            SelectObject(dc, old);
        };
        let pad = p.px(14);
        let edge = p.px(1).max(1);
        fill(rect(0, 0, p.width, p.height), p.palette.border);
        fill(rect(edge, edge, p.width - edge, p.height - edge), p.palette.surface);
        fill(rect(edge, edge, p.px(4), p.height - edge), p.palette.accent);
        fill(rect(pad, p.px(15), pad + p.px(8), p.px(23)), p.palette.accent);
        text(&p.header, 0, p.palette.muted, rect(pad + p.px(15), p.px(8), p.width - pad, p.px(30)), false);
        // Static brand mark using the existing GDI surface.
        let disc = |cx: i32, cy: i32, r: i32, color: COLORREF| {
            let brush = CreateSolidBrush(color);
            if !brush.is_invalid() {
                let old_brush = SelectObject(dc, brush.into());
                let old_pen = SelectObject(dc, GetStockObject(NULL_PEN));
                let _ = Ellipse(dc, cx - r, cy - r, cx + r, cy + r);
                SelectObject(dc, old_pen);
                SelectObject(dc, old_brush);
                let _ = DeleteObject(brush.into());
            }
        };
        let cx = pad + p.px(14);
        let cy = p.px(43);
        disc(cx, cy, p.px(12), p.palette.logo_ring);
        disc(cx, cy, p.px(10), p.palette.surface);
        disc(cx, cy, p.px(5), p.palette.logo_core);
        disc(cx - p.px(9), cy - p.px(8), p.px(3), p.palette.logo_satellite);
        text(&p.sender, 1, p.palette.text, rect(pad + p.px(34), p.px(29), p.width - pad, p.px(58)), false);
        text(&p.subtitle, 0, p.palette.muted, rect(pad, p.px(58), p.width - pad, p.px(78)), false);
        for (i, r) in p.buttons().into_iter().enumerate() {
            let primary = i == 0;
            let fg = if primary { p.palette.on_accent } else { p.palette.secondary_text };
            let bg = if primary { p.palette.accent } else { p.palette.secondary };
            fill(r, if primary { bg } else { p.palette.secondary_border });
            let inner = rect(r.left + edge, r.top + edge, r.right - edge, r.bottom - edge);
            fill(inner, bg);
            let has_hint = !p.hints[i].is_empty();
            let mid = if has_hint { r.top + p.px(23) } else { r.bottom };
            text(&p.labels[i], 2, fg, rect(r.left + p.px(5), r.top, r.right - p.px(5), mid), true);
            if has_hint {
                text(
                    &p.hints[i],
                    0,
                    fg,
                    rect(r.left + p.px(5), mid - p.px(3), r.right - p.px(5), r.bottom - p.px(2)),
                    true,
                );
            }
        }
    }
}

unsafe extern "system" fn popup_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_CLOSE => {
            if ACTIVE.with(|cell| cell.borrow().as_ref().and_then(|a| a.popup.as_ref()).is_some_and(|p| p.hwnd == hwnd))
            {
                answer(false);
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            unsafe {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                ACTIVE.with(|cell| {
                    if let Some(p) = cell.borrow().as_ref().and_then(|a| a.popup.as_ref()).filter(|p| p.hwnd == hwnd) {
                        paint(p, dc);
                    }
                });
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let pressed = ACTIVE.with(|cell| {
                if let Some(p) = cell.borrow_mut().as_mut().and_then(|a| a.popup.as_mut()).filter(|p| p.hwnd == hwnd) {
                    p.pressed = p.hit(lp);
                    return p.pressed.is_some();
                }
                false
            });
            if pressed {
                unsafe {
                    let _ = SetCapture(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            ACTIVE.with(|cell| {
                if let Some(p) = cell.borrow_mut().as_mut().and_then(|a| a.popup.as_mut()).filter(|p| p.hwnd == hwnd) {
                    p.pressed = None;
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let clicked = ACTIVE.with(|cell| {
                let mut a = cell.borrow_mut();
                let p = a.as_mut()?.popup.as_mut()?;
                if p.hwnd != hwnd {
                    return None;
                }
                let pressed = p.pressed.take();
                pressed.filter(|&choice| p.hit(lp) == Some(choice))
            });
            unsafe {
                let _ = ReleaseCapture();
            }
            if let Some(accept) = clicked {
                answer(accept);
            }
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER => {
            if !ACTIVE
                .with(|cell| cell.borrow().as_ref().and_then(|a| a.popup.as_ref()).is_some_and(|p| p.hwnd == hwnd))
            {
                return LRESULT(0);
            }
            let (expire, open) = ACTIVE.with(|cell| {
                cell.borrow()
                    .as_ref()
                    .map_or((true, false), |a| (a.since.elapsed() >= a.ttl, !a.preview && main_is_open(a.main)))
            });
            if expire {
                answer(false);
            }
            // Keep the pending invitation and registered response keys alive;
            // only the external window goes away when Orbit is restored.
            else if open {
                hide_popup();
            }
            LRESULT(0)
        }
        // SAFETY: forwards unhandled Win32 messages as received.
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn positions_respect_negative_monitor_origins_and_taskbar() {
        let work = RECT { left: -1920, top: 0, right: 0, bottom: 1040 };
        assert_eq!(position(work, 390, 182, 2, 16), (-406, 429));
        assert_eq!(position(work, 390, 182, 6, 16), (-1904, 842));
    }
}

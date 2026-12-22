//! Windows shell integration on one dedicated thread with a hidden window:
//! the notification-area (tray) icon with its menu, and the global
//! share/stop hotkey. The UI thread talks to it through window messages.

#![allow(unsafe_code)]

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey, UnregisterHotKey,
};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
    Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DispatchMessageW, GetCursorPos,
    GetMessageW, HICON, IDI_APPLICATION, IMAGE_ICON, LR_DEFAULTSIZE, LoadIconW, LoadImageW, MF_GRAYED, MF_SEPARATOR,
    MF_STRING, MSG, PostMessageW, RegisterClassW, SendMessageW, SetForegroundWindow, TPM_BOTTOMALIGN, TPM_NONOTIFY,
    TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage, WINDOW_EX_STYLE, WM_APP, WM_HOTKEY,
    WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_RBUTTONUP, WM_SETTINGCHANGE, WM_TIMER, WNDCLASSW, WS_OVERLAPPED,
};
use windows::core::{HSTRING, PCWSTR, w};

use crate::shortcuts::{ALT, CTRL, SHIFT};

/// What the user picked in the tray (handled on the UI thread).
#[derive(Debug, Clone, Copy)]
pub enum TrayCommand {
    Open,
    ToggleShare,
    LeaveRoom,
    Quit,
    /// Windows' colors or high contrast mode changed.
    SystemColors,
    InviteAnswer {
        id: u64,
        accept: bool,
    },
}

const WM_TRAY: u32 = WM_APP + 1;
const WM_SET_HOTKEY: u32 = WM_APP + 2;
const WM_UPDATE: u32 = WM_APP + 3;
const WM_NOTIFY_USER: u32 = WM_APP + 4;
/// Sent by a second launch: bring this instance to the front.
const WM_ACTIVATE_OTHER: u32 = WM_APP + 5;
const WM_PRESENT_INVITE: u32 = WM_APP + 6;
const WM_DISMISS_INVITE: u32 = WM_APP + 7;
const SHELL_CLASS: PCWSTR = w!("OrbitShellWindow");
/// Also named in `scripts/installer.iss` (AppMutex) so setup can tell
/// that Orbit is running.
const INSTANCE_MUTEX: PCWSTR = w!("Orbit.SingleInstance");
const HOTKEY_ID: i32 = 0x0B17;
const CMD_OPEN: u32 = 1;
const CMD_SHARE: u32 = 2;
const CMD_LEAVE: u32 = 3;
const CMD_QUIT: u32 = 4;

struct Callbacks {
    hotkey: Box<dyn Fn() + Send + Sync>,
    tray: Box<dyn Fn(TrayCommand) + Send + Sync>,
}

static HWND_RAW: AtomicIsize = AtomicIsize::new(0);
static CALLBACKS: OnceLock<Callbacks> = OnceLock::new();
static IN_ROOM: AtomicBool = AtomicBool::new(false);
static SHARING: AtomicBool = AtomicBool::new(false);
static TIP: Mutex<String> = Mutex::new(String::new());
static BALLOON: Mutex<Option<(String, String)>> = Mutex::new(None);
static INVITE_REQUEST: Mutex<Option<crate::invite_popup::Request>> = Mutex::new(None);

fn hwnd() -> Option<HWND> {
    let raw = HWND_RAW.load(Ordering::Acquire);
    (raw != 0).then_some(HWND(raw as *mut _))
}

fn wide(s: &str, out: &mut [u16]) {
    let n = out.len() - 1;
    for (i, c) in s.encode_utf16().take(n).enumerate() {
        out[i] = c;
    }
    out[s.encode_utf16().count().min(n)] = 0;
}

/// `MAKEINTRESOURCE(1)`: resource ids are passed as small integer "pointers".
#[allow(clippy::manual_dangling_ptr)]
const ICON_ID: PCWSTR = PCWSTR(1 as *const u16);

fn icon() -> HICON {
    // SAFETY: loads the executable's own icon resource (id 1, embedded by
    // build.rs); falls back to the stock application icon.
    unsafe {
        let module = GetModuleHandleW(None).ok();
        if let Some(m) = module
            && let Ok(h) = LoadImageW(Some(m.into()), ICON_ID, IMAGE_ICON, 0, 0, LR_DEFAULTSIZE)
        {
            return HICON(h.0);
        }
        LoadIconW(None, IDI_APPLICATION).unwrap_or_default()
    }
}

fn icon_data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW { cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd, uID: 1, ..Default::default() }
}

/// Starts the shell thread: tray icon plus the global hotkey.
pub fn start(hotkey: impl Fn() + Send + Sync + 'static, tray: impl Fn(TrayCommand) + Send + Sync + 'static) {
    let _ = CALLBACKS.set(Callbacks { hotkey: Box::new(hotkey), tray: Box::new(tray) });
    let _ = std::thread::Builder::new().name("orbit-shell".into()).spawn(|| {
        // SAFETY: standard Win32 window-class/window creation and message
        // loop; every pointer passed refers to live locals or statics.
        unsafe {
            let Ok(module) = GetModuleHandleW(None) else { return };
            let class = SHELL_CLASS;
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wnd_proc),
                hInstance: module.into(),
                lpszClassName: class,
                ..Default::default()
            };
            RegisterClassW(&wc);
            let Ok(hwnd) = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                w!("Orbit"),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(module.into()),
                None,
            ) else {
                tracing::warn!("tray window could not be created");
                return;
            };
            HWND_RAW.store(hwnd.0 as isize, Ordering::Release);

            let mut nid = icon_data(hwnd);
            nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
            nid.uCallbackMessage = WM_TRAY;
            nid.hIcon = icon();
            wide("Orbit", &mut nid.szTip);
            let _ = Shell_NotifyIconW(NIM_ADD, &nid);

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let _ = Shell_NotifyIconW(NIM_DELETE, &icon_data(hwnd));
        }
    });
}

/// One Orbit per session. Returns false when another instance already runs;
/// that one is asked to show its window (it may be in the tray).
pub fn claim_single_instance() -> bool {
    use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::Win32::UI::WindowsAndMessaging::FindWindowW;
    // SAFETY: plain Win32 calls with static strings. The mutex handle is
    // deliberately kept open for the whole process lifetime.
    unsafe {
        let Ok(_mutex) = CreateMutexW(None, false, INSTANCE_MUTEX) else { return true };
        if GetLastError() != ERROR_ALREADY_EXISTS {
            return true;
        }
        if let Ok(other) = FindWindowW(SHELL_CLASS, None) {
            // This launch was started by the user, so it may hand the
            // foreground over to the running instance.
            let _ = windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(
                windows::Win32::UI::WindowsAndMessaging::ASFW_ANY,
            );
            let _ = PostMessageW(Some(other), WM_ACTIVATE_OTHER, WPARAM(0), LPARAM(0));
        }
        false
    }
}

/// Tells the taskbar the main window is fullscreen (or not), so it stays
/// behind it. Windows' own detection misses borderless windows at times.
pub fn mark_fullscreen(ui: &crate::AppWindow, on: bool) {
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    };
    use windows::Win32::UI::Shell::{ITaskbarList2, TaskbarList};
    let Some(hwnd) = main_hwnd(ui) else { return };
    // SAFETY: COM on the UI thread (already initialized by the windowing
    // library; a mode mismatch is harmless). `hwnd` is the live main window.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let Ok(list) = CoCreateInstance::<_, ITaskbarList2>(&TaskbarList, None, CLSCTX_INPROC_SERVER) else { return };
        if list.HrInit().is_ok() {
            let _ = list.MarkFullscreenWindow(hwnd, on);
        }
    }
}

pub(crate) fn main_hwnd(ui: &crate::AppWindow) -> Option<HWND> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use slint::ComponentHandle;
    let handle = ui.window().window_handle();
    let h = handle.window_handle().ok()?;
    match h.as_raw() {
        RawWindowHandle::Win32(w) => Some(HWND(w.hwnd.get() as *mut _)),
        _ => None,
    }
}

/// Removes the tray icon (call before exiting).
pub fn stop() {
    if let Some(h) = hwnd() {
        // SAFETY: the window belongs to the shell thread; NIM_DELETE only
        // reads the identifying fields.
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &icon_data(h));
        }
    }
}

/// (Re)registers the global hotkey. Returns false if another app owns it.
pub fn set_hotkey(mods: u32, vk: u32) -> bool {
    let Some(h) = hwnd() else { return false };
    // SAFETY: cross-thread SendMessage; the shell thread performs the
    // registration (hotkeys belong to the registering window's thread).
    unsafe { SendMessageW(h, WM_SET_HOTKEY, Some(WPARAM(mods as usize)), Some(LPARAM(vk as isize))).0 == 1 }
}

/// Tray state: whether a room is open and whether the own screen is shared.
pub fn update(in_room: bool, sharing: bool, tip: &str) {
    let room_changed = IN_ROOM.swap(in_room, Ordering::Relaxed) != in_room;
    let share_changed = SHARING.swap(sharing, Ordering::Relaxed) != sharing;
    let tip_changed = TIP
        .lock()
        .map(|mut t| {
            if *t != tip {
                *t = tip.to_owned();
                true
            } else {
                false
            }
        })
        .unwrap_or(false);
    if (room_changed || share_changed || tip_changed)
        && let Some(h) = hwnd()
    {
        // SAFETY: posting to a window owned by the shell thread.
        unsafe {
            let _ = PostMessageW(Some(h), WM_UPDATE, WPARAM(0), LPARAM(0));
        }
    }
}

/// Shows a notification balloon from the tray icon.
/// Whether the user is looking at Orbit right now: visible, not minimized
/// and the foreground window.
pub fn in_front(ui: &crate::AppWindow) -> bool {
    use slint::ComponentHandle;
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    let w = ui.window();
    if !w.is_visible() || w.is_minimized() {
        return false;
    }
    // SAFETY: plain query without arguments.
    let fg = unsafe { GetForegroundWindow() };
    main_hwnd(ui).is_some_and(|h| h == fg)
}

/// Another app fills the whole monitor Orbit is on and is in front of it (a
/// game, a fullscreen video): nothing of Orbit can be seen, so video needn't
/// be drawn. Orbit on another monitor, or always on top, still shows.
pub fn covered(ui: &crate::AppWindow) -> bool {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromWindow,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetClassNameW, GetForegroundWindow, GetWindowLongW, GetWindowRect, WS_EX_TOPMOST,
    };
    let Some(me) = main_hwnd(ui) else { return false };
    // SAFETY: window and monitor queries on handles the system just gave us;
    // every out-pointer is a properly sized local.
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() || fg == me || GetWindowLongW(me, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0 {
            return false;
        }
        // The desktop also spans the monitor but always sits behind.
        let mut class = [0u16; 16];
        let n = GetClassNameW(fg, &mut class).max(0) as usize;
        if matches!(String::from_utf16_lossy(&class[..n]).as_str(), "Progman" | "WorkerW") {
            return false;
        }
        let monitor = MonitorFromWindow(me, MONITOR_DEFAULTTONEAREST);
        if MonitorFromWindow(fg, MONITOR_DEFAULTTONULL) != monitor {
            return false;
        }
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let mut r = RECT::default();
        if !GetMonitorInfoW(monitor, &mut info).as_bool() || GetWindowRect(fg, &mut r).is_err() {
            return false;
        }
        let m = info.rcMonitor;
        r.left <= m.left && r.top <= m.top && r.right >= m.right && r.bottom >= m.bottom
    }
}

/// Flashes Orbit's taskbar button until it comes to the front (never steals
/// focus from a game).
pub fn flash(ui: &crate::AppWindow) {
    use windows::Win32::UI::WindowsAndMessaging::{FLASHW_TIMERNOFG, FLASHW_TRAY, FLASHWINFO, FlashWindowEx};
    let Some(hwnd) = main_hwnd(ui) else { return };
    let info = FLASHWINFO {
        cbSize: std::mem::size_of::<FLASHWINFO>() as u32,
        hwnd,
        dwFlags: FLASHW_TRAY | FLASHW_TIMERNOFG,
        uCount: 0,
        dwTimeout: 0,
    };
    // SAFETY: the struct is fully initialized and only read by the call.
    unsafe {
        let _ = FlashWindowEx(&info);
    }
}

pub fn notify(title: &str, text: &str) {
    if let Ok(mut b) = BALLOON.lock() {
        *b = Some((title.to_owned(), text.to_owned()));
    }
    if let Some(h) = hwnd() {
        // SAFETY: posting to a window owned by the shell thread.
        unsafe {
            let _ = PostMessageW(Some(h), WM_NOTIFY_USER, WPARAM(0), LPARAM(0));
        }
    }
}

/// Present a native invitation and register temporary global response keys.
/// The message is synchronous so the UI can report only actually registered keys.
pub fn present_invite(request: crate::invite_popup::Request) -> u8 {
    let Some(h) = hwnd() else { return 0 };
    if let Ok(mut slot) = INVITE_REQUEST.lock() {
        *slot = Some(request);
    } else {
        return 0;
    }
    // SAFETY: shell owns the popup and registers hotkeys on its own thread.
    unsafe { SendMessageW(h, WM_PRESENT_INVITE, None, None).0 as u8 }
}

pub fn dismiss_invite() {
    if let Some(h) = hwnd() {
        // SAFETY: shell thread destroys the native window and unregisters keys.
        unsafe {
            let _ = SendMessageW(h, WM_DISMISS_INVITE, None, None);
        }
    }
}

pub(crate) fn invite_answer(id: u64, accept: bool) {
    if let Some(cb) = CALLBACKS.get() {
        (cb.tray)(TrayCommand::InviteAnswer { id, accept });
    }
}

fn modifiers(mods: u32) -> HOT_KEY_MODIFIERS {
    let mut m = MOD_NOREPEAT;
    if mods & CTRL != 0 {
        m |= MOD_CONTROL;
    }
    if mods & ALT != 0 {
        m |= MOD_ALT;
    }
    if mods & SHIFT != 0 {
        m |= MOD_SHIFT;
    }
    m
}

unsafe fn show_menu(hwnd: HWND) {
    // SAFETY: menu handles are created and destroyed here; TrackPopupMenu
    // requires the owner to be foreground so the menu closes on click-away.
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let in_room = IN_ROOM.load(Ordering::Relaxed);
        let sharing = SHARING.load(Ordering::Relaxed);
        let room_flag = if in_room { MF_STRING } else { MF_STRING | MF_GRAYED };
        let open = HSTRING::from(tr!("Abrir o Orbit"));
        let share = HSTRING::from(if sharing { tr!("Parar de compartilhar") } else { tr!("Compartilhar minha tela") });
        let leave = HSTRING::from(tr!("Sair da sala"));
        let quit = HSTRING::from(tr!("Fechar o Orbit"));
        let _ = AppendMenuW(menu, MF_STRING, CMD_OPEN as usize, &open);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(menu, room_flag, CMD_SHARE as usize, &share);
        let _ = AppendMenuW(menu, room_flag, CMD_LEAVE as usize, &leave);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(menu, MF_STRING, CMD_QUIT as usize, &quit);
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN,
            pt.x,
            pt.y,
            None,
            hwnd,
            None,
        );
        let _ = DestroyMenu(menu);
        let pick = match cmd.0 as u32 {
            CMD_OPEN => Some(TrayCommand::Open),
            CMD_SHARE => Some(TrayCommand::ToggleShare),
            CMD_LEAVE => Some(TrayCommand::LeaveRoom),
            CMD_QUIT => Some(TrayCommand::Quit),
            _ => None,
        };
        if let (Some(c), Some(cb)) = (pick, CALLBACKS.get()) {
            (cb.tray)(c);
        }
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: called by the system on the shell thread with valid arguments.
    unsafe {
        match msg {
            WM_TRAY => {
                match lparam.0 as u32 {
                    WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                        if let Some(cb) = CALLBACKS.get() {
                            (cb.tray)(TrayCommand::Open);
                        }
                    }
                    WM_RBUTTONUP => show_menu(hwnd),
                    _ => {}
                }
                LRESULT(0)
            }
            WM_HOTKEY => {
                if wparam.0 == HOTKEY_ID as usize {
                    if let Some(cb) = CALLBACKS.get() {
                        (cb.hotkey)();
                    }
                } else {
                    crate::invite_popup::hotkey(wparam.0 as i32);
                }
                LRESULT(0)
            }
            WM_PRESENT_INVITE => {
                let request = INVITE_REQUEST.lock().ok().and_then(|mut slot| slot.take());
                LRESULT(request.map_or(0, |r| isize::from(crate::invite_popup::present(hwnd, r))))
            }
            WM_DISMISS_INVITE => {
                crate::invite_popup::dismiss();
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == crate::invite_popup::EXPIRY_TIMER => {
                crate::invite_popup::expire();
                LRESULT(0)
            }
            // Broadcast to top-level windows; only high contrast matters.
            WM_SETTINGCHANGE if wparam.0 as u32 == windows::Win32::UI::WindowsAndMessaging::SPI_SETHIGHCONTRAST.0 => {
                if let Some(cb) = CALLBACKS.get() {
                    (cb.tray)(TrayCommand::SystemColors);
                }
                LRESULT(0)
            }
            WM_SET_HOTKEY => {
                let _ = UnregisterHotKey(Some(hwnd), HOTKEY_ID);
                let ok = RegisterHotKey(Some(hwnd), HOTKEY_ID, modifiers(wparam.0 as u32), lparam.0 as u32).is_ok();
                LRESULT(isize::from(ok))
            }
            WM_UPDATE => {
                let mut nid = icon_data(hwnd);
                nid.uFlags = NIF_TIP;
                let tip = TIP.lock().map(|t| t.clone()).unwrap_or_default();
                wide(if tip.is_empty() { "Orbit" } else { &tip }, &mut nid.szTip);
                let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
                LRESULT(0)
            }
            WM_ACTIVATE_OTHER => {
                if let Some(cb) = CALLBACKS.get() {
                    (cb.tray)(TrayCommand::Open);
                }
                LRESULT(0)
            }
            WM_NOTIFY_USER => {
                if let Some((title, text)) = BALLOON.lock().ok().and_then(|mut b| b.take()) {
                    let mut nid = icon_data(hwnd);
                    nid.uFlags = NIF_INFO;
                    nid.dwInfoFlags = NIIF_INFO;
                    wide(&title, &mut nid.szInfoTitle);
                    wide(&text, &mut nid.szInfo);
                    let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

/// Keeps the main window out of every screen capture (WGC included) while
/// `on`. Windows 10 2004+; silently ignored where unsupported.
pub fn hide_from_capture(ui: &crate::AppWindow, on: bool) {
    use windows::Win32::UI::WindowsAndMessaging::{SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE, WDA_NONE};
    static HIDDEN: AtomicBool = AtomicBool::new(false);
    if HIDDEN.swap(on, Ordering::Relaxed) == on {
        return;
    }
    let Some(hwnd) = main_hwnd(ui) else { return };
    // SAFETY: `hwnd` is the live main window owned by this (UI) thread.
    unsafe {
        let _ = SetWindowDisplayAffinity(hwnd, if on { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE });
    }
}

/// Main window chrome without the system frame: asks DWM for rounded corners
/// (Windows 11). Returns false where the system does not round them
/// (Windows 10), so the UI draws its own edge.
pub fn round_main_window(ui: &crate::AppWindow) -> bool {
    use windows::Win32::Graphics::Dwm::{DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute};

    let Some(hwnd) = main_hwnd(ui) else { return false };
    let pref = DWMWCP_ROUND;
    // SAFETY: `hwnd` is the live main window; the attribute value is a
    // DWM_WINDOW_CORNER_PREFERENCE passed by pointer with its exact size.
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &pref as *const _ as *const _,
            std::mem::size_of_val(&pref) as u32,
        )
    }
    .is_ok()
}

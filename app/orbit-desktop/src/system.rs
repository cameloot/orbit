//! Windows integration: firewall rule, timer resolution, process hardening.

#![allow(unsafe_code)]

use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows::core::{HSTRING, w};

const RULE_NAME: &str = "Orbit";
/// Rule name used before the rename; removed along the way.
const LEGACY_RULE: &str = "Project Orbit";

/// Adds an inbound UDP allow rule for this executable (all profiles: Radmin
/// VPN networks are usually "Public"). Shows one UAC prompt. Returns false if
/// the prompt could not be shown or was refused.
pub fn allow_through_firewall() -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let exe = exe.display().to_string();
    if exe.contains('"') {
        return false;
    }
    // Delete first so repeated clicks never stack duplicate rules.
    let params = format!(
        "/c netsh advfirewall firewall delete rule name=\"{LEGACY_RULE}\" & \
         netsh advfirewall firewall delete rule name=\"{RULE_NAME}\" & \
         netsh advfirewall firewall add rule name=\"{RULE_NAME}\" dir=in action=allow \
         program=\"{exe}\" protocol=UDP profile=any enable=yes"
    );
    // SAFETY: all strings are valid NUL-terminated HSTRINGs for the call.
    let r = unsafe { ShellExecuteW(None, w!("runas"), w!("cmd.exe"), &HSTRING::from(params), None, SW_HIDE) };
    // ShellExecute returns a value > 32 on success.
    r.0 as usize > 32
}

/// Whether Windows Firewall already lets this executable receive UDP (the
/// rule added by [`allow_through_firewall`], enabled and pointing at the
/// running exe; reinstalling elsewhere needs it again).
pub fn firewall_allowed() -> bool {
    use windows::Win32::NetworkManagement::WindowsFirewall::{INetFwPolicy2, NetFwPolicy2};
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    };
    use windows::core::BSTR;
    let Ok(exe) = std::env::current_exe() else { return false };
    // SAFETY: COM calls on interfaces owned here (COM initialized for this
    // thread first; an existing initialization is fine).
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let Ok(policy) = CoCreateInstance::<_, INetFwPolicy2>(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER) else {
            return false;
        };
        let Ok(rules) = policy.Rules() else { return false };
        let Ok(rule) = rules.Item(&BSTR::from(RULE_NAME)) else { return false };
        let enabled = rule.Enabled().is_ok_and(|e| e.as_bool());
        let same_exe =
            rule.ApplicationName().is_ok_and(|a| a.to_string().eq_ignore_ascii_case(&exe.display().to_string()));
        enabled && same_exe
    }
}

/// 1 ms system timer resolution while a room is open. Windows' default
/// (15.6 ms) quantizes every wait: at 60 fps frames would be presented,
/// captured and sent on an uneven 0/15.6/31.2 ms grid, which shows as
/// micro-stutter. Since Windows 10 2004 this only affects Orbit's process.
/// What Windows must not do while Orbit needs the PC.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Awake {
    /// Back to normal power settings.
    No = 0,
    /// In a room: don't sleep (the room would drop).
    System = 1,
    /// Watching or sharing: don't turn the display off either. Watching
    /// moves no mouse or keyboard, so Windows would think nobody is there.
    Display = 2,
}

/// Same mechanism video players use; only valid from the UI thread, which
/// is the only caller.
pub fn keep_awake(level: Awake) {
    use std::sync::atomic::{AtomicU8, Ordering};
    use windows::Win32::System::Power::{
        ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
    };
    static LEVEL: AtomicU8 = AtomicU8::new(Awake::No as u8);
    if LEVEL.swap(level as u8, Ordering::Relaxed) == level as u8 {
        return;
    }
    let flags = match level {
        Awake::No => ES_CONTINUOUS,
        Awake::System => ES_CONTINUOUS | ES_SYSTEM_REQUIRED,
        Awake::Display => ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED,
    };
    // SAFETY: plain flag call; ES_CONTINUOUS keeps it until the next call
    // from this same thread.
    unsafe {
        SetThreadExecutionState(flags);
    }
}

pub fn precise_timers(on: bool) {
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod};
    static ACTIVE: AtomicBool = AtomicBool::new(false);
    if ACTIVE.swap(on, Ordering::Relaxed) == on {
        return;
    }
    // SAFETY: balanced begin/end pairs (guarded by `ACTIVE`).
    unsafe {
        if on {
            timeBeginPeriod(1);
        } else {
            timeEndPeriod(1);
        }
    }
}

/// Cheap process hardening at startup: DLLs load only from the app folder
/// and System32 (never the current or a download folder, no DLL planting).
pub fn harden_process() {
    use windows::Win32::System::LibraryLoader::{
        LOAD_LIBRARY_SEARCH_APPLICATION_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, LOAD_LIBRARY_SEARCH_USER_DIRS,
        SetDefaultDllDirectories, SetDllDirectoryW,
    };
    // SAFETY: process-wide loader settings, set once before any thread or
    // late DLL load.
    unsafe {
        let _ = SetDefaultDllDirectories(
            LOAD_LIBRARY_SEARCH_APPLICATION_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32 | LOAD_LIBRARY_SEARCH_USER_DIRS,
        );
        // Drops the current directory from the legacy search order too.
        let _ = SetDllDirectoryW(windows::core::w!(""));
    }
}

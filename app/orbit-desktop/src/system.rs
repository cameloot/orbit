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
    // Delete first so repeated clicks never stack duplicate rules. Every
    // other inbound rule for this exe goes too: when Windows' own prompt was
    // cancelled on a public network (often Wi-Fi), it leaves block rules,
    // and a block rule beats any allow rule.
    let params = format!(
        "/c netsh advfirewall firewall delete rule name=\"{LEGACY_RULE}\" & \
         netsh advfirewall firewall delete rule name=\"{RULE_NAME}\" & \
         netsh advfirewall firewall delete rule name=all dir=in program=\"{exe}\" & \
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

/// What else in Windows Firewall keeps friends out, beyond Orbit's own rule.
#[derive(Debug, Default, Clone)]
pub struct FirewallIssues {
    /// An enabled inbound block rule for this exe (left by Windows' prompt).
    pub block_rule: bool,
    /// A current network profile blocks every inbound connection, allowed
    /// apps included ("Block all incoming connections").
    pub block_all: bool,
    /// Another firewall (usually an antivirus suite) is registered with
    /// Windows; it has its own rules that Orbit can't see or change.
    pub other: Option<String>,
}

/// Walks all firewall rules (slower than [`firewall_allowed`]: run it off
/// the UI thread).
pub fn firewall_issues() -> FirewallIssues {
    use windows::Win32::NetworkManagement::WindowsFirewall::{
        INetFwPolicy2, INetFwRule, NET_FW_ACTION_BLOCK, NET_FW_PROFILE_TYPE2, NET_FW_RULE_DIR_IN, NetFwPolicy2,
    };
    use windows::Win32::System::Com::IDispatch;
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
    use windows::Win32::System::Ole::IEnumVARIANT;
    use windows::Win32::System::Variant::VARIANT;
    use windows::core::Interface;
    let mut out = FirewallIssues { other: third_party_firewall(), ..Default::default() };
    let Ok(exe) = std::env::current_exe() else { return out };
    let exe = exe.display().to_string();
    // SAFETY: COM calls on interfaces owned here, on a thread initialized
    // for COM first; every VARIANT is owned and dropped by Rust.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let Ok(policy) = CoCreateInstance::<_, INetFwPolicy2>(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER) else {
            return out;
        };
        let current = policy.CurrentProfileTypes().unwrap_or(0);
        for bit in [1, 2, 4] {
            let p = NET_FW_PROFILE_TYPE2(bit);
            if current & bit != 0
                && policy.get_FirewallEnabled(p).is_ok_and(|b| b.as_bool())
                && policy.get_BlockAllInboundTraffic(p).is_ok_and(|b| b.as_bool())
            {
                out.block_all = true;
            }
        }
        let Some(list) =
            policy.Rules().ok().and_then(|r| r._NewEnum().ok()).and_then(|e| e.cast::<IEnumVARIANT>().ok())
        else {
            return out;
        };
        loop {
            let mut v = [VARIANT::default()];
            let mut got = 0u32;
            if list.Next(&mut v, &mut got).is_err() || got == 0 {
                break;
            }
            let Some(rule) = IDispatch::try_from(&v[0]).ok().and_then(|d| d.cast::<INetFwRule>().ok()) else {
                continue;
            };
            let applies = rule.Enabled().is_ok_and(|e| e.as_bool())
                && rule.Direction().is_ok_and(|d| d == NET_FW_RULE_DIR_IN)
                && rule.Action().is_ok_and(|a| a == NET_FW_ACTION_BLOCK)
                // UDP (17) or any protocol (256).
                && rule.Protocol().is_ok_and(|p| p == 17 || p == 256)
                && rule.ApplicationName().is_ok_and(|a| a.to_string().eq_ignore_ascii_case(&exe));
            if applies {
                out.block_rule = true;
                break;
            }
        }
    }
    out
}

/// A security product (antivirus or firewall) Windows Security Center knows.
#[derive(Debug, Clone)]
pub struct SecurityProduct {
    pub name: String,
    /// Turned on right now. Uninstalled or expired suites can stay listed
    /// as off, so only these count.
    pub enabled: bool,
}

/// Products of a Security Center class (`FirewallProduct`,
/// `AntiVirusProduct`), Windows' own included.
pub fn security_products(class: &str) -> Vec<SecurityProduct> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::System::Wmi::{
        IWbemClassObject, IWbemLocator, WBEM_FLAG_FORWARD_ONLY, WBEM_FLAG_RETURN_IMMEDIATELY, WBEM_INFINITE,
        WbemLocator,
    };
    use windows::core::BSTR;
    let mut out = Vec::new();
    // SAFETY: COM/WMI calls on interfaces owned here, on a thread initialized
    // for COM first; VARIANTs are owned and dropped by Rust.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let Ok(locator) = CoCreateInstance::<_, IWbemLocator>(&WbemLocator, None, CLSCTX_INPROC_SERVER) else {
            return out;
        };
        let Ok(services) = locator.ConnectServer(
            &BSTR::from("ROOT\\SecurityCenter2"),
            &BSTR::new(),
            &BSTR::new(),
            &BSTR::new(),
            0,
            &BSTR::new(),
            None,
        ) else {
            return out;
        };
        let Ok(rows) = services.ExecQuery(
            &BSTR::from("WQL"),
            &BSTR::from(format!("SELECT displayName, productState FROM {class}")),
            WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
            None,
        ) else {
            return out;
        };
        loop {
            let mut row: [Option<IWbemClassObject>; 1] = [None];
            let mut got = 0u32;
            if rows.Next(WBEM_INFINITE, &mut row, &mut got).is_err() || got == 0 {
                break;
            }
            let Some(obj) = row[0].take() else { break };
            let (mut name, mut state) = (VARIANT::default(), VARIANT::default());
            if obj.Get(windows::core::w!("displayName"), 0, &mut name, None, None).is_err() {
                continue;
            }
            let _ = obj.Get(windows::core::w!("productState"), 0, &mut state, None, None);
            let name: String = name.to_string().chars().take(60).collect();
            if name.is_empty() {
                continue;
            }
            // productState packs the state in its middle byte: 0x10 = on.
            let state = u32::try_from(&state).or_else(|_| i32::try_from(&state).map(|v| v as u32)).unwrap_or(0);
            out.push(SecurityProduct { name, enabled: (state >> 12) & 0xF == 1 });
        }
    }
    out
}

/// Name of an active firewall other than Windows' own.
fn third_party_firewall() -> Option<String> {
    let names: Vec<String> = security_products("FirewallProduct")
        .into_iter()
        .filter(|p| p.enabled && !p.name.to_lowercase().contains("windows"))
        .map(|p| p.name)
        .collect();
    (!names.is_empty()).then(|| names.join(", "))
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

const DWM_KEY: &str = "SOFTWARE\\Microsoft\\Windows\\Dwm";

/// Windows' multiplane overlay is turned off (`OverlayTestMode` = 5).
pub fn mpo_off() -> bool {
    crate::report::reg_dword(DWM_KEY, "OverlayTestMode") == Some(5)
}

/// Turns Windows' multiplane overlay off, or back to the default. Its
/// interplay with screen capture makes some drivers (AMD especially) stutter
/// or time out. One UAC prompt; takes effect after a restart. Returns false
/// if the prompt could not be shown.
pub fn set_mpo_off(off: bool) -> bool {
    let params = if off {
        r#"/c reg add "HKLM\SOFTWARE\Microsoft\Windows\Dwm" /v OverlayTestMode /t REG_DWORD /d 5 /f"#
    } else {
        r#"/c reg delete "HKLM\SOFTWARE\Microsoft\Windows\Dwm" /v OverlayTestMode /f"#
    };
    // SAFETY: plain call with wide strings that outlive it.
    let r = unsafe { ShellExecuteW(None, w!("runas"), w!("cmd.exe"), &HSTRING::from(params), None, SW_HIDE) };
    r.0 as usize > 32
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
    // No code from network shares or from low-integrity (sandboxed,
    // downloaded-and-marked) files ever maps into Orbit.
    {
        use windows::Win32::System::SystemServices::PROCESS_MITIGATION_IMAGE_LOAD_POLICY;
        use windows::Win32::System::Threading::{ProcessImageLoadPolicy, SetProcessMitigationPolicy};
        let mut policy = PROCESS_MITIGATION_IMAGE_LOAD_POLICY::default();
        // NoRemoteImages (bit 0) | NoLowMandatoryLabelImages (bit 1).
        policy.Anonymous.Flags = 0b11;
        // SAFETY: the policy struct is sized and outlives the call.
        unsafe {
            let _ = SetProcessMitigationPolicy(
                ProcessImageLoadPolicy,
                (&raw const policy).cast(),
                size_of::<PROCESS_MITIGATION_IMAGE_LOAD_POLICY>(),
            );
        }
    }
}

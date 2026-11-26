//! Start-up integration: open the private-network client together with
//! Orbit, and start with Windows (in the tray).

#![allow(unsafe_code)]

use std::path::{Path, PathBuf};

use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW,
};
use windows::core::{HSTRING, w};

/// Private-network clients Orbit recognizes (default install locations).
const KNOWN: &[(&str, &str)] = &[
    ("Radmin VPN", r"%ProgramFiles(x86)%\Radmin VPN\RvRvpnGui.exe"),
    ("Tailscale", r"%ProgramFiles%\Tailscale\tailscale-ipn.exe"),
    ("Tailscale", r"%ProgramFiles(x86)%\Tailscale IPN\tailscale-ipn.exe"),
    ("ZeroTier", r"%ProgramFiles(x86)%\ZeroTier\One\zerotier_desktop_ui.exe"),
    ("Hamachi", r"%ProgramFiles(x86)%\LogMeIn Hamachi\hamachi-2-ui.exe"),
];

/// Command-line flag used by the "start with Windows" entry.
pub const TRAY_FLAG: &str = "--tray";

fn expand(template: &str) -> Option<PathBuf> {
    let mut out = String::new();
    let mut rest = template;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let tail = &rest[start + 1..];
        let end = tail.find('%')?;
        out.push_str(&std::env::var(&tail[..end]).ok()?);
        rest = &tail[end + 1..];
    }
    out.push_str(rest);
    Some(PathBuf::from(out))
}

/// The first installed private-network client, if any.
pub fn detect() -> Option<PathBuf> {
    KNOWN.iter().filter_map(|(_, t)| expand(t)).find(|p| p.is_file())
}

/// Friendly name for a program path.
pub fn name_of(path: &Path) -> String {
    let file = path.file_name().map(|f| f.to_string_lossy().to_lowercase()).unwrap_or_default();
    KNOWN
        .iter()
        .find(|(_, t)| t.to_lowercase().ends_with(&file) && !file.is_empty())
        .map(|(n, _)| (*n).to_owned())
        .unwrap_or_else(|| path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default())
}

/// Opens `path` unless a process with the same executable name is running.
pub fn open(path: &Path) {
    let Some(exe) = path.file_name().map(|f| f.to_string_lossy().to_lowercase()) else { return };
    if !path.is_file() {
        tracing::info!("start-up program not found; skipped");
        return;
    }
    if is_running(&exe) {
        return;
    }
    match std::process::Command::new(path).spawn() {
        Ok(_) => tracing::info!(program = %exe, "start-up program opened"),
        Err(e) => tracing::warn!(error = %e, "start-up program could not be opened"),
    }
}

fn is_running(exe_lower: &str) -> bool {
    // SAFETY: snapshot handle owned and closed here; the entry struct is
    // initialized with its size as the API requires.
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return false };
        let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut found = false;
        let mut ok = Process32FirstW(snap, &mut entry).is_ok();
        while ok {
            let len = entry.szExeFile.iter().position(|c| *c == 0).unwrap_or(entry.szExeFile.len());
            if String::from_utf16_lossy(&entry.szExeFile[..len]).to_lowercase() == exe_lower {
                found = true;
                break;
            }
            ok = Process32NextW(snap, &mut entry).is_ok();
        }
        let _ = CloseHandle(snap);
        found
    }
}

/// Adds or removes Orbit from the user's start-up programs (no admin).
pub fn set_with_windows(on: bool) -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let mut key = HKEY::default();
    // SAFETY: the key handle is opened and closed here; the value buffer is a
    // NUL-terminated UTF-16 string passed with its byte length.
    unsafe {
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Run"),
            Some(0),
            KEY_SET_VALUE,
            &mut key,
        )
        .is_err()
        {
            return false;
        }
        let ok = if on {
            let cmd: Vec<u16> = format!("\"{}\" {TRAY_FLAG}", exe.display()).encode_utf16().chain([0]).collect();
            let bytes = std::slice::from_raw_parts(cmd.as_ptr().cast::<u8>(), cmd.len() * 2);
            RegSetValueExW(key, w!("Orbit"), Some(0), REG_SZ, Some(bytes)).is_ok()
        } else {
            let r = RegDeleteValueW(key, w!("Orbit"));
            r.is_ok() || r == windows::Win32::Foundation::ERROR_FILE_NOT_FOUND
        };
        let _ = RegCloseKey(key);
        ok
    }
}

/// Lets the user pick a program (.exe) to open together with Orbit.
pub fn pick_program(owner: Option<windows::Win32::Foundation::HWND>) -> Option<PathBuf> {
    use windows::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
    };
    let filter: Vec<u16> = format!("{}\0*.exe\0\0", tr!("Programas (*.exe)")).encode_utf16().collect();
    let title = HSTRING::from(tr!("Programa para abrir junto com o Orbit"));
    let mut file = vec![0u16; 1024];
    let mut ofn = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner.unwrap_or_default(),
        lpstrFilter: windows::core::PCWSTR(filter.as_ptr()),
        lpstrFile: windows::core::PWSTR(file.as_mut_ptr()),
        nMaxFile: file.len() as u32,
        lpstrTitle: windows::core::PCWSTR(title.as_ptr()),
        Flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    // SAFETY: every pointer in `ofn` refers to buffers alive for the call.
    if !unsafe { GetOpenFileNameW(&mut ofn) }.as_bool() {
        return None;
    }
    let len = file.iter().position(|c| *c == 0).unwrap_or(file.len());
    Some(PathBuf::from(String::from_utf16_lossy(&file[..len])))
}

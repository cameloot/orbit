use std::collections::{BTreeMap, HashMap};

use windows::Wdk::System::SystemServices::RtlGetVersion;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
use windows::core::Interface;

use crate::{AudioApp, display_name_for, is_communication_app};

/// Process loopback capture exists since Windows 10 build 20348 (Windows 11).
pub fn process_loopback_supported() -> bool {
    let mut v =
        OSVERSIONINFOW { dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32, ..Default::default() };
    // SAFETY: size field set; RtlGetVersion only writes into `v`.
    let ok = unsafe { RtlGetVersion(&mut v).is_ok() };
    ok && (v.dwMajorVersion > 10 || (v.dwMajorVersion == 10 && v.dwBuildNumber >= 20348))
}

/// pid → (exe stem, parent pid) for every running process.
pub(crate) fn process_table() -> HashMap<u32, (String, u32)> {
    let mut map = HashMap::new();
    // SAFETY: snapshot handle is closed below; the entry struct has dwSize set.
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return map };
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        if Process32FirstW(snap, &mut e).is_ok() {
            loop {
                let end = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
                let name = String::from_utf16_lossy(&e.szExeFile[..end]);
                let stem = name.strip_suffix(".exe").or_else(|| name.strip_suffix(".EXE")).unwrap_or(&name).to_owned();
                map.insert(e.th32ProcessID, (stem, e.th32ParentProcessID));
                if Process32NextW(snap, &mut e).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    map
}

/// Root processes of an application: processes named `exe` whose parent is
/// not also `exe`. Capturing a root's process tree includes every helper
/// process (e.g. Chrome's audio service), including ones started later.
pub(crate) fn app_roots(exe: &str, table: &HashMap<u32, (String, u32)>) -> Vec<u32> {
    let is = |pid: u32| table.get(&pid).is_some_and(|(n, _)| n.eq_ignore_ascii_case(exe));
    table
        .iter()
        .filter(|(pid, (name, parent))| name.eq_ignore_ascii_case(exe) && **pid != 0 && !is(*parent))
        .map(|(pid, _)| *pid)
        .collect()
}

/// Whether a communication app (Discord, Teams…) has an audio session on
/// the default output device, i.e. would be heard in its loopback.
pub fn communication_on_default_device() -> bool {
    let table = process_table();
    // SAFETY: COM calls on owned interfaces; COM is initialized on the
    // calling (audio) thread.
    let r: windows::core::Result<bool> = unsafe {
        (|| {
            let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let dev = en.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let mgr: IAudioSessionManager2 = dev.Activate(CLSCTX_ALL, None)?;
            let sessions = mgr.GetSessionEnumerator()?;
            for j in 0..sessions.GetCount()? {
                let Ok(ctl2) = sessions.GetSession(j)?.cast::<IAudioSessionControl2>() else { continue };
                let Ok(pid) = ctl2.GetProcessId() else { continue };
                // Helper processes of these apps carry the same name.
                if table.get(&pid).is_some_and(|(name, _)| is_communication_app(name)) {
                    return Ok(true);
                }
            }
            Ok(false)
        })()
    };
    // Unknown counts as "maybe": better silence than a leaked conversation.
    r.unwrap_or(true)
}

/// Applications with audio sessions on any active output device.
pub fn list_audio_apps() -> Vec<AudioApp> {
    let table = process_table();
    let mut apps: BTreeMap<String, AudioApp> = BTreeMap::new();
    // SAFETY: COM calls on owned interfaces. COM is initialized (MTA) for the
    // calling thread first; repeated initialization is harmless.
    let r: windows::core::Result<()> = unsafe {
        (|| {
            let _ =
                windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
            let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let devices = en.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
            for i in 0..devices.GetCount()? {
                let dev = devices.Item(i)?;
                let mgr: IAudioSessionManager2 = dev.Activate(CLSCTX_ALL, None)?;
                let sessions = mgr.GetSessionEnumerator()?;
                for j in 0..sessions.GetCount()? {
                    let ctl = sessions.GetSession(j)?;
                    let Ok(ctl2) = ctl.cast::<IAudioSessionControl2>() else { continue };
                    if ctl2.IsSystemSoundsSession().0 == 0 {
                        continue; // S_OK means it IS the system sounds session
                    }
                    let Ok(pid) = ctl2.GetProcessId() else { continue };
                    // Orbit's own playback is never offered as a source.
                    if pid == 0 || pid == std::process::id() {
                        continue;
                    }
                    // Attribute helper processes to their application root.
                    let mut cur = pid;
                    let mut name = None;
                    for _ in 0..16 {
                        let Some((n, parent)) = table.get(&cur) else { break };
                        name = Some(n.clone());
                        match table.get(parent) {
                            Some((pn, _)) if pn.eq_ignore_ascii_case(n) => cur = *parent,
                            _ => break,
                        }
                    }
                    let Some(exe) = name else { continue };
                    let active = ctl.GetState().map(|s| s == AudioSessionStateActive).unwrap_or(false);
                    let key = exe.to_ascii_lowercase();
                    let entry = apps.entry(key).or_insert_with(|| AudioApp {
                        display_name: display_name_for(&exe),
                        blocked: is_communication_app(&exe),
                        exe: exe.clone(),
                        active: false,
                    });
                    entry.active |= active;
                }
            }
            Ok(())
        })()
    };
    if let Err(e) = r {
        tracing::warn!(error = %e, "audio session enumeration failed");
    }
    let mut v: Vec<AudioApp> = apps.into_values().collect();
    v.sort_by(|a, b| a.blocked.cmp(&b.blocked).then(b.active.cmp(&a.active)).then(a.display_name.cmp(&b.display_name)));
    v
}

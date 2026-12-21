use std::collections::{BTreeMap, HashMap};

use windows::Wdk::System::SystemServices::RtlGetVersion;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
use windows::core::Interface;

use crate::{AudioApp, OutputDevice, display_name_for, is_communication_app};

// Balance successful COM initialization (including S_FALSE). If the caller
// is already in another apartment, its existing initialization is enough.
struct ComGuard(bool);
impl ComGuard {
    fn enter() -> Self {
        Self(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() })
    }
}
impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

/// Windows build number (19045 for Windows 10 22H2, 22000+ for Windows 11).
pub fn windows_build() -> u32 {
    let mut v =
        OSVERSIONINFOW { dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32, ..Default::default() };
    // SAFETY: size field set; RtlGetVersion only writes into `v`.
    let ok = unsafe { RtlGetVersion(&mut v).is_ok() };
    if !ok {
        return 0;
    }
    if v.dwMajorVersion > 10 { u32::MAX } else { v.dwBuildNumber }
}

/// Per-app (process loopback) capture. Documented from build 20348, but it
/// also works on updated Windows 10 2004+ (19041), so there it is tried once
/// for real: Orbit's own process is activated and released again.
pub fn process_loopback_supported() -> bool {
    static SUPPORTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        let build = windows_build();
        if build >= 20348 {
            return true;
        }
        if build < 19041 {
            tracing::info!(build, "per-app audio unavailable on this Windows");
            return false;
        }
        // A thread of its own: COM apartment and the wait stay off the caller.
        let ok = std::thread::spawn(super::capture::probe_process_loopback).join().unwrap_or(false);
        tracing::info!(build, ok, "per-app audio probed on Windows 10");
        ok
    })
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

/// Render session owners across all active endpoints. The caller owns COM.
pub(crate) fn audio_session_pids() -> windows::core::Result<Vec<u32>> {
    let mut pids = Vec::new();
    unsafe {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let devices = en.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        for i in 0..devices.GetCount()? {
            let Ok(dev) = devices.Item(i) else { continue };
            let Ok(mgr): windows::core::Result<IAudioSessionManager2> = dev.Activate(CLSCTX_ALL, None) else {
                continue;
            };
            let Ok(sessions) = mgr.GetSessionEnumerator() else { continue };
            let Ok(count) = sessions.GetCount() else { continue };
            for j in 0..count {
                let Ok(ctl) = sessions.GetSession(j) else { continue };
                if ctl.GetState().is_ok_and(|state| state == AudioSessionStateExpired) {
                    continue;
                }
                let Ok(ctl2) = ctl.cast::<IAudioSessionControl2>() else { continue };
                if ctl2.IsSystemSoundsSession().0 == 0 {
                    continue;
                }
                if let Ok(pid) = ctl2.GetProcessId()
                    && pid != 0
                {
                    pids.push(pid);
                }
            }
        }
    }
    Ok(pids)
}

/// The output device chosen for system audio, or Windows' default one when
/// none was chosen or it is gone (unplugged headset).
pub(crate) fn render_device(id: Option<&str>) -> windows::core::Result<IMMDevice> {
    // SAFETY: COM calls on owned interfaces; COM is initialized on the
    // calling thread.
    unsafe {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        if let Some(id) = id {
            let wide: Vec<u16> = id.encode_utf16().chain(Some(0)).collect();
            if let Ok(dev) = en.GetDevice(windows::core::PCWSTR(wide.as_ptr()))
                && dev.GetState().is_ok_and(|s| s == DEVICE_STATE_ACTIVE)
            {
                return Ok(dev);
            }
        }
        en.GetDefaultAudioEndpoint(eRender, eConsole)
    }
}

/// Whether the system-audio device is the one Orbit plays through (the
/// default): then others' screens would be sent back, so they are muted.
pub(crate) fn is_default_render(id: Option<&str>) -> bool {
    let Some(id) = id else { return true };
    // SAFETY: COM calls on owned interfaces; ids are freed after copying.
    let r: windows::core::Result<bool> = unsafe {
        (|| {
            let take = |dev: IMMDevice| -> windows::core::Result<String> {
                let p = dev.GetId()?;
                let s = p.to_string().unwrap_or_default();
                windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
                Ok(s)
            };
            let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            // A chosen device that is gone falls back to the default one.
            Ok(take(en.GetDefaultAudioEndpoint(eRender, eConsole)?)? == take(render_device(Some(id))?)?)
        })()
    };
    r.unwrap_or(true)
}

/// Communication app (Discord, Teams…) with an audio session on `dev`,
/// i.e. one that would be heard in its loopback.
fn communication_on(dev: &IMMDevice, table: &HashMap<u32, (String, u32)>) -> windows::core::Result<Option<String>> {
    // SAFETY: COM calls on owned interfaces.
    unsafe {
        let mgr: IAudioSessionManager2 = dev.Activate(CLSCTX_ALL, None)?;
        let sessions = mgr.GetSessionEnumerator()?;
        for j in 0..sessions.GetCount()? {
            let ctl = sessions.GetSession(j)?;
            if ctl.GetState().is_ok_and(|s| s == AudioSessionStateExpired) {
                continue;
            }
            let Ok(ctl2) = ctl.cast::<IAudioSessionControl2>() else {
                return Ok(Some("?".into()));
            };
            if ctl2.IsSystemSoundsSession().0 == 0 {
                continue;
            }
            let Ok(pid) = ctl2.GetProcessId() else {
                return Ok(Some("?".into()));
            };
            if pid != 0 && !table.contains_key(&pid) {
                return Ok(Some("?".into()));
            }
            // Inspect ancestors as well as the audio helper process.
            if let Some(name) = crate::routing::communication_ancestor(pid, table) {
                return Ok(Some(display_name_for(name)));
            }
        }
        Ok(None)
    }
}

/// Communication app playing on the system-audio device, if any.
pub fn communication_on_device(id: Option<&str>) -> Option<String> {
    let table = process_table();
    let r = render_device(id).and_then(|dev| communication_on(&dev, &table));
    // Unknown counts as "maybe": better silence than a leaked conversation.
    r.unwrap_or_else(|_| Some("?".into()))
}

/// Active output devices, for picking where system audio comes from on
/// Windows 10.
pub fn list_output_devices() -> Vec<OutputDevice> {
    use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
    use windows::Win32::System::Com::{CoTaskMemFree, STGM_READ};
    let table = process_table();
    let mut out = Vec::new();
    // SAFETY: COM calls on owned interfaces; device ids are freed with
    // CoTaskMemFree after copying them.
    let r: windows::core::Result<()> = unsafe {
        (|| {
            let _com = ComGuard::enter();
            let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let default_id = en
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .and_then(|d| {
                    let p = d.GetId()?;
                    let s = p.to_string().unwrap_or_default();
                    CoTaskMemFree(Some(p.0 as *const _));
                    Ok(s)
                })
                .unwrap_or_default();
            let devices = en.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
            for i in 0..devices.GetCount()? {
                let dev = devices.Item(i)?;
                let p = dev.GetId()?;
                let id = p.to_string().unwrap_or_default();
                CoTaskMemFree(Some(p.0 as *const _));
                let name = dev
                    .OpenPropertyStore(STGM_READ)
                    .and_then(|st| st.GetValue(&PKEY_Device_FriendlyName))
                    .map(|v| v.to_string())
                    .unwrap_or_default();
                let talk = communication_on(&dev, &table).unwrap_or_else(|_| Some("?".into()));
                out.push(OutputDevice { default: id == default_id, id, name, talk });
            }
            Ok(())
        })()
    };
    if let Err(e) = r {
        tracing::warn!(error = %e, "listing output devices failed");
    }
    out
}

/// Applications with audio sessions on any active output device.
pub fn list_audio_apps() -> Vec<AudioApp> {
    let table = process_table();
    let mut apps: BTreeMap<String, AudioApp> = BTreeMap::new();
    // SAFETY: COM calls on owned interfaces. COM is initialized (MTA) for the
    // calling thread first; the successful initialization is balanced.
    let r: windows::core::Result<()> = unsafe {
        (|| {
            let _com = ComGuard::enter();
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
                        blocked: is_communication_app(&exe)
                            || crate::routing::communication_ancestor(pid, &table).is_some(),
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

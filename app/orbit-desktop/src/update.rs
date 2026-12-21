//! Updates from the GitHub releases, checked once when Orbit opens (never in
//! the background afterwards). The manifest and the installer are verified
//! against the key built into the app before anything runs; see
//! `orbit_security::update`.

#![allow(unsafe_code)]

use std::path::PathBuf;
use std::time::{Duration, Instant};

use orbit_security::update::{self, MANIFEST_NAME, UpdateInfo};
use slint::ComponentHandle;
use windows::Win32::Networking::WinHttp::{
    INTERNET_DEFAULT_HTTPS_PORT, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE,
    WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle,
    WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData,
    WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetTimeouts,
};
use windows::core::{HSTRING, PCWSTR};

use crate::Orbit;
use crate::app::{App, Mode, post};

const REPO: &str = "https://github.com/cameloot/orbit";
const KEY: &str = include_str!("../assets/update-key.txt");
const MAX_MANIFEST: usize = 4 * 1024;
const MAX_INSTALLER: usize = 300 * 1024 * 1024;

/// What the home screen shows (`Orbit.update-state`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum State {
    None = 0,
    Available = 1,
    Downloading = 2,
    Ready = 3,
    Failed = 4,
}

pub struct Pending {
    info: UpdateInfo,
    file: Option<PathBuf>,
}

/// Runs once at startup: says "updated to X" after an update, clears old
/// downloads and, when allowed, asks GitHub whether there is a newer version.
pub fn on_startup(app: &mut App) {
    let current = env!("CARGO_PKG_VERSION");
    let last = std::mem::replace(&mut app.config.startup.last_version, current.to_owned());
    if last != current {
        if update::parse_version(&last).is_some_and(|l| Some(l) < update::parse_version(current)) {
            app.toast(tr!("Orbit atualizado para a versão {}.", current));
        }
        app.persist();
    }
    let dir = downloads_dir(app);
    let check = app.config.startup.check_updates;
    let Some(key) = update::public_key(KEY) else { return };
    if check {
        app.orbit_set(|o| o.set_update_check(1));
    }
    if std::thread::Builder::new()
        .name("orbit-update".into())
        .spawn(move || {
            if let Some(dir) = &dir {
                let _ = std::fs::remove_dir_all(dir);
            }
            if check {
                let found = latest(&key);
                post(move |app| found_update(app, found, false));
            }
        })
        .is_err()
        && check
    {
        app.orbit_set(|o| o.set_update_check(0));
    }
}

/// "Procurar atualizações" on the home screen: the same check, on demand
/// (whether or not the automatic one is on), with an answer either way.
pub fn check_now(app: &mut App) {
    let Some(key) = update::public_key(KEY) else {
        app.orbit_set(|o| o.set_update_check(3));
        return;
    };
    if app.update.is_some() || app.ui.upgrade().is_some_and(|ui| ui.global::<Orbit>().get_update_check() == 1) {
        return;
    }
    app.orbit_set(|o| o.set_update_check(1));
    if std::thread::Builder::new()
        .name("orbit-update".into())
        .spawn(move || {
            let found = latest(&key);
            post(move |app| found_update(app, found, true));
        })
        .is_err()
    {
        app.orbit_set(|o| o.set_update_check(3));
    }
}

/// What the latest release offers: `Ok(Some)` when it is newer.
fn latest(key: &[u8; 32]) -> Result<Option<update::UpdateInfo>, ()> {
    let url = format!("{REPO}/releases/latest/download/{MANIFEST_NAME}");
    let text = match get(&url, MAX_MANIFEST, |_, _| {}) {
        Ok(b) => String::from_utf8_lossy(&b).into_owned(),
        Err(e) => {
            tracing::info!(error = %e, "update check failed");
            return Err(());
        }
    };
    let info = match update::read_manifest(&text, key) {
        Ok(i) => i,
        Err(e) => {
            tracing::warn!(error = %e, "update manifest rejected");
            return Err(());
        }
    };
    let current = env!("CARGO_PKG_VERSION");
    let newer = update::parse_version(&info.version) > update::parse_version(current);
    tracing::info!(latest = %info.version, newer, "update check");
    Ok(newer.then_some(info))
}

fn found_update(app: &mut App, found: Result<Option<update::UpdateInfo>, ()>, manual: bool) {
    if app.update.is_some() {
        return;
    }
    app.orbit_set(|o| o.set_update_check(0));
    match found {
        Ok(Some(info)) => {
            app.update = Some(Pending { info, file: None });
            publish(app, State::Available, 0.0);
        }
        Ok(None) if manual => app.orbit_set(|o| o.set_update_check(2)),
        Err(()) if manual => app.orbit_set(|o| o.set_update_check(3)),
        _ => {}
    }
    if manual {
        // The answer stays a few seconds, then the button comes back.
        slint::Timer::single_shot(std::time::Duration::from_secs(5), || {
            crate::app::with_app(|app| {
                app.orbit_set(|o| {
                    if o.get_update_check() >= 2 {
                        o.set_update_check(0);
                    }
                })
            });
        });
    }
}

/// "Atualizar": downloads, verifies and installs (Orbit closes and reopens).
pub fn update_now(app: &mut App) {
    if app.ui.upgrade().is_some_and(|ui| ui.global::<Orbit>().get_update_state() == State::Downloading as i32) {
        return;
    }
    let Some(p) = app.update.as_ref() else { return };
    if let Some(file) = p.file.clone() {
        install(app, file);
        return;
    }
    let info = p.info.clone();
    let Some(dir) = downloads_dir(app) else {
        publish(app, State::Failed, 0.0);
        return;
    };
    publish(app, State::Downloading, 0.0);
    if std::thread::Builder::new()
        .name("orbit-update".into())
        .spawn(move || {
            let url = format!("{REPO}/releases/download/v{}/{}", info.version, info.file);
            let mut last = Instant::now();
            let result = get(&url, MAX_INSTALLER, |done, total| {
                if let Some(total) = total.filter(|t| *t > 0)
                    && last.elapsed() >= Duration::from_millis(200)
                {
                    last = Instant::now();
                    let f = done as f32 / total as f32;
                    post(move |app| publish(app, State::Downloading, f));
                }
            })
            .and_then(|bytes| {
                if update::sha256(&bytes) != info.sha256 {
                    return Err("installer does not match the signed manifest".to_owned());
                }
                std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
                let path = dir.join(&info.file);
                std::fs::write(&path, &bytes).map_err(|e| e.to_string())?;
                Ok(path)
            });
            post(move |app| match result {
                Ok(path) => {
                    if let Some(p) = app.update.as_mut() {
                        p.file = Some(path.clone());
                    }
                    // In a room the installer waits for the user, never
                    // closing Orbit under the others.
                    if matches!(app.mode, Mode::Idle) {
                        install(app, path);
                    } else {
                        publish(app, State::Ready, 1.0);
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, "update download failed");
                    publish(app, State::Failed, 0.0);
                }
            });
        })
        .is_err()
    {
        publish(app, State::Failed, 0.0);
    }
}

pub fn open_notes(app: &App) {
    let Some(p) = app.update.as_ref() else { return };
    let url = format!("{REPO}/releases/tag/v{}", p.info.version);
    let _ = std::process::Command::new("explorer").arg(url).spawn();
}

pub fn dismiss(app: &mut App) {
    if app.ui.upgrade().is_some_and(|ui| ui.global::<Orbit>().get_update_state() == State::Downloading as i32) {
        return;
    }
    // Clearing the pending update lets a manual check find it again later.
    app.update = None;
    publish(app, State::None, 0.0);
}

/// Runs the downloaded installer silently and closes Orbit; the installer
/// waits for it to exit and opens the new version.
fn install(app: &mut App, path: PathBuf) {
    match std::process::Command::new(&path)
        .args(["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/RELAUNCH=1"])
        .spawn()
    {
        Ok(_) => {
            tracing::info!(file = %path.display(), "installing update");
            app.persist();
            let _ = slint::quit_event_loop();
        }
        Err(e) => {
            tracing::warn!(error = %e, "could not start the installer");
            publish(app, State::Failed, 0.0);
        }
    }
}

fn publish(app: &mut App, state: State, progress: f32) {
    let version = app.update.as_ref().map(|p| p.info.version.clone()).unwrap_or_default();
    if let Some(ui) = app.ui.upgrade() {
        let o = ui.global::<Orbit>();
        o.set_update_state(state as i32);
        o.set_update_version(version.into());
        o.set_update_progress(progress);
    }
}

fn downloads_dir(app: &App) -> Option<PathBuf> {
    app.config_dir().map(|d| d.join("updates"))
}

/// HTTPS GET through WinHTTP (system proxy, redirects followed), refusing
/// bodies over `max` bytes. `progress(done, total)` follows the download.
fn get(url: &str, max: usize, mut progress: impl FnMut(u64, Option<u64>)) -> Result<Vec<u8>, String> {
    let rest = url.strip_prefix("https://").ok_or("https only")?;
    let (host, path) = rest.split_once('/').map_or((rest, "/".to_owned()), |(h, p)| (h, format!("/{p}")));
    let agent = HSTRING::from(format!("Orbit/{}", env!("CARGO_PKG_VERSION")));
    let host = HSTRING::from(host);
    let path = HSTRING::from(path);
    let verb = HSTRING::from("GET");
    // SAFETY: every handle comes from WinHTTP, is checked for null before use
    // and closed exactly once by `Handle::drop`; buffers outlive the calls
    // that write into them.
    unsafe {
        let session =
            Handle(WinHttpOpen(&agent, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0));
        if session.0.is_null() {
            return Err("WinHttpOpen failed".into());
        }
        let _ = WinHttpSetTimeouts(session.0, 10_000, 10_000, 15_000, 30_000);
        let connect = Handle(WinHttpConnect(session.0, &host, INTERNET_DEFAULT_HTTPS_PORT, 0));
        if connect.0.is_null() {
            return Err("WinHttpConnect failed".into());
        }
        let request = Handle(WinHttpOpenRequest(
            connect.0,
            &verb,
            &path,
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        ));
        if request.0.is_null() {
            return Err("WinHttpOpenRequest failed".into());
        }
        WinHttpSendRequest(request.0, None, None, 0, 0, 0).map_err(|e| e.to_string())?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut()).map_err(|e| e.to_string())?;
        let number = |query: u32| {
            let mut value = 0u32;
            let mut len = size_of::<u32>() as u32;
            WinHttpQueryHeaders(
                request.0,
                query | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some((&raw mut value).cast()),
                &mut len,
                std::ptr::null_mut(),
            )
            .ok()
            .map(|_| value)
        };
        let status = number(WINHTTP_QUERY_STATUS_CODE).unwrap_or(0);
        if status != 200 {
            return Err(format!("HTTP {status}"));
        }
        let total = number(WINHTTP_QUERY_CONTENT_LENGTH).map(u64::from);
        if total.is_some_and(|t| t as usize > max) {
            return Err("response too large".into());
        }
        let mut body = Vec::with_capacity(total.map_or(0, |t| t as usize));
        let mut chunk = vec![0u8; 64 * 1024];
        loop {
            let mut avail = 0u32;
            WinHttpQueryDataAvailable(request.0, &mut avail).map_err(|e| e.to_string())?;
            if avail == 0 {
                break;
            }
            let want = (avail as usize).min(chunk.len());
            let mut read = 0u32;
            WinHttpReadData(request.0, chunk.as_mut_ptr().cast(), want as u32, &mut read).map_err(|e| e.to_string())?;
            if read == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..read as usize]);
            if body.len() > max {
                return Err("response too large".into());
            }
            progress(body.len() as u64, total);
        }
        Ok(body)
    }
}

struct Handle(*mut core::ffi::c_void);

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: a live WinHTTP handle, closed once.
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

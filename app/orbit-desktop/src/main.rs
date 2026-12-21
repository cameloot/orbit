// No console window in release builds on Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
// Orbit runs on Windows only. Other targets compile just the UI shell (for
// development), so most controller code is unused there.
#![cfg_attr(not(windows), allow(dead_code, unused_variables))]

#[macro_use]
mod i18n;
mod app;
mod forms;
mod lists;
mod text;

#[cfg(windows)]
mod clipboard;
#[cfg(windows)]
mod connect;
#[cfg(windows)]
mod devmode;
#[cfg(windows)]
mod fixed_room;
#[cfg(windows)]
mod floating;
#[cfg(windows)]
mod host;
#[cfg(windows)]
mod invite_popup;
#[cfg(windows)]
mod pointer;
#[cfg(windows)]
mod region;
#[cfg(windows)]
mod report;
#[cfg(windows)]
mod room;
#[cfg(windows)]
mod share;
#[cfg(windows)]
mod shell;
mod shortcuts;
#[cfg(windows)]
mod sounds;
#[cfg(windows)]
mod stage;
#[cfg(windows)]
mod startup;
#[cfg(windows)]
mod system;
mod theme;
#[cfg(windows)]
mod update;
#[cfg(windows)]
mod viewer;

slint::include_modules!();

fn main() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(windows)]
    system::harden_process();
    #[cfg(windows)]
    if !shell::claim_single_instance() {
        // The running Orbit was asked to show itself.
        return Ok(());
    }
    init_logging();
    tracing::info!(version = orbit_core::APP_VERSION, windows_build = orbit_audio::windows_build(), "starting Orbit");
    // The Windows 10 per-app audio probe takes a moment: run it off the UI.
    std::thread::spawn(orbit_audio::process_loopback_supported);

    let runtime =
        tokio::runtime::Builder::new_multi_thread().worker_threads(2).thread_name("orbit-net").enable_all().build()?;

    let ui = AppWindow::new()?;
    app::install(&ui, runtime);
    // Started with Windows: only the tray icon until the user opens it.
    #[cfg(windows)]
    let in_tray = std::env::args().any(|a| a == startup::TRAY_FLAG);
    #[cfg(not(windows))]
    let in_tray = false;
    if !in_tray {
        ui.show()?;
        app::after_show();
    }
    // Hiding the window (tray) must not end the app: only an explicit quit does.
    slint::run_event_loop_until_quit()?;
    let _ = ui.hide();
    app::shutdown();
    #[cfg(windows)]
    shell::stop();
    Ok(())
}

/// Logs go to `orbit.log` in the app folder (`%APPDATA%\Orbit`)
/// and, in debug builds, to the console. The previous run's log is kept as
/// `orbit.previous.log` (handy after a crash); both are size-capped. Secrets
/// and display names are never logged.
fn init_logging() {
    use tracing_subscriber::EnvFilter;
    use tracing_subscriber::fmt::writer::MakeWriterExt;

    let filter = EnvFilter::try_from_env("ORBIT_LOG").unwrap_or_else(|_| EnvFilter::new("info"));
    let store = orbit_config::ConfigStore::default_location().ok();
    if let Some(s) = &store {
        s.tidy();
    }
    let file = store.and_then(|s| s.path().parent().map(|p| p.to_path_buf())).and_then(|dir| {
        std::fs::create_dir_all(&dir).ok()?;
        let path = dir.join("orbit.log");
        let _ = std::fs::rename(&path, dir.join("orbit.previous.log"));
        std::fs::File::create(path).ok().map(CappedLog::new)
    });
    let builder = tracing_subscriber::fmt().with_env_filter(filter).with_target(false).with_ansi(false);
    match file {
        Some(f) if cfg!(debug_assertions) => builder.with_writer(std::sync::Mutex::new(f).and(std::io::stderr)).init(),
        Some(f) => builder.with_writer(std::sync::Mutex::new(f)).init(),
        None => builder.with_writer(std::io::stderr).init(),
    }
}

/// Log file that starts over once it reaches its cap, so a session left
/// running for days never fills the disk.
struct CappedLog {
    file: std::fs::File,
    written: u64,
}

impl CappedLog {
    const CAP: u64 = 16 * 1024 * 1024;

    fn new(file: std::fs::File) -> Self {
        Self { file, written: 0 }
    }
}

impl std::io::Write for CappedLog {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        use std::io::Seek;
        if self.written + buf.len() as u64 > Self::CAP {
            self.file.set_len(0)?;
            self.file.seek(std::io::SeekFrom::Start(0))?;
            self.written = 0;
            self.file.write_all(b"(log restarted: size limit reached)\n")?;
        }
        let n = self.file.write(buf)?;
        self.written += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

//! Developer mode: every few seconds Orbit records its own health to
//! `diagnostics\samples.csv` (memory, GPU memory, handles, CPU, interface
//! stalls and room metrics), watches for steady growth that looks like a
//! leak, and makes "Copiar relatório" complete. Everything stays on this PC
//! and nothing identifies anyone: no addresses, invites or names.
//!
//! `unsafe` is only for the Win32 process queries, each with its reason.
#![allow(unsafe_code)]

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, FILETIME};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, MODULEENTRY32W, Module32FirstW, Module32NextW, PROCESSENTRY32W, Process32FirstW,
    Process32NextW, TH32CS_SNAPMODULE, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
};
use windows::Win32::System::SystemInformation::{GetSystemTimeAsFileTime, GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::{
    GR_GDIOBJECTS, GR_USEROBJECTS, GetCurrentProcess, GetCurrentProcessId, GetGuiResources, GetProcessHandleCount,
    GetProcessTimes,
};

use crate::app::{App, Mode};

const INTERVAL: Duration = Duration::from_secs(5);
/// Samples kept for trends and the report: 15 minutes.
const HISTORY: usize = 180;
/// A trend is only judged over 10 steady minutes.
const TREND_MIN: usize = 120;
/// samples.csv is rotated to samples.1.csv at this size.
const CSV_CAP: u64 = 4 * 1024 * 1024;
/// A possible leak is logged again only after this long.
const WARN_EVERY: Duration = Duration::from_secs(600);

const HEADER: &str = "unix,uptime_s,mode,people,private_mb,working_mb,peak_working_mb,gpu_mb,gpu_budget_mb,handles,gdi,user,threads,cpu_pct,sys_load_pct,sys_free_mb,ui_stall_ms,capture_fps,encode_fps,encode_ms,send_kbps,target_kbps,dropped,screens,present_fps,decode_ms,late,rtt_ms,loss_pct,down_mbps,up_mbps";

/// One health reading.
#[derive(Debug, Clone, Copy, Default)]
pub struct Sample {
    pub unix: u64,
    pub uptime_s: u64,
    pub mode: &'static str,
    pub people: u32,
    pub private_mb: f32,
    pub working_mb: f32,
    pub peak_working_mb: f32,
    pub gpu_mb: f32,
    pub gpu_budget_mb: f32,
    pub handles: u32,
    pub gdi: u32,
    pub user: u32,
    pub threads: u32,
    pub cpu_pct: f32,
    pub sys_load_pct: u32,
    pub sys_free_mb: u64,
    /// Longest the interface thread took to answer since the last sample.
    pub ui_stall_ms: u32,
    pub capture_fps: f32,
    pub encode_fps: f32,
    pub encode_ms: f32,
    pub send_kbps: u32,
    pub target_kbps: u32,
    pub dropped: u32,
    /// Screens being watched.
    pub screens: u32,
    pub present_fps: f32,
    pub decode_ms: f32,
    pub late: u32,
    pub rtt_ms: u32,
    pub loss_pct: f32,
    pub down_mbps: f32,
    pub up_mbps: f32,
}

impl Sample {
    /// What Orbit is doing: memory naturally steps when this changes, so
    /// trends are only judged within one activity.
    fn activity(&self) -> (&'static str, bool, u32) {
        (self.mode, self.capture_fps > 0.0 || self.encode_fps > 0.0, self.screens)
    }

    fn csv(&self) -> String {
        format!(
            "{},{},{},{},{:.1},{:.1},{:.1},{:.1},{:.0},{},{},{},{},{:.1},{},{},{},{:.1},{:.1},{:.1},{},{},{},{},{:.1},{:.1},{},{},{:.1},{:.1},{:.1}",
            self.unix,
            self.uptime_s,
            self.mode,
            self.people,
            self.private_mb,
            self.working_mb,
            self.peak_working_mb,
            self.gpu_mb,
            self.gpu_budget_mb,
            self.handles,
            self.gdi,
            self.user,
            self.threads,
            self.cpu_pct,
            self.sys_load_pct,
            self.sys_free_mb,
            self.ui_stall_ms,
            self.capture_fps,
            self.encode_fps,
            self.encode_ms,
            self.send_kbps,
            self.target_kbps,
            self.dropped,
            self.screens,
            self.present_fps,
            self.decode_ms,
            self.late,
            self.rtt_ms,
            self.loss_pct,
            self.down_mbps,
            self.up_mbps
        )
    }
}

/// Room link numbers, filled by the host or viewer side.
#[derive(Debug, Clone, Copy, Default)]
pub struct Link {
    pub people: u32,
    pub rtt_ms: u32,
    pub loss_pct: f32,
    pub down_mbps: f32,
    pub up_mbps: f32,
}

/// Measures how long the interface thread takes to run a posted task.
#[derive(Default)]
struct Probe {
    stop: AtomicBool,
    pending: AtomicBool,
    max_ms: AtomicU32,
}

pub struct DevMode {
    _timer: slint::Timer,
    writer: mpsc::SyncSender<String>,
    sample_count: u64,
    probe: Arc<Probe>,
    history: VecDeque<Sample>,
    /// Last CPU time reading: when, and process CPU time in 100 ns units.
    cpu: Option<(Instant, u64)>,
    warned: Option<Instant>,
    /// Current suspicion, in English (log and report).
    pub leak: Option<String>,
    pub dir: PathBuf,
}

impl Drop for DevMode {
    fn drop(&mut self) {
        self.probe.stop.store(true, Ordering::Relaxed);
    }
}

/// Starts or stops recording to match the setting.
pub fn apply(app: &mut App) {
    let on = app.config.diagnostics.developer;
    if on && app.dev.is_none() {
        app.dev = start(app);
    } else if !on && app.dev.take().is_some() {
        tracing::info!("developer mode off");
    }
    let active = app.dev.is_some();
    app.orbit_set(|o| {
        o.set_developer_active(active);
        if !active {
            o.set_dev_readout(slint::ModelRc::default());
            o.set_dev_warning(slint::SharedString::new());
        }
    });
}

fn start(app: &App) -> Option<DevMode> {
    let dir = app.config_dir()?.join("diagnostics");
    std::fs::create_dir_all(&dir).ok()?;
    let (writer, rx) = mpsc::sync_channel(120);
    let port = app.config.network.port;
    let out = dir.clone();
    std::thread::Builder::new().name("orbit-devmode".into()).spawn(move || write_loop(&out, &rx, port)).ok()?;
    let probe = Arc::new(Probe::default());
    let p = probe.clone();
    std::thread::Builder::new().name("orbit-ui-probe".into()).spawn(move || probe_loop(&p)).ok()?;
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, INTERVAL, || {
        crate::app::with_app(sample);
    });
    tracing::info!("developer mode on: recording to diagnostics\\samples.csv every {} s", INTERVAL.as_secs());
    Some(DevMode {
        _timer: timer,
        writer,
        sample_count: 0,
        probe,
        history: VecDeque::with_capacity(HISTORY),
        cpu: process_cpu().map(|c| (Instant::now(), c)),
        warned: None,
        leak: None,
        dir,
    })
}

fn probe_loop(p: &Arc<Probe>) {
    while !p.stop.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(250));
        // Still waiting on the last one: the interface is busy, and that
        // one will tell for how long.
        if p.pending.swap(true, Ordering::AcqRel) {
            continue;
        }
        let sent = Instant::now();
        let q = p.clone();
        let posted = slint::invoke_from_event_loop(move || {
            q.max_ms.fetch_max(sent.elapsed().as_millis().min(u32::MAX as u128) as u32, Ordering::Relaxed);
            q.pending.store(false, Ordering::Release);
        });
        if posted.is_err() {
            break;
        }
    }
}

fn sample(app: &mut App) {
    let Some(mut dev) = app.dev.take() else { return };
    let s = dev.read(app);
    if dev.history.len() == HISTORY {
        dev.history.pop_front();
    }
    dev.history.push_back(s);
    // A slow or full disk must not block the UI or accumulate samples forever.
    let _ = dev.writer.try_send(s.csv());
    dev.sample_count = dev.sample_count.wrapping_add(1);
    if dev.sample_count.is_multiple_of(12) {
        tracing::info!(
            private_mb = s.private_mb as u32,
            gpu_mb = s.gpu_mb as u32,
            handles = s.handles,
            gdi = s.gdi,
            user = s.user,
            threads = s.threads,
            cpu_pct = s.cpu_pct as u32,
            ui_stall_ms = s.ui_stall_ms,
            "health"
        );
    }
    dev.leak = trend(&dev.history);
    if let Some(leak) = &dev.leak
        && dev.warned.is_none_or(|t| t.elapsed() > WARN_EVERY)
    {
        dev.warned = Some(Instant::now());
        tracing::warn!("possible leak: {leak}");
    }
    publish(app, &dev, &s);
    app.dev = Some(dev);
}

impl DevMode {
    fn read(&mut self, app: &mut App) -> Sample {
        let mut s = Sample { unix: unix_now(), ..Sample::default() };
        process_numbers(&mut s);
        let now = Instant::now();
        if let Some(cpu) = process_cpu() {
            if let Some((then, before)) = self.cpu {
                let wall = now.duration_since(then).as_secs_f32() * 10_000_000.0;
                let cores = std::thread::available_parallelism().map_or(1, |n| n.get()) as f32;
                if wall > 0.0 {
                    s.cpu_pct = cpu.saturating_sub(before) as f32 / wall / cores * 100.0;
                }
            }
            self.cpu = Some((now, cpu));
        }
        s.ui_stall_ms = self.probe.max_ms.swap(0, Ordering::Relaxed);
        if let Some((used, budget)) = app.gpu_if_ready().and_then(orbit_gpu::GpuDevice::memory_use) {
            s.gpu_mb = mb(used);
            s.gpu_budget_mb = mb(budget);
        }
        let link = match &app.mode {
            Mode::Idle => {
                s.mode = "idle";
                None
            }
            Mode::Host(_) => {
                s.mode = "host";
                crate::host::dev_link(app)
            }
            Mode::Viewer(_) => {
                s.mode = "viewer";
                crate::viewer::dev_link(app)
            }
        };
        if let Some(l) = link {
            s.people = l.people;
            s.rtt_ms = l.rtt_ms;
            s.loss_pct = l.loss_pct;
            s.down_mbps = l.down_mbps;
            s.up_mbps = l.up_mbps;
        }
        if let Some(share) = crate::share::share_mut(app).filter(|sh| sh.live()) {
            let v = &share.video_stats;
            s.capture_fps = v.capture_fps;
            s.encode_fps = v.encode_fps;
            s.encode_ms = v.encode_latency_ms;
            s.send_kbps = v.bitrate_kbps;
            s.target_kbps = v.target_kbps;
            s.dropped = v.dropped_frames;
        }
        if let Some(stage) = crate::stage::stage_mut(app) {
            s.screens = stage.watched_count() as u32;
            if s.screens > 0 {
                let p = stage.focused_stats();
                s.present_fps = p.presented_fps;
                s.decode_ms = p.decode_ms;
                s.late = p.late_frames;
            }
        }
        s
    }

    /// Extra report section: trend, session summary, environment, loaded
    /// modules and the recent samples.
    pub fn report(&self, r: &mut String) {
        r.push_str("\n--- developer mode ---\n");
        let _ = writeln!(r, "Leak check: {}", self.leak.as_deref().unwrap_or("nothing growing steadily"));
        if let (Some(first), Some(last)) = (self.history.front(), self.history.back()) {
            let max = |f: fn(&Sample) -> f32| self.history.iter().map(f).fold(0.0f32, f32::max);
            let min = |f: fn(&Sample) -> f32| self.history.iter().map(f).fold(f32::MAX, f32::min);
            let _ = writeln!(
                r,
                "Last {} min: private {:.0}-{:.0} MB (now {:.0}), GPU {:.0}-{:.0} MB, handles {:.0}-{:.0}, GDI {:.0}, USER {:.0}, threads {:.0}, CPU avg {:.1}%, worst UI stall {:.0} ms, uptime {} min",
                (last.uptime_s.saturating_sub(first.uptime_s)) / 60,
                min(|s| s.private_mb),
                max(|s| s.private_mb),
                last.private_mb,
                min(|s| s.gpu_mb),
                max(|s| s.gpu_mb),
                min(|s| s.handles as f32),
                max(|s| s.handles as f32),
                max(|s| s.gdi as f32),
                max(|s| s.user as f32),
                max(|s| s.threads as f32),
                self.history.iter().map(|s| s.cpu_pct).sum::<f32>() / self.history.len() as f32,
                max(|s| s.ui_stall_ms as f32),
                last.uptime_s / 60
            );
        }
        let _ = writeln!(r, "Injected modules: {}", or_none(&third_party_modules()));
        if let Ok(env) = std::fs::read_to_string(self.dir.join("environment.txt")) {
            r.push_str("\n--- environment ---\n");
            r.push_str(&env);
        }
        r.push_str("\n--- samples (every 5 s) ---\n");
        r.push_str(HEADER);
        r.push('\n');
        for s in &self.history {
            r.push_str(&s.csv());
            r.push('\n');
        }
    }
}

/// Pushes the live readout to the Diagnóstico page.
fn publish(app: &App, dev: &DevMode, s: &Sample) {
    let lines = [
        (tr!("Memória").to_owned(), tr!("{} MB (pico {} MB)", s.private_mb as u32, s.peak_working_mb as u32)),
        (
            tr!("Memória de vídeo").to_owned(),
            if s.gpu_budget_mb > 0.0 {
                tr!("{} MB de {} MB disponíveis", s.gpu_mb as u32, s.gpu_budget_mb as u32)
            } else {
                tr!("GPU ainda não usada").to_owned()
            },
        ),
        (
            tr!("Recursos do Windows").to_owned(),
            tr!("{} handles · {} GDI · {} USER · {} threads", s.handles, s.gdi, s.user, s.threads),
        ),
        (
            tr!("Processador").to_owned(),
            tr!("{}% · interface travou até {} ms", crate::text::dec1(s.cpu_pct), s.ui_stall_ms),
        ),
        (
            tr!("Tendência").to_owned(),
            if dev.leak.is_some() {
                tr!("crescendo sem parar (veja o relatório)").to_owned()
            } else if dev.history.len() < TREND_MIN {
                tr!("medindo ({} de 10 min)", dev.history.len() / 12)
            } else {
                tr!("estável").to_owned()
            },
        ),
    ];
    let model: Vec<crate::DiagLine> =
        lines.into_iter().map(|(l, v)| crate::DiagLine { label: l.into(), value: v.into() }).collect();
    let warning = if dev.leak.is_some() {
        tr!(
            "O uso de memória ou de recursos está crescendo de forma contínua. Copie o relatório e envie para quem desenvolve o Orbit."
        )
    } else {
        ""
    };
    app.orbit_set(|o| {
        o.set_dev_readout(slint::ModelRc::new(slint::VecModel::from(model)));
        o.set_dev_warning(warning.into());
    });
}

/// Name, reading, per-minute slope and total growth that count as a leak, unit.
type Check = (&'static str, fn(&Sample) -> f32, f32, f32, &'static str);

/// Steady growth over the last 10+ minutes of the same activity.
fn trend(history: &VecDeque<Sample>) -> Option<String> {
    let last = history.back()?;
    let run: Vec<&Sample> = history.iter().rev().take_while(|s| s.activity() == last.activity()).collect();
    if run.len() < TREND_MIN {
        return None;
    }
    let pts = |f: fn(&Sample) -> f32| -> (f32, f32) {
        let xs: Vec<(f32, f32)> = run.iter().rev().map(|s| (s.uptime_s as f32 / 60.0, f(s))).collect();
        let n = xs.len() as f32;
        let (mx, my) = (xs.iter().map(|p| p.0).sum::<f32>() / n, xs.iter().map(|p| p.1).sum::<f32>() / n);
        let num: f32 = xs.iter().map(|p| (p.0 - mx) * (p.1 - my)).sum();
        let den: f32 = xs.iter().map(|p| (p.0 - mx).powi(2)).sum();
        let slope = if den > 0.0 { num / den } else { 0.0 };
        let growth = xs.last().map_or(0.0, |p| p.1) - xs.first().map_or(0.0, |p| p.1);
        (slope, growth)
    };
    // (name, reading, per-minute slope and total growth that count as a leak)
    let checks: [Check; 4] = [
        ("private memory", |s| s.private_mb, 2.0, 30.0, "MB"),
        ("GPU memory", |s| s.gpu_mb, 2.0, 30.0, "MB"),
        ("handles", |s| s.handles as f32, 20.0, 200.0, ""),
        ("GDI/USER objects", |s| (s.gdi + s.user) as f32, 3.0, 40.0, ""),
    ];
    let found: Vec<String> = checks
        .iter()
        .filter_map(|&(name, f, slope_min, growth_min, unit)| {
            let (slope, growth) = pts(f);
            (slope >= slope_min && growth >= growth_min)
                .then(|| format!("{name} +{slope:.1}{unit}/min over {} min (+{growth:.0}{unit})", run.len() / 12))
        })
        .collect();
    (!found.is_empty()).then(|| format!("{} while {}", found.join(", "), last.mode))
}

fn write_loop(dir: &Path, rx: &mpsc::Receiver<String>, port: u16) {
    let _ = std::fs::write(dir.join("environment.txt"), environment(port));
    let path = dir.join("samples.csv");
    let mut file = None;
    let mut size = 0u64;
    while let Ok(line) = rx.recv() {
        if size > CSV_CAP {
            file = None;
            let _ = std::fs::rename(&path, dir.join("samples.1.csv"));
        }
        if file.is_none() {
            let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) else { continue };
            size = f.metadata().map_or(0, |m| m.len());
            if size == 0 {
                let _ = writeln!(f, "{HEADER}");
                size = HEADER.len() as u64 + 1;
            }
            file = Some(f);
        }
        if let Some(f) = &mut file
            && writeln!(f, "{line}").is_ok()
        {
            size += line.len() as u64 + 1;
        }
    }
}

/// Snapshot of what around Orbit can affect it, written once per session.
pub fn environment(port: u16) -> String {
    let mut r = String::new();
    let _ = writeln!(r, "Orbit {}", env!("CARGO_PKG_VERSION"));
    let _ = writeln!(r, "Windows: {}", crate::report::windows_version());
    for g in orbit_gpu::adapters() {
        let _ = writeln!(
            r,
            "GPU: {} (driver {}, {} MB dedicated, {} MB shared)",
            g.name, g.driver, g.dedicated_mb, g.shared_mb
        );
    }
    let hags = crate::report::reg_dword("SYSTEM\\CurrentControlSet\\Control\\GraphicsDrivers", "HwSchMode");
    let _ = writeln!(
        r,
        "Hardware-accelerated GPU scheduling: {}",
        match hags {
            Some(2) => "on",
            Some(1) => "off",
            _ => "default",
        }
    );
    // Multiplane overlay: 5 turns it off (a common fix for capture stutter).
    let mpo = crate::report::reg_dword("SOFTWARE\\Microsoft\\Windows\\Dwm", "OverlayTestMode");
    let _ = writeln!(r, "Multiplane overlay: {}", if mpo == Some(5) { "off (OverlayTestMode=5)" } else { "default" });
    let _ = writeln!(r, "Power plan: {}", command("powercfg", &["/getactivescheme"]).trim());
    for class in ["AntiVirusProduct", "FirewallProduct"] {
        let list: Vec<String> = crate::system::security_products(class)
            .into_iter()
            .map(|p| format!("{} ({})", p.name, if p.enabled { "on" } else { "off" }))
            .collect();
        let _ = writeln!(r, "{class}: {}", or_none(&list));
    }
    let fw = crate::system::firewall_issues();
    let _ = writeln!(
        r,
        "Windows Firewall: Orbit rule {}, block rule {}, block all inbound {}",
        crate::system::firewall_allowed(),
        fw.block_rule,
        fw.block_all
    );
    r.push_str(&command("netsh", &["advfirewall", "show", "allprofiles", "state"]));
    let mut reserved = Vec::new();
    for ip in ["ipv4", "ipv6"] {
        let out = command("netsh", &["int", ip, "show", "excludedportrange", "protocol=udp"]);
        for line in out.lines() {
            let mut n = line.split_whitespace().filter_map(|w| w.trim_end_matches('*').parse::<u16>().ok());
            if let (Some(a), Some(b)) = (n.next(), n.next()) {
                reserved.push(format!("{ip} {a}-{b}"));
                if (a..=b).contains(&port) {
                    let _ = writeln!(r, "WARNING: Orbit's port {port} is reserved by Windows ({ip} {a}-{b})");
                }
            }
        }
    }
    let _ = writeln!(r, "Reserved UDP ports: {}", or_none(&reserved));
    let _ = writeln!(r, "Per-app audio: {}", orbit_audio::process_loopback_supported());
    let _ = writeln!(r, "Injected modules: {}", or_none(&third_party_modules()));
    r
}

/// Output of a system tool, run without a window.
fn command(program: &str, args: &[&str]) -> String {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    std::process::Command::new(program)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).replace("\r\n", "\n"))
        .unwrap_or_default()
}

fn or_none(list: &[String]) -> String {
    if list.is_empty() { "none".to_owned() } else { list.join(", ") }
}

/// DLLs loaded into Orbit that are neither Windows' nor Orbit's own:
/// antivirus hooks, overlays, screen recorders. File names only.
pub fn third_party_modules() -> Vec<String> {
    let windir = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into()).to_lowercase();
    let own = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_string_lossy().to_lowercase()))
        .unwrap_or_default();
    let mut out = Vec::new();
    // SAFETY: snapshot of this process's modules; the entry is a properly
    // sized local and the handle is closed before returning.
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPMODULE, 0) else { return out };
        let mut e = MODULEENTRY32W { dwSize: size_of::<MODULEENTRY32W>() as u32, ..Default::default() };
        let mut ok = Module32FirstW(snap, &mut e).is_ok();
        while ok {
            let path = wide(&e.szExePath).to_lowercase();
            if !path.starts_with(&windir) && (own.is_empty() || !path.starts_with(&own)) {
                out.push(wide(&e.szModule));
            }
            ok = Module32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    out.sort_unstable();
    out.dedup();
    out
}

fn wide(s: &[u16]) -> String {
    let end = s.iter().position(|&c| c == 0).unwrap_or(s.len());
    String::from_utf16_lossy(&s[..end])
}

fn process_numbers(s: &mut Sample) {
    // SAFETY: the pseudo handle needs no closing; every out-pointer is a
    // properly sized local that outlives its call.
    unsafe {
        let me = GetCurrentProcess();
        let mut m =
            PROCESS_MEMORY_COUNTERS_EX { cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32, ..Default::default() };
        if GetProcessMemoryInfo(me, (&raw mut m).cast::<PROCESS_MEMORY_COUNTERS>(), m.cb).is_ok() {
            s.private_mb = mb(m.PrivateUsage as u64);
            s.working_mb = mb(m.WorkingSetSize as u64);
            s.peak_working_mb = mb(m.PeakWorkingSetSize as u64);
        }
        let _ = GetProcessHandleCount(me, &mut s.handles);
        s.gdi = GetGuiResources(me, GR_GDIOBJECTS);
        s.user = GetGuiResources(me, GR_USEROBJECTS);
        let mut sys = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        if GlobalMemoryStatusEx(&mut sys).is_ok() {
            s.sys_load_pct = sys.dwMemoryLoad;
            s.sys_free_mb = sys.ullAvailPhys >> 20;
        }
        let (mut created, mut exited, mut kernel, mut user) = Default::default();
        if GetProcessTimes(me, &mut created, &mut exited, &mut kernel, &mut user).is_ok() {
            let now = filetime(GetSystemTimeAsFileTime());
            s.uptime_s = now.saturating_sub(filetime(created)) / 10_000_000;
        }
        s.threads = thread_count();
    }
}

/// CPU time used by this process so far, in 100 ns units.
fn process_cpu() -> Option<u64> {
    let (mut a, mut b, mut kernel, mut user) = Default::default();
    // SAFETY: pseudo handle; the FILETIMEs are locals that outlive the call.
    unsafe { GetProcessTimes(GetCurrentProcess(), &mut a, &mut b, &mut kernel, &mut user).ok()? };
    Some(filetime(kernel) + filetime(user))
}

fn thread_count() -> u32 {
    // SAFETY: process snapshot with a properly sized entry; the handle is
    // closed before returning.
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return 0 };
        let me = GetCurrentProcessId();
        let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snap, &mut e).is_ok();
        let mut n = 0;
        while ok {
            if e.th32ProcessID == me {
                n = e.cntThreads;
                break;
            }
            ok = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
        n
    }
}

fn filetime(t: FILETIME) -> u64 {
    (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)
}

fn mb(bytes: u64) -> f32 {
    bytes as f32 / (1024.0 * 1024.0)
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

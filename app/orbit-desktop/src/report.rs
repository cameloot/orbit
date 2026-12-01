//! "Copiar relatório": what someone helping needs, copied for the user to
//! paste wherever they choose. Nothing is sent anywhere. No invite, no
//! secret and no public address goes in it.

use std::fmt::Write as _;
use std::io::{Read, Seek, SeekFrom};
use std::net::{IpAddr, SocketAddr};

use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::core::{HSTRING, PCWSTR};

use crate::app::{App, Mode};

/// End of the log that goes in (the latest session is what matters), and
/// how much more developer mode takes.
const LOG_TAIL_BYTES: u64 = 48 * 1024;
const LOG_TAIL_LINES: usize = 250;
const DEV_LOG_TAIL_BYTES: u64 = 256 * 1024;
const DEV_LOG_TAIL_LINES: usize = 1500;
/// The previous run's end, which shows how it ended (crash or close).
const PREVIOUS_TAIL_LINES: usize = 80;

pub fn copy(app: &mut App) {
    let text = build(app);
    if crate::clipboard::set_text(&text) {
        app.toast(tr!("Relatório copiado. Cole na conversa com quem for ajudar."));
    } else {
        app.toast(tr!("Não foi possível acessar a área de transferência."));
    }
}

fn build(app: &mut App) -> String {
    let mut r = String::new();
    let _ = writeln!(r, "Orbit {} report", env!("CARGO_PKG_VERSION"));
    let _ = writeln!(r, "Windows: {}", windows_version());
    let _ =
        writeln!(r, "CPU: {} ({} threads)", cpu_name(), std::thread::available_parallelism().map_or(0, |n| n.get()));
    if let Some(gb) = memory_gb() {
        let _ = writeln!(r, "RAM: {gb} GB");
    }
    match app.gpu() {
        Ok(g) => {
            let _ = writeln!(r, "GPU: {}", g.adapter_name);
        }
        Err(e) => {
            let _ = writeln!(r, "GPU: unavailable ({e})");
        }
    }
    if app.encoders.is_none() {
        app.encoders = Some(orbit_video::detect_encoders().into_iter().map(|e| e.name).collect());
    }
    let _ = writeln!(r, "Encoders: {}", app.encoders.iter().flatten().cloned().collect::<Vec<_>>().join(", "));
    let caps = app.codec_caps();
    let _ = writeln!(
        r,
        "Hardware codecs: decode {:?}, encode {:?}, AV1-capable GPU {}",
        caps.decode, caps.encode, caps.av1_gpu
    );
    let _ = writeln!(r, "Per-app audio: {}", orbit_audio::process_loopback_supported());
    for s in orbit_capture::list_sources().iter().filter(|s| matches!(s.id, orbit_capture::SourceId::Monitor(_))) {
        let _ = writeln!(r, "Display: {}x{}{}", s.width, s.height, if s.primary { " (primary)" } else { "" });
    }
    for a in orbit_network::list_adapters() {
        let _ = writeln!(r, "Network: {} [{:?}]", a.name, a.kind);
    }
    let _ = writeln!(r, "Public IPv6 on this PC: {}", orbit_network::internet::route_source_v6().is_some());
    let _ = writeln!(r, "Firewall rule: {}", crate::system::firewall_allowed());
    let fw = crate::system::firewall_issues();
    let _ = writeln!(
        r,
        "Firewall: block rule {}, block all inbound {}, other firewall {}",
        fw.block_rule,
        fw.block_all,
        fw.other.as_deref().unwrap_or("none")
    );

    let c = &app.config;
    let _ = writeln!(
        r,
        "Video: {:?} {:?} {} kbps {:?}, encoder {:?}, codec {:?}, cursor {}",
        c.video.resolution,
        c.video.frame_rate,
        c.video.bitrate_kbps.kbps(),
        c.video.profile,
        c.video.encoder,
        c.video.codec,
        c.video.capture_cursor
    );
    let _ = writeln!(
        r,
        "Audio: share {}, {} app(s), {} kbps",
        c.audio.share_audio,
        c.audio.apps.len(),
        c.audio.bitrate_kbps.kbps()
    );
    let _ = writeln!(r, "Playback: latency {:?}", c.playback.latency);
    let _ = writeln!(
        r,
        "Network settings: port {}, max {}, invite {:?}, internet option {}",
        c.network.port, c.network.max_viewers, c.network.invite_lifetime, c.network.internet_option
    );
    let _ = writeln!(r, "Language: {}", c.ui.language);
    let mode = match &app.mode {
        Mode::Idle => "idle".to_owned(),
        Mode::Host(h) => {
            let (reached, answered) = h.room.internet_attempts();
            format!(
                "hosting, {} participant(s), internet {}, internet attempts reached {reached} / answered check {answered}, status: {}",
                h.room.viewer_count(),
                h.room.internet(),
                slint::ComponentHandle::global::<crate::Orbit>(&app.ui()).get_internet_status()
            )
        }
        Mode::Viewer(_) => "in a room".to_owned(),
    };
    let _ = writeln!(r, "Now: {mode}");
    let dev = app.dev.is_some();
    if let Some(d) = &app.dev {
        d.report(&mut r);
        r.push_str("\n--- orbit.previous.log (end) ---\n");
        r.push_str(&log_tail(app, "orbit.previous.log", 16 * 1024, PREVIOUS_TAIL_LINES));
    }
    r.push_str("\n--- orbit.log (end) ---\n");
    let (bytes, lines) = if dev { (DEV_LOG_TAIL_BYTES, DEV_LOG_TAIL_LINES) } else { (LOG_TAIL_BYTES, LOG_TAIL_LINES) };
    r.push_str(&log_tail(app, "orbit.log", bytes, lines));
    r
}

fn log_tail(app: &App, name: &str, max_bytes: u64, max_lines: usize) -> String {
    let Some(path) = app.config_dir().map(|d| d.join(name)) else { return String::new() };
    let Ok(mut f) = std::fs::File::open(path) else { return String::new() };
    let len = f.metadata().map_or(0, |m| m.len());
    let _ = f.seek(SeekFrom::Start(len.saturating_sub(max_bytes)));
    let mut bytes = Vec::new();
    let _ = f.read_to_end(&mut bytes);
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(max_lines);
    let mut out = String::new();
    for line in &lines[start..] {
        out.push_str(&redact(line));
        out.push('\n');
    }
    out
}

/// Masks public addresses (private network ones help and identify nobody).
fn redact(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    for (i, word) in line.split(' ').enumerate() {
        if i > 0 {
            out.push(' ');
        }
        let (key, value) = match word.rfind('=') {
            Some(p) => word.split_at(p + 1),
            None => ("", word),
        };
        let trimmed = value.trim_matches(|c: char| matches!(c, ',' | ')' | '(' | '"' | '[' | ']' | ';'));
        let ip = trimmed.parse::<SocketAddr>().map(|a| a.ip()).or_else(|_| trimmed.parse::<IpAddr>());
        let public = match ip {
            Ok(IpAddr::V4(v4)) => orbit_network::internet::is_public_v4(v4) && v4.octets()[0] != 26,
            Ok(IpAddr::V6(v6)) => orbit_network::internet::is_public_v6(v6),
            Err(_) => false,
        };
        if public {
            out.push_str(key);
            out.push_str("[public address]");
        } else {
            out.push_str(word);
        }
    }
    out
}

fn reg_string(key: &str, value: &str) -> Option<String> {
    let (key, value) = (HSTRING::from(key), HSTRING::from(value));
    let mut buf = [0u16; 256];
    let mut size = (buf.len() * 2) as u32;
    // SAFETY: `buf` holds `size` bytes; the strings live through the call.
    #[allow(unsafe_code)]
    let rc = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(key.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    if rc.is_err() {
        return None;
    }
    let n = (size as usize / 2).min(buf.len());
    Some(String::from_utf16_lossy(&buf[..n]).trim_end_matches('\0').trim().to_owned())
}

pub fn reg_dword(key: &str, value: &str) -> Option<u32> {
    let (key, value) = (HSTRING::from(key), HSTRING::from(value));
    let mut v = 0u32;
    let mut size = 4u32;
    // SAFETY: `v` is 4 writable bytes; the strings live through the call.
    #[allow(unsafe_code)]
    let rc = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(key.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut v as *mut u32).cast()),
            Some(&mut size),
        )
    };
    rc.is_ok().then_some(v)
}

pub fn windows_version() -> String {
    const KEY: &str = "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion";
    let build: u32 = reg_string(KEY, "CurrentBuild").and_then(|b| b.parse().ok()).unwrap_or(0);
    // ProductName still says "Windows 10" on Windows 11.
    let product = reg_string(KEY, "ProductName").unwrap_or_default();
    let product = if build >= 22_000 { product.replace("Windows 10", "Windows 11") } else { product };
    let display = reg_string(KEY, "DisplayVersion").unwrap_or_default();
    let ubr = reg_dword(KEY, "UBR").unwrap_or(0);
    format!("{product} {display} (build {build}.{ubr})")
}

fn cpu_name() -> String {
    reg_string("HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0", "ProcessorNameString")
        .unwrap_or_else(|| "unknown".into())
}

fn memory_gb() -> Option<u64> {
    let mut m = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    // SAFETY: `m` is a properly sized MEMORYSTATUSEX with dwLength set.
    #[allow(unsafe_code)]
    let ok = unsafe { GlobalMemoryStatusEx(&mut m) };
    ok.is_ok().then(|| (m.ullTotalPhys + (1 << 29)) >> 30)
}

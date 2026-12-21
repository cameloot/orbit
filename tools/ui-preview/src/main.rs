//! Renders each screen of the desktop UI to PNG using Slint's software
//! renderer, so the design can be reviewed without a display or Windows.
//!
//! Sample names/sources/metrics below exist ONLY in this tool, to review
//! layouts. The application never shows invented data.
//!
//! Usage: cargo run --release -- <output-dir> [scale]

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use slint::{ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};

slint::include_modules!();

// The app's translation macro, untranslated (enough for the shared modules).
macro_rules! tr {
    ($s:expr) => {
        $s
    };
    ($s:expr, $($a:expr),+) => {{
        let _ = ($(&$a),+);
        String::from($s)
    }};
}

#[path = "../../../app/orbit-desktop/src/shortcuts.rs"]
#[allow(dead_code)]
mod shortcuts;
#[path = "../../../app/orbit-desktop/src/theme.rs"]
#[allow(dead_code)]
mod theme;

struct PreviewPlatform {
    window: Rc<MinimalSoftwareWindow>,
    clock: Rc<Cell<Duration>>,
}

impl Platform for PreviewPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }
    fn duration_since_start(&self) -> Duration {
        self.clock.get()
    }
}

const W: u32 = 1180;
const H: u32 = 740;

fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

/// Synthetic gradient standing in for a decoded frame (layout review only).
fn sample_frame() -> Image {
    let (w, h) = (1280u32, 720u32);
    let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(w, h);
    for (i, px) in buf.make_mut_slice().iter_mut().enumerate() {
        let (x, y) = ((i as u32 % w) as f32 / w as f32, (i as u32 / w) as f32 / h as f32);
        *px = Rgba8Pixel {
            r: (30.0 + 60.0 * x) as u8,
            g: (40.0 + 50.0 * y) as u8,
            b: (70.0 + 90.0 * (1.0 - x)) as u8,
            a: 255,
        };
    }
    Image::from_rgba8(buf)
}

fn render_sized(
    window: &MinimalSoftwareWindow,
    clock: &Cell<Duration>,
    out: &std::path::Path,
    name: &str,
    w: u32,
    h: u32,
) -> Result<(), Box<dyn std::error::Error>> {
    clock.set(clock.get() + Duration::from_secs(1));
    slint::platform::update_timers_and_animations();
    window.request_redraw();
    let mut buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
    window.draw_if_needed(|r| {
        r.render(&mut buf, w as usize);
    });
    let bytes: Vec<u8> = buf.iter().flat_map(|p| [p.red, p.green, p.blue, 255]).collect();
    let file = std::fs::File::create(out.join(format!("{name}.png")))?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header()?.write_image_data(&bytes)?;
    println!("{name}.png");
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let out = std::path::PathBuf::from(args.next().unwrap_or_else(|| "preview".into()));
    let scale: f32 = args.next().and_then(|s| s.parse().ok()).unwrap_or(1.0);
    let english = args.next().as_deref() == Some("en");
    std::fs::create_dir_all(&out)?;

    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock = Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(PreviewPlatform { window: window.clone(), clock: clock.clone() }))
        .map_err(|e| format!("{e:?}"))?;

    let ui = AppWindow::new()?;
    if english {
        slint::select_bundled_translation("en").map_err(|e| format!("{e:?}"))?;
    }
    window.dispatch_event(slint::platform::WindowEvent::ScaleFactorChanged { scale_factor: scale });
    let (pw, ph) = ((W as f32 * scale) as u32, (H as f32 * scale) as u32);
    window.set_size(slint::PhysicalSize::new(pw, ph));
    ui.show()?;

    let render = |name: &str| -> Result<(), Box<dyn std::error::Error>> {
        clock.set(clock.get() + Duration::from_secs(1));
        slint::platform::update_timers_and_animations();
        window.request_redraw();
        let mut buf = vec![PremultipliedRgbaColor::default(); (pw * ph) as usize];
        window.draw_if_needed(|r| {
            r.render(&mut buf, pw as usize);
        });
        let bytes: Vec<u8> = buf.iter().flat_map(|p| [p.red, p.green, p.blue, 255]).collect();
        let file = std::fs::File::create(out.join(format!("{name}.png")))?;
        let mut enc = png::Encoder::new(std::io::BufWriter::new(file), pw, ph);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header()?.write_image_data(&bytes)?;
        println!("{name}.png");
        Ok(())
    };

    let o = ui.global::<Orbit>();
    o.set_version("0.2.0".into());
    o.set_config_path(r"C:\Users\Celso\AppData\Roaming\Orbit\config.toml".into());
    o.set_set_port("47800".into());
    o.set_set_max_viewers("4".into());
    o.set_set_timeout("10".into());
    o.set_gpu_name("NVIDIA GeForce RTX 3070".into());
    o.set_encoders(model(vec!["NVIDIA H.264 Encoder MFT".into()]));

    o.set_window_edge(true);
    o.set_screen(Screen::Welcome);
    render("00-welcome")?;
    o.set_welcome_name("Celso".into());
    render("00b-welcome-filled")?;
    o.set_profile_name("Celso".into());
    o.set_screen(Screen::Home);
    render("01-home")?;
    o.set_update_version("0.17.0".into());
    o.set_update_state(1);
    render("01d-home-update")?;
    o.set_update_state(2);
    o.set_update_progress(0.45);
    render("01e-home-updating")?;
    o.set_update_state(0);
    o.set_quick_room_available(true);
    o.set_quick_room_summary("Monitor 1 · DELL U2720Q · 1080p · 60 FPS · 20 Mbps".into());
    render("01b-home-quick")?;
    o.set_help_open(true);
    render("01c-help")?;
    o.set_help_tab(1);
    render("01f-help-problems")?;
    o.set_help_tab(0);
    o.set_help_open(false);
    o.set_startup_detected("Radmin VPN".into());
    o.set_startup_prompt(true);
    render("01d-startup-prompt")?;
    o.set_startup_prompt(false);
    o.set_quick_room_available(false);
    o.set_banner("O anfitrião encerrou a sala.".into());
    render("02-home-banner")?;
    o.set_banner("".into());

    o.set_screen(Screen::CreateRoom);
    o.set_create_name("Celso".into());
    let src = |index, t: &str, d: &str, kind, thumb: bool| CaptureSource {
        index,
        title: t.into(),
        detail: d.into(),
        kind,
        thumb: if thumb { sample_frame() } else { Image::default() },
        has_thumb: thumb,
    };
    o.set_screen_sources(model(vec![
        src(0, "Monitor 1 · DELL U2720Q", "2560 × 1440 · principal", SourceKind::Monitor, true),
        src(1, "Monitor 2", "1920 × 1080", SourceKind::Monitor, false),
    ]));
    o.set_window_sources(model(vec![
        src(2, "YouTube - Google Chrome", "chrome · 1600 × 900", SourceKind::Window, true),
        src(3, "VLC media player", "vlc · 1280 × 720", SourceKind::Window, true),
        src(4, "Explorador de Arquivos", "explorer · 1100 × 700", SourceKind::Window, false),
    ]));
    o.set_create_source(0);
    o.set_adapters(model(vec![
        AdapterItem { name: "Radmin VPN".into(), address: "26.14.201.9".into(), recommended: true },
        AdapterItem { name: "Ethernet".into(), address: "192.168.0.12".into(), recommended: false },
    ]));
    o.set_create_adapter(0);
    o.set_audio_apps(model(vec![
        AudioAppItem {
            gain: 1.0,
            name: "Google Chrome".into(),
            detail: "".into(),
            selected: true,
            blocked: false,
            warn: false,
            active: true,
        },
        AudioAppItem {
            gain: 1.0,
            name: "VLC".into(),
            detail: "".into(),
            selected: false,
            blocked: false,
            warn: false,
            active: false,
        },
        AudioAppItem {
            gain: 1.0,
            name: "Discord".into(),
            detail: "Comunicação · bloqueado".into(),
            selected: false,
            blocked: true,
            warn: false,
            active: true,
        },
    ]));
    render("03-create-room")?;
    let apps = o.get_audio_apps();
    o.set_audio_supported(false);
    o.set_audio_system(true);
    o.set_audio_notice("No Windows 10 não dá para separar o som de cada aplicativo.".into());
    o.set_audio_apps(model(vec![
        AudioAppItem {
            gain: 1.0,
            name: "Fone (HyperX Cloud)".into(),
            detail: "Discord toca aqui: som fica de fora".into(),
            selected: false,
            blocked: false,
            warn: true,
            active: false,
        },
        AudioAppItem {
            gain: 1.0,
            name: "Alto-falantes (Realtek)".into(),
            detail: "padrão do Windows".into(),
            selected: true,
            blocked: false,
            warn: false,
            active: false,
        },
    ]));
    render("03g-create-win10-audio")?;
    o.set_audio_supported(true);
    o.set_audio_system(false);
    o.set_audio_apps(apps);
    o.set_source_tab(1);
    o.set_create_source(2);
    render("03b-create-room-windows")?;
    o.set_source_tab(0);
    o.set_create_source(0);
    o.set_internet_option(true);
    o.set_create_internet(1);
    o.set_region_available(true);
    o.set_region_label("1280 × 720".into());
    render("03c-create-internet-region")?;
    window.dispatch_event(slint::platform::WindowEvent::PointerScrolled {
        position: slint::LogicalPosition::new(590.0, 400.0),
        delta_x: 0.0,
        delta_y: -520.0,
    });
    render("03e-create-internet-network")?;
    window.dispatch_event(slint::platform::WindowEvent::PointerScrolled {
        position: slint::LogicalPosition::new(590.0, 400.0),
        delta_x: 0.0,
        delta_y: 520.0,
    });
    o.set_region_source_w(2560);
    o.set_region_source_h(1440);
    o.set_region_image(sample_frame());
    o.set_region_x(0.12);
    o.set_region_y(0.18);
    o.set_region_w(0.5);
    o.set_region_h(0.5);
    o.set_region_open(true);
    render("03d-region-picker")?;
    o.set_region_open(false);
    o.set_create_internet(0);
    o.set_create_fixed(true);
    window.dispatch_event(slint::platform::WindowEvent::PointerScrolled {
        position: slint::LogicalPosition::new(590.0, 400.0),
        delta_x: 0.0,
        delta_y: -520.0,
    });
    render("03f-create-vpn-fixed")?;
    window.dispatch_event(slint::platform::WindowEvent::PointerScrolled {
        position: slint::LogicalPosition::new(590.0, 400.0),
        delta_x: 0.0,
        delta_y: 520.0,
    });

    o.set_screen(Screen::JoinRoom);
    o.set_join_name("Marina".into());
    o.set_join_invite("orbit://AQR_AAABnbNOGzLPwaOG5XFX3DntbWq".into());
    o.set_join_hint("Convite colado da área de transferência.".into());
    render("04-join-room-pasted")?;
    o.set_join_error("O convite está incompleto ou foi copiado errado.".into());
    render("04b-join-room-error")?;

    o.set_screen(Screen::Room);
    o.set_invite("orbit://AQQaDskJuOA_AAABnbNOGzLPwaOG5XFX3DntbWq-8O6_aAAWgZ08rboEvD0M".into());
    o.set_invite_expiry("expira em 58 min".into());
    let status = |live: bool, host: bool| RoomStatus {
        is_host: host,
        status_level: 0,
        status_text: if host { "3 participantes na sala".into() } else { "Conectado · 18 ms".into() },
        live,
        stream_summary: if live {
            "Monitor 1 · 1920 × 1080 · 60 FPS · 35 Mbps · AMDh264Encoder".into()
        } else {
            "".into()
        },
        capture_active: live,
        audio_active: live,
        audio_level: 0.6,
        can_share: true,
        guests_can_share: true,
        waiting_title: "Escolha uma tela para assistir".into(),
        waiting_detail: "2 telas sendo compartilhadas".into(),
        ..Default::default()
    };
    o.set_room(status(true, true));
    let p = |id, n: &str, h, s, pr, health, d: &str| Participant {
        id,
        name: n.into(),
        initial: n[..1].into(),
        hue: (n.len() * 7 % 9) as i32,
        is_host: h,
        is_self: s,
        presenting: pr,
        health,
        detail: d.into(),
    };
    o.set_participants(model(vec![
        p(0, "Celso", true, true, true, -1, ""),
        p(1, "Marina", false, false, true, 0, "18 ms · 59 fps"),
        p(2, "Rafael", false, false, false, 1, "96 ms · leve 2,8 Mbps"),
    ]));
    let card = |id, n: &str, w, s: bool, f| ScreenCard {
        id,
        name: n.into(),
        initial: if s { "".into() } else { n[..1].into() },
        hue: (n.len() * 7 % 9) as i32,
        has_audio: !s,
        watching: w,
        is_self: s,
        focused: f,
    };
    o.set_screens(model(vec![
        card(-1, "Sua tela", true, true, false),
        card(1, "Marina", true, false, true),
        card(3, "Bia", false, false, false),
    ]));
    let tile = |id, n: &str, focused, audio: bool, light, me: bool, r: (f32, f32, f32, f32)| Tile {
        id,
        name: n.into(),
        frame: sample_frame(),
        has_frame: true,
        playback_failed: false,
        focused,
        audio,
        has_audio: !me,
        volume: if audio { 1.0 } else { 0.0 },
        light,
        is_self: me,
        x: r.0,
        y: r.1,
        w: r.2,
        h: r.3,
        ping: false,
        ping_x: 0.0,
        ping_y: 0.0,
        ping_name: "".into(),
    };
    // Focus layout: Marina large, own preview in the strip.
    o.set_tiles(model(vec![
        tile(1, "Marina", false, true, false, false, (0.0, 0.0, 1.0, 0.78)),
        tile(-1, "Sua tela", false, false, false, true, (0.375, 0.78, 0.25, 0.22)),
    ]));
    render("05-room-host-focus")?;
    o.set_internet_status("Aberta pela internet (IPv4 e IPv6). Quem entrar por ali precisa da sua aprovação.".into());
    o.set_internet_level(0);
    o.set_join_requests(model(vec![JoinRequest { req: 1, name: "Rafael".into() }]));
    render("05e-room-join-request")?;
    o.set_join_requests(model(vec![]));
    // Ctrl + wheel over the big tile zooms it.
    window.dispatch_event(slint::platform::WindowEvent::KeyPressed { text: slint::platform::Key::Control.into() });
    for _ in 0..3 {
        window.dispatch_event(slint::platform::WindowEvent::PointerScrolled {
            position: slint::LogicalPosition::new(420.0, 260.0),
            delta_x: 0.0,
            delta_y: 120.0,
        });
    }
    window.dispatch_event(slint::platform::WindowEvent::KeyReleased { text: slint::platform::Key::Control.into() });
    render("05f-room-zoom")?;
    let mut pinged = tile(1, "Marina", false, true, false, false, (0.0, 0.0, 1.0, 0.78));
    pinged.ping = true;
    pinged.ping_x = 0.62;
    pinged.ping_y = 0.4;
    pinged.ping_name = "Rafael".into();
    o.set_tiles(model(vec![pinged, tile(-1, "Sua tela", false, false, false, true, (0.375, 0.78, 0.25, 0.22))]));
    render("05g-room-ping")?;
    // Grid layout with three screens.
    o.set_stage_grid(true);
    o.set_tiles(model(vec![
        tile(1, "Marina", true, true, true, false, (0.0, 0.0, 0.5, 0.5)),
        tile(3, "Bia", false, false, true, false, (0.5, 0.0, 0.5, 0.5)),
        tile(-1, "Sua tela", false, false, false, true, (0.25, 0.5, 0.5, 0.5)),
    ]));
    render("05b-room-grid")?;
    // Hovering a tile shows its own volume pill.
    window.dispatch_event(slint::platform::WindowEvent::PointerMoved {
        position: slint::LogicalPosition::new(200.0, 200.0),
    });
    render("05c-room-grid-hover")?;
    window.dispatch_event(slint::platform::WindowEvent::PointerExited);
    // Two side by side (tall cells): controls stay on the picture.
    o.set_tiles(model(vec![
        tile(1, "Gustavo", true, true, false, false, (0.0, 0.0, 0.5, 1.0)),
        tile(3, "Bia", false, false, true, false, (0.5, 0.0, 0.5, 1.0)),
    ]));
    window.dispatch_event(slint::platform::WindowEvent::PointerMoved {
        position: slint::LogicalPosition::new(200.0, 300.0),
    });
    render("05d-room-two-hover")?;
    window.dispatch_event(slint::platform::WindowEvent::PointerExited);
    o.set_stage_grid(false);

    o.set_diagnostics_visible(true);
    o.set_diagnostics(model(vec![
        DiagLine { label: "Sua tela".into(), value: "1920 × 1080 · AMDh264Encoder".into() },
        DiagLine { label: "Codificação".into(), value: "60,0 fps · 15,2 ms · 35 Mbps".into() },
        DiagLine {
            label: "Tela de Marina".into(), value: "1920 × 1080 · 59,8 fps · decod. 0,2 ms · 0 atras.".into()
        },
        DiagLine {
            label: "Rafael".into(),
            value: "96 ms · 0,8% · 2,9 Mbps · 0 desc. · 1 tela(s) · leve 2,8 Mbps".into(),
        },
    ]));
    o.set_tiles(model(vec![tile(1, "Marina", false, true, false, false, (0.0, 0.0, 1.0, 1.0))]));
    render("06-room-diagnostics")?;
    o.set_diagnostics_visible(false);

    o.set_room(status(false, false));
    o.set_stream_settings_open(true);
    render("07-room-share-sheet")?;
    o.set_stream_settings_open(false);
    o.set_confirm_title("Sair da sala?".into());
    o.set_confirm_text("2 participantes estão na sala. Você pode passar a sala para quem tem a melhor conexão (ela continua sem você, todos são levados sozinhos) ou encerrá-la para todos.".into());
    o.set_confirm_action("Encerrar para todos".into());
    o.set_confirm_alt("Passar a sala".into());
    o.set_confirm_open(true);
    render("07b-room-confirm-close")?;
    o.set_confirm_open(false);

    // Guest, nobody watched yet.
    o.set_tiles(model(vec![]));
    let idle = vec![card(0, "Celso", false, false, false), card(1, "Marina", false, false, false)];
    o.set_screens(model(idle.clone()));
    o.set_idle_screens(model(idle));
    o.set_participants(model(vec![
        p(0, "Celso", true, false, true, -1, ""),
        p(1, "Marina", false, false, true, -1, ""),
        p(2, "Rafael", false, true, false, -1, ""),
    ]));
    render("08-room-guest-choose")?;
    o.set_idle_screens(model(vec![card(0, "Celso", false, false, false)]));
    render("08a-room-one-screen")?;
    let five = vec![
        card(0, "Celso", false, false, false),
        card(1, "Marina", false, false, false),
        card(2, "Rafael", false, false, false),
        card(3, "Bia", false, false, false),
        card(4, "Davi", false, false, false),
    ];
    o.set_idle_screens(model(five.clone()));
    o.set_screens(model(five));
    render("08b-room-mosaic")?;
    o.set_idle_screens(model(vec![]));
    o.set_room(RoomStatus {
        waiting_title: "Ninguém está compartilhando".into(),
        waiting_detail: "Compartilhe sua tela ou aguarde alguém começar.".into(),
        ..status(false, false)
    });
    render("08c-room-nobody")?;
    o.set_room(status(false, false));

    o.set_tiles(model(vec![tile(0, "Celso", false, true, false, false, (0.0, 0.0, 1.0, 1.0))]));
    o.set_compact(true);
    window.set_size(slint::PhysicalSize::new((560.0 * scale) as u32, (315.0 * scale) as u32));
    render_sized(&window, &clock, &out, "09a-room-compact", (560.0 * scale) as u32, (315.0 * scale) as u32)?;
    window.set_size(slint::PhysicalSize::new(pw, ph));
    o.set_compact(false);
    o.set_fullscreen(true);
    render("09-room-fullscreen-controls")?;
    // Interaction check: the floating controls must take clicks.
    {
        use slint::platform::{PointerEventButton, WindowEvent};
        let click = |x: f32, y: f32| {
            let position = slint::LogicalPosition::new(x, y);
            window.dispatch_event(WindowEvent::PointerMoved { position });
            window.dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
            window.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
        };
        let before = o.get_volume();
        click(843.0, 710.0);
        eprintln!("interaction: mute {before:.2} -> {:.2}", o.get_volume());
        click(843.0, 710.0);
        click(900.0, 710.0);
        eprintln!("interaction: slider -> {:.2}", o.get_volume());
        window.dispatch_event(WindowEvent::PointerExited);
    }
    clock.set(clock.get() + Duration::from_secs(4));
    slint::platform::update_timers_and_animations();
    render("10-room-fullscreen-clean")?;
    render("10-room-fullscreen-clean")?;
    o.set_fullscreen(false);

    o.set_screen(Screen::Settings);
    let defaults = orbit_config::Shortcuts::default();
    let mut rows: Vec<ShortcutRow> = shortcuts::ROOM_ACTIONS
        .iter()
        .enumerate()
        .map(|(i, l)| ShortcutRow { label: (*l).into(), key: shortcuts::room_key(&defaults, i).into(), global: false })
        .collect();
    rows.push(ShortcutRow {
        label: shortcuts::GLOBAL_ACTION.into(),
        key: defaults.global_share.clone().into(),
        global: true,
    });
    o.set_shortcut_rows(model(rows));
    o.set_accent_swatches(model(
        theme::SWATCHES
            .iter()
            .map(|h| {
                let c = theme::parse_hex(h).unwrap();
                Swatch { hex: (*h).into(), value: slint::Color::from_rgb_u8((c >> 16) as u8, (c >> 8) as u8, c as u8) }
            })
            .collect(),
    ));
    for (i, name) in
        ["video", "encoder", "audio", "room", "network", "appearance", "shortcuts", "app", "diagnostics", "about"]
            .iter()
            .enumerate()
    {
        o.set_settings_page(i as i32);
        render(&format!("{:02}-settings-{name}", 11 + i))?;
    }
    // Themes: room in "Rosa e branco" and custom violet.
    let mut ui_cfg = orbit_config::UiConfig { theme: orbit_config::ThemeChoice::Rose, ..Default::default() };
    theme::apply(&ui, &ui_cfg);
    o.set_theme_index(1);
    o.set_settings_page(5);
    render("21-theme-rose-settings")?;
    o.set_screen(Screen::Room);
    o.set_room(status(true, true));
    o.set_screens(model(vec![card(-1, "Sua tela", true, true, false), card(1, "Marina", true, false, true)]));
    o.set_tiles(model(vec![
        tile(1, "Marina", false, true, false, false, (0.0, 0.0, 1.0, 0.78)),
        tile(-1, "Sua tela", false, false, false, true, (0.375, 0.78, 0.25, 0.22)),
    ]));
    render("22-theme-rose-room")?;
    ui_cfg.theme = orbit_config::ThemeChoice::Custom;
    ui_cfg.custom_accent = "#8b5cf6".into();
    theme::apply(&ui, &ui_cfg);
    o.set_theme_index(4);
    o.set_custom_accent("#8b5cf6".into());
    render("23-theme-custom-room")?;
    o.set_screen(Screen::Settings);
    render("24-theme-custom-settings")?;

    // Personalization: round corners and 125% interface (same physical size).
    ui_cfg.corners = orbit_config::Corners::Round;
    theme::apply(&ui, &ui_cfg);
    let z = scale * 1.25;
    window.dispatch_event(slint::platform::WindowEvent::ScaleFactorChanged { scale_factor: z });
    window.dispatch_event(slint::platform::WindowEvent::Resized {
        size: slint::LogicalSize::new(pw as f32 / z, ph as f32 / z),
    });
    o.set_screen(Screen::Home);
    render("25-zoom125-round-home")?;
    Ok(())
}

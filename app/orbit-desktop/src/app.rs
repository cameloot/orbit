//! Application controller.
//!
//! All state lives on the UI thread in [`App`]. Background threads (network,
//! capture, encode, decode, audio) never touch it directly: they `post`
//! closures that run on the UI thread.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use orbit_config::{AppConfig, ButtonStyle, ConfigStore, Corners, UiConfig, UiFont};
#[cfg(windows)]
use slint::Model;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::forms::{self, SettingsForm, VideoForm};
use crate::lists::Lists;
use crate::{AppWindow, Orbit, Screen};

const BRAND_WELCOME_REVISION: u8 = 1;

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// Runs `f` with the application state (UI thread only). Returns `None` if
/// the state is unavailable or already borrowed (re-entrant call).
pub fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|cell| {
        let mut guard = cell.try_borrow_mut().ok()?;
        guard.as_mut().map(f)
    })
}

/// Schedules `f` on the UI thread. Safe to call from any thread.
pub fn post(f: impl FnOnce(&mut App) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        let retry = APP.with(|cell| match cell.try_borrow_mut() {
            Ok(mut guard) => {
                if let Some(app) = guard.as_mut() {
                    f(app);
                }
                // If the application already shut down, discard late events.
                None
            }
            Err(_) => Some(f),
        });
        if let Some(f) = retry {
            // Only a re-entrant borrow is retried, never an absent controller.
            post(f);
        }
    });
}

/// Actions that need explicit confirmation when viewers would be affected.
#[derive(Clone, Copy)]
pub enum Confirm {
    CloseRoom,
    ExitApp,
    DiscardSettings(Screen),
}

#[cfg(windows)]
pub use crate::sounds::Sound as SoundKind;
/// Stand-in so callers compile everywhere; sounds play on Windows only.
#[cfg(not(windows))]
#[derive(Debug, Clone, Copy)]
pub enum SoundKind {
    Join,
    Leave,
    Share,
}

#[derive(Clone, Copy)]
pub struct Sounds(Option<usize>, [bool; 4]);

impl Sounds {
    pub fn play(self, _sound: SoundKind) {
        let index = match _sound {
            SoundKind::Join => 0,
            SoundKind::Leave => 1,
            SoundKind::Share => 2,
            #[cfg(windows)]
            SoundKind::Invite => 3,
        };
        if self.1[index] {
            #[cfg(windows)]
            if let Some(level) = self.0 {
                crate::sounds::play(_sound, level);
            }
            #[cfg(not(windows))]
            let _ = self.0;
        }
    }
}

/// Hardware codecs of this PC besides H.264.
#[derive(Debug, Clone, Copy, Default)]
pub struct Codecs {
    pub decode: orbit_core::CodecSet,
    pub encode: orbit_core::CodecSet,
    /// The GPU decodes AV1 (whether or not the Windows decoder is installed).
    pub av1_gpu: bool,
}

pub enum Mode {
    Idle,
    #[cfg(windows)]
    Host(Box<crate::host::Hosting>),
    #[cfg(windows)]
    Viewer(Box<crate::viewer::Viewing>),
}

pub struct App {
    pub ui: slint::Weak<AppWindow>,
    pub rt: tokio::runtime::Runtime,
    store: Option<ConfigStore>,
    pub config: AppConfig,
    prepared_settings_page: Option<i32>,
    pub lists: Lists,
    pub mode: Mode,
    participants: Rc<VecModel<crate::Participant>>,
    #[cfg(windows)]
    pub(crate) connect: crate::connect::State,
    fullscreen: bool,
    toast_timer: slint::Timer,
    tick_timer: slint::Timer,
    #[cfg(windows)]
    gpu: Option<orbit_gpu::GpuDevice>,
    pub encoders: Option<Vec<String>>,
    #[cfg(windows)]
    codecs: Option<Codecs>,
    pending_confirm: Option<Confirm>,
    /// Volume before the mute shortcut, restored by pressing it again.
    muted_volume: f32,
    tray_hint_shown: bool,
    compact: bool,
    /// Normal window placement while the floating window is up.
    #[cfg(windows)]
    floating: Option<crate::floating::Saved>,
    /// Floating window upkeep (fullscreen program in front, proportion).
    floating_timer: slint::Timer,
    was_maximized: bool,
    styled: bool,
    /// System DPI scale and the scale applied with the interface zoom.
    system_scale: f32,
    applied_scale: f32,
    /// A newer version found when Orbit opened.
    #[cfg(windows)]
    pub update: Option<crate::update::Pending>,
    /// Developer mode recorder, while turned on.
    #[cfg(windows)]
    pub dev: Option<crate::devmode::DevMode>,
}

impl App {
    pub fn ui(&self) -> AppWindow {
        self.ui.upgrade().expect("UI alive while the event loop runs")
    }

    pub fn orbit_set(&self, f: impl FnOnce(&Orbit)) {
        if let Some(ui) = self.ui.upgrade() {
            f(&ui.global::<Orbit>());
        }
    }

    /// Keep the repeater and its hover/focus state alive when only stats change.
    #[cfg(windows)]
    pub fn publish_participants(&self, rows: Vec<crate::Participant>) {
        if self.participants.row_count() == rows.len()
            && rows.iter().enumerate().all(|(i, r)| self.participants.row_data(i).is_some_and(|old| old.id == r.id))
        {
            for (i, row) in rows.into_iter().enumerate() {
                if self.participants.row_data(i).as_ref() != Some(&row) {
                    self.participants.set_row_data(i, row);
                }
            }
        } else {
            self.participants.set_vec(rows);
        }
    }

    /// Folder of the settings file (%APPDATA%\Orbit).
    pub fn config_dir(&self) -> Option<std::path::PathBuf> {
        self.store.as_ref().and_then(|s| s.path().parent().map(|p| p.to_path_buf()))
    }

    pub fn persist(&self) {
        if let Some(store) = &self.store
            && let Err(e) = store.save(&self.config)
        {
            tracing::warn!(error = %e, "configuration not saved");
        }
    }

    /// Short, non-intrusive message in the room's status line.
    pub fn toast(&mut self, msg: impl Into<SharedString>) {
        self.orbit_set(|o| o.set_toast(msg.into()));
        self.toast_timer.start(slint::TimerMode::SingleShot, Duration::from_secs(4), || {
            with_app(|app| app.orbit_set(|o| o.set_toast(SharedString::new())));
        });
    }

    pub fn banner(&self, msg: &str, error: bool) {
        self.orbit_set(|o| {
            o.set_banner(msg.into());
            o.set_banner_error(error);
        });
    }

    /// Hardware codecs on this PC beyond H.264. Probed once.
    #[cfg(windows)]
    pub fn codec_caps(&mut self) -> Codecs {
        if let Some(c) = self.codecs {
            return c;
        }
        let caps = match self.gpu() {
            Ok(g) => {
                let (decode, av1_gpu) = orbit_decoder::decoder_codecs(&g);
                Codecs { decode, encode: orbit_video::encoder_codecs(&g), av1_gpu }
            }
            Err(_) => Codecs::default(),
        };
        tracing::info!(decode = ?caps.decode, encode = ?caps.encode, "hardware codecs");
        self.codecs = Some(caps);
        caps
    }

    /// The GPU was reset or removed (driver crash or update): the cached
    /// device is dropped so the next user gets a fresh one. Returns whether
    /// that happened.
    #[cfg(windows)]
    pub fn gpu_lost(&mut self) -> bool {
        let lost = self.gpu.as_ref().is_some_and(orbit_gpu::GpuDevice::is_lost);
        if lost {
            tracing::warn!("GPU device lost (driver reset); a new one will be created");
            self.gpu = None;
            self.codecs = None;
            self.encoders = None;
        }
        lost
    }

    /// The shared GPU device, if something already created it.
    #[cfg(windows)]
    pub fn gpu_if_ready(&self) -> Option<&orbit_gpu::GpuDevice> {
        self.gpu.as_ref()
    }

    #[cfg(windows)]
    pub fn gpu(&mut self) -> Result<orbit_gpu::GpuDevice, String> {
        self.gpu_lost();
        if let Some(g) = &self.gpu {
            return Ok(g.clone());
        }
        let g = orbit_gpu::GpuDevice::create().map_err(|_| {
            tr!("Nenhuma GPU compatível com Direct3D 11 e vídeo por hardware foi encontrada.").to_owned()
        })?;
        self.orbit_set(|o| o.set_gpu_name(g.adapter_name.clone().into()));
        self.gpu = Some(g.clone());
        Ok(g)
    }

    pub fn set_fullscreen(&mut self, on: bool) {
        if self.fullscreen == on {
            return;
        }
        if on {
            self.set_compact(false);
        }
        self.fullscreen = on;
        let ui = self.ui();
        let window = ui.window();
        if on {
            // Going fullscreen from maximized can leave the taskbar on top:
            // restore first, and maximize again on the way out.
            self.was_maximized = window.is_maximized();
            if self.was_maximized {
                window.set_maximized(false);
            }
            window.set_fullscreen(true);
        } else {
            window.set_fullscreen(false);
            if std::mem::take(&mut self.was_maximized) {
                window.set_maximized(true);
            }
        }
        #[cfg(windows)]
        crate::shell::mark_fullscreen(&ui, on);
        ui.global::<Orbit>().set_fullscreen(on);
    }

    /// Small always-on-top window showing only one screen
    /// (picture-in-picture): the focused one.
    pub fn set_compact(&mut self, on: bool) {
        if self.compact == on {
            return;
        }
        if on {
            self.set_fullscreen(false);
        }
        self.compact = on;
        #[cfg(windows)]
        let ratio = crate::stage::stage_mut(self).map_or(16.0 / 9.0, |s| {
            s.set_pip(on);
            s.pip_ratio()
        });
        #[cfg(not(windows))]
        let ratio = 16.0_f32 / 9.0;
        let ui = self.ui();
        let o = ui.global::<Orbit>();
        o.set_compact(on);
        o.set_compact_locked(false);
        if on {
            // Placed once the UI has dropped the normal window's minimum
            // size (it would clamp the small one).
            slint::Timer::single_shot(Duration::from_millis(40), move || {
                with_app(|app| {
                    #[cfg(windows)]
                    if app.compact {
                        app.floating = crate::floating::enter(&app.ui(), ratio);
                    }
                    let _ = (app, ratio);
                });
            });
            self.floating_timer.start(slint::TimerMode::Repeated, Duration::from_millis(300), || {
                with_app(|app| app.floating_tick());
            });
        } else {
            self.floating_timer.stop();
            #[cfg(windows)]
            crate::floating::leave(&ui, self.floating.take());
        }
    }

    /// Floating window: frozen while a fullscreen program is in front, and
    /// in the proportion of the screen it shows.
    fn floating_tick(&mut self) {
        #[cfg(windows)]
        if self.compact {
            let ui = self.ui();
            let locked = crate::floating::fullscreen_in_front(&ui);
            if crate::floating::set_locked(&ui, locked) {
                ui.global::<Orbit>().set_compact_locked(locked);
            }
            if let Some(ratio) = crate::stage::stage_mut(self).map(|s| s.pip_ratio()) {
                crate::floating::set_ratio(&ui, ratio);
            }
        }
    }

    pub fn open_create_with_notice(&mut self, msg: &str) {
        self.navigate(Screen::CreateRoom);
        self.orbit_set(|o| o.set_create_error(msg.into()));
    }

    /// Home screen "Transmitir de novo" entry.
    pub fn refresh_home(&self) {
        let c = &self.config;
        let summary = c.last_room.as_ref().map(|l| {
            let res = match c.video.resolution {
                orbit_core::Resolution::Hd720 => "720p",
                orbit_core::Resolution::FullHd1080 => "1080p",
                orbit_core::Resolution::Source => tr!("nativa"),
            };
            let fps = c.video.frame_rate.fixed().map_or(tr!("FPS da origem").to_owned(), |f| format!("{f} FPS"));
            let title = l.source_title.replace([' ', '\u{2014}', '\u{2013}'], " ");
            let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
            format!("{title} · {res} · {fps} · {}", crate::text::mbps(c.video.bitrate_kbps.kbps()))
        });
        let available = summary.is_some() && c.profile.display_name.is_some() && c.network.bind_address.is_some();
        self.orbit_set(|o| {
            o.set_quick_room_available(cfg!(windows) && available);
            o.set_quick_room_summary(summary.unwrap_or_default().into());
        });
    }

    /// Ends hosting/viewing and returns to the home screen.
    pub fn go_home(&mut self) {
        self.pending_confirm = None;
        self.cancel_source_previews();
        self.orbit_set(|o| o.set_confirm_open(false));
        self.set_compact(false);
        self.set_fullscreen(false);
        // Replacing the mode drops the old one: pipelines, sessions and the
        // room shut down in their Drop impls.
        let old = std::mem::replace(&mut self.mode, Mode::Idle);
        self.tick_timer.stop();
        self.toast_timer.stop();
        drop(old);
        #[cfg(windows)]
        {
            crate::connect::clear_edit(self);
            crate::connect::close_panel(self);
            crate::connect::availability(self);
        }
        // The room's router mapping was just removed with it.
        self.config.network.upnp_leftover = None;
        #[cfg(windows)]
        crate::shell::hide_from_capture(&self.ui(), false);
        #[cfg(windows)]
        crate::system::precise_timers(false);
        #[cfg(windows)]
        crate::system::keep_awake(crate::system::Awake::No);
        self.persist();
        self.participants.clear();
        self.orbit_set(|o| {
            o.set_tiles(ModelRc::default());
            o.set_screens(ModelRc::default());
            o.set_idle_screens(ModelRc::default());
            o.set_invite(SharedString::new());
            o.set_invite_expiry(SharedString::new());
            o.set_room_active(false);
            o.set_room_locked(false);
            o.set_single_use_invite(false);
            o.set_room_fixed(false);
            o.set_join_hint(SharedString::new());
            o.set_join_error(SharedString::new());
            o.set_internet_status(SharedString::new());
            o.set_join_requests(ModelRc::default());
            o.set_stream_settings_open(false);
            o.set_diagnostics(ModelRc::default());
            o.set_toast(SharedString::new());
            o.set_room(Default::default());
            o.set_create_busy(false);
            o.set_join_busy(false);
            o.set_screen(Screen::Home);
        });
        self.refresh_home();
        self.publish_profile();
        self.sync_tray();
    }

    /// Starts the 1 Hz room tick (invite expiry, diagnostics, reports).
    /// Room started: once-a-second housekeeping, and 1 ms timer resolution
    /// for the room's lifetime.
    pub fn start_tick(&mut self) {
        #[cfg(windows)]
        crate::connect::availability(self);
        #[cfg(windows)]
        crate::system::precise_timers(true);
        self.tick_timer.start(slint::TimerMode::Repeated, Duration::from_secs(1), || {
            with_app(|app| app.tick());
        });
    }

    fn tick(&mut self) {
        // Nothing to draw while minimized, in the tray or behind a
        // fullscreen game on the same monitor: video pauses its on-screen
        // conversion (audio keeps playing), leaving the GPU to the game.
        #[cfg(windows)]
        if let Some(ui) = self.ui.upgrade() {
            let w = ui.window();
            let hidden = !w.is_visible()
                || w.is_minimized()
                || crate::shell::covered(&ui)
                || ui.global::<Orbit>().get_screen() == Screen::Settings;
            let watching = crate::stage::stage_mut(self).is_some_and(|stage| {
                stage.set_suspended(hidden);
                stage.watching_any()
            });
            // A capture stops when the display sleeps, so sharing keeps it on
            // even with Orbit in the tray.
            let sharing = crate::share::share_mut(self).is_some_and(|s| s.live());
            let watch_awake = watching && !hidden && self.config.playback.keep_awake;
            crate::system::keep_awake(if sharing || watch_awake {
                crate::system::Awake::Display
            } else {
                crate::system::Awake::System
            });
        }
        #[cfg(windows)]
        if !matches!(&self.mode, Mode::Viewer(v) if v.is_reconnecting()) {
            crate::stage::tick_health(self);
        }
        match &self.mode {
            Mode::Idle => {}
            #[cfg(windows)]
            Mode::Host(_) => crate::host::tick(self),
            #[cfg(windows)]
            Mode::Viewer(_) => crate::viewer::tick(self),
        }
    }

    /// Asks for confirmation when hosting with viewers connected; otherwise
    /// performs the action immediately.
    pub fn request(&mut self, action: Confirm) {
        if self.pending_confirm.is_some() {
            return;
        }
        #[cfg(windows)]
        if matches!(&self.mode, Mode::Viewer(v) if v.in_room()) {
            if self.config.ui.skip_leave_confirmation {
                return self.perform(action);
            }
            let (title, label) = match action {
                Confirm::CloseRoom => (tr!("Sair da sala?"), tr!("Sair da sala")),
                Confirm::ExitApp => (tr!("Fechar o Orbit?"), tr!("Sair e fechar")),
                Confirm::DiscardSettings(_) => return,
            };
            self.pending_confirm = Some(action);
            self.orbit_set(|o| {
                o.set_confirm_title(title.into());
                o.set_confirm_action(label.into());
                o.set_confirm_alt("".into());
                o.set_confirm_text(tr!("Você sairá da sala e suas transmissões serão interrompidas. A sala continuará aberta para os outros participantes.").into());
                o.set_confirm_open(true);
            });
            return;
        }
        #[cfg(windows)]
        let viewers = crate::host::viewer_count(self);
        #[cfg(not(windows))]
        let viewers = 0usize;
        if viewers == 0 {
            return self.perform(action);
        }
        let who = if viewers == 1 {
            tr!("1 participante está na sala").to_owned()
        } else {
            tr!("{} participantes estão na sala", viewers)
        };
        #[cfg(windows)]
        let internet = crate::host::hosting(self).is_some_and(|h| h.room.internet());
        #[cfg(not(windows))]
        let internet = false;
        let (title, action_label, alt) = match action {
            Confirm::CloseRoom => (tr!("Sair da sala?"), tr!("Encerrar para todos"), tr!("Passar a sala")),
            Confirm::ExitApp => (tr!("Fechar o Orbit?"), tr!("Encerrar e fechar"), tr!("Passar a sala e fechar")),
            Confirm::DiscardSettings(_) => return,
        };
        // A room open to the internet can't move: the others reach it
        // through this PC's router.
        let (alt, text) = if internet {
            (
                "",
                tr!(
                    "{}. Esta sala está aberta pela internet e não pode ser passada para outra pessoa: encerrá-la desconecta todos.",
                    who
                ),
            )
        } else {
            (
                alt,
                tr!(
                    "{}. Você pode passar a sala para quem tem a melhor conexão (ela continua sem você, todos são levados sozinhos) ou encerrá-la para todos.",
                    who
                ),
            )
        };
        self.pending_confirm = Some(action);
        self.orbit_set(|o| {
            o.set_confirm_title(title.into());
            o.set_confirm_text(text.into());
            o.set_confirm_action(action_label.into());
            o.set_confirm_alt(alt.into());
            o.set_confirm_open(true);
        });
    }

    fn perform(&mut self, action: Confirm) {
        self.pending_confirm = None;
        self.orbit_set(|o| o.set_confirm_open(false));
        if let Confirm::DiscardSettings(destination) = action {
            let ui = self.ui();
            self.load_settings(&ui.global::<Orbit>());
            self.navigate(destination);
            return;
        }
        #[cfg(windows)]
        let hosting = matches!(self.mode, Mode::Host(_));
        #[cfg(not(windows))]
        let hosting = false;
        self.go_home();
        match action {
            Confirm::CloseRoom => {
                if hosting {
                    self.banner(tr!("Sala encerrada."), false);
                } else {
                    self.banner(tr!("Você saiu da sala."), false);
                }
            }
            Confirm::ExitApp => {
                let _ = slint::quit_event_loop();
            }
            Confirm::DiscardSettings(_) => unreachable!("handled before ending a room"),
        }
    }

    pub fn diagnostics_visible(&self) -> bool {
        self.ui.upgrade().is_some_and(|u| u.global::<Orbit>().get_diagnostics_visible())
    }

    pub fn publish_diagnostics(&self, lines: Vec<(String, String)>) {
        let model: Vec<crate::DiagLine> =
            lines.into_iter().map(|(l, v)| crate::DiagLine { label: l.into(), value: v.into() }).collect();
        self.orbit_set(|o| {
            if !same(&o.get_diagnostics(), &model) {
                o.set_diagnostics(ModelRc::new(VecModel::from(model)));
            }
        });
    }

    // ------------------------------------------------------------ screens

    pub(crate) fn navigate(&mut self, screen: Screen) {
        let ui = self.ui();
        let o = ui.global::<Orbit>();
        // The screen and the network session are separate. A room is not
        // left by opening settings; back/ESC returns to the same session.
        #[cfg(windows)]
        let active = match &self.mode {
            Mode::Idle => false,
            Mode::Host(_) => true,
            Mode::Viewer(v) => v.in_room(),
        };
        #[cfg(not(windows))]
        let active = false;
        let screen = if active && screen != Screen::Settings {
            Screen::Room
        } else if !active && screen == Screen::Room {
            // Never display an empty room while a connection is still pending.
            return;
        } else {
            screen
        };
        #[cfg(windows)]
        if !active && matches!(&self.mode, Mode::Viewer(_)) {
            if screen == Screen::JoinRoom {
                return;
            }
            // Cancel all stages of the join, including host approval.
            self.go_home();
        }
        if o.get_screen() == Screen::Settings && screen != Screen::Settings && o.get_settings_dirty() {
            if self.pending_confirm.is_none() {
                self.pending_confirm = Some(Confirm::DiscardSettings(screen));
                o.set_confirm_title(tr!("Descartar alterações?").into());
                o.set_confirm_text(tr!("As alterações ainda não salvas serão descartadas. As preferências aplicadas imediatamente serão mantidas.").into());
                o.set_confirm_action(tr!("Descartar").into());
                o.set_confirm_alt(SharedString::new());
                o.set_confirm_open(true);
            }
            return;
        }
        if o.get_screen() == Screen::CreateRoom && screen != Screen::CreateRoom {
            self.cancel_source_previews();
        }
        #[cfg(windows)]
        if active && screen == Screen::Settings {
            self.set_fullscreen(false);
            self.set_compact(false);
            crate::connect::close_panel(self);
            self.close_stream_settings();
        }
        #[cfg(windows)]
        if o.get_screen() == Screen::Settings && screen != Screen::Settings {
            crate::connect::clear_edit(self);
        }
        match screen {
            Screen::CreateRoom => {
                self.refresh_firewall();
                let name = self.config.profile.display_name.as_ref().map(|n| n.to_string()).unwrap_or_default();
                o.set_create_name(name.into());
                o.set_create_autostart(self.config.ui.auto_start);
                // Internet access is chosen every time, never carried over.
                o.set_create_internet(0);
                o.set_create_watch_only(false);
                o.set_create_fixed(self.config.network.fixed_room);
                o.set_create_approve(self.config.network.approve_joins);
                o.set_internet_option(self.config.network.internet_option);
                self.load_stream_form(
                    &ui,
                    forms::video_from_config(&self.config),
                    self.config.video.capture_cursor,
                    self.config.audio.share_audio,
                );
                o.set_create_audio_automatic(self.config.audio.automatic_apps);
                self.lists.audio_selected = self.config.audio.apps.iter().map(|a| a.to_lowercase()).collect();
                self.lists.audio_excluded =
                    self.config.audio.excluded_apps.iter().map(|a| a.to_ascii_lowercase()).collect();
                self.lists.audio_gains = self.config.audio.app_gains.clone();
                self.lists.audio_device = self.config.audio.system_device.clone();
                self.lists.crop =
                    self.config.last_room.as_ref().and_then(|l| l.crop.map(|c| (l.source_key.clone(), c)));
                self.refresh_sources(None);
                #[cfg(windows)]
                crate::region::source_changed(self);
                self.lists.refresh_adapters(&ui, self.config.network.bind_address);
                self.lists.refresh_audio(&ui);
                o.set_create_error(SharedString::new());
            }
            Screen::JoinRoom => {
                let name = self.config.profile.display_name.as_ref().map(|n| n.to_string()).unwrap_or_default();
                o.set_join_name(name.into());
                o.set_join_error(SharedString::new());
                // An invite already on the clipboard is pasted for the user.
                let pasted = clipboard_invite();
                o.set_join_hint(if pasted.is_some() {
                    tr!("Convite colado da área de transferência.").into()
                } else {
                    SharedString::new()
                });
                o.set_join_invite(pasted.unwrap_or_default().into());
            }
            Screen::Settings => {
                self.prepared_settings_page = None;
                self.load_settings(&o);
                self.prepare_settings_page(o.get_settings_page());
                #[cfg(windows)]
                if matches!(o.get_settings_page(), 10 | 11) {
                    crate::connect::open_settings(self);
                }
            }
            Screen::Home => self.publish_profile(),
            Screen::Welcome | Screen::Room => {}
        }
        o.set_screen(screen);
        #[cfg(windows)]
        {
            // Stop the hidden video conversion immediately; the session,
            // audio, outgoing screen and all subscriptions stay alive.
            if active {
                let hidden = screen == Screen::Settings
                    || !ui.window().is_visible()
                    || ui.window().is_minimized()
                    || crate::shell::covered(&ui);
                if let Some(stage) = crate::stage::stage_mut(self) {
                    stage.set_suspended(hidden);
                }
            }
            crate::connect::availability(self);
        }
    }

    /// Re-enumerates capture sources and fills their thumbnails in the background.
    #[cfg(windows)]
    pub fn notify_stream_started(&self, name: &str) {
        if !self.config.ui.notifications {
            return;
        }
        let ui = self.ui();
        let w = ui.window();
        // Don't overlay notifications over a fullscreen game.
        if (!w.is_visible() || w.is_minimized()) && !crate::shell::covered(&ui) {
            crate::shell::notify("Orbit", &tr!("{} começou a compartilhar a tela.", name));
        }
    }

    pub fn cancel_source_previews(&mut self) {
        let ui = self.ui();
        self.lists.cancel_thumbnails(&ui);
    }

    pub fn close_stream_settings(&mut self) {
        self.cancel_source_previews();
        self.orbit_set(|o| o.set_stream_settings_open(false));
    }

    pub fn refresh_sources(&mut self, keep: Option<orbit_capture::SourceId>) {
        let ui = self.ui();
        self.lists.refresh_sources(&ui, keep);
        #[cfg(windows)]
        {
            let Ok(gpu) = self.gpu() else { return };
            let gen_ref = self.lists.thumb_gen.clone();
            let generation = gen_ref.load(std::sync::atomic::Ordering::Relaxed);
            let sharing = crate::share::share_mut(self).is_some_and(|s| s.live());
            let mut ids: Vec<(usize, orbit_capture::SourceId)> =
                self.lists.sources.iter().enumerate().map(|(i, s)| (i, s.id)).collect();
            // The selected source and monitors get their thumbnail first.
            ids.sort_by_key(|(_, id)| (Some(*id) != keep, !matches!(id, orbit_capture::SourceId::Monitor(_))));
            // Avoid starting dozens of extra captures while a game is streaming.
            if sharing {
                ids.truncate(12);
            }
            let size = if sharing { (320, 180) } else { (480, 270) };
            let _ = std::thread::Builder::new().name("orbit-thumbnails".into()).spawn(move || {
                orbit_capture::init_thread();
                for (i, id) in ids {
                    if gen_ref.load(std::sync::atomic::Ordering::Relaxed) != generation {
                        return; // a newer refresh started
                    }
                    if let Ok((w, h, rgba)) = orbit_capture::snapshot(&gpu, id, size) {
                        let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(&rgba, w, h);
                        post(move |app| app.lists.set_thumb(generation, i, slint::Image::from_rgba8(buf)));
                    }
                }
            });
        }
    }

    pub fn load_stream_form(&self, ui: &AppWindow, video: forms::VideoChoice, cursor: bool, audio: bool) {
        let o = ui.global::<Orbit>();
        o.set_preset_status("".into());
        let v = forms::video_to_form(video);
        o.set_create_resolution(v.resolution);
        o.set_create_fps(v.fps);
        o.set_create_bitrate(v.bitrate);
        o.set_create_custom_mbps(v.custom_mbps.into());
        o.set_create_profile(v.profile);
        o.set_create_gpu_budget(v.gpu_budget);
        o.set_create_cursor(cursor);
        o.set_create_share_audio(audio);
    }

    pub fn read_video_form(&self, ui: &AppWindow) -> Result<forms::VideoChoice, String> {
        let o = ui.global::<Orbit>();
        forms::video_from_form(&VideoForm {
            resolution: o.get_create_resolution(),
            fps: o.get_create_fps(),
            bitrate: o.get_create_bitrate(),
            custom_mbps: o.get_create_custom_mbps().to_string(),
            profile: o.get_create_profile(),
            gpu_budget: o.get_create_gpu_budget(),
        })
    }

    fn video_preset(&mut self, index: i32, settings: bool, save: bool) {
        let Ok(i) = usize::try_from(index) else {
            return;
        };
        if i >= self.config.video_presets.len() {
            return;
        }
        let ui = self.ui();
        let o = ui.global::<Orbit>();
        if save {
            let value = if settings {
                forms::video_from_form(&VideoForm {
                    resolution: o.get_set_resolution(),
                    fps: o.get_set_fps(),
                    bitrate: o.get_set_bitrate(),
                    custom_mbps: o.get_set_custom_mbps().to_string(),
                    profile: o.get_set_profile(),
                    gpu_budget: o.get_set_gpu_budget(),
                })
            } else {
                self.read_video_form(&ui)
            };
            match value {
                Ok(video) => {
                    forms::write_video_settings(&mut self.config.video_presets[i], video);
                    self.persist();
                    o.set_preset_status(tr!("Perfil salvo.").into());
                }
                Err(message) => o.set_preset_status(message.into()),
            }
        } else {
            let v = forms::video_to_form(forms::video_from_settings(&self.config.video_presets[i]));
            if settings {
                o.set_set_resolution(v.resolution);
                o.set_set_fps(v.fps);
                o.set_set_bitrate(v.bitrate);
                o.set_set_custom_mbps(v.custom_mbps.into());
                o.set_set_profile(v.profile);
                o.set_set_gpu_budget(v.gpu_budget);
            } else {
                o.set_create_resolution(v.resolution);
                o.set_create_fps(v.fps);
                o.set_create_bitrate(v.bitrate);
                o.set_create_custom_mbps(v.custom_mbps.into());
                o.set_create_profile(v.profile);
                o.set_create_gpu_budget(v.gpu_budget);
            }
            o.set_preset_status(tr!("Perfil carregado. Confira os ajustes e aplique.").into());
        }
    }

    fn load_settings(&mut self, o: &Orbit<'_>) {
        o.set_preset_status("".into());
        let f = forms::settings_to_form(&self.config);
        o.set_set_resolution(f.video.resolution);
        o.set_set_fps(f.video.fps);
        o.set_set_bitrate(f.video.bitrate);
        o.set_set_custom_mbps(f.video.custom_mbps.into());
        o.set_set_profile(f.video.profile);
        o.set_set_gpu_budget(f.video.gpu_budget);
        o.set_set_encoder(f.encoder);
        o.set_set_share_audio(f.share_audio);
        o.set_set_audio_automatic(f.automatic_audio);
        o.set_set_audio_bitrate(f.audio_bitrate);
        o.set_set_port(f.port.into());
        o.set_set_max_viewers(f.max_viewers.into());
        o.set_set_invite_lifetime(f.invite_lifetime);
        o.set_set_timeout(f.timeout.into());
        o.set_set_overlay(f.overlay);
        o.set_set_developer(f.developer);
        o.set_set_preview(f.preview);
        o.set_set_latency(f.latency);
        o.set_room_latency(f.latency);
        o.set_set_codec(f.codec);
        o.set_set_close_to_tray(f.close_to_tray);
        o.set_set_skip_leave_confirmation(f.skip_leave_confirmation);
        o.set_set_internet_option(f.internet_option);
        #[cfg(windows)]
        o.set_fixed_room_saved(crate::fixed_room::exists(self));
        o.set_set_balance(f.balance);
        o.set_set_keep_awake(f.keep_awake);
        o.set_set_notifications(f.notifications);
        o.set_set_pointer_overlay(f.pointer_overlay);
        o.set_set_allow_pointing(f.allow_pointing);
        o.set_set_hide_from_share(f.hide_from_share);
        o.set_remembered_volumes(self.config.playback.people_volume.len() as i32);
        o.set_settings_error(SharedString::new());
        o.set_settings_status(SharedString::new());
        o.set_appearance_error(SharedString::new());
        o.set_appearance_status(SharedString::new());
        o.set_settings_baseline(o.get_settings_signature());
    }

    fn prepare_settings_page(&mut self, page: i32) {
        if self.prepared_settings_page == Some(page) {
            return;
        }
        self.prepared_settings_page = Some(page);
        let ui = self.ui();
        let o = ui.global::<Orbit>();
        match page {
            1 => {
                if self.encoders.is_none() {
                    #[cfg(windows)]
                    {
                        let _ = self.gpu();
                        self.encoders = Some(orbit_video::detect_encoders().into_iter().map(|e| e.name).collect());
                    }
                    #[cfg(not(windows))]
                    {
                        self.encoders = Some(Vec::new());
                    }
                }
                #[cfg(windows)]
                {
                    let caps = self.codec_caps();
                    o.set_hevc_missing(!caps.decode.has(orbit_core::VideoCodec::Hevc));
                    o.set_av1_missing(caps.av1_gpu && !caps.decode.has(orbit_core::VideoCodec::Av1));
                }
                let enc: Vec<SharedString> = self.encoders.iter().flatten().map(|s| s.as_str().into()).collect();
                o.set_encoders(ModelRc::new(VecModel::from(enc)));
            }
            4 => {
                self.refresh_firewall();
            }
            5 => {
                self.publish_palette_editor();
            }
            8 => {
                #[cfg(windows)]
                o.set_mpo_off(crate::system::mpo_off());
            }
            _ => {}
        }
    }

    fn save_settings(&mut self) {
        let ui = self.ui();
        let o = ui.global::<Orbit>();
        let form = SettingsForm {
            video: VideoForm {
                resolution: o.get_set_resolution(),
                fps: o.get_set_fps(),
                bitrate: o.get_set_bitrate(),
                custom_mbps: o.get_set_custom_mbps().to_string(),
                profile: o.get_set_profile(),
                gpu_budget: o.get_set_gpu_budget(),
            },
            encoder: o.get_set_encoder(),
            share_audio: o.get_set_share_audio(),
            automatic_audio: o.get_set_audio_automatic(),
            audio_bitrate: o.get_set_audio_bitrate(),
            port: o.get_set_port().to_string(),
            max_viewers: o.get_set_max_viewers().to_string(),
            invite_lifetime: o.get_set_invite_lifetime(),
            timeout: o.get_set_timeout().to_string(),
            overlay: o.get_set_overlay(),
            developer: o.get_set_developer(),
            preview: o.get_set_preview(),
            latency: o.get_set_latency(),
            codec: o.get_set_codec(),
            close_to_tray: o.get_set_close_to_tray(),
            skip_leave_confirmation: o.get_set_skip_leave_confirmation(),
            internet_option: o.get_set_internet_option(),
            balance: o.get_set_balance(),
            keep_awake: o.get_set_keep_awake(),
            notifications: o.get_set_notifications(),
            pointer_overlay: o.get_set_pointer_overlay(),
            allow_pointing: o.get_set_allow_pointing(),
            hide_from_share: o.get_set_hide_from_share(),
        };
        match forms::settings_from_form(&self.config, &form) {
            Ok(c) => {
                if c == self.config {
                    o.set_settings_baseline(o.get_settings_signature());
                    o.set_settings_error(SharedString::new());
                    o.set_settings_status(tr!("Configurações salvas.").into());
                    return;
                }
                let Some(store) = &self.store else {
                    o.set_settings_error(tr!("Diretório de configuração indisponível.").into());
                    return;
                };
                match store.save(&c) {
                    Ok(()) => {
                        #[cfg(windows)]
                        let previous_port = self.config.network.port;
                        #[cfg(windows)]
                        let latency_changed = self.config.playback.latency != c.playback.latency;
                        #[cfg(windows)]
                        let pointing_changed = self.config.ui.allow_pointing != c.ui.allow_pointing;
                        #[cfg(windows)]
                        let developer_changed = self.config.diagnostics.developer != c.diagnostics.developer;
                        self.config = c;
                        o.set_diagnostics_visible(self.config.diagnostics.show_overlay);
                        o.set_room_latency(
                            orbit_config::LatencyMode::ALL
                                .iter()
                                .position(|l| *l == self.config.playback.latency)
                                .unwrap_or(1) as i32,
                        );
                        #[cfg(windows)]
                        {
                            let balance = self.config.playback.balance;
                            let latency = self.config.playback.latency;
                            let gpu = if latency_changed && !matches!(self.mode, Mode::Idle) {
                                self.gpu().ok()
                            } else {
                                None
                            };
                            if let Some(stage) = crate::stage::stage_mut(self) {
                                stage.set_balance(balance);
                                if let Some(gpu) = gpu {
                                    stage.set_latency(&gpu, latency);
                                }
                            }
                            if pointing_changed {
                                crate::share::apply_pointing(self);
                            }
                            if developer_changed {
                                crate::devmode::apply(self);
                            }
                            if !matches!(self.mode, Mode::Idle) {
                                crate::room::refresh(self);
                            }
                            if self.config.connect.enabled && previous_port != self.config.network.port {
                                crate::connect::refresh(self);
                            }
                        }
                        o.set_settings_baseline(o.get_settings_signature());
                        o.set_settings_error(SharedString::new());
                        o.set_settings_status(tr!("Configurações salvas.").into());
                    }
                    Err(e) => o.set_settings_error(forms::config_error_message(&e).into()),
                }
            }
            Err(msg) => {
                o.set_settings_status(SharedString::new());
                o.set_settings_error(msg.into());
            }
        }
    }

    #[cfg(not(windows))]
    fn not_supported(&self) -> &'static str {
        tr!("O Orbit transmite e reproduz somente no Windows.")
    }
}

#[cfg(windows)]
const OTHER_FIREWALL_NOTE: &str =
    "Seu antivírus ({}) também tem firewall. Se seus amigos não conseguirem entrar, libere o Orbit nele também.";
#[cfg(windows)]
const BLOCK_ALL_NOTE: &str = "O Windows está bloqueando todas as conexões de entrada nesta rede, até as de apps liberados. Em Segurança do Windows > Firewall, desmarque “Bloquear todas as conexões de entrada” ou marque esta rede como privada.";

/// An invite currently on the clipboard, if any.
fn clipboard_invite() -> Option<String> {
    #[cfg(windows)]
    {
        crate::clipboard::get_text().map(|t| t.trim().to_owned()).filter(|t| orbit_security::Invite::decode(t).is_ok())
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Once the window exists: its chrome, maximized state and interface zoom.
pub fn after_show() {
    with_app(|app| {
        app.style_window();
        #[cfg(windows)]
        crate::connect::show(app);
    });
}

pub fn install(ui: &AppWindow, rt: tokio::runtime::Runtime) {
    let (store, config) = match ConfigStore::default_location() {
        Ok(store) => {
            let outcome = store.load();
            (Some(store), outcome.config)
        }
        Err(e) => {
            tracing::warn!(error = %e, "no configuration directory; settings will not persist");
            (None, AppConfig::default())
        }
    };
    let mut config = config;
    crate::shortcuts::sanitize(&mut config.ui.shortcuts);
    crate::theme::apply(ui, &config.ui);
    crate::i18n::set(crate::i18n::Language::resolve(&config.ui.language));
    let o = ui.global::<Orbit>();
    o.set_ui_language(UiConfig::LANGUAGES.iter().position(|l| *l == config.ui.language).unwrap_or(0) as i32);
    o.set_version(orbit_core::APP_VERSION.into());
    o.set_brand_intro(config.ui.welcome_revision < BRAND_WELCOME_REVISION);
    let participants = Rc::new(VecModel::from(Vec::<crate::Participant>::new()));
    o.set_participants(ModelRc::from(participants.clone()));
    o.set_config_path(store.as_ref().map(|s| s.path().display().to_string()).unwrap_or_default().into());
    o.set_volume(config.playback.volume);
    o.set_panel_visible(config.ui.side_panel);
    o.set_panel_left(config.ui.side_panel_left);
    o.set_diagnostics_visible(config.diagnostics.show_overlay);
    o.set_room_latency(forms::index_of(&orbit_config::LatencyMode::ALL, &config.playback.latency));
    if let Some(w) = config.ui.window
        && w.width >= 640
        && w.height >= 400
    {
        ui.window().set_size(slint::PhysicalSize::new(w.width, w.height));
        if w.maximized {
            ui.window().set_maximized(true);
        }
    }

    APP.with(|cell| {
        *cell.borrow_mut() = Some(App {
            ui: ui.as_weak(),
            rt,
            store,
            config,
            prepared_settings_page: None,
            lists: Lists::default(),
            mode: Mode::Idle,
            participants,
            #[cfg(windows)]
            connect: crate::connect::State::default(),
            fullscreen: false,
            toast_timer: slint::Timer::default(),
            tick_timer: slint::Timer::default(),
            #[cfg(windows)]
            gpu: None,
            #[cfg(windows)]
            codecs: None,
            encoders: None,
            pending_confirm: None,
            muted_volume: 0.0,
            tray_hint_shown: false,
            compact: false,
            #[cfg(windows)]
            floating: None,
            floating_timer: slint::Timer::default(),
            #[cfg(windows)]
            update: None,
            #[cfg(windows)]
            dev: None,
            was_maximized: false,
            styled: false,
            system_scale: 0.0,
            applied_scale: 0.0,
        });
    });
    wire(&o);
    o.on_brand_intro_done(|| {
        with_app(|app| {
            app.config.ui.welcome_revision = BRAND_WELCOME_REVISION;
            app.persist();
            app.orbit_set(|o| o.set_brand_intro(false));
        });
    });
    with_app(|app| {
        #[cfg(windows)]
        crate::devmode::apply(app);
        app.refresh_home();
        app.publish_profile();
        let onboarded = app.config.ui.onboarded || app.config.profile.display_name.is_some();
        if !onboarded {
            app.orbit_set(|o| o.set_screen(Screen::Welcome));
        }
        app.publish_startup();
        app.maybe_ask_startup();
        #[cfg(windows)]
        crate::update::on_startup(app);
        if let Some(port) = app.config.network.upnp_leftover.take() {
            app.persist();
            std::thread::spawn(move || orbit_network::internet::remove_leftover(port));
        }
        #[cfg(windows)]
        if let Some(program) = app.config.startup.open_with.clone() {
            let _ =
                std::thread::Builder::new().name("orbit-startup".into()).spawn(move || crate::startup::open(&program));
        }
    });

    with_app(|app| {
        app.publish_appearance();
        app.publish_swatches();
        app.publish_shortcuts();
        #[cfg(windows)]
        crate::connect::publish_preferences(app);
    });

    // Tray icon + global share/stop hotkey (shell thread).
    #[cfg(windows)]
    {
        crate::shell::start(|| post(crate::share::toggle), |cmd| post(move |app| app.on_tray(cmd)));
        // The shell window is created asynchronously: register shortly after.
        slint::Timer::single_shot(Duration::from_millis(400), || {
            with_app(|app| {
                let combo = app.config.ui.shortcuts.global_share.clone();
                if !app.register_global(&combo) {
                    tracing::info!(hotkey = %combo, "global hotkey unavailable (in use by another app)");
                }
            });
        });
    }

    // Closing the window: during a room it can go to the tray; with people
    // connected to the own room it asks first; otherwise the app exits.
    ui.window().on_close_requested(|| {
        let r = with_app(|app| app.on_close_requested()).unwrap_or(CloseAction::Exit);
        match r {
            CloseAction::Exit => {
                let _ = slint::quit_event_loop();
                slint::CloseRequestResponse::HideWindow
            }
            CloseAction::Tray => slint::CloseRequestResponse::HideWindow,
            CloseAction::Ask => slint::CloseRequestResponse::KeepWindowShown,
        }
    });
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CloseAction {
    Exit,
    Tray,
    Ask,
}

impl App {
    fn on_close_requested(&mut self) -> CloseAction {
        let in_room = !matches!(self.mode, Mode::Idle);
        #[cfg(windows)]
        if in_room && self.config.ui.close_to_tray {
            if !self.tray_hint_shown {
                self.tray_hint_shown = true;
                crate::shell::notify(
                    tr!("O Orbit continua aberto"),
                    tr!("A sala segue rodando. Clique no ícone perto do relógio para voltar."),
                );
            }
            crate::connect::hide(self);
            return CloseAction::Tray;
        }
        #[cfg(windows)]
        let viewers = crate::host::viewer_count(self);
        #[cfg(not(windows))]
        let viewers = 0usize;
        let _ = in_room;
        if viewers > 0 {
            self.request(Confirm::ExitApp);
            CloseAction::Ask
        } else {
            CloseAction::Exit
        }
    }

    /// Brings the window back (from the tray or behind other windows).
    pub fn show_window(&mut self) {
        if let Some(ui) = self.ui.upgrade() {
            let _ = ui.show();
            ui.window().set_minimized(false);
        }
        self.style_window();
        #[cfg(windows)]
        crate::connect::show(self);
    }

    /// First time the window exists (it may start hidden in the tray): the
    /// frameless chrome, Windows 11 rounds it and Windows 10 gets a drawn
    /// edge; then the zoom and maximized state.
    fn style_window(&mut self) {
        if !self.styled {
            self.styled = true;
            let ui = self.ui();
            #[cfg(windows)]
            let rounded = crate::shell::round_main_window(&ui);
            #[cfg(not(windows))]
            let rounded = false;
            ui.global::<Orbit>().set_window_edge(!rounded);
        }
        self.window_changed();
    }

    #[cfg(windows)]
    fn on_tray(&mut self, cmd: crate::shell::TrayCommand) {
        use crate::shell::TrayCommand;
        match cmd {
            TrayCommand::Open => self.show_window(),
            TrayCommand::InviteAnswer { id, accept } => crate::connect::answer_serial(self, id, accept),
            TrayCommand::SystemColors => {
                crate::theme::apply(&self.ui(), &self.config.ui);
                self.publish_appearance();
            }
            TrayCommand::ToggleShare => crate::share::toggle(self),
            TrayCommand::LeaveRoom => {
                self.show_window();
                self.request(Confirm::CloseRoom);
            }
            TrayCommand::Quit => {
                if crate::host::viewer_count(self) > 0 {
                    self.show_window();
                    self.request(Confirm::ExitApp);
                } else {
                    let _ = slint::quit_event_loop();
                }
            }
        }
    }

    /// Mirrors the room state into the tray icon (tooltip and menu).
    pub fn sync_tray(&self) {
        #[cfg(windows)]
        {
            let (in_room, sharing) = match &self.mode {
                Mode::Idle => (false, false),
                Mode::Host(h) => (true, h.share.live()),
                Mode::Viewer(v) => (true, v.share.live()),
            };
            let tip = match (in_room, sharing) {
                (false, _) => "Orbit",
                (true, false) => tr!("Orbit · na sala"),
                (true, true) => tr!("Orbit · compartilhando sua tela"),
            };
            crate::shell::update(in_room, sharing, tip);
        }
    }

    pub fn publish_appearance(&self) {
        let ui = self.ui();
        let o = ui.global::<Orbit>();
        let u = &self.config.ui;
        o.set_ui_zoom(UiConfig::ZOOMS.iter().position(|z| *z == u.zoom).unwrap_or(1) as i32);
        o.set_ui_corners(Corners::ALL.iter().position(|c| *c == u.corners).unwrap_or(1) as i32);
        o.set_ui_button_style(u.button_style.index());
        o.set_ui_font(UiFont::ALL.iter().position(|f| *f == u.font).unwrap_or(0) as i32);
        o.set_ui_motion(u.motion);
        o.set_ui_home_logo_motion(u.home_logo_motion);
        o.set_ui_logo_speed(i32::from(u.logo_speed));
        o.set_ui_logo_reverse(u.logo_reverse);
        o.set_ui_sound_join(u.sound_join);
        o.set_ui_sound_leave(u.sound_leave);
        o.set_ui_sound_share(u.sound_share);
        o.set_ui_tile_names(u.tile_names);
        o.set_ui_sounds(u.sounds);
        o.set_ui_sound_level(i32::from(u.sound_level.min(2)));
        o.set_theme_index(orbit_config::ThemeChoice::ALL.iter().position(|t| *t == u.theme).unwrap_or(0) as i32);
        let tint = crate::theme::parse_hex(&u.custom_accent).unwrap_or(0x3b78e0);
        o.set_custom_tint(crate::theme::color(tint));
        o.set_custom_background(crate::theme::custom_base(u));
        o.set_custom_light(u.custom_light);
        o.set_follow_contrast(u.follow_system_contrast);
        o.set_system_contrast(u.follow_system_contrast && crate::theme::system_high_contrast());
    }

    fn publish_palette_editor(&self) {
        let ui = self.ui();
        let o = ui.global::<Orbit>();
        let u = &self.config.ui;
        let rows = crate::theme::editor_rows(u);
        if !same(&o.get_custom_colors(), &rows) {
            o.set_custom_colors(ModelRc::new(VecModel::from(rows)));
        }
        o.set_custom_low_contrast(u.theme == orbit_config::ThemeChoice::Custom && crate::theme::low_contrast(u));
    }

    fn publish_swatches(&self) {
        let ui = self.ui();
        let o = ui.global::<Orbit>();
        let swatches: Vec<crate::Swatch> = crate::theme::SWATCHES
            .iter()
            .map(|h| {
                let c = crate::theme::parse_hex(h).unwrap_or(0);
                crate::Swatch {
                    hex: (*h).into(),
                    value: slint::Color::from_rgb_u8((c >> 16) as u8, (c >> 8) as u8, c as u8),
                }
            })
            .collect();
        o.set_accent_swatches(ModelRc::new(VecModel::from(swatches)));
    }

    /// Switches the interface language at once: the Slint text follows by
    /// itself, the text built here is published again.
    fn set_language(&mut self, index: i32) {
        let Some(lang) = usize::try_from(index).ok().and_then(|i| UiConfig::LANGUAGES.get(i)) else { return };
        if self.config.ui.language == *lang {
            return;
        }
        self.config.ui.language = (*lang).to_owned();
        self.persist();
        crate::i18n::set(crate::i18n::Language::resolve(lang));
        self.orbit_set(|o| o.set_ui_language(index));
        self.refresh_home();
        self.publish_shortcuts();
        self.publish_palette_editor();
        // Source/audio lists are regenerated when their picker is opened,
        // not for a language preference on an unrelated screen.
        #[cfg(windows)]
        if !matches!(self.mode, Mode::Idle) {
            crate::room::refresh(self);
        }
    }

    fn set_theme(&mut self, index: i32) {
        let Some(t) = usize::try_from(index).ok().and_then(|i| orbit_config::ThemeChoice::ALL.get(i)) else { return };
        if self.config.ui.theme == *t {
            return;
        }
        self.config.ui.theme = *t;
        self.apply_theme();
    }

    fn set_custom_color(&mut self, index: i32, hex: &str) {
        let Some(role) = crate::theme::Role::from_index(index) else { return };
        let previous = self.config.ui.clone();
        if !crate::theme::set_color(&mut self.config.ui, role, hex) {
            self.orbit_set(|o| {
                o.set_appearance_error(tr!("Cor inválida: use o formato #rrggbb (ex.: #e0679a).").into())
            });
            return;
        }
        self.orbit_set(|o| {
            o.set_appearance_error(SharedString::new());
            o.set_appearance_status(SharedString::new());
        });
        if previous != self.config.ui {
            self.apply_theme();
        }
    }

    fn reset_custom_color(&mut self, index: i32) {
        let Some(role) = crate::theme::Role::from_index(index) else { return };
        let previous = self.config.ui.clone();
        crate::theme::reset_color(&mut self.config.ui, role);
        self.orbit_set(|o| o.set_appearance_error(SharedString::new()));
        if previous != self.config.ui {
            self.apply_theme();
        }
    }

    fn set_follow_contrast(&mut self, on: bool) {
        if self.config.ui.follow_system_contrast == on {
            return;
        }
        self.config.ui.follow_system_contrast = on;
        self.apply_theme();
    }

    fn set_custom_light(&mut self, on: bool) {
        if self.config.ui.custom_light == on && self.config.ui.theme == orbit_config::ThemeChoice::Custom {
            return;
        }
        self.config.ui.custom_light = on;
        self.config.ui.theme = orbit_config::ThemeChoice::Custom;
        self.apply_theme();
    }

    fn set_ui_button_style(&mut self, index: i32) {
        let Some(style) = usize::try_from(index).ok().and_then(|i| ButtonStyle::ALL.get(i)) else { return };
        if self.config.ui.button_style == *style {
            return;
        }
        self.config.ui.button_style = *style;
        self.apply_theme();
    }

    fn reset_custom_theme(&mut self) {
        let defaults = UiConfig::default();
        self.config.ui.custom_accent = defaults.custom_accent;
        self.config.ui.custom_light = defaults.custom_light;
        self.config.ui.custom_colors.clear();
        self.config.ui.theme = orbit_config::ThemeChoice::Custom;
        self.orbit_set(|o| {
            o.set_appearance_error(SharedString::new());
            o.set_appearance_status(SharedString::new());
        });
        self.apply_theme();
    }

    fn set_ui_zoom(&mut self, index: i32) {
        let Some(z) = usize::try_from(index).ok().and_then(|i| UiConfig::ZOOMS.get(i)) else { return };
        if self.config.ui.zoom == *z {
            return;
        }
        self.config.ui.zoom = *z;
        self.apply_zoom();
        self.persist();
    }

    fn set_ui_corners(&mut self, index: i32) {
        let Some(c) = usize::try_from(index).ok().and_then(|i| Corners::ALL.get(i)) else { return };
        if self.config.ui.corners == *c {
            return;
        }
        self.config.ui.corners = *c;
        self.apply_theme();
    }

    fn set_ui_font(&mut self, index: i32) {
        let Some(f) = usize::try_from(index).ok().and_then(|i| UiFont::ALL.get(i)) else { return };
        if self.config.ui.font == *f {
            return;
        }
        self.config.ui.font = *f;
        self.apply_theme();
    }

    /// Interface size: Slint's scale factor is the system's times the
    /// chosen zoom. The system's is re-read whenever it changes underneath
    /// (another monitor, a DPI change).
    pub fn apply_zoom(&mut self) {
        let ui = self.ui();
        let window = ui.window();
        let current = window.scale_factor();
        if (current - self.applied_scale).abs() > 1e-3 {
            self.system_scale = current;
        }
        let zoom = f32::from(self.config.ui.zoom.clamp(80, 150)) / 100.0;
        let wanted = self.system_scale * zoom;
        if (current - wanted).abs() > 1e-3 {
            // Same physical size, new logical size: the layout reflows.
            let physical = window.size();
            window.dispatch_event(slint::platform::WindowEvent::ScaleFactorChanged { scale_factor: wanted });
            window.dispatch_event(slint::platform::WindowEvent::Resized {
                size: slint::LogicalSize::new(physical.width as f32 / wanted, physical.height as f32 / wanted),
            });
        }
        self.applied_scale = wanted;
    }

    /// Window resized or (un)maximized: keep the title bar's state and the
    /// interface zoom in step.
    fn window_changed(&mut self) {
        let ui = self.ui();
        let maximized = ui.window().is_maximized();
        ui.global::<Orbit>().set_window_maximized(maximized);
        self.apply_zoom();
    }

    fn window_maximize_toggle(&mut self) {
        let ui = self.ui();
        let on = !ui.window().is_maximized();
        ui.window().set_maximized(on);
        ui.global::<Orbit>().set_window_maximized(on);
    }

    /// The title bar's close button behaves like the system one.
    fn window_close(&mut self) {
        match self.on_close_requested() {
            CloseAction::Exit => {
                let _ = slint::quit_event_loop();
            }
            CloseAction::Tray => {
                if let Some(ui) = self.ui.upgrade() {
                    let _ = ui.hide();
                }
            }
            CloseAction::Ask => {}
        }
    }

    /// Room notification sound, when enabled.
    pub fn sound(&self, sound: SoundKind) {
        self.sounds().play(sound);
    }

    /// Sound settings, copied so event handlers can play while they hold
    /// the room state.
    pub fn sounds(&self) -> Sounds {
        let u = &self.config.ui;
        Sounds(u.sounds.then_some(usize::from(u.sound_level)), [u.sound_join, u.sound_leave, u.sound_share, true])
    }

    /// Start-up options for the settings page.
    fn publish_startup(&self) {
        #[cfg(windows)]
        let program = self.config.startup.open_with.as_deref().map(crate::startup::name_of).unwrap_or_default();
        #[cfg(not(windows))]
        let program = String::new();
        let with_windows = self.config.startup.with_windows;
        let check_updates = self.config.startup.check_updates;
        self.orbit_set(|o| {
            o.set_startup_program(program.into());
            o.set_start_with_windows(with_windows);
            o.set_check_updates(check_updates);
        });
    }

    /// Asks Windows (UAC) to add the firewall rule, then re-checks a few
    /// times while the user answers the prompt.
    fn allow_firewall(&mut self) {
        #[cfg(windows)]
        {
            let ok = crate::system::allow_through_firewall();
            let msg = if ok {
                tr!("Confirme a janela do Windows para liberar o Orbit no Firewall.")
            } else {
                tr!("Não foi possível abrir o pedido de permissão do Firewall.")
            };
            self.orbit_set(|o| match o.get_screen() {
                Screen::CreateRoom => o.set_create_error(msg.into()),
                Screen::Settings => o.set_settings_status(msg.into()),
                _ => {}
            });
            self.toast(msg);
            if ok {
                for secs in [3u64, 8, 20] {
                    slint::Timer::single_shot(Duration::from_secs(secs), || {
                        with_app(|app| {
                            if app.refresh_firewall() {
                                app.orbit_set(|o| {
                                    o.set_create_error(SharedString::new());
                                    o.set_settings_status(SharedString::new());
                                });
                            }
                        });
                    });
                }
            }
        }
    }

    /// Turns Windows' multiplane overlay off or back on (asks for admin).
    fn toggle_mpo(&mut self) {
        #[cfg(windows)]
        {
            let off = !crate::system::mpo_off();
            let msg = if crate::system::set_mpo_off(off) {
                tr!("Confirme a janela do Windows. A mudança vale depois de reiniciar o PC.")
            } else {
                tr!("Não foi possível abrir o pedido de permissão do Windows.")
            };
            self.toast(msg);
            for secs in [3u64, 8, 20] {
                slint::Timer::single_shot(Duration::from_secs(secs), || {
                    with_app(|app| app.orbit_set(|o| o.set_mpo_off(crate::system::mpo_off())));
                });
            }
        }
    }

    /// Re-reads whether Windows Firewall lets Orbit in (cheap COM query).
    pub fn refresh_firewall(&self) -> bool {
        #[cfg(windows)]
        let ok = crate::system::firewall_allowed();
        #[cfg(not(windows))]
        let ok = false;
        self.orbit_set(|o| o.set_firewall_ok(ok));
        // The full rule walk takes a moment: off the UI thread.
        #[cfg(windows)]
        std::thread::spawn(|| {
            let issues = crate::system::firewall_issues();
            if issues.block_rule || issues.block_all {
                tracing::info!(
                    block_rule = issues.block_rule,
                    block_all = issues.block_all,
                    "firewall keeps Orbit out"
                );
            }
            if let Some(other) = &issues.other {
                tracing::info!(firewall = %other, "another firewall is active");
            }
            post(move |app| {
                app.orbit_set(|o| {
                    if issues.block_rule {
                        o.set_firewall_ok(false);
                    }
                    let note = match (issues.block_all, &issues.other) {
                        (true, _) => tr!(BLOCK_ALL_NOTE).to_string(),
                        (false, Some(other)) => tr!(OTHER_FIREWALL_NOTE, other),
                        (false, None) => String::new(),
                    };
                    o.set_firewall_note(note.into());
                    o.set_firewall_blocked(issues.block_all);
                });
            });
        });
        ok
    }

    /// First-run setup, once, after the name is chosen: allow Orbit through
    /// the firewall (if not yet), then offer to open the private-network
    /// client together with Orbit.
    fn maybe_ask_startup(&self) {
        let onboarded = self.config.ui.onboarded || self.config.profile.display_name.is_some();
        if !onboarded {
            return;
        }
        if !self.config.startup.firewall_asked && !self.refresh_firewall() {
            self.orbit_set(|o| o.set_firewall_prompt(true));
        }
        if self.config.startup.asked {
            return;
        }
        #[cfg(windows)]
        let detected = crate::startup::detect().map(|p| crate::startup::name_of(&p)).unwrap_or_default();
        #[cfg(not(windows))]
        let detected = String::new();
        self.orbit_set(|o| {
            o.set_startup_detected(detected.into());
            o.set_startup_prompt(true);
        });
    }

    fn startup_answer(&mut self, program: Option<std::path::PathBuf>) {
        self.config.startup.asked = true;
        if program.is_some() {
            self.config.startup.open_with = program;
        }
        self.persist();
        self.publish_startup();
        self.orbit_set(|o| o.set_startup_prompt(false));
    }

    #[cfg(windows)]
    fn pick_startup_program(&mut self) -> Option<std::path::PathBuf> {
        let ui = self.ui();
        let owner = {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            let handle = ui.window().window_handle();
            handle.window_handle().ok().and_then(|h| match h.as_raw() {
                RawWindowHandle::Win32(w) => Some(windows::Win32::Foundation::HWND(w.hwnd.get() as *mut _)),
                _ => None,
            })
        };
        crate::startup::pick_program(owner)
    }

    pub fn publish_profile(&self) {
        let name = self.config.profile.display_name.as_ref().map(|n| n.to_string()).unwrap_or_default();
        self.orbit_set(|o| o.set_profile_name(name.into()));
    }

    fn edit_name(&mut self) {
        let name = self.config.profile.display_name.as_ref().map(|n| n.to_string()).unwrap_or_default();
        self.orbit_set(|o| {
            o.set_welcome_name(name.into());
            o.set_welcome_error(SharedString::new());
            o.set_screen(Screen::Welcome);
        });
    }

    fn welcome_done(&mut self) {
        let raw = self.ui().global::<Orbit>().get_welcome_name().to_string();
        match forms::parse_display_name(&raw) {
            Ok(name) => {
                self.config.profile.display_name = Some(name);
                self.config.ui.onboarded = true;
                self.persist();
                self.publish_profile();
                self.refresh_home();
                self.orbit_set(|o| o.set_screen(Screen::Home));
                self.maybe_ask_startup();
            }
            Err(msg) => self.orbit_set(|o| o.set_welcome_error(msg.into())),
        }
    }

    fn apply_theme(&mut self) {
        let ui = self.ui();
        crate::theme::apply(&ui, &self.config.ui);
        self.publish_appearance();
        let o = ui.global::<Orbit>();
        if o.get_screen() == Screen::Settings && o.get_settings_page() == 5 {
            self.publish_palette_editor();
        }
        self.persist();
    }

    pub fn publish_shortcuts(&self) {
        use crate::shortcuts::{GLOBAL_ACTION, ROOM_ACTIONS, display_key, room_key};
        let s = &self.config.ui.shortcuts;
        let mut rows: Vec<crate::ShortcutRow> = ROOM_ACTIONS
            .iter()
            .enumerate()
            .map(|(i, l)| crate::ShortcutRow {
                label: tr!(*l).into(),
                key: display_key(&room_key(s, i)).into(),
                global: false,
            })
            .collect();
        rows.push(crate::ShortcutRow {
            label: tr!(GLOBAL_ACTION).into(),
            key: display_key(&s.global_share).into(),
            global: true,
        });
        for (label, key) in [
            (tr!("Aceitar convite (Orbit Connect)"), &s.invite_accept),
            (tr!("Recusar convite (Orbit Connect)"), &s.invite_decline),
        ] {
            rows.push(crate::ShortcutRow { label: label.into(), key: display_key(key).into(), global: true });
        }
        let keys: Vec<SharedString> = (0..ROOM_ACTIONS.len()).map(|i| display_key(&room_key(s, i)).into()).collect();
        self.orbit_set(|o| {
            o.set_connect_accept_key_label(display_key(&s.invite_accept).into());
            o.set_connect_decline_key_label(display_key(&s.invite_decline).into());
            o.set_shortcut_rows(ModelRc::new(VecModel::from(rows)));
            o.set_keys(ModelRc::new(VecModel::from(keys)));
        });
    }

    /// On-demand detection only: no active capture, uploads or benchmarking.
    #[cfg(windows)]
    fn run_orbit_check(&mut self) {
        let ui = self.ui();
        let o = ui.global::<Orbit>();
        if o.get_check_running() {
            return;
        }
        o.set_check_running(true);
        o.set_check_rows(ModelRc::default());
        drop(self.rt.spawn(async {
            let result = tokio::task::spawn_blocking(|| {
                let encoders = orbit_video::detect_encoders();
                let sources = orbit_capture::list_sources().len();
                let audio = orbit_audio::process_loopback_supported();
                (encoders, sources, audio)
            })
            .await;
            post(move |app| {
                app.orbit_set(|o| {
                    let mut rows = Vec::new();
                    let mut line = |label: &str, value: String| {
                        rows.push(crate::DiagLine { label: label.into(), value: value.into() })
                    };
                    match result {
                        Ok((encoders, sources, audio)) => {
                            line(tr!("Fontes de captura"), sources.to_string());
                            line(
                                tr!("Áudio por aplicativo"),
                                if audio {
                                    tr!("Disponível")
                                } else {
                                    tr!("Não disponível nesta versão do Windows")
                                }
                                .into(),
                            );
                            let mut names: Vec<_> = encoders.into_iter().map(|e| e.name).collect();
                            names.sort_unstable();
                            names.dedup();
                            line(
                                tr!("Codificadores detectados"),
                                if names.is_empty() {
                                    tr!("Nenhum codificador de hardware encontrado").into()
                                } else {
                                    names.join(" · ")
                                },
                            );
                        }
                        Err(_) => line(tr!("Verificação"), tr!("Não foi possível concluir a verificação.").into()),
                    }
                    o.set_check_rows(ModelRc::new(VecModel::from(rows)));
                    o.set_check_running(false);
                });
            });
        }));
    }

    /// Registers the global combination; false if another app owns it.
    #[cfg(windows)]
    fn register_global(&self, combo: &str) -> bool {
        let Some((mods, key)) = crate::shortcuts::parse_global(combo) else { return false };
        let Some(vk) = crate::shortcuts::virtual_key(&key) else { return false };
        let ok = crate::shell::set_hotkey(mods, vk);
        if ok {
            tracing::info!(hotkey = combo, "global hotkey registered");
        }
        ok
    }

    fn shortcut_captured(&mut self, index: i32, text: &str, ctrl: bool, alt: bool, shift: bool) {
        use crate::shortcuts::{ROOM_ACTIONS, format_global, key_name, set_room_key};
        let error = |app: &App, m: &str| app.orbit_set(|o| o.set_shortcut_error(m.into()));
        let Some(key) = key_name(text) else {
            return error(self, tr!("Essa tecla não pode ser usada. Use letras, números, F1 a F12 ou Espaço."));
        };
        let i = usize::try_from(index).unwrap_or(usize::MAX);
        if i < ROOM_ACTIONS.len() {
            if ctrl || alt {
                return error(self, tr!("Na sala, use uma tecla sem Ctrl ou Alt."));
            }
            if let Err(m) = set_room_key(&mut self.config.ui.shortcuts, i, &key) {
                return error(self, &m);
            }
        } else if i == ROOM_ACTIONS.len() {
            if !ctrl && !alt {
                return error(self, tr!("O atalho global precisa de Ctrl e/ou Alt (ex.: Ctrl+Alt+O)."));
            }
            let mut mods = 0;
            for (on, bit) in
                [(ctrl, crate::shortcuts::CTRL), (alt, crate::shortcuts::ALT), (shift, crate::shortcuts::SHIFT)]
            {
                if on {
                    mods |= bit;
                }
            }
            let combo = format_global(mods, &key);
            if combo == self.config.ui.shortcuts.invite_accept || combo == self.config.ui.shortcuts.invite_decline {
                return error(self, tr!("Esse atalho já é usado para convites."));
            }
            #[cfg(windows)]
            if !self.register_global(&combo) {
                let old = self.config.ui.shortcuts.global_share.clone();
                let _ = self.register_global(&old);
                return error(self, &tr!("{} já é usado por outro aplicativo. Escolha outra combinação.", combo));
            }
            self.config.ui.shortcuts.global_share = combo;
        } else if i == ROOM_ACTIONS.len() + 1 || i == ROOM_ACTIONS.len() + 2 {
            let mods = (if ctrl { crate::shortcuts::CTRL } else { 0 })
                | (if alt { crate::shortcuts::ALT } else { 0 })
                | (if shift { crate::shortcuts::SHIFT } else { 0 });
            let combo = format_global(mods, &key);
            if crate::shortcuts::parse_invite(&combo).is_none() {
                return error(self, tr!("Use F1 a F12 ou uma combinação com Ctrl ou Alt."));
            }
            let s = &mut self.config.ui.shortcuts;
            let accept = i == ROOM_ACTIONS.len() + 1;
            if combo == s.global_share
                || combo.as_str() == if accept { s.invite_decline.as_str() } else { s.invite_accept.as_str() }
            {
                return error(self, tr!("Esse atalho já está em uso no Orbit."));
            }
            if accept {
                s.invite_accept = combo;
            } else {
                s.invite_decline = combo;
            }
        } else {
            return;
        }
        self.persist();
        self.publish_shortcuts();
        self.orbit_set(|o| {
            o.set_capturing_shortcut(-1);
            o.set_shortcut_error(SharedString::new());
        });
    }

    fn reset_shortcuts(&mut self) {
        self.config.ui.shortcuts = orbit_config::Shortcuts::default();
        #[cfg(windows)]
        {
            let combo = self.config.ui.shortcuts.global_share.clone();
            let _ = self.register_global(&combo);
        }
        self.persist();
        self.publish_shortcuts();
        self.orbit_set(|o| {
            o.set_capturing_shortcut(-1);
            o.set_shortcut_error(SharedString::new());
        });
    }

    /// Room keys (configurable). Returns whether the key was used.
    /// Free "HEVC Video Extensions from Device Manufacturer" or "AV1 Video
    /// Extension" Store page.
    fn open_store(&mut self, av1: bool) {
        let uri = if av1 {
            "ms-windows-store://pdp/?ProductId=9mvzqvxjbq9v"
        } else {
            "ms-windows-store://pdp/?ProductId=9n4wgh0z6vhq"
        };
        if std::process::Command::new("explorer").arg(uri).spawn().is_err() {
            self.toast(tr!("Não foi possível abrir a Microsoft Store."));
        }
    }

    /// Opens the folder that holds the config and logs (or a folder in it).
    fn open_app_folder(&mut self, sub: Option<&str>) {
        let dir = self.store.as_ref().and_then(|s| s.path().parent().map(std::path::Path::to_path_buf));
        let dir = dir.map(|d| sub.map_or_else(|| d.clone(), |s| d.join(s)));
        let opened = dir.is_some_and(|d| std::process::Command::new("explorer").arg(d).spawn().is_ok());
        if !opened {
            self.toast(tr!("Não foi possível abrir a pasta do aplicativo."));
        }
    }

    /// 1-9 bring the n-th screen on stage into focus.
    fn focus_by_number(&mut self, text: &str) -> bool {
        let Some(n) = text.parse::<usize>().ok().filter(|n| (1..=9).contains(n) && text.len() == 1) else {
            return false;
        };
        #[cfg(windows)]
        {
            let Some(id) = crate::stage::stage_mut(self).and_then(|s| s.tile_at(n - 1)) else { return false };
            crate::stage::focus_tile(self, id);
            true
        }
        #[cfg(not(windows))]
        {
            let _ = n;
            false
        }
    }

    fn room_key(&mut self, text: &str) -> bool {
        use crate::shortcuts::{RoomAction, action_for};
        let Some(action) = action_for(&self.config.ui.shortcuts, text) else { return self.focus_by_number(text) };
        let ui = self.ui();
        let o = ui.global::<Orbit>();
        match action {
            RoomAction::Fullscreen => {
                let on = !self.fullscreen;
                self.set_fullscreen(on);
            }
            RoomAction::Compact => {
                let on = !self.compact;
                self.set_compact(on);
            }
            RoomAction::Layout => {
                let grid = !o.get_stage_grid();
                o.set_stage_grid(grid);
                #[cfg(windows)]
                crate::stage::set_layout(self, grid);
            }
            RoomAction::Share => {
                if !o.get_room().can_share {
                    return false;
                }
                #[cfg(windows)]
                crate::share::toggle(self);
            }
            RoomAction::Mute => {
                let v = o.get_volume();
                let next = if v > 0.001 {
                    self.muted_volume = v;
                    0.0
                } else if self.muted_volume > 0.001 {
                    self.muted_volume
                } else {
                    0.8
                };
                o.set_volume(next);
                self.config.playback.volume = next;
                #[cfg(windows)]
                if let Some(stage) = crate::stage::stage_mut(self) {
                    stage.set_volume(next);
                }
            }
            RoomAction::Diagnostics => {
                let on = !o.get_diagnostics_visible();
                o.set_diagnostics_visible(on);
                self.config.diagnostics.show_overlay = on;
                if !on {
                    self.publish_diagnostics(Vec::new());
                }
            }
            RoomAction::Panel => {
                let on = !o.get_panel_visible();
                o.set_panel_visible(on);
                self.config.ui.side_panel = on;
                self.persist();
            }
            RoomAction::CopyInvite => {
                if !o.get_room().is_host {
                    return false;
                }
                #[cfg(windows)]
                crate::host::copy_invite(self);
            }
        }
        true
    }
}

pub fn shutdown() {
    with_app(|app| {
        if !app.fullscreen
            && !app.compact
            && let Some(ui) = app.ui.upgrade()
        {
            let w = ui.window();
            let size = w.size();
            app.config.ui.window =
                Some(orbit_config::WindowState { width: size.width, height: size.height, maximized: w.is_maximized() });
        }
        app.go_home();
        #[cfg(windows)]
        crate::connect::hide(app);
    });
    // Give the router a moment to drop the room's port mapping.
    orbit_network::internet::wait_cleanups(Duration::from_millis(1_500));
    APP.with(|cell| {
        if let Some(app) = cell.borrow_mut().take() {
            app.rt.shutdown_timeout(Duration::from_millis(500));
        }
    });
}

macro_rules! on {
    ($o:expr, $setter:ident, |$app:ident $(, $arg:ident)*| $body:expr) => {
        $o.$setter(move |$($arg),*| {
            with_app(|$app: &mut App| { $body; });
        });
    };
}

fn wire(o: &Orbit<'_>) {
    on!(o, on_navigate, |app, screen| app.navigate(screen));
    on!(o, on_close_stream_settings, |app| app.close_stream_settings());
    on!(o, on_home_settings, |app, page| {
        app.orbit_set(|o| o.set_settings_page(page));
        app.navigate(Screen::Settings);
    });
    // Slint property-change handlers can run during an existing controller
    // action. Queue this work so it is never lost to a re-entrant borrow.
    o.on_settings_page_opened(|page| {
        post(move |app| {
            let ui = app.ui();
            let o = ui.global::<Orbit>();
            if o.get_screen() == Screen::Settings && o.get_settings_page() == page {
                app.prepare_settings_page(page);
            }
        })
    });
    on!(o, on_quick_adjust, |app| {
        app.navigate(Screen::CreateRoom);
        #[cfg(windows)]
        if let Some(key) = app.config.last_room.as_ref().map(|l| l.source_key.clone())
            && let Some((index, item)) = app.lists.sources.iter().enumerate().find(|(_, s)| s.key == key)
        {
            let monitor = matches!(item.id, orbit_capture::SourceId::Monitor(_));
            app.orbit_set(|o| {
                o.set_create_source(index as i32);
                o.set_source_tab(if monitor { 0 } else { 1 });
            });
            crate::region::source_changed(app);
        }
    });
    on!(o, on_dismiss_banner, |app| app.banner("", false));
    on!(o, on_refresh_sources, |app| {
        let ui = app.ui();
        let keep = app.lists.selected_source(&ui).map(|s| s.id);
        app.refresh_sources(keep);
    });
    on!(o, on_refresh_audio_apps, |app| {
        let ui = app.ui();
        app.lists.refresh_audio(&ui);
    });
    on!(o, on_toggle_audio_app, |app, index| {
        let ui = app.ui();
        app.lists.toggle_audio(&ui, index);
    });
    on!(o, on_set_audio_app_gain, |app, index, value| app.lists.set_audio_gain(index, value));
    on!(o, on_video_preset, |app, index, settings, save| app.video_preset(index, settings, save));
    on!(o, on_save_settings, |app| app.save_settings());
    on!(o, on_clear_settings_message, |app| app.orbit_set(|o| {
        o.set_settings_error(SharedString::new());
        o.set_settings_status(SharedString::new());
    }));
    on!(o, on_reset_settings_draft, |app| {
        let ui = app.ui();
        app.load_settings(&ui.global::<Orbit>());
    });
    on!(o, on_set_custom_color, |app, index, hex| app.set_custom_color(index, &hex));
    on!(o, on_reset_custom_color, |app, index| app.reset_custom_color(index));
    on!(o, on_set_theme, |app, i| app.set_theme(i));
    on!(o, on_set_ui_button_style, |app, i| app.set_ui_button_style(i));
    on!(o, on_customize_current_theme, |app| {
        crate::theme::customize_current(&mut app.config.ui);
        app.orbit_set(|o| o.set_appearance_error(SharedString::new()));
        app.apply_theme();
    });
    on!(o, on_reset_custom_theme, |app| app.reset_custom_theme());
    on!(o, on_set_ui_home_logo_motion, |app, on| {
        if app.config.ui.home_logo_motion == on {
            return;
        }
        app.config.ui.home_logo_motion = on;
        app.orbit_set(|o| o.set_ui_home_logo_motion(on));
        app.persist();
    });
    on!(o, on_set_custom_light, |app, on| app.set_custom_light(on));
    on!(o, on_set_follow_contrast, |app, on| app.set_follow_contrast(on));
    on!(o, on_shortcut_captured, |app, i, text, ctrl, alt, shift| app.shortcut_captured(i, &text, ctrl, alt, shift));
    on!(o, on_reset_shortcuts, |app| app.reset_shortcuts());
    on!(o, on_open_app_folder, |app| app.open_app_folder(None));
    on!(o, on_toggle_mpo, |app| app.toggle_mpo());
    on!(o, on_open_dev_folder, |app| app.open_app_folder(Some("diagnostics")));
    on!(o, on_open_hevc_store, |app| app.open_store(false));
    on!(o, on_open_av1_store, |app| app.open_store(true));
    on!(o, on_window_minimize, |app| app.ui().window().set_minimized(true));
    on!(o, on_window_maximize_toggle, |app| app.window_maximize_toggle());
    on!(o, on_window_close, |app| app.window_close());
    on!(o, on_window_resized, |app| app.window_changed());
    on!(o, on_welcome_done, |app| app.welcome_done());
    on!(o, on_edit_name, |app| app.edit_name());
    on!(o, on_startup_accept, |app| {
        #[cfg(windows)]
        let found = crate::startup::detect();
        #[cfg(not(windows))]
        let found = None;
        app.startup_answer(found);
    });
    on!(o, on_startup_decline, |app| app.startup_answer(None));
    on!(o, on_firewall_answer, |app, allow| {
        app.config.startup.firewall_asked = true;
        app.persist();
        app.orbit_set(|o| o.set_firewall_prompt(false));
        if allow {
            app.allow_firewall();
        }
    });
    on!(o, on_startup_pick, |app| {
        #[cfg(windows)]
        if let Some(p) = app.pick_startup_program() {
            app.startup_answer(Some(p));
        }
    });
    on!(o, on_startup_clear, |app| {
        app.config.startup.open_with = None;
        app.persist();
        app.publish_startup();
    });
    on!(o, on_set_check_updates, |app, on| {
        app.config.startup.check_updates = on;
        app.persist();
        app.publish_startup();
    });
    on!(o, on_update_now, |app| {
        #[cfg(windows)]
        crate::update::update_now(app);
        let _ = app;
    });
    on!(o, on_check_updates_now, |app| {
        #[cfg(windows)]
        crate::update::check_now(app);
        let _ = app;
    });
    on!(o, on_update_notes, |app| {
        #[cfg(windows)]
        crate::update::open_notes(app);
        let _ = app;
    });
    on!(o, on_update_dismiss, |app| {
        #[cfg(windows)]
        crate::update::dismiss(app);
        let _ = app;
    });
    on!(o, on_set_start_with_windows, |app, on| {
        #[cfg(windows)]
        let ok = crate::startup::set_with_windows(on);
        #[cfg(not(windows))]
        let ok = false;
        if ok {
            app.config.startup.with_windows = on;
            app.persist();
        } else {
            app.toast(tr!("Não foi possível alterar a inicialização com o Windows."));
        }
        app.publish_startup();
    });
    on!(o, on_paste_invite, |app| match clipboard_invite() {
        Some(invite) => app.orbit_set(|o| {
            o.set_join_invite(invite.into());
            o.set_join_error(SharedString::new());
            o.set_join_hint(tr!("Convite colado.").into());
        }),
        None => app.orbit_set(|o| {
            o.set_join_hint(SharedString::new());
            o.set_join_error(tr!("A área de transferência não tem um convite do Orbit (orbit://…).").into());
        }),
    });
    on!(o, on_open_bfxr, |app| {
        #[cfg(windows)]
        if std::process::Command::new("explorer").arg("https://www.bfxr.net").spawn().is_err() {
            app.banner(tr!("Não foi possível abrir o site do Bfxr."), true);
        }
        #[cfg(not(windows))]
        let _ = app;
    });
    on!(o, on_set_ui_zoom, |app, i| app.set_ui_zoom(i));
    on!(o, on_set_ui_corners, |app, i| app.set_ui_corners(i));
    on!(o, on_set_ui_font, |app, i| app.set_ui_font(i));
    on!(o, on_set_ui_motion, |app, on| {
        if app.config.ui.motion == on {
            return;
        }
        app.config.ui.motion = on;
        app.apply_theme();
    });
    on!(o, on_set_ui_logo_speed, |app, index| {
        let speed = index.clamp(0, 2) as u8;
        if app.config.ui.logo_speed == speed {
            return;
        }
        app.config.ui.logo_speed = speed;
        app.apply_theme();
    });
    on!(o, on_set_ui_logo_reverse, |app, on| {
        if app.config.ui.logo_reverse == on {
            return;
        }
        app.config.ui.logo_reverse = on;
        app.apply_theme();
    });
    on!(o, on_set_ui_event_sound, |app, index, on| {
        match index {
            0 => app.config.ui.sound_join = on,
            1 => app.config.ui.sound_leave = on,
            2 => app.config.ui.sound_share = on,
            _ => return,
        }
        app.publish_appearance();
        app.persist();
    });
    on!(o, on_preview_event_sound, |app, index| {
        #[cfg(windows)]
        if let Some(sound) = [SoundKind::Join, SoundKind::Leave, SoundKind::Share].get(index as usize) {
            crate::sounds::play(*sound, usize::from(app.config.ui.sound_level));
        }
        #[cfg(not(windows))]
        let _ = (app, index);
    });
    on!(o, on_copy_theme, |app| {
        #[cfg(windows)]
        {
            let code = crate::theme::export_code(&app.config.ui);
            let message = if crate::clipboard::set_text(&code) {
                tr!("Tema copiado.")
            } else {
                tr!("Não foi possível copiar o tema.")
            };
            app.orbit_set(|o| {
                o.set_appearance_error(SharedString::new());
                o.set_appearance_status(message.into());
            });
        }
        #[cfg(not(windows))]
        let _ = app;
    });
    on!(o, on_paste_theme, |app| {
        #[cfg(windows)]
        {
            if crate::clipboard::get_text().is_some_and(|code| crate::theme::import_code(&mut app.config.ui, &code)) {
                app.apply_theme();
                app.orbit_set(|o| {
                    o.set_appearance_error(SharedString::new());
                    o.set_appearance_status(tr!("Tema importado.").into());
                });
            } else {
                app.orbit_set(|o| {
                    o.set_appearance_status(SharedString::new());
                    o.set_appearance_error(tr!("Código de tema inválido ou incompatível.").into());
                });
            }
        }
        #[cfg(not(windows))]
        let _ = app;
    });
    on!(o, on_set_ui_sounds, |app, on| {
        app.config.ui.sounds = on;
        app.persist();
        app.sound(SoundKind::Join);
    });
    on!(o, on_set_ui_language, |app, i| app.set_language(i));
    on!(o, on_set_ui_sound_level, |app, i| {
        app.config.ui.sound_level = i.clamp(0, 2) as u8;
        app.persist();
        app.sound(SoundKind::Join);
    });
    on!(o, on_set_ui_tile_names, |app, on| {
        app.config.ui.tile_names = on;
        app.publish_appearance();
        app.persist();
    });
    o.on_room_key(|text| with_app(|app| app.room_key(&text)).unwrap_or(false));
    on!(o, on_volume_changed, |app, v| {
        if !v.is_finite() {
            return;
        }
        let v = v.clamp(0.0, 1.0);
        app.config.playback.volume = v;
        #[cfg(windows)]
        if let Some(stage) = crate::stage::stage_mut(app) {
            stage.set_volume(v);
        }
    });
    on!(o, on_toggle_fullscreen, |app| {
        let on = !app.fullscreen;
        app.set_fullscreen(on);
    });
    on!(o, on_panel_toggled, |app, visible| {
        app.config.ui.side_panel = visible;
        app.persist();
    });
    on!(o, on_set_panel_left, |app, left| {
        if app.config.ui.side_panel_left == left {
            return;
        }
        app.config.ui.side_panel_left = left;
        app.orbit_set(|o| o.set_panel_left(left));
        app.persist();
    });
    on!(o, on_diagnostics_toggled, |app, visible| {
        app.config.diagnostics.show_overlay = visible;
        if !visible {
            app.publish_diagnostics(Vec::new());
        }
    });
    on!(o, on_toggle_compact, |app| {
        let on = !app.compact;
        app.set_compact(on);
    });
    on!(o, on_allow_firewall, |app| app.allow_firewall());
    on!(o, on_confirm_accepted, |app| {
        if let Some(a) = app.pending_confirm.take() {
            app.perform(a);
        }
    });
    on!(o, on_confirm_alt_accepted, |app| {
        let Some(action) = app.pending_confirm.take() else { return };
        app.orbit_set(|o| o.set_confirm_open(false));
        #[cfg(windows)]
        crate::host::hand_over(app, matches!(action, Confirm::ExitApp));
        #[cfg(not(windows))]
        let _ = action;
    });
    on!(o, on_confirm_dismissed, |app| {
        app.pending_confirm = None;
        app.orbit_set(|o| o.set_confirm_open(false));
    });
    on!(o, on_tile_resized, |app, id, w, h| {
        #[cfg(windows)]
        crate::stage::tile_resized(app, id, w, h);
        let _ = (id, w, h);
    });

    #[cfg(windows)]
    {
        on!(o, on_run_orbit_check, |app| app.run_orbit_check());
        on!(o, on_connect_set_invite_sound, |app, enabled| {
            app.config.connect.invite_sound = enabled;
            app.persist();
            crate::connect::publish_preferences(app);
        });
        on!(o, on_connect_set_invite_hotkeys, |app, enabled| {
            app.config.connect.invite_hotkeys = enabled;
            app.persist();
            crate::connect::publish_preferences(app);
        });
        on!(o, on_connect_set_invite_popup, |app, index| {
            app.config.connect.invite_popup = index.clamp(0, 6) as u8;
            if index > 0 {
                app.config.connect.invite_position = app.config.connect.invite_popup;
            }
            app.persist();
            crate::connect::publish_preferences(app);
        });
        on!(o, on_connect_set_quiet_fullscreen, |app, enabled| {
            app.config.connect.quiet_fullscreen = enabled;
            app.persist();
            crate::connect::publish_preferences(app);
        });
        on!(o, on_connect_set_invite_size, |app, size| {
            app.config.connect.invite_size = size.clamp(0, 2) as u8;
            app.persist();
            crate::connect::publish_preferences(app);
        });
        on!(o, on_connect_set_dnd, |app, enabled| crate::connect::set_dnd(app, enabled));
        on!(o, on_connect_preview_popup, |app| crate::connect::preview_popup(app));
        on!(o, on_connect_test_contact, |app, index| crate::connect::test_contact(app, index));
        on!(o, on_request_contact, |app, id| crate::connect::request_contact(app, id));
        on!(o, on_answer_contact, |app, accept| crate::connect::answer_contact(app, accept));
        on!(o, on_connect_preview_sound, |app| {
            crate::sounds::play(SoundKind::Invite, usize::from(app.config.ui.sound_level));
        });
        on!(o, on_connect_intro_answer, |app, enable| crate::connect::intro(app, enable));
        on!(o, on_connect_enable, |app, enabled| crate::connect::enable(app, enabled));
        on!(o, on_connect_refresh, |app| crate::connect::refresh(app));
        on!(o, on_connect_open_settings, |app| crate::connect::open_settings(app));
        on!(o, on_connect_edit, |app, index| crate::connect::edit(app, index));
        on!(o, on_connect_clear_edit, |app| crate::connect::clear_edit(app));
        on!(o, on_connect_paste, |app| crate::connect::paste(app));
        on!(o, on_connect_select_adapter, |app, index| crate::connect::select_adapter(app, index));
        on!(o, on_connect_copy_code, |app| crate::connect::copy_code(app));
        on!(o, on_connect_add, |app| crate::connect::add(app));
        on!(o, on_connect_remove, |app, index| crate::connect::remove(app, index));
        on!(o, on_connect_open_panel, |app| crate::connect::open_panel(app));
        on!(o, on_connect_close_panel, |app| crate::connect::close_panel(app));
        on!(o, on_connect_send, |app, index| crate::connect::invite(app, index));
        on!(o, on_connect_answer, |app, accept| crate::connect::answer(app, accept));
        on!(o, on_create_room, |app| crate::host::create(app));
        on!(o, on_regenerate_invite, |app| crate::host::regenerate_invite(app));
        on!(o, on_toggle_share, |app| crate::share::toggle(app));
        on!(o, on_room_latency_changed, |app, index| {
            if let Some(latency) =
                usize::try_from(index).ok().and_then(|i| orbit_config::LatencyMode::ALL.get(i)).copied()
                && let Ok(gpu) = app.gpu()
                && let Some(stage) = crate::stage::stage_mut(app)
            {
                stage.set_latency(&gpu, latency);
                app.config.playback.latency = latency;
                app.persist();
                app.toast(tr!("Modo de reprodução alterado."));
            }
        });
        on!(o, on_open_stream_settings, |app| crate::share::open_settings(app));
        on!(o, on_apply_stream_settings, |app| crate::share::apply_settings(app));
        on!(o, on_toggle_watch, |app, id| crate::stage::toggle_watch(app, id));
        on!(o, on_retry_tile, |app, id| crate::stage::retry_tile(app, id));
        on!(o, on_tile_volume, |app, id, v| crate::stage::tile_volume(app, id, v));
        on!(o, on_tile_mute, |app, id| crate::stage::tile_mute(app, id));
        on!(o, on_zoom_tile, |app, id| crate::stage::zoom_tile(app, id));
        on!(o, on_watch_all, |app| crate::stage::watch_all(app));
        on!(o, on_room_escape, |app| {
            let ui = app.ui();
            let orbit = ui.global::<Orbit>();
            // Both the room FocusScope and the window fallback use this
            // same priority, so the focused control cannot change ESC.
            if orbit.get_contact_request_incoming() {
                crate::connect::answer_contact(app, false);
            } else if orbit.get_stream_settings_open() {
                app.close_stream_settings();
            } else if app.fullscreen {
                app.set_fullscreen(false);
            } else if app.compact {
                app.set_compact(false);
            } else {
                crate::stage::escape(app);
            }
        });
        on!(o, on_focus_tile, |app, id| crate::stage::focus_tile(app, id));
        on!(o, on_set_layout, |app, grid| crate::stage::set_layout(app, grid));
        on!(o, on_stop_presenter, |app, id| crate::host::stop_presenter(app, id));
        on!(o, on_lock_room, |app, on| crate::host::lock_room(app, on));
        on!(o, on_set_single_use_invite, |app, on| crate::host::single_use_invite(app, on));
        on!(o, on_set_guest_sharing, |app, on| crate::host::set_guest_sharing(app, on));
        on!(o, on_remove_participant, |app, id| crate::host::remove(app, id));
        on!(o, on_copy_invite, |app| crate::host::copy_invite(app));
        on!(o, on_answer_join, |app, req, accept| crate::host::answer_join(app, req, accept));
        on!(o, on_source_changed, |app| crate::region::source_changed(app));
        on!(o, on_pick_region, |app| crate::region::pick(app));
        on!(o, on_region_apply, |app| crate::region::apply(app));
        on!(o, on_region_cancel, |app| crate::region::cancel(app));
        on!(o, on_clear_region, |app| crate::region::clear(app));
        on!(o, on_copy_report, |app| crate::report::copy(app));
        on!(o, on_point_tile, |app, id, x, y| crate::pointer::point_tile(app, id, x, y));
        on!(o, on_allow_pointing_changed, |app, allowed| {
            app.config.ui.allow_pointing = allowed;
            app.persist();
            app.orbit_set(|o| o.set_set_allow_pointing(allowed));
            #[cfg(windows)]
            crate::share::apply_pointing(app);
        });
        on!(o, on_forget_fixed_room, |app| {
            if matches!(&app.mode, Mode::Host(h) if h.room.fixed()) {
                return;
            }
            crate::fixed_room::forget(app);
            app.orbit_set(|o| o.set_fixed_room_saved(false));
            app.toast(tr!("Sala fixa esquecida. A próxima terá um convite novo."));
        });
        on!(o, on_forget_volumes, |app| {
            app.config.playback.people_volume.clear();
            app.persist();
            app.orbit_set(|o| o.set_remembered_volumes(0));
        });
        on!(o, on_quick_room, |app| crate::host::quick(app));
        on!(o, on_close_room, |app| app.request(Confirm::CloseRoom));
        on!(o, on_join_room, |app| crate::viewer::join(app));
        on!(o, on_leave_room, |app| app.request(Confirm::CloseRoom));
    }
    #[cfg(not(windows))]
    {
        on!(o, on_create_room, |app| {
            let msg = app.not_supported();
            app.orbit_set(|o| o.set_create_error(msg.into()));
        });
        on!(o, on_join_room, |app| {
            let msg = app.not_supported();
            app.orbit_set(|o| o.set_join_error(msg.into()));
        });
        on!(o, on_leave_room, |app| app.go_home());
        on!(o, on_close_room, |app| app.go_home());
    }
}

/// The model already shows exactly these rows. Replacing a model rebuilds
/// its elements (and drops their hover state), so the once-a-second refresh
/// only swaps what changed.
pub fn same<T: Clone + PartialEq + 'static>(model: &slint::ModelRc<T>, rows: &[T]) -> bool {
    use slint::Model;
    model.row_count() == rows.len() && rows.iter().enumerate().all(|(i, r)| model.row_data(i).as_ref() == Some(r))
}

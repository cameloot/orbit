//! Hosting a room: the network room, membership, invites and host controls.
//! The host's own screen is a [`Share`]; other participants' screens are
//! watched on the [`Stage`] like any guest would.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use orbit_core::DisplayName;
use orbit_network::NetAdapter;
use orbit_session::{
    HostError, HostEvent, HostRoom, HostSettings, InternetStatus, LeaveReason, MediaRouter, PeerInfo, ViewerStat,
};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::app::{App, Mode, SoundKind, post};
use crate::forms;
use crate::share::{self, Share, ShareSink, StreamChoice};
use crate::stage::{self, Stage};
use crate::{JoinRequest, Orbit, Participant, Screen, ScreenCard, text};

// A fixed room can reuse the same certificate; the generation distinguishes
// each local lifetime even when the room ID is identical.
static HOST_GENERATION: AtomicU64 = AtomicU64::new(1);

pub struct PreparedRoom {
    pub room: HostRoom,
    generation: u64,
}

pub struct Hosting {
    generation: u64,
    pub room: HostRoom,
    pub share: Share,
    pub stage: Stage,
    host_name: DisplayName,
    adapter: NetAdapter,
    viewer_stats: Vec<ViewerStat>,
    pub roster: Vec<PeerInfo>,
    invite_expires: u64,
    /// Consecutive seconds in which every viewer struggled.
    poor_streak: u32,
    last_suggestion: Option<std::time::Instant>,
    ticks: u32,
    handover: Option<Handover>,
    /// Internet room: the invite is copied once the router answered.
    copy_when_ready: bool,
    /// People waiting to join over the internet: (request, name).
    requests: Vec<(u64, String)>,
}

impl Hosting {
    pub fn sync_contact_presence(&self, own: Option<orbit_security::ContactCode>) {
        let scope = orbit_network::connect::PrivateScope::for_adapter(&self.adapter).filter(|s| s.is_vpn());
        self.room.set_contact_scope(scope, own);
    }
}

/// Passing the room to a participant when the host leaves.
struct Handover {
    /// Candidates still to try, best first.
    queue: Vec<u32>,
    current: u32,
    since: Instant,
    /// The candidate's room answered; checking it is reachable.
    probing: bool,
    /// Close Orbit once the room has moved.
    quit_after: bool,
}

/// How long a candidate may take to open its room (and to be reached).
const HANDOVER_STEP: Duration = Duration::from_secs(10);

impl Drop for Hosting {
    fn drop(&mut self) {
        // Order matters: stop producers first, then close the room.
        self.share.shutdown();
        self.room.close();
    }
}

pub fn hosting(app: &mut App) -> Option<&mut Hosting> {
    match &mut app.mode {
        Mode::Host(h) => Some(h),
        _ => None,
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

pub fn create(app: &mut App) {
    if !matches!(app.mode, Mode::Idle) {
        app.navigate(Screen::Room);
        return;
    }
    let ui = app.ui();
    let o = ui.global::<Orbit>();
    let fail = |msg: &str| ui.global::<Orbit>().set_create_error(msg.into());

    let name = match forms::parse_display_name(&o.get_create_name()) {
        Ok(n) => n,
        Err(m) => return fail(&m),
    };
    let internet = app.config.network.internet_option && o.get_create_internet() == 1;
    let watch_only = internet && o.get_create_watch_only();
    let stream = if watch_only {
        None
    } else {
        match share::read_choice(app) {
            Ok(s) => Some(s),
            Err(m) => return fail(&m),
        }
    };
    let Some(adapter) = app.lists.selected_adapter(&ui).cloned() else {
        return fail(tr!("Escolha a rede pela qual seus amigos vão se conectar."));
    };
    if !watch_only {
        app.config.ui.auto_start = o.get_create_autostart();
    }
    app.config.network.approve_joins = o.get_create_approve();
    if !internet {
        app.config.network.fixed_room = o.get_create_fixed();
    }
    if let Err(m) = start_room(app, name, stream, adapter, internet) {
        fail(&m);
    }
}

/// "Transmitir de novo": same source (matched by stable key), network and
/// quality as last time. Falls back to the create screen if anything changed.
pub fn quick(app: &mut App) {
    if !matches!(app.mode, Mode::Idle) {
        app.navigate(Screen::Room);
        return;
    }
    let c = &app.config;
    let (Some(last), Some(name), Some(ip)) =
        (c.last_room.clone(), c.profile.display_name.clone(), c.network.bind_address)
    else {
        return app.open_create_with_notice(tr!("Escolha novamente o que compartilhar."));
    };
    let Some(source) = orbit_capture::list_sources().into_iter().find(|s| s.key == last.source_key) else {
        return app.open_create_with_notice(tr!("A tela ou janela da última vez não está disponível. Escolha outra."));
    };
    let Some(adapter) = orbit_network::list_adapters().into_iter().find(|a| a.ip == ip) else {
        return app.open_create_with_notice(tr!(
            "A rede da última vez não está conectada. Verifique a VPN e escolha a rede."
        ));
    };
    let stream = StreamChoice {
        source: source.id,
        source_key: source.key.clone(),
        source_title: source.title.clone(),
        video: forms::video_from_config(c),
        cursor: c.video.capture_cursor,
        // Per-app capture needs apps; Windows 10 sends the PC's sound.
        audio: c.audio.share_audio
            && (!orbit_audio::process_loopback_supported() || c.audio.automatic_apps || !c.audio.apps.is_empty()),
        automatic_audio: c.audio.automatic_apps,
        apps: c.audio.apps.clone(),
        excluded_apps: c.audio.excluded_apps.clone(),
        app_gains: c.audio.app_gains.clone(),
        device: c.audio.system_device.clone(),
        crop: last.crop.filter(|_| matches!(source.id, orbit_capture::SourceId::Monitor(_))),
    };
    let internet = last.internet && app.config.network.internet_option;
    if let Err(m) = start_room(app, name, Some(stream), adapter, internet) {
        app.open_create_with_notice(&m);
    }
}

fn start_room(
    app: &mut App,
    name: DisplayName,
    stream: Option<StreamChoice>,
    adapter: NetAdapter,
    internet: bool,
) -> Result<(), String> {
    app.config.profile.display_name = Some(name.clone());
    app.config.network.bind_address = Some(adapter.ip);
    if let Some(stream) = &stream {
        share::remember(app, stream, internet);
    }
    let room = open_room(app, &name, adapter.ip, internet)?;
    app.cancel_source_previews();
    let watch_only = stream.is_none();
    if watch_only {
        room.room.set_presenting_allowed(true);
        // Name, network and approval choice were set above; a sharing room
        // saves them through share::remember, a watch-only room here.
        app.persist();
    }
    let invite = install_room(app, room, name, adapter, stream);
    app.orbit_set(|o| o.set_create_error("".into()));
    if !watch_only && app.config.ui.auto_start {
        share::start(app);
    }
    if internet {
        // The invite gains the internet addresses once the router answers.
        if let Some(h) = hosting(app) {
            h.copy_when_ready = true;
        }
        app.toast(tr!("Sala criada. Preparando a entrada pela internet…"));
        return Ok(());
    }
    let copied = crate::clipboard::set_text(&invite);
    app.toast(if copied {
        tr!("Sala criada. Convite copiado: cole no chat com seus amigos (Ctrl+V).")
    } else {
        tr!("Sala criada. Copie o convite e envie para seus amigos.")
    });
    Ok(())
}

/// Opens the network room on `ip` with the configured port (retrying the
/// next few ports if it is still held by a room closed a moment ago).
pub fn open_room(
    app: &mut App,
    name: &DisplayName,
    ip: std::net::IpAddr,
    internet: bool,
) -> Result<PreparedRoom, String> {
    crate::connect::yield_room_port(app);
    let codecs = app.codec_caps().decode;
    let net = &app.config.network;
    // A handover is a new session, never an implicit reuse of the viewer's
    // saved private room. A fixed room cannot silently change its port.
    let fixed = !internet && net.fixed_room && matches!(app.mode, Mode::Idle);
    let settings = HostSettings {
        bind: SocketAddr::new(ip, net.port),
        host_name: name.clone(),
        max_viewers: net.max_viewers,
        invite_lifetime: Duration::from_secs(net.invite_lifetime.as_secs()),
        idle_timeout: Duration::from_secs(u64::from(net.connect_timeout_secs)),
        allow_presenting: net.allow_guest_sharing,
        codecs,
        internet,
        // Only rooms created as fixed on the private network.
        saved: if fixed {
            Some(Arc::new(
                crate::fixed_room::load_or_create(app)
                    .ok_or_else(|| tr!("Não foi possível carregar as credenciais da sala fixa.").to_owned())?,
            ))
        } else {
            None
        },
        approve_all: app.config.network.approve_joins,
    };
    let port = net.port;
    let generation = HOST_GENERATION.fetch_add(1, Ordering::Relaxed);
    let on_event: Arc<dyn Fn(HostEvent) + Send + Sync> =
        Arc::new(move |e: HostEvent| post(move |app| on_host_event(app, generation, e)));
    let mut attempt = 0u16;
    let retries = if fixed { 5 } else { 8 };
    let started = loop {
        let mut s = settings.clone();
        // Give a recently closed socket a brief opportunity to release the
        // configured port. For normal rooms only, try five adjacent ports.
        let offset = if fixed { 0 } else { attempt.saturating_sub(3) };
        let Some(candidate) = port.checked_add(offset) else {
            break Err(HostError::Endpoint(orbit_network::EndpointError::Bind(std::io::Error::from(
                std::io::ErrorKind::AddrInUse,
            ))));
        };
        s.bind.set_port(candidate);
        match HostRoom::start(app.rt.handle(), s, on_event.clone()) {
            Err(HostError::Endpoint(orbit_network::EndpointError::Bind(e)))
                if e.kind() == std::io::ErrorKind::AddrInUse && attempt < retries =>
            {
                if fixed || attempt < 3 {
                    std::thread::sleep(Duration::from_millis(100));
                }
                attempt += 1;
            }
            r => break r,
        }
    };
    started.map(|room| PreparedRoom { room, generation }).map_err(|e| match e {
        HostError::Endpoint(orbit_network::EndpointError::Bind(e)) => {
            tracing::warn!(error = %e, "bind failed");
            if e.kind() == std::io::ErrorKind::AddrInUse {
                tr!("A porta {} já está em uso. Altere-a em Configurações › Rede.", port)
            } else {
                tr!("Não foi possível abrir a sala nesta rede. Verifique se o adaptador ainda está conectado.").into()
            }
        }
        e => {
            tracing::warn!(error = %e, "room start failed");
            tr!("Não foi possível criar a sala.").into()
        }
    })
}

/// Makes `room` this app's room (Host mode) and shows it. Returns the invite.
pub fn install_room(
    app: &mut App,
    prepared: PreparedRoom,
    name: DisplayName,
    adapter: NetAdapter,
    stream: Option<StreamChoice>,
) -> String {
    let ui = app.ui();
    let o = ui.global::<Orbit>();
    let keep_settings = o.get_room_active() && o.get_screen() == Screen::Settings;
    let PreparedRoom { room, generation } = prepared;
    let (invite, expires) = room.invite();
    let router = MediaRouter::new();
    room.watch(router.clone());
    let subscribe = {
        // The stage lives inside `Hosting`; it reaches the room through the
        // app state rather than holding a second handle to it.
        Box::new(move |subs| {
            post(move |app| {
                if let Some(h) = hosting(app).filter(|h| h.generation == generation) {
                    h.room.set_local_subscriptions(subs);
                }
            })
        })
    };
    let mut share = Share::new(ShareSink::Host(room.media()));
    share.choice = stream;
    let stage = Stage::new(
        router,
        room.local_keyframe_fn(),
        subscribe,
        app.config.playback.volume,
        app.config.playback.latency,
        app.config.playback.balance,
    );
    let tiles = stage.tiles.clone();
    let h = Hosting {
        generation,
        room,
        share,
        stage,
        host_name: name,
        adapter,
        viewer_stats: Vec::new(),
        roster: Vec::new(),
        invite_expires: expires,
        poor_streak: 0,
        last_suggestion: None,
        ticks: 0,
        handover: None,
        copy_when_ready: false,
        requests: Vec::new(),
    };
    o.set_invite(invite.clone().into());
    o.set_invite_expiry(text::invite_expiry(expires, unix_now()).into());
    o.set_internet_status(SharedString::new());
    o.set_join_requests(ModelRc::default());
    o.set_tiles(ModelRc::from(tiles));
    o.set_stage_grid(false);
    app.mode = Mode::Host(Box::new(h));
    crate::connect::clear_pairing(app);
    let own = crate::connect::local_pair_code(app);
    if let Some(h) = hosting(app) {
        h.sync_contact_presence(own);
    }
    crate::connect::availability(app);
    refresh(app);
    app.start_tick();
    o.set_room_active(true);
    if !keep_settings {
        o.set_screen(Screen::Room);
    }
    invite
}

/// Publish and use the same authoritative snapshot, never the UI's cached
/// string. Expired temporary codes are renewed on demand.
pub fn current_invite(app: &mut App) -> Option<String> {
    let h = hosting(app)?;
    let result = h.room.invite_for_share();
    match result {
        Ok((invite, expires)) => {
            h.invite_expires = expires;
            app.orbit_set(|o| {
                o.set_invite(invite.clone().into());
                o.set_invite_expiry(text::invite_expiry(expires, unix_now()).into());
            });
            Some(invite)
        }
        Err(HostError::NotAccepting) => {
            app.toast(tr!("A sala está bloqueada para novas entradas."));
            None
        }
        Err(_) => {
            app.toast(tr!("Não foi possível preparar o convite. Tente novamente."));
            None
        }
    }
}

pub fn copy_invite(app: &mut App) {
    let Some(invite) = current_invite(app) else { return };
    if crate::clipboard::set_text(&invite) {
        app.toast(tr!("Convite copiado. Envie por mensagem privada."));
    } else {
        app.toast(tr!("Não foi possível acessar a área de transferência."));
    }
}

pub fn viewer_count(app: &mut App) -> usize {
    hosting(app).map_or(0, |h| h.room.viewer_count())
}

fn health(s: &ViewerStat) -> i32 {
    if s.loss_pct > 3.0 || s.dropped_frames > 10 || s.rtt_ms > 250 {
        2
    } else if s.lite || s.loss_pct > 0.5 || s.dropped_frames > 0 || s.rtt_ms > 100 {
        1
    } else {
        0
    }
}

/// Pushes the whole host view to the UI.
pub fn refresh(app: &mut App) {
    let addable = crate::connect::addable(app);
    let Some(h) = hosting(app) else { return };
    let allow = h.room.presenting_allowed();
    let (locked, single_use, fixed) = h.room.admission_policy();
    let viewers = h.roster.iter().filter(|p| !p.is_host).count();
    let status = if viewers == 0 {
        tr!("Sala aberta em {} · aguardando participantes", h.adapter.name)
    } else if viewers == 1 {
        tr!("1 participante na sala").to_owned()
    } else {
        tr!("{} participantes na sala", viewers)
    };
    let status = crate::room::status(&h.share, &h.stage, true, 0, status, false, allow, true);
    let mut rows = vec![Participant {
        id: 0,
        name: h.host_name.to_string().into(),
        initial: text::initial(h.host_name.as_str()).into(),
        hue: text::hue(h.host_name.as_str()),
        is_host: true,
        is_self: true,
        presenting: h.share.live(),
        contact_addable: false,
        health: -1,
        detail: "".into(),
    }];
    for p in h.roster.iter().filter(|p| !p.is_host) {
        let stat = h.viewer_stats.iter().find(|s| s.id == p.id);
        let detail = stat.map(|s| {
            let mut d = if s.internet { tr!("internet · {} ms", s.rtt_ms) } else { format!("{} ms", s.rtt_ms) };
            if let Some(r) = s.report
                && r.fps_x10 > 0
            {
                d.push_str(&format!(" · {} fps", r.fps_x10 / 10));
            }
            if s.loss_pct >= 0.1 {
                d.push_str(&tr!(" · {}% perda", text::dec1(s.loss_pct)));
            }
            d.push_str(&link_note(s));
            d
        });
        rows.push(Participant {
            id: p.id as i32,
            name: p.name.clone().into(),
            initial: text::initial(&p.name).into(),
            hue: text::hue(&p.name),
            is_host: false,
            is_self: false,
            presenting: p.presenting,
            contact_addable: addable.contains(&p.id),
            health: stat.map_or(-1, health),
            detail: detail.unwrap_or_default().into(),
        });
    }
    let screens = crate::room::screen_cards(&h.share, &h.stage);
    app.publish_participants(rows);
    app.orbit_set(|o| {
        o.set_room(status);
        o.set_room_locked(locked);
        o.set_single_use_invite(single_use);
        o.set_room_fixed(fixed);
        let idle: Vec<ScreenCard> = screens.iter().filter(|c| !c.watching).cloned().collect();
        if !crate::app::same(&o.get_idle_screens(), &idle) {
            o.set_idle_screens(ModelRc::new(VecModel::from(idle)));
        }
        if !crate::app::same(&o.get_screens(), &screens) {
            o.set_screens(ModelRc::new(VecModel::from(screens)));
        }
    });
    app.sync_tray();
}

/// How the link toward a participant is adapted right now.
fn link_note(s: &ViewerStat) -> String {
    match (s.lite, s.main_kbps) {
        (true, _) => tr!(" · leve {}", text::mbps(s.lite_kbps)),
        (false, Some(k)) => tr!(" · ajustado {}", text::mbps(k)),
        _ => String::new(),
    }
}

/// Room numbers for developer mode: the worst link and the total upload.
pub fn dev_link(app: &mut App) -> Option<crate::devmode::Link> {
    let h = hosting(app)?;
    Some(crate::devmode::Link {
        people: h.room.viewer_count() as u32,
        rtt_ms: h.viewer_stats.iter().map(|s| s.rtt_ms).max().unwrap_or(0),
        loss_pct: h.viewer_stats.iter().map(|s| s.loss_pct).fold(0.0, f32::max),
        down_mbps: h.viewer_stats.iter().map(|s| s.recv_mbps).sum(),
        up_mbps: h.viewer_stats.iter().map(|s| s.send_mbps).sum(),
    })
}

pub fn tick(app: &mut App) {
    share::tick(app);
    handover_tick(app);
    let diag = app.diagnostics_visible();
    let Some(h) = hosting(app) else { return };
    h.ticks = h.ticks.wrapping_add(1);
    if h.ticks % 5 == 0 {
        for s in &h.viewer_stats {
            tracing::info!(
                viewer = s.id,
                rtt_ms = s.rtt_ms,
                loss_pct = %format_args!("{:.1}", s.loss_pct),
                send_mbps = %format_args!("{:.2}", s.send_mbps),
                recv_mbps = %format_args!("{:.2}", s.recv_mbps),
                dropped = s.dropped_frames,
                fps = s.report.map_or(0.0, |r| f32::from(r.fps_x10) / 10.0),
                late = s.report.map_or(0, |r| r.dropped_frames),
                lite = s.lite,
                lite_kbps = s.lite_kbps,
                main_kbps = s.main_kbps.unwrap_or(0),
                delay_ms = s.delay_ms,
                watching = s.watching,
                "viewer link"
            );
        }
        h.stage.log();
    }
    // Weak links are handled automatically (light encode); suggest a lower
    // bitrate only when every viewer struggles even on the main one.
    let struggling = !h.viewer_stats.is_empty() && h.viewer_stats.iter().all(|s| !s.lite && health(s) == 2);
    h.poor_streak = if struggling && h.share.live() { h.poor_streak + 1 } else { 0 };
    let suggest = h.poor_streak >= 5 && h.last_suggestion.is_none_or(|t| t.elapsed() > Duration::from_secs(90));
    let rate = h.share.choice.as_ref().map(|c| text::mbps(c.video.bitrate.kbps())).unwrap_or_default();
    if suggest {
        h.last_suggestion = Some(std::time::Instant::now());
        app.toast(tr!(
            "A rede dos participantes não está aguentando {}. Considere reduzir em Ajustes da sua tela.",
            rate
        ));
    }
    let Some(h) = hosting(app) else { return };
    let expiry = text::invite_expiry(h.invite_expires, unix_now());
    let lines = diag.then(|| {
        let mut v = Vec::new();
        h.share.diagnostics(&mut v);
        h.stage.diagnostics(&mut v);
        for st in &h.viewer_stats {
            v.push((
                st.name.clone(),
                tr!(
                    "{} ms · {}% · {} Mbps · {} desc. · {} tela(s){}",
                    st.rtt_ms,
                    text::dec1(st.loss_pct),
                    text::dec1(st.send_mbps),
                    st.dropped_frames,
                    st.watching,
                    link_note(st)
                ),
            ));
        }
        v
    });
    app.orbit_set(|o| o.set_invite_expiry(expiry.into()));
    if let Some(lines) = lines {
        app.publish_diagnostics(lines);
    }
    refresh(app);
}

fn on_host_event(app: &mut App, generation: u64, e: HostEvent) {
    if !hosting(app).is_some_and(|h| h.generation == generation) {
        return;
    }
    // Presence changes must not initialize a video device or touch the media path.
    if let HostEvent::ContactPeers { room, peers } = e {
        if hosting(app).is_some_and(|h| h.room.room_id() == room) {
            crate::connect::room_peers(app, peers);
        }
        return;
    }
    let gpu = if matches!(&e, HostEvent::StreamStarted { .. } | HostEvent::StreamStopped { .. }) {
        app.gpu().ok()
    } else {
        None
    };
    let sounds = app.sounds();
    let Some(h) = hosting(app) else { return };
    match e {
        HostEvent::ContactPeers { .. } => unreachable!("handled above"),
        HostEvent::Roster(r) => {
            h.roster = r;
            refresh(app);
        }
        HostEvent::Joined { name, .. } => {
            sounds.play(SoundKind::Join);
            app.toast(tr!("{} entrou na sala", name));
        }
        HostEvent::Left { name, reason, .. } => {
            sounds.play(SoundKind::Leave);
            app.toast(match reason {
                LeaveReason::Left => tr!("{} saiu da sala", name),
                LeaveReason::Removed => tr!("{} foi removido", name),
                LeaveReason::ConnectionLost => tr!("{} perdeu a conexão", name),
            });
        }
        HostEvent::Stats(s) => h.viewer_stats = s,
        HostEvent::InternetAddressMoved => {
            app.toast(tr!("O roteador mudou a porta da sala. Envie o convite novo para quem ainda vai entrar."));
        }
        HostEvent::InviteChanged { .. } => {
            // Always read current state: a queued event must never display
            // an older invite if another admission rotated it again.
            let (invite, expires_unix) = h.room.invite();
            h.invite_expires = expires_unix;
            app.orbit_set(|o| {
                o.set_invite(invite.into());
                o.set_invite_expiry(text::invite_expiry(expires_unix, unix_now()).into());
            });
        }
        HostEvent::StreamStarted { stream, name, info } => {
            let new = !h.stage.screens.contains_key(&stream);
            if new {
                sounds.play(SoundKind::Share);
            }
            let shown = h.stage.screen_started(gpu.as_ref(), stream, stage::Screen { name: name.clone(), info });
            h.stage.apply();
            stage::apply_remembered_volume(app, stream, &name);
            if new {
                app.notify_stream_started(&name);
            }
            if !shown {
                app.toast(tr!("{} começou a compartilhar a tela · veja em Telas", name));
            }
            refresh(app);
        }
        HostEvent::StreamStopped { stream } => {
            h.stage.screen_stopped(gpu.as_ref(), stream);
            h.stage.apply();
            refresh(app);
        }
        HostEvent::RoomCodecs { .. } => share::codecs_changed(app),
        HostEvent::HandoverReady { from, invite } => {
            let Some(hd) = h.handover.as_mut().filter(|hd| hd.current == from && !hd.probing) else { return };
            let Ok(decoded) = orbit_security::Invite::decode(&invite) else { return next_candidate(app) };
            hd.probing = true;
            hd.since = Instant::now();
            // Everyone must be able to reach the new host: check from here
            // first (a firewall on the other PC would strand the room).
            orbit_session::probe_room(app.rt.handle(), decoded, Duration::from_secs(5), move |ok| {
                post(move |app| {
                    if hosting(app).is_some_and(|h| h.generation == generation) {
                        handover_probed(app, from, invite, ok);
                    }
                });
            });
        }
        HostEvent::HandoverFailed { from } => {
            if h.handover.as_ref().is_some_and(|hd| hd.current == from) {
                next_candidate(app);
            }
        }
        HostEvent::Internet(status) => internet_changed(app, status),
        HostEvent::JoinRequest { req, name } => {
            h.requests.push((req, name.clone()));
            publish_requests(app);
            sounds.play(SoundKind::Join);
            // The card is on screen; when Orbit is behind something else,
            // minimized or in the tray, a notification and a flashing taskbar
            // button too (never stealing focus from a game).
            if !crate::shell::in_front(&app.ui()) {
                if app.config.ui.notifications {
                    crate::shell::notify(
                        &tr!("{} quer entrar na sala", name),
                        tr!("Abra o Orbit para aceitar ou recusar."),
                    );
                }
                crate::shell::flash(&app.ui());
            }
        }
        HostEvent::Pointed { stream, from, x, y } => crate::pointer::pointed(app, stream, from, x, y),
        HostEvent::Pointing { stream, allowed } => {
            if let Some(stage) = crate::stage::stage_mut(app) {
                stage.set_pointing(stream, allowed);
            }
        }
        HostEvent::JoinRequestGone { req } => {
            h.requests.retain(|(r, _)| *r != req);
            publish_requests(app);
        }
    }
}

fn publish_requests(app: &mut App) {
    let Some(h) = hosting(app) else { return };
    let rows: Vec<JoinRequest> =
        h.requests.iter().map(|(r, n)| JoinRequest { req: *r as i32, name: n.as_str().into() }).collect();
    app.orbit_set(|o| o.set_join_requests(ModelRc::new(VecModel::from(rows))));
}

/// The host's answer to someone waiting to join over the internet.
pub fn answer_join(app: &mut App, req: i32, accept: bool) {
    let Some(h) = hosting(app) else { return };
    let Some(pos) = h.requests.iter().position(|(r, _)| *r as i32 == req) else { return };
    let (req, _) = h.requests.remove(pos);
    h.room.answer_join(req, accept);
    publish_requests(app);
}

fn internet_changed(app: &mut App, status: InternetStatus) {
    let (text, level) = match status {
        InternetStatus::Preparing => (tr!("Internet: pedindo uma porta ao roteador…").to_owned(), 1),
        InternetStatus::Ready { ipv4: true, ipv6, .. } => (
            tr!(
                "Aberta pela internet ({}). Quem entrar por ali precisa da sua aprovação.",
                if ipv6 { tr!("IPv4 e IPv6") } else { tr!("IPv4") }
            ),
            0,
        ),
        InternetStatus::Ready { ipv6_opened: true, .. } => (
            tr!("Aberta só por IPv6: entra quem também tiver IPv6 na internet, com a sua aprovação.").to_owned(),
            1,
        ),
        // Only this PC's IPv6, with nothing opened on the router: most
        // routers drop such connections, so don't call the room open.
        InternetStatus::Ready { .. } => (
            tr!(
                "O roteador não abriu nenhuma porta. O convite leva só o seu IPv6, e a maioria dos roteadores bloqueia entradas por ele: é provável que ninguém consiga entrar. Ative o UPnP no roteador, use a VPN ou peça para quem vai assistir criar a sala."
            )
            .to_owned(),
            2,
        ),
        InternetStatus::Unavailable { cgnat } => (
            if cgnat {
                tr!("Não deu para abrir pela internet: sua operadora compartilha o IP (CGNAT). Use a VPN, ou peça para quem vai assistir criar a sala.").to_owned()
            } else {
                tr!("Não deu para abrir pela internet: o roteador não abriu a porta (UPnP desligado?). Ative o UPnP no roteador, use a VPN ou peça para quem vai assistir criar a sala.").to_owned()
            },
            2,
        ),
        InternetStatus::Locked => (
            tr!("Muitas tentativas inválidas pela internet: a sala parou de aceitar entradas por ali. Quem já está continua.")
                .to_owned(),
            2,
        ),
    };
    if let InternetStatus::Ready { permanent_port, .. } = status
        && app.config.network.upnp_leftover != permanent_port
    {
        // Removed on close; remembered so a crash can't leave it open.
        app.config.network.upnp_leftover = permanent_port;
        app.persist();
    }
    app.orbit_set(|o| {
        o.set_internet_status(text.into());
        o.set_internet_level(level);
    });
    let ready = !matches!(status, InternetStatus::Preparing | InternetStatus::Locked);
    let Some(h) = hosting(app) else { return };
    if ready && std::mem::take(&mut h.copy_when_ready) {
        let Some(invite) = current_invite(app) else { return };
        let copied = crate::clipboard::set_text(&invite);
        // "Open" only when a way in exists for sure; IPv6 alone without
        // the router's say-so is the doubtful case.
        let open = matches!(
            status,
            InternetStatus::Ready { ipv4: true, .. } | InternetStatus::Ready { ipv6_opened: true, .. }
        );
        let doubtful = matches!(status, InternetStatus::Ready { .. }) && !open;
        app.toast(match (copied, open, doubtful) {
            (true, true, _) => tr!("Pronto. Convite copiado: cole no chat com seus amigos (Ctrl+V)."),
            (true, false, true) => {
                tr!("Convite copiado, mas pela internet provavelmente não vai funcionar: veja o aviso na sala.")
            }
            (true, false, false) => tr!("Convite copiado, mas só funciona pela VPN ou rede privada."),
            (false, ..) => tr!("Sala criada. Copie o convite e envie para seus amigos."),
        });
    }
}

/// Leaves the room without ending it: the participant with the best
/// connection becomes the host and everyone moves to its room.
pub fn hand_over(app: &mut App, quit_after: bool) {
    let Some(h) = hosting(app) else { return };
    if h.handover.is_some() {
        return;
    }
    let mut stats: Vec<&ViewerStat> = h.viewer_stats.iter().collect();
    stats.sort_by_key(|s| s.rtt_ms);
    let mut queue: Vec<u32> = stats.iter().map(|s| s.id).collect();
    // Participants without stats yet (just joined) come last.
    for p in &h.roster {
        if !p.is_host && !queue.contains(&p.id) {
            queue.push(p.id);
        }
    }
    queue.reverse(); // popped from the end
    h.handover = Some(Handover { queue, current: u32::MAX, since: Instant::now(), probing: false, quit_after });
    next_candidate(app);
}

fn next_candidate(app: &mut App) {
    let Some(h) = hosting(app) else { return };
    let Some(hd) = h.handover.as_mut() else { return };
    if hd.current != u32::MAX {
        h.room.cancel_handover(hd.current);
    }
    while let Some(id) = hd.queue.pop() {
        if h.room.hand_over(id) {
            hd.current = id;
            hd.since = Instant::now();
            hd.probing = false;
            let name = h.roster.iter().find(|p| p.id == id).map(|p| p.name.clone()).unwrap_or_default();
            tracing::info!(to = id, "handing the room over");
            app.toast(tr!("Passando a sala para {}…", name));
            return;
        }
    }
    // Nobody could take it: end the room as before.
    let quit = hd.quit_after;
    tracing::info!("handover failed; closing the room");
    app.go_home();
    app.banner(tr!("Não deu para passar a sala (rede ou firewall dos outros). Ela foi encerrada."), true);
    if quit {
        let _ = slint::quit_event_loop();
    }
}

fn handover_probed(app: &mut App, from: u32, invite: String, ok: bool) {
    let Some(h) = hosting(app) else { return };
    if !h.handover.as_ref().is_some_and(|hd| hd.current == from && hd.probing) {
        return;
    }
    if !ok {
        tracing::info!(to = from, "new host not reachable; trying the next participant");
        return next_candidate(app);
    }
    let quit = h.handover.as_ref().is_some_and(|hd| hd.quit_after);
    let name = h.roster.iter().find(|p| p.id == from).map(|p| p.name.clone()).unwrap_or_default();
    h.share.shutdown();
    h.room.close_moved(invite);
    tracing::info!(to = from, "room handed over");
    app.go_home();
    app.banner(&tr!("Você saiu. A sala continua com {} como anfitrião.", name), false);
    if quit {
        let _ = slint::quit_event_loop();
    }
}

/// Once per second: a candidate that does not answer in time is skipped.
fn handover_tick(app: &mut App) {
    let late = hosting(app).and_then(|h| h.handover.as_ref()).is_some_and(|hd| hd.since.elapsed() > HANDOVER_STEP);
    if late {
        next_candidate(app);
    }
}

pub fn regenerate_invite(app: &mut App) {
    let path = crate::fixed_room::path(app);
    let Some(h) = hosting(app) else { return };
    if h.room.regenerate_invite(|bytes| crate::fixed_room::save_to(path, bytes)).is_err() {
        return app.toast(tr!("Não foi possível preparar o convite. Tente novamente."));
    }
    let (invite, expires) = h.room.invite();
    h.invite_expires = expires;
    let locked = h.room.admission_policy().0;
    // Update the displayed value in the same UI action, before the queued
    // InviteChanged callback. Also replace the stale clipboard automatically.
    app.orbit_set(|o| {
        o.set_invite(invite.clone().into());
        o.set_invite_expiry(text::invite_expiry(expires, unix_now()).into());
    });
    if locked {
        app.toast(tr!("Novo convite gerado. Desbloqueie a sala antes de enviar."));
    } else if crate::clipboard::set_text(&invite) {
        app.toast(tr!("Novo convite gerado e copiado. O anterior foi invalidado."));
    } else {
        app.toast(tr!("Novo convite gerado. O anterior não serve mais para novas entradas."));
    }
}

pub fn remove(app: &mut App, id: i32) {
    if let Some(h) = hosting(app)
        && let Ok(id) = u32::try_from(id)
    {
        h.room.remove(id);
    }
}

/// Stops one participant's screen sharing (host control).
pub fn stop_presenter(app: &mut App, id: i32) {
    let Some(h) = hosting(app) else { return };
    let Ok(id) = u32::try_from(id) else { return };
    if id == 0 {
        return;
    }
    let Some(name) = h.roster.iter().find(|p| p.id == id && p.presenting).map(|p| p.name.clone()) else { return };
    h.room.stop_presenter(id);
    app.toast(tr!("Compartilhamento de {} encerrado.", name));
}

pub fn set_guest_sharing(app: &mut App, allowed: bool) {
    app.config.network.allow_guest_sharing = allowed;
    app.persist();
    if let Some(h) = hosting(app) {
        h.room.set_presenting_allowed(allowed);
    }
    app.toast(if allowed {
        tr!("Participantes podem compartilhar a tela.")
    } else {
        tr!("Só você pode compartilhar a tela.")
    });
    refresh(app);
}

pub fn lock_room(app: &mut App, locked: bool) {
    if let Some(h) = hosting(app) {
        h.room.set_admissions_locked(locked);
    }
    if locked {
        crate::connect::close_panel(app);
    }
    refresh(app);
}

pub fn single_use_invite(app: &mut App, enabled: bool) {
    if let Some(h) = hosting(app) {
        h.room.set_single_use_invites(enabled);
    }
    refresh(app);
}

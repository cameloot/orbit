//! Taking part in someone else's room: the session, the stage of watched
//! screens and (if the host allows it) sharing this participant's screen.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

static SESSION_GENERATION: AtomicU64 = AtomicU64::new(1);
use std::time::Duration;

use orbit_core::DisplayName;
use orbit_security::Invite;
use orbit_session::{
    EndReason, MediaRouter, NetStats, PeerInfo, ViewerCommandHandle, ViewerEvent, ViewerReport, ViewerSession,
    ViewerSettings,
};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::app::{App, Mode, SoundKind, post};
use crate::share::{self, Share, ShareSink};
use crate::stage::{self, Stage};
use crate::{Orbit, Participant, Screen, ScreenCard, forms, text};

pub struct Viewing {
    generation: u64,
    pub session: ViewerSession,
    commands: ViewerCommandHandle,
    pub share: Share,
    pub stage: Stage,
    pub me: Option<u32>,
    joined_once: bool,
    /// How the invite reaches the host, to explain a failed join.
    reach: text::InviteReach,
    /// A roster was received since the last (re)join: later ones are diffed
    /// for join/leave sounds.
    roster_known: bool,
    reconnecting: bool,
    /// The host lets participants share their screen.
    can_share: bool,
    pub roster: Vec<PeerInfo>,
    net: NetStats,
    ticks: u32,
    /// Room opened here because the host asked this participant to take over.
    takeover: Option<Takeover>,
    /// Joined because the room moved (handover): failures go back home.
    moved: bool,
    /// Share again once joined (this participant was sharing when the room moved).
    resume_share: bool,
}

struct Takeover {
    room: crate::host::PreparedRoom,
    invite: String,
    ip: std::net::IpAddr,
}

impl Viewing {
    pub fn can_present(&self) -> bool {
        self.joined_once && self.can_share
    }

    pub fn is_reconnecting(&self) -> bool {
        self.reconnecting
    }

    /// A handover is still a room even while joining the new host.
    pub fn in_room(&self) -> bool {
        self.joined_once || self.moved
    }
}

impl Drop for Viewing {
    fn drop(&mut self) {
        self.share.shutdown();
        self.session.leave();
    }
}

/// Room numbers for developer mode.
pub fn dev_link(app: &mut App) -> Option<crate::devmode::Link> {
    let v = viewing(app)?;
    Some(crate::devmode::Link {
        people: v.roster.len() as u32,
        rtt_ms: v.net.rtt_ms,
        loss_pct: v.net.loss_pct,
        down_mbps: v.net.recv_mbps,
        up_mbps: v.net.send_mbps,
    })
}

fn viewing(app: &mut App) -> Option<&mut Viewing> {
    match &mut app.mode {
        Mode::Viewer(v) => Some(v),
        _ => None,
    }
}

pub fn join(app: &mut App) {
    let ui = app.ui();
    let o = ui.global::<Orbit>();
    let fail = |m: &str| ui.global::<Orbit>().set_join_error(m.into());
    if !matches!(app.mode, Mode::Idle) {
        // A second click on Join must not start a second session.
        if viewing(app).is_some_and(|v| v.in_room()) {
            app.navigate(Screen::Room);
        }
        return;
    }
    let name: DisplayName = match forms::parse_display_name(&o.get_join_name()) {
        Ok(n) => n,
        Err(m) => return fail(&m),
    };
    let invite = match Invite::decode(&o.get_join_invite()) {
        Ok(i) => i,
        Err(e) => return fail(text::invite_error(&e)),
    };
    if let Err(m) = app.gpu() {
        return fail(&m);
    }
    app.config.profile.display_name = Some(name.clone());
    app.persist();
    start_session(app, invite, name, None);
    crate::connect::availability(app);
    o.set_join_error("".into());
    o.set_join_busy(true);
}

/// Connects to `invite` and makes this the app's room session. With a
/// `moved_share`, this is a handover: the stage stays up (showing
/// "reconnecting") and the participant's screen is shared again once in.
fn start_session(app: &mut App, invite: Invite, name: DisplayName, moved_share: Option<Option<share::StreamChoice>>) {
    let ui = app.ui();
    let o = ui.global::<Orbit>();
    let codecs = app.codec_caps().decode;

    let reach = text::InviteReach::of(&invite);
    let settings = ViewerSettings {
        invite,
        name,
        connect_timeout: Duration::from_secs(u64::from(app.config.network.connect_timeout_secs)),
        idle_timeout: Duration::from_secs(u64::from(app.config.network.connect_timeout_secs)),
        codecs,
    };
    let router = MediaRouter::new();
    let generation = SESSION_GENERATION.fetch_add(1, Ordering::Relaxed);
    let session = ViewerSession::start(
        app.rt.handle(),
        settings,
        router.clone(),
        Arc::new(move |e: ViewerEvent| post(move |app| on_event(app, generation, e))),
    );
    let commands = session.commands();
    let kf = commands.clone();
    let sub = commands.clone();
    let stage = Stage::new(
        router,
        Arc::new(move |s| kf.request_keyframe(s)),
        Box::new(move |subs| sub.subscribe(subs)),
        app.config.playback.volume,
        app.config.playback.latency,
        app.config.playback.balance,
    );
    let mut share = Share::new(ShareSink::Guest(session.uplink()));
    let moved = moved_share.is_some();
    let resume_share = matches!(moved_share, Some(Some(_)));
    share.choice = moved_share.flatten();
    o.set_tiles(ModelRc::from(stage.tiles.clone()));
    o.set_stage_grid(false);
    app.mode = Mode::Viewer(Box::new(Viewing {
        generation,
        session,
        commands,
        share,
        stage,
        me: None,
        joined_once: false,
        reach,
        roster_known: false,
        reconnecting: moved,
        can_share: false,
        roster: Vec::new(),
        net: NetStats::default(),
        ticks: 0,
        takeover: None,
        moved,
        resume_share,
    }));
}

/// The upload lowered the main bitrate below the configured one.
fn upload_adapted(v: &Viewing) -> bool {
    let configured = v.share.choice.as_ref().map_or(0, |c| c.video.bitrate.kbps());
    v.net.upload_kbps > 0 && v.net.upload_kbps < configured
}

pub fn refresh(app: &mut App) {
    let addable = crate::connect::addable(app);
    let Some(v) = viewing(app) else { return };
    let (level, status) = if v.reconnecting {
        (1, "Reconectando…".to_owned())
    } else if v.net.loss_pct > 3.0 || v.net.rtt_ms > 250 {
        (1, tr!("Conexão instável · {} ms · {}% perda", v.net.rtt_ms, text::dec1(v.net.loss_pct)))
    } else if v.share.live() && v.net.upload_limited {
        (1, tr!("Conectado · {} ms · seu envio está limitado ({})", v.net.rtt_ms, text::mbps(v.net.upload_kbps)))
    } else if v.share.live() && upload_adapted(v) {
        (0, tr!("Conectado · {} ms · envio ajustado a {}", v.net.rtt_ms, text::mbps(v.net.upload_kbps)))
    } else {
        (0, tr!("Conectado · {} ms", v.net.rtt_ms))
    };
    let status =
        crate::room::status(&v.share, &v.stage, false, level, status, v.reconnecting, v.can_share, v.joined_once);
    let me = v.me;
    let rows: Vec<Participant> = v
        .roster
        .iter()
        .map(|p| Participant {
            id: p.id as i32,
            name: p.name.clone().into(),
            initial: text::initial(&p.name).into(),
            hue: text::hue(&p.name),
            is_host: p.is_host,
            is_self: Some(p.id) == me,
            presenting: p.presenting,
            contact_addable: addable.contains(&p.id),
            health: -1,
            detail: "".into(),
        })
        .collect();
    let screens = crate::room::screen_cards(&v.share, &v.stage);
    app.publish_participants(rows);
    app.orbit_set(|o| {
        o.set_room(status);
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

fn on_event(app: &mut App, generation: u64, e: ViewerEvent) {
    if !viewing(app).is_some_and(|v| v.generation == generation) {
        return;
    }
    if let ViewerEvent::ContactPeers { peers, remote } = e {
        if crate::connect::local_pair_route(app).is_some_and(|(_, scope)| scope.allows(remote)) {
            crate::connect::room_peers(app, peers);
        } else {
            crate::connect::clear_pairing(app);
        }
        return;
    }
    if matches!(&e, ViewerEvent::Connecting { .. }) {
        crate::connect::clear_pairing(app);
    }
    let own_contact = crate::connect::local_pair_route(app);
    let gpu = if matches!(
        &e,
        ViewerEvent::StreamStarted { .. }
            | ViewerEvent::StreamStopped { .. }
            | ViewerEvent::Joined { resumed: true, .. }
    ) {
        app.gpu().ok()
    } else {
        None
    };
    let sounds = app.sounds();
    let Some(v) = viewing(app) else { return };
    match e {
        ViewerEvent::ContactPeers { .. } => unreachable!("handled above"),
        ViewerEvent::Connecting { attempt } => {
            if v.joined_once && attempt > 0 {
                v.reconnecting = true;
            }
        }
        ViewerEvent::Waiting => {
            app.orbit_set(|o| {
                o.set_join_error(SharedString::new());
                o.set_join_hint(tr!("Aguardando o anfitrião aceitar sua entrada…").into());
            });
            return;
        }
        ViewerEvent::Joined { participant_id, can_present, .. } => {
            v.session.set_contact_presence(own_contact);
            v.me = Some(participant_id);
            v.roster_known = false;
            if !v.joined_once {
                sounds.play(SoundKind::Join);
            }
            let resumed = v.reconnecting && v.joined_once;
            v.reconnecting = false;
            v.can_share = can_present;
            if resumed {
                v.stage.reconnected(gpu.as_ref());
            }
            if !can_present && v.share.live() {
                share::stop(app);
                refresh(app);
                return;
            }
            if !v.joined_once {
                v.joined_once = true;
                let resume = std::mem::take(&mut v.resume_share) && can_present;
                app.orbit_set(|o| {
                    o.set_join_busy(false);
                    o.set_join_hint(SharedString::new());
                    o.set_room_active(true);
                    // A handover may complete while the settings page is open.
                    if o.get_screen() != Screen::Settings {
                        o.set_screen(Screen::Room);
                    }
                });
                app.start_tick();
                if resume {
                    share::start(app);
                }
            }
        }
        ViewerEvent::Roster(r) => {
            v.stage.set_names(&r);
            // Sounds for arrivals and departures (not for the first roster
            // after joining or reconnecting).
            let change = if std::mem::replace(&mut v.roster_known, true) {
                let had = |id: u32| v.roster.iter().any(|p| p.id == id);
                let has = |id: u32| r.iter().any(|p| p.id == id);
                if r.iter().any(|p| !had(p.id)) {
                    Some(SoundKind::Join)
                } else if v.roster.iter().any(|p| !has(p.id)) {
                    Some(SoundKind::Leave)
                } else {
                    None
                }
            } else {
                None
            };
            v.roster = r;
            if let Some(s) = change {
                sounds.play(s);
            }
        }
        ViewerEvent::StreamStarted { stream, info } => {
            let new = !v.stage.screens.contains_key(&stream) && Some(stream) != v.me;
            if new {
                sounds.play(SoundKind::Share);
            }
            let name = v.roster.iter().find(|p| p.id == stream).map(|p| p.name.clone()).unwrap_or_default();
            let shown = v.stage.screen_started(gpu.as_ref(), stream, stage::Screen { name: name.clone(), info });
            v.stage.apply();
            if Some(stream) != v.me {
                stage::apply_remembered_volume(app, stream, &name);
            }
            if new {
                app.notify_stream_started(&name);
            }
            if !shown {
                app.toast(tr!("{} começou a compartilhar a tela · veja em Telas", name));
            }
        }
        ViewerEvent::StreamStopped { stream } => {
            v.stage.screen_stopped(gpu.as_ref(), stream);
            v.stage.apply();
        }
        ViewerEvent::Stats(s) => v.net = s,
        ViewerEvent::PresentDenied => {
            share::stop(app);
            app.toast(tr!("O anfitrião não permitiu o compartilhamento agora (desativado ou telas demais)."));
        }
        ViewerEvent::PresentStopped => {
            share::stop(app);
            app.toast(tr!("O anfitrião encerrou o seu compartilhamento."));
        }
        ViewerEvent::PresentPolicy { allowed } => {
            v.can_share = allowed;
            if !allowed {
                share::stop(app);
            }
            app.toast(if allowed {
                tr!("O anfitrião liberou o compartilhamento de tela.")
            } else {
                tr!("O anfitrião desativou o compartilhamento de tela.")
            });
        }
        ViewerEvent::RoomCodecs { .. } => {
            share::codecs_changed(app);
            return;
        }
        ViewerEvent::Pointed { stream, from, x, y } => {
            crate::pointer::pointed(app, stream, from, x, y);
            return;
        }
        ViewerEvent::Pointing { stream, allowed } => {
            if let Some(stage) = crate::stage::stage_mut(app) {
                stage.set_pointing(stream, allowed);
            }
            return;
        }
        ViewerEvent::HandOver { address } => return take_over(app, address),
        ViewerEvent::HandoverCancel => {
            v.takeover = None; // closes the room opened for it
            tracing::info!("handover withdrawn");
            return;
        }
        ViewerEvent::Ended(EndReason::Moved(invite)) => return moved(app, invite),
        ViewerEvent::Ended(reason) => {
            let joined = v.joined_once || v.moved;
            let (msg, error) = text::end_reason(&reason, v.reach);
            if joined {
                // The window may be in the tray: show why the room ended.
                app.show_window();
                app.go_home();
                if reason != EndReason::Left {
                    app.banner(&msg, error);
                }
            } else {
                app.mode = Mode::Idle;
                crate::connect::availability(app);
                app.orbit_set(|o| {
                    o.set_join_busy(false);
                    o.set_join_hint(SharedString::new());
                    o.set_join_error(msg.into());
                });
            }
            return;
        }
    }
    refresh(app);
}

/// The host is leaving and picked this participant: open a room on the
/// address the host reaches us at and report its invite.
fn take_over(app: &mut App, address: std::net::IpAddr) {
    let name = app.config.profile.display_name.clone();
    let opened = match &name {
        Some(n) => crate::host::open_room(app, n, address, false),
        None => Err(String::new()),
    };
    let Some(v) = viewing(app) else { return };
    match opened {
        Ok(room) => {
            let (invite, _) = room.room.invite();
            tracing::info!("room opened to take over");
            v.commands.handover_ready(invite.clone());
            v.takeover = Some(Takeover { room, invite, ip: address });
        }
        Err(e) => {
            tracing::warn!(error = %e, "could not open a room to take over");
            v.commands.handover_failed();
        }
    }
}

/// The host handed the room over and it continues at `invite`: become the
/// host (if it is the room opened here) or join it, sharing again if this
/// participant was sharing.
fn moved(app: &mut App, invite: String) {
    let Some(v) = viewing(app) else { return };
    let resume = v.share.live().then(|| v.share.choice.clone()).flatten();
    let choice = v.share.choice.clone();
    let mine = v.takeover.as_ref().is_some_and(|t| t.invite == invite);
    let takeover = if mine { v.takeover.take() } else { None };
    let name = app.config.profile.display_name.clone();
    app.mode = Mode::Idle; // leaves the old room
    let Some(name) = name else { return app.go_home() };
    if let Some(t) = takeover {
        let adapter =
            orbit_network::list_adapters().into_iter().find(|a| a.ip == t.ip).unwrap_or(orbit_network::NetAdapter {
                name: t.ip.to_string(),
                ip: t.ip,
                kind: orbit_network::AdapterKind::PrivateVpn,
            });
        crate::host::install_room(app, t.room, name, adapter, choice);
        app.sound(SoundKind::Join);
        app.toast(tr!("O anfitrião saiu: agora você é o anfitrião da sala."));
        if resume.is_some() {
            share::start(app);
        }
        return;
    }
    match Invite::decode(&invite) {
        Ok(inv) => {
            app.toast(tr!("O anfitrião saiu: reconectando à sala com o novo anfitrião…"));
            start_session(app, inv, name, Some(resume));
        }
        Err(_) => {
            app.go_home();
            app.banner(tr!("O anfitrião saiu e não foi possível continuar na sala."), true);
        }
    }
}

pub fn tick(app: &mut App) {
    share::tick(app);
    let diag = app.diagnostics_visible();
    let Some(v) = viewing(app) else { return };
    v.ticks = v.ticks.wrapping_add(1);
    if v.ticks % 5 == 0 {
        tracing::info!(
            rtt_ms = v.net.rtt_ms,
            loss_pct = v.net.loss_pct,
            recv_mbps = v.net.recv_mbps,
            send_mbps = v.net.send_mbps,
            upload_limited = v.net.upload_limited,
            "network"
        );
        v.stage.log();
    }
    let p = v.stage.focused_stats();
    v.commands.report(ViewerReport {
        fps_x10: (p.presented_fps * 10.0) as u16,
        dropped_frames: p.late_frames,
        decode_ms_x10: (p.decode_ms * 10.0) as u16,
    });
    if diag {
        let mut lines = vec![
            (tr!("Recebido").to_owned(), format!("{} Mbps", text::dec1(v.net.recv_mbps))),
            (tr!("Latência (RTT)").to_owned(), format!("{} ms", v.net.rtt_ms)),
            (tr!("Perda de pacotes").to_owned(), format!("{}%", text::dec1(v.net.loss_pct))),
        ];
        if v.share.live() {
            lines.push((
                tr!("Enviado").to_owned(),
                format!(
                    "{} Mbps{}",
                    text::dec1(v.net.send_mbps),
                    if v.net.upload_limited {
                        tr!(" · limitado a {}", text::mbps(v.net.upload_kbps))
                    } else if upload_adapted(v) {
                        tr!(" · ajustado a {}", text::mbps(v.net.upload_kbps))
                    } else {
                        String::new()
                    }
                ),
            ));
        }
        v.share.diagnostics(&mut lines);
        v.stage.diagnostics(&mut lines);
        app.publish_diagnostics(lines);
    }
    refresh(app);
}

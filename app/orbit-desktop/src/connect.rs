//! Local-only contact invitations; no social presence, no public listener,
//! no recent-room log. Personal identity and contact routes are DPAPI sealed.
use crate::{
    ConnectRow, Orbit, Screen,
    app::{App, Mode, post},
};
use orbit_network::{
    ContactPeer, NetAdapter,
    connect::{ConnectService, PairAction, PrivateScope, ReceivedInvite, ReceivedPair},
};
use orbit_security::{ContactCode, HostIdentity, MAX_CONTACTS, SavedRoom};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::{
    collections::BTreeMap,
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

const MAX_SEALED: u64 = 128 * 1024;
const PAIR_TIMEOUT: Duration = Duration::from_secs(45);

#[derive(Clone)]
struct PairPending {
    id: u32,
    code: ContactCode,
    name: String,
    token: [u8; 16],
    at: Instant,
}

impl PairPending {
    fn matches(&self, code: ContactCode, token: [u8; 16]) -> bool {
        self.code == code && self.token == token && self.at.elapsed() < PAIR_TIMEOUT
    }
}

#[derive(Clone)]
struct Contact {
    label: String,
    code: ContactCode,
}

/// An edited route may move to a new address but must keep the same
/// pinned identity. Replacing a person's identity is a new contact.
fn update_existing_contact(contact: &mut Contact, label: String, code: ContactCode) -> bool {
    if !contact.code.fingerprint.matches(&code.fingerprint) {
        return false;
    }
    *contact = Contact { label, code };
    true
}

#[derive(Default)]
pub struct State {
    shown: bool,
    loaded: bool,
    identity: Option<Arc<HostIdentity>>,
    contacts: Vec<Contact>,
    adapters: Vec<NetAdapter>,
    scopes: Vec<PrivateScope>,
    service: Option<ConnectService>,
    service_generation: u64,
    probe_generation: u64,
    probe_task: Option<tokio::task::JoinHandle<()>>,
    send_task: Option<tokio::task::JoinHandle<()>>,
    test_task: Option<tokio::task::JoinHandle<()>>,
    found: Vec<usize>,
    pending: Option<(ReceivedInvite, Instant)>,
    invite_serial: u64,
    room_peers: BTreeMap<u32, ContactCode>,
    incoming_pair: Option<PairPending>,
    outgoing_pair: Option<PairPending>,
    answering_pair: bool,
    pair_recent: Vec<(ContactCode, Instant)>,
}

fn path(app: &App, file: &str) -> Option<PathBuf> {
    app.config_dir().map(|dir| dir.join(file))
}

fn read_sealed(path: &Path) -> Result<Option<Vec<u8>>, ()> {
    match std::fs::metadata(path) {
        Ok(m) if m.len() <= MAX_SEALED => {
            let mut bytes = Vec::new();
            std::fs::File::open(path).map_err(|_| ())?.take(MAX_SEALED + 1).read_to_end(&mut bytes).map_err(|_| ())?;
            if bytes.len() as u64 > MAX_SEALED {
                return Err(());
            }
            crate::fixed_room::unprotect(&bytes).map(Some).ok_or(())
        }
        Ok(_) => Err(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(()),
    }
}

fn write_sealed(path: &Path, mut data: Vec<u8>) -> Result<(), ()> {
    let sealed = crate::fixed_room::protect(&data);
    data.fill(0);
    let sealed = sealed.ok_or(())?;
    if sealed.len() as u64 > MAX_SEALED {
        return Err(());
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, sealed).map_err(|_| ())?;
    if std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(tmp);
        return Err(());
    }
    Ok(())
}

fn valid_label(s: &str) -> bool {
    !s.trim().is_empty() && s.chars().count() <= 32 && !s.chars().any(char::is_control)
}

fn parse_contacts(data: &[u8]) -> Result<Vec<Contact>, ()> {
    let mut out: Vec<Contact> = Vec::new();
    for line in std::str::from_utf8(data).map_err(|_| ())?.lines() {
        let (label, raw) = line.split_once('\t').ok_or(())?;
        let code = ContactCode::decode(raw).ok_or(())?;
        if !valid_label(label)
            || out.len() >= MAX_CONTACTS
            || out.iter().any(|c| c.code.fingerprint.matches(&code.fingerprint))
        {
            return Err(());
        }
        out.push(Contact { label: label.to_owned(), code });
    }
    Ok(out)
}

fn load(app: &mut App) -> Result<(), ()> {
    if app.connect.loaded {
        return Ok(());
    }
    let identity_path = path(app, "connect-identity.bin").ok_or(())?;
    let contacts_path = path(app, "connect-contacts.bin").ok_or(())?;
    // Refuse to silently replace damaged identity/contact files.
    let identity = match read_sealed(&identity_path)? {
        Some(mut bytes) => {
            let saved = SavedRoom::from_bytes(&bytes);
            bytes.fill(0);
            saved.ok_or(())?
        }
        None => {
            let saved = SavedRoom::generate().ok_or(())?;
            write_sealed(&identity_path, saved.to_bytes())?;
            saved
        }
    };
    let contacts = match read_sealed(&contacts_path)? {
        Some(mut bytes) => {
            let parsed = parse_contacts(&bytes);
            bytes.fill(0);
            parsed?
        }
        None => Vec::new(),
    };
    app.connect.identity = Some(Arc::new(identity.identity));
    app.connect.contacts = contacts;
    app.connect.loaded = true;
    Ok(())
}

fn save_contacts(app: &App, contacts: &[Contact]) -> Result<(), ()> {
    let p = path(app, "connect-contacts.bin").ok_or(())?;
    let data = contacts.iter().map(|c| format!("{}\t{}\n", c.label, c.code.encode())).collect::<String>();
    write_sealed(&p, data.into_bytes())
}

fn status(app: &App, text: &str) {
    app.orbit_set(|o| o.set_connect_status(text.into()));
}

fn contact_status(app: &App, text: &str) {
    app.orbit_set(|o| o.set_connect_contact_status(text.into()));
}

fn selected(app: &App) -> Option<(usize, PrivateScope)> {
    let config = &app.config.connect;
    app.connect.adapters.iter().enumerate().find_map(|(i, a)| {
        if a.name == config.adapter_name && Some(a.ip) == config.bind_address.map(std::net::IpAddr::V4) {
            app.connect.scopes.get(i).copied().map(|scope| (i, scope))
        } else {
            None
        }
    })
}

fn row(index: usize, c: &Contact) -> ConnectRow {
    ConnectRow { index: index as i32, name: c.label.as_str().into(), detail: c.code.short_id().into() }
}

fn publish_found(app: &App) {
    let found: Vec<_> =
        app.connect.found.iter().filter_map(|i| app.connect.contacts.get(*i).map(|c| row(*i, c))).collect();
    app.orbit_set(|o| o.set_connect_found(ModelRc::new(VecModel::from(found))));
}

pub fn publish_preferences(app: &App) {
    let c = &app.config.connect;
    app.orbit_set(|o| {
        o.set_connect_invite_sound(c.invite_sound);
        o.set_connect_invite_hotkeys(c.invite_hotkeys);
        o.set_connect_invite_popup(i32::from(c.invite_popup));
        o.set_connect_invite_position(i32::from(c.invite_position));
        o.set_connect_invite_size(i32::from(c.invite_size));
        o.set_connect_dnd(c.do_not_disturb);
        o.set_connect_quiet_fullscreen(c.quiet_fullscreen);
    });
}

fn publish(app: &App) {
    publish_preferences(app);
    let adapters: Vec<SharedString> =
        app.connect.adapters.iter().map(|a| format!("{} · {}", a.name, a.ip).into()).collect();
    let contacts: Vec<_> = app.connect.contacts.iter().enumerate().map(|(i, c)| row(i, c)).collect();
    let scope = selected(app);
    let code = scope.and_then(|(_, scope)| {
        app.connect.identity.as_ref().map(|i| ContactCode { fingerprint: i.fingerprint, address: scope.local })
    });
    app.orbit_set(|o| {
        o.set_connect_enabled(app.config.connect.enabled);
        o.set_connect_adapters(ModelRc::new(VecModel::from(adapters)));
        o.set_connect_adapter(scope.map_or(-1, |(i, _)| i as i32));
        o.set_connect_contacts(ModelRc::new(VecModel::from(contacts)));
        o.set_connect_code_ready(code.is_some());
        o.set_connect_copy_status("".into());
        o.set_connect_contact_revision(o.get_connect_contact_revision().wrapping_add(1));
        let id = app
            .connect
            .identity
            .as_ref()
            .map(|i| ContactCode { fingerprint: i.fingerprint, address: std::net::Ipv4Addr::UNSPECIFIED }.short_id())
            .unwrap_or_default();
        o.set_connect_id(id.into());
        o.set_connect_ready(app.connect.service.is_some());
    });
    publish_found(app);
}

pub fn intro(app: &mut App, enable: bool) {
    app.config.connect.intro_seen = true;
    if enable {
        app.config.connect.enabled = true;
    }
    app.persist();
    app.orbit_set(|o| o.set_connect_intro(false));
    if enable {
        app.orbit_set(|o| o.set_settings_page(11));
        app.navigate(Screen::Settings);
        refresh(app);
    }
}

pub fn show(app: &mut App) {
    if app.connect.shown {
        return;
    }
    app.connect.shown = true;
    app.orbit_set(|o| o.set_connect_intro(!app.config.connect.intro_seen));
    if app.config.connect.enabled {
        refresh(app);
    }
}

pub fn hide(app: &mut App) {
    app.connect.shown = false;
    clear_pairing(app);
    stop(app);
    sync_presence(app);
    app.orbit_set(|o| o.set_connect_incoming(false));
}

fn stop(app: &mut App) {
    close_panel(app);
    app.connect.service_generation = app.connect.service_generation.wrapping_add(1);
    app.connect.service = None;
    cancel_pair_requests(app);
    if let Some(task) = app.connect.test_task.take() {
        task.abort();
    }
    crate::shell::dismiss_invite();
    clear_pending(app);
    app.orbit_set(|o| {
        o.set_connect_ready(false);
        o.set_connect_testing(false);
        o.set_connect_test_status("".into());
        o.set_connect_incoming(false);
    });
}

pub fn open_settings(app: &mut App) {
    if !app.connect.loaded {
        refresh(app);
    }
}

pub fn refresh(app: &mut App) {
    clear_pairing(app);
    // Enumerate and validate adapters only on an explicit refresh, not on the
    // 1 Hz participant/status tick.
    (app.connect.adapters, app.connect.scopes) = orbit_network::list_adapters()
        .into_iter()
        .filter_map(|a| PrivateScope::for_adapter(&a).map(|scope| (a, scope)))
        .take(16)
        .unzip();
    if load(app).is_err() {
        stop(app);
        publish(app);
        status(app, tr!("Não foi possível abrir a identidade protegida do Orbit Connect."));
        sync_presence(app);
        return;
    }
    restart(app);
    resync_presence(app);
}

fn restart(app: &mut App) {
    stop(app);
    publish(app);
    if !app.config.connect.enabled {
        status(app, tr!("Orbit Connect desativado."));
        return;
    }
    let Some((_, scope)) = selected(app) else {
        status(app, tr!("Escolha sua rede privada ou local."));
        return;
    };
    if app.connect.contacts.is_empty() && app.connect.room_peers.is_empty() {
        status(app, tr!("Adicione contatos pelo código ou pela mesma sala e VPN."));
        return;
    }
    if !app.connect.shown {
        return;
    }
    if conflicts_with_room_port(app) {
        status(app, tr!("A porta de vídeo escolhida coincide com a do Orbit Connect. A sala tem prioridade."));
        return;
    }
    let Some(identity) = app.connect.identity.clone() else { return };
    let contacts: Vec<_> = app.connect.contacts.iter().map(|c| c.code).collect();
    let pairing: Vec<_> = app.connect.room_peers.values().copied().collect();
    if !contacts.iter().chain(&pairing).any(|c| scope.allows(c.address)) {
        status(app, tr!("Nenhum contato está na rede selecionada. Atualize o código se o endereço mudou."));
        return;
    }
    let generation = app.connect.service_generation;
    let callback = Arc::new(move |invite| post(move |app| receive(app, generation, invite)));
    let pair_callback = Arc::new(move |event| post(move |app| receive_pair(app, generation, event)));
    match ConnectService::start(
        app.rt.handle(),
        scope,
        identity,
        contacts,
        pairing,
        matches!(app.mode, Mode::Idle) && !app.config.connect.do_not_disturb,
        callback,
        pair_callback,
    ) {
        Ok(service) => {
            app.connect.service = Some(service);
            status(app, tr!("Pronto para convites na rede selecionada."));
        }
        Err(_) => status(
            app,
            tr!("Não foi possível abrir Orbit Connect nesta rede. Verifique o firewall e a porta UDP 47896."),
        ),
    }
    publish(app);
}

fn conflicts_with_room_port(app: &App) -> bool {
    let port = app.config.network.port;
    (port..=port.saturating_add(5)).contains(&orbit_security::CONNECT_PORT)
}

pub fn yield_room_port(app: &mut App) {
    if conflicts_with_room_port(app) && app.connect.service.is_some() {
        stop(app);
        status(app, tr!("A porta de vídeo escolhida coincide com a do Orbit Connect. A sala tem prioridade."));
    }
}

/// Called on every room transition. A queued UI invite cannot survive
/// entry into a room, including a join in progress or a reconnect.
pub fn availability(app: &mut App) {
    if matches!(&app.mode, Mode::Idle) {
        clear_pairing(app);
    }
    if !matches!(&app.mode, Mode::Idle) || app.config.connect.do_not_disturb {
        crate::shell::dismiss_invite();
        clear_pending(app);
    }
    if let Some(service) = &app.connect.service {
        service.set_available(
            app.connect.shown
                && app.connect.pending.is_none()
                && !app.config.connect.do_not_disturb
                && matches!(app.mode, Mode::Idle),
        );
    }
}

/// Do not advertise availability or play/queue invitations in this mode.
pub fn set_dnd(app: &mut App, enabled: bool) {
    app.config.connect.do_not_disturb = enabled;
    if enabled {
        clear_pairing(app);
    }
    availability(app);
    resync_presence(app);
    app.persist();
    publish_preferences(app);
}

// ---- Room-assisted *direct* mutually pinned contact exchange ----

pub fn local_pair_code(app: &App) -> Option<ContactCode> {
    if !app.connect.shown
        || !app.config.connect.enabled
        || app.config.connect.do_not_disturb
        || conflicts_with_room_port(app)
    {
        return None;
    }
    let (_, scope) = selected(app)?;
    if !scope.is_vpn() {
        return None;
    }
    let identity = app.connect.identity.as_ref()?;
    Some(ContactCode { fingerprint: identity.fingerprint, address: scope.local })
}

pub fn local_pair_route(app: &App) -> Option<(ContactCode, PrivateScope)> {
    Some((local_pair_code(app)?, selected(app)?.1))
}

fn sync_presence(app: &mut App) {
    let code = local_pair_code(app);
    let route = local_pair_route(app);
    match &mut app.mode {
        Mode::Host(h) => h.sync_contact_presence(code),
        Mode::Viewer(v) => v.session.set_contact_presence(route),
        Mode::Idle => {}
    }
}

fn resync_presence(app: &mut App) {
    sync_presence(app);
    if matches!(app.mode, Mode::Viewer(_)) && local_pair_route(app).is_some() {
        slint::Timer::single_shot(Duration::from_millis(2100), || {
            crate::app::with_app(|app| {
                if matches!(app.mode, Mode::Viewer(_)) && local_pair_route(app).is_some() {
                    sync_presence(app);
                }
            });
        });
    }
}

fn peer_name(app: &App, id: u32) -> Option<String> {
    let roster = match &app.mode {
        Mode::Host(h) => &h.roster,
        Mode::Viewer(v) if v.me.is_some() => &v.roster,
        _ => return None,
    };
    roster.iter().find(|p| p.id == id).map(|p| p.name.clone())
}

/// Visible '+' means eligible, not yet saved, and direct TLS listener ready.
/// No allocation unless a small roster actually needs refreshing.
pub fn addable(app: &App) -> Vec<u32> {
    if local_pair_code(app).is_none() || app.connect.service.is_none() || app.connect.contacts.len() >= MAX_CONTACTS {
        return Vec::new();
    }
    app.connect
        .room_peers
        .iter()
        .filter(|(_, code)| !app.connect.contacts.iter().any(|c| c.code.fingerprint.matches(&code.fingerprint)))
        .map(|(&id, _)| id)
        .collect()
}

fn update_pair_routes(app: &mut App) {
    let contacts: Vec<_> = app.connect.contacts.iter().map(|c| c.code).collect();
    let pairing: Vec<_> = app.connect.room_peers.values().copied().collect();
    if let Some(service) = &app.connect.service {
        // Updating the TLS allowlist also revokes the ephemeral room routes.
        if service.set_routes(contacts, pairing).is_err() {
            stop(app);
        }
    } else if !pairing.is_empty() {
        restart(app);
    }
}

fn publish_pair_state(app: &App) {
    app.orbit_set(|o| {
        o.set_contact_request_incoming(app.connect.incoming_pair.is_some() && !app.connect.answering_pair);
        o.set_contact_request_name(
            app.connect.incoming_pair.as_ref().map_or(SharedString::new(), |p| p.name.as_str().into()),
        );
        o.set_contact_request_id(app.connect.outgoing_pair.as_ref().map_or(-1, |p| p.id as i32));
        o.set_contact_request_busy(app.connect.incoming_pair.is_some() || app.connect.outgoing_pair.is_some());
    });
}

fn cancel_pair_requests(app: &mut App) {
    app.connect.incoming_pair = None;
    app.connect.outgoing_pair = None;
    app.connect.answering_pair = false;
    publish_pair_state(app);
}

/// Leaving a room or reconnecting clears all capabilities and pending consent.
pub fn clear_pairing(app: &mut App) {
    let had = !app.connect.room_peers.is_empty();
    app.connect.room_peers.clear();
    app.connect.pair_recent.clear();
    cancel_pair_requests(app);
    if had {
        if app.connect.contacts.is_empty() {
            stop(app);
        } else {
            update_pair_routes(app);
        }
        crate::room::refresh(app);
    }
}

/// Route data originates in the authenticated room connection. Verify it
/// again against our selected VPN and live roster; direct TLS is still
/// required before either side can persist a contact.
pub fn room_peers(app: &mut App, peers: Vec<ContactPeer>) {
    let Some(own) = local_pair_code(app) else {
        clear_pairing(app);
        return;
    };
    let Some((_, scope)) = selected(app) else {
        clear_pairing(app);
        return;
    };
    let mut next = BTreeMap::new();
    for peer in peers.into_iter().take(9) {
        let Some(code) = ContactCode::decode(&peer.code) else { continue };
        if !scope.allows(code.address)
            || code.fingerprint.matches(&own.fingerprint)
            || peer_name(app, peer.participant_id).is_none()
            || next.values().any(|c: &ContactCode| c.fingerprint.matches(&code.fingerprint))
        {
            continue;
        }
        next.insert(peer.participant_id, code);
    }
    if next == app.connect.room_peers {
        return;
    }
    app.connect.room_peers = next;
    if app.connect.incoming_pair.as_ref().is_some_and(|p| app.connect.room_peers.get(&p.id) != Some(&p.code))
        || app.connect.outgoing_pair.as_ref().is_some_and(|p| app.connect.room_peers.get(&p.id) != Some(&p.code))
    {
        cancel_pair_requests(app);
    }
    if app.connect.room_peers.is_empty() && app.connect.contacts.is_empty() {
        stop(app);
    } else {
        update_pair_routes(app);
    }
    crate::room::refresh(app);
}

fn expire_pair(app: &mut App, token: [u8; 16], from: ContactCode) {
    if app
        .connect
        .outgoing_pair
        .as_ref()
        .is_some_and(|p| p.token == token && p.code == from && p.at.elapsed() >= PAIR_TIMEOUT)
    {
        app.connect.outgoing_pair = None;
        app.toast(tr!("A solicitação de contato expirou."));
    }
    if app
        .connect
        .incoming_pair
        .as_ref()
        .is_some_and(|p| p.token == token && p.code == from && p.at.elapsed() >= PAIR_TIMEOUT)
    {
        app.connect.incoming_pair = None;
        app.connect.answering_pair = false;
    }
    publish_pair_state(app);
}

fn pair_deadline(token: [u8; 16], code: ContactCode) {
    slint::Timer::single_shot(PAIR_TIMEOUT, move || {
        crate::app::with_app(|app| expire_pair(app, token, code));
    });
}

pub fn request_contact(app: &mut App, id: i32) {
    let Ok(id) = u32::try_from(id) else { return };
    if !addable(app).contains(&id) || app.connect.outgoing_pair.is_some() || app.connect.incoming_pair.is_some() {
        return;
    }
    let Some(code) = app.connect.room_peers.get(&id).copied() else { return };
    let Some(name) = peer_name(app, id) else { return };
    let Some(service) = &app.connect.service else { return };
    let Ok(token) = orbit_security::SessionToken::generate() else { return };
    let token = token.0;
    let client = service.client();
    app.connect.outgoing_pair = Some(PairPending { id, code, name, token, at: Instant::now() });
    publish_pair_state(app);
    pair_deadline(token, code);
    drop(app.rt.spawn(async move {
        let ok = client.send_pair(code, PairAction::Request, token).await;
        post(move |app| {
            if !app.connect.outgoing_pair.as_ref().is_some_and(|p| p.matches(code, token)) {
                return;
            }
            if ok {
                app.toast(tr!("Solicitação de contato enviada."));
            } else {
                app.connect.outgoing_pair = None;
                publish_pair_state(app);
                app.toast(tr!("Não foi possível solicitar o contato. Confira a VPN e o firewall."));
            }
        });
    }));
}

/// Persist with the existing DPAPI storage. Do not overwrite an existing
/// local alias; a new route is only saved after explicit mutual consent.
fn save_pair(app: &mut App, p: &PairPending) -> bool {
    if local_pair_code(app).is_none()
        || app.connect.room_peers.get(&p.id) != Some(&p.code)
        || peer_name(app, p.id).is_none()
    {
        return false;
    }
    let mut contacts = app.connect.contacts.clone();
    if let Some(existing) = contacts.iter_mut().find(|c| c.code.fingerprint.matches(&p.code.fingerprint)) {
        existing.code = p.code;
    } else {
        if contacts.len() >= MAX_CONTACTS || !valid_label(&p.name) {
            return false;
        }
        contacts.push(Contact { label: p.name.clone(), code: p.code });
    }
    if save_contacts(app, &contacts).is_err() {
        return false;
    }
    app.connect.contacts = contacts;
    publish(app);
    update_pair_routes(app);
    crate::room::refresh(app);
    true
}

fn receive_pair(app: &mut App, generation: u64, event: ReceivedPair) {
    let ReceivedPair { from, action, token, reply } = event;
    if reply.is_closed() {
        return;
    }
    let accepted = if generation != app.connect.service_generation || local_pair_code(app).is_none() || token == [0; 16]
    {
        false
    } else if let Some((&id, _)) = app.connect.room_peers.iter().find(|(_, code)| **code == from) {
        match action {
            PairAction::Request => {
                // Per-peer cooldown, one visible offer, bounded by the room.
                app.connect.pair_recent.retain(|(_, t)| t.elapsed() < Duration::from_secs(15));
                if app.connect.outgoing_pair.is_some()
                    || app.connect.incoming_pair.is_some()
                    || app.connect.contacts.len() >= MAX_CONTACTS
                    || app.connect.pair_recent.iter().any(|(c, _)| c.fingerprint.matches(&from.fingerprint))
                    || app.connect.pair_recent.len() >= 8
                {
                    false
                } else if let Some(name) = peer_name(app, id) {
                    app.connect.pair_recent.push((from, Instant::now()));
                    app.connect.incoming_pair = Some(PairPending { id, code: from, name, token, at: Instant::now() });
                    publish_pair_state(app);
                    pair_deadline(token, from);
                    true
                } else {
                    false
                }
            }
            PairAction::Accept | PairAction::Decline => {
                if app.connect.outgoing_pair.as_ref().is_some_and(|p| p.matches(from, token)) {
                    let p = app.connect.outgoing_pair.take().expect("checked");
                    publish_pair_state(app);
                    if action == PairAction::Decline {
                        app.toast(tr!("Solicitação de contato recusada."));
                        true
                    } else if save_pair(app, &p) {
                        app.toast(tr!("{} adicionado aos contatos.", p.name));
                        true
                    } else {
                        app.toast(tr!("Não foi possível salvar o contato."));
                        false
                    }
                } else {
                    false
                }
            }
        }
    } else {
        false
    };
    let _ = reply.send(accepted);
}

pub fn answer_contact(app: &mut App, accept: bool) {
    if app.connect.answering_pair {
        return;
    }
    let Some(p) = app.connect.incoming_pair.clone().filter(|p| p.at.elapsed() < PAIR_TIMEOUT) else { return };
    let Some(service) = &app.connect.service else {
        cancel_pair_requests(app);
        return;
    };
    let client = service.client();
    app.connect.answering_pair = true;
    publish_pair_state(app);
    drop(app.rt.spawn(async move {
        let action = if accept { PairAction::Accept } else { PairAction::Decline };
        let ok = client.send_pair(p.code, action, p.token).await;
        post(move |app| {
            if !app.connect.incoming_pair.as_ref().is_some_and(|current| current.matches(p.code, p.token)) {
                return;
            }
            app.connect.answering_pair = false;
            app.connect.incoming_pair = None;
            publish_pair_state(app);
            if !accept {
                return;
            }
            if ok && save_pair(app, &p) {
                app.toast(tr!("{} adicionado aos contatos.", p.name));
            } else {
                app.toast(tr!("Não foi possível confirmar o contato. Tente novamente."));
            }
        });
    }));
}

/// Preview is intentionally inert: never registers keys, never joins a room.
pub fn preview_popup(app: &mut App) {
    if app.connect.pending.is_some() || !matches!(app.mode, Mode::Idle) {
        return;
    }
    let ui = app.ui();
    let cfg = &app.config.connect;
    let _ = crate::shell::present_invite(crate::invite_popup::Request {
        id: 0,
        sender: tr!("Seu contato").into(),
        main: crate::shell::main_hwnd(&ui).map_or(0, |h| h.0 as isize),
        position: cfg.invite_position,
        hotkeys: cfg.invite_hotkeys,
        shortcuts: [app.config.ui.shortcuts.invite_accept.clone(), app.config.ui.shortcuts.invite_decline.clone()],
        size: cfg.invite_size,
        palette: crate::invite_popup::Palette::from_ui(&ui),
        preview: true,
        quiet_fullscreen: false,
        private: app.config.ui.hide_from_share,
    });
}

/// An explicit mutual-identity probe on the existing private scope. No
/// scanning, presence polling, public endpoints, or persistent test sockets.
pub fn test_contact(app: &mut App, index: i32) {
    if app.connect.test_task.is_some() {
        return;
    }
    let Some(contact) = usize::try_from(index).ok().and_then(|i| app.connect.contacts.get(i)) else { return };
    let Some(service) = &app.connect.service else {
        return app
            .orbit_set(|o| o.set_connect_test_status(tr!("Ative o Connect e selecione a rede primeiro.").into()));
    };
    let Some((_, scope)) = selected(app) else { return };
    if !scope.allows(contact.code.address) {
        return app.orbit_set(|o| o.set_connect_test_status(tr!("O contato está fora da rede selecionada.").into()));
    }
    let code = contact.code;
    let label = contact.label.clone();
    let client = service.client();
    let generation = app.connect.service_generation;
    app.orbit_set(|o| {
        o.set_connect_testing(true);
        o.set_connect_test_status(tr!("Verificando {}…", label).into());
    });
    app.connect.test_task = Some(app.rt.spawn(async move {
        let start = Instant::now();
        let available = client.probe(code).await;
        let elapsed = start.elapsed().as_millis();
        post(move |app| {
            if app.connect.service_generation != generation {
                return;
            }
            app.connect.test_task = None;
            app.orbit_set(|o| {
                o.set_connect_testing(false);
                o.set_connect_test_status(
                    if available {
                        tr!("{}: disponível · conexão autenticada em {} ms.", label, elapsed)
                    } else {
                        tr!(
                            "{}: indisponível. Verifique a rede, ambos os IDs, o firewall e se o contato está livre.",
                            label
                        )
                    }
                    .into(),
                );
            });
        });
    }));
}

pub fn enable(app: &mut App, enabled: bool) {
    app.config.connect.enabled = enabled;
    app.persist();
    if enabled {
        refresh(app);
    } else {
        clear_pairing(app);
        stop(app);
        sync_presence(app);
        publish(app);
        status(app, tr!("Orbit Connect desativado."));
    }
}

pub fn select_adapter(app: &mut App, index: i32) {
    let Some(adapter) = usize::try_from(index).ok().and_then(|i| app.connect.adapters.get(i)) else { return };
    let IpAddr::V4(ip) = adapter.ip else { return };
    let name = adapter.name.clone();
    clear_pairing(app);
    app.config.connect.adapter_name = name;
    app.config.connect.bind_address = Some(ip);
    app.persist();
    restart(app);
    resync_presence(app);
}

use std::net::IpAddr;

pub fn copy_code(app: &mut App) {
    let Some((_, scope)) = selected(app) else { return };
    let Some(identity) = app.connect.identity.as_ref() else { return };
    let code = ContactCode { fingerprint: identity.fingerprint, address: scope.local }.encode();
    if crate::clipboard::set_text(&code) {
        app.orbit_set(|o| o.set_connect_copy_status(tr!("Código de contato copiado.").into()));
    } else {
        app.orbit_set(|o| o.set_connect_copy_status(tr!("Não foi possível copiar o código.").into()));
    }
}

pub fn clear_edit(app: &App) {
    app.orbit_set(|o| {
        o.set_connect_editing(-1);
        o.set_connect_label("".into());
        o.set_connect_input("".into());
        o.set_connect_contact_status("".into());
    });
}

pub fn edit(app: &App, index: i32) {
    let Some(contact) = usize::try_from(index).ok().and_then(|i| app.connect.contacts.get(i)) else { return };
    app.orbit_set(|o| {
        o.set_connect_editing(index);
        o.set_connect_label(contact.label.as_str().into());
        o.set_connect_input(contact.code.encode().into());
        o.set_connect_contact_status("".into());
    });
}

pub fn paste(app: &App) {
    let Some(code) = crate::clipboard::get_text().and_then(|text| ContactCode::decode(&text)) else {
        return contact_status(app, tr!("A área de transferência não contém um código completo válido."));
    };
    app.orbit_set(|o| {
        o.set_connect_input(code.encode().into());
        o.set_connect_contact_status("".into());
    });
}

pub fn add(app: &mut App) {
    if !app.connect.loaded && load(app).is_err() {
        return contact_status(app, tr!("Não foi possível abrir a identidade protegida do Orbit Connect."));
    }
    let ui = app.ui();
    let o = ui.global::<Orbit>();
    let name = o.get_connect_label().trim().to_owned();
    let value = o.get_connect_input().to_string();
    let editing = o.get_connect_editing();
    if !valid_label(&name) {
        return contact_status(app, tr!("Use um nome de até 32 caracteres."));
    }
    let Some(code) = ContactCode::decode(&value) else {
        return contact_status(app, tr!("Cole o código completo do contato, não apenas o ID curto."));
    };
    if app.connect.identity.as_ref().is_some_and(|i| i.fingerprint.matches(&code.fingerprint)) {
        return contact_status(app, tr!("Você não pode cadastrar seu próprio ID."));
    }
    let mut contacts = app.connect.contacts.clone();
    if let Ok(index) = usize::try_from(editing) {
        let Some(c) = contacts.get_mut(index) else {
            clear_edit(app);
            return contact_status(app, tr!("O contato não está mais disponível. Tente novamente."));
        };
        // Never silently replace a trusted identity (for example if a
        // different person's code was pasted while renaming a contact).
        if !update_existing_contact(c, name, code) {
            return contact_status(app, tr!("Este código pertence a outro ID. Adicione um novo contato."));
        }
    } else if let Some(c) = contacts.iter_mut().find(|c| c.code.fingerprint.matches(&code.fingerprint)) {
        *c = Contact { label: name, code };
    } else {
        if contacts.len() >= MAX_CONTACTS {
            return contact_status(app, tr!("Você pode cadastrar até 32 contatos."));
        }
        contacts.push(Contact { label: name, code });
    }
    if save_contacts(app, &contacts).is_err() {
        return contact_status(app, tr!("Não foi possível salvar os contatos protegidos."));
    }
    // Renaming alone does not change the authenticated contact allowlist.
    let routes_changed = app.connect.contacts.iter().map(|c| c.code).ne(contacts.iter().map(|c| c.code));
    app.connect.contacts = contacts;
    clear_edit(app);
    if routes_changed {
        restart(app);
    } else {
        publish(app);
    }
    contact_status(app, tr!("Contato salvo."));
}

pub fn remove(app: &mut App, index: i32) {
    let Ok(i) = usize::try_from(index) else { return };
    if i >= app.connect.contacts.len() {
        return;
    }
    let mut contacts = app.connect.contacts.clone();
    let _ = contacts.remove(i);
    if save_contacts(app, &contacts).is_err() {
        return contact_status(app, tr!("Não foi possível salvar os contatos protegidos."));
    }
    app.connect.contacts = contacts;
    clear_edit(app);
    restart(app);
    contact_status(app, tr!("Contato removido."));
}

pub fn close_panel(app: &mut App) {
    app.connect.probe_generation = app.connect.probe_generation.wrapping_add(1);
    if let Some(task) = app.connect.probe_task.take() {
        task.abort();
    }
    if let Some(task) = app.connect.send_task.take() {
        task.abort();
    }
    app.connect.found.clear();
    app.orbit_set(|o| {
        o.set_connect_panel(false);
        o.set_connect_busy(false);
        o.set_connect_sending(false);
        o.set_connect_found(ModelRc::default());
    });
}

pub fn open_panel(app: &mut App) {
    if !matches!(app.mode, Mode::Host(_)) {
        return;
    }
    close_panel(app);
    app.orbit_set(|o| {
        o.set_connect_panel(true);
        o.set_connect_panel_status("".into());
    });
    if !app.config.connect.enabled {
        return app.orbit_set(|o| {
            o.set_connect_panel_status(tr!("Ative Orbit Connect em Configurações › Orbit Connect › ID.").into())
        });
    }
    let Some(service) = &app.connect.service else {
        return app.orbit_set(|o| {
            o.set_connect_panel_status(tr!("Escolha a rede e cadastre contatos nas configurações.").into())
        });
    };
    let Some((_, scope)) = selected(app) else { return };
    let Mode::Host(host) = &app.mode else { return };
    let (invite, _) = host.room.invite();
    if !orbit_security::Invite::decode(&invite).is_ok_and(|i| i.addrs.iter().any(|a| a.ip() == IpAddr::V4(scope.local)))
    {
        return app.orbit_set(|o| {
            o.set_connect_panel_status(tr!("A sala deve usar a mesma rede autorizada no Orbit Connect.").into())
        });
    }
    let client = service.client();
    let contacts: Vec<_> = app
        .connect
        .contacts
        .iter()
        .enumerate()
        .filter(|(_, c)| scope.allows(c.code.address))
        .map(|(i, c)| (i, c.code))
        .collect();
    let generation = app.connect.probe_generation;
    app.orbit_set(|o| o.set_connect_busy(true));
    // Four tiny short-lived TLS connections at most, only while panel is open.
    app.connect.probe_task = Some(app.rt.spawn(async move {
        for chunk in contacts.chunks(4) {
            let mut probes = tokio::task::JoinSet::new();
            for &(index, code) in chunk {
                let client = client.clone();
                probes.spawn(async move { (index, client.probe(code).await) });
            }
            while let Some(result) = probes.join_next().await {
                if let Ok((index, true)) = result {
                    post(move |app| {
                        if app.connect.probe_generation == generation && !app.connect.found.contains(&index) {
                            app.connect.found.push(index);
                            app.connect.found.sort_unstable();
                            publish_found(app);
                        }
                    });
                }
            }
        }
        post(move |app| {
            if app.connect.probe_generation == generation {
                app.connect.probe_task = None;
                let empty = app.connect.found.is_empty();
                app.orbit_set(|o| {
                    o.set_connect_busy(false);
                    if empty {
                        o.set_connect_panel_status(tr!("Nenhum contato disponível na rede selecionada.").into());
                    }
                });
            }
        });
    }));
}

pub fn invite(app: &mut App, index: i32) {
    if app.connect.send_task.is_some() {
        return;
    }
    let Some(invite) = crate::host::current_invite(app) else { return };
    let Ok(i) = usize::try_from(index) else { return };
    if !app.connect.found.contains(&i) {
        return;
    }
    let Some(service) = &app.connect.service else { return };
    let Some(contact) = app.connect.contacts.get(i) else { return };
    let client = service.client();
    let code = contact.code;
    let generation = app.connect.probe_generation;
    app.orbit_set(|o| o.set_connect_sending(true));
    app.connect.send_task = Some(app.rt.spawn(async move {
        let ok = client.send_invite(code, &invite).await;
        post(move |app| {
            if app.connect.probe_generation == generation {
                app.connect.send_task = None;
                let changed = crate::host::hosting(app).is_some_and(|h| h.room.invite().0 != invite);
                app.orbit_set(|o| {
                    o.set_connect_sending(false);
                    o.set_connect_panel_status(
                        if ok && changed {
                            tr!("O código mudou após o envio. Se o contato não entrar, envie novamente.")
                        } else if ok {
                            tr!("Convite enviado. Aguarde a pessoa aceitar.")
                        } else {
                            tr!("O contato não está mais disponível. Tente novamente.")
                        }
                        .into(),
                    );
                });
            }
        });
    }));
}

fn clear_pending(app: &mut App) {
    if app.connect.pending.take().is_some() {
        crate::shell::dismiss_invite();
        app.orbit_set(|o| {
            o.set_connect_incoming(false);
            o.set_connect_sender("".into());
            o.set_connect_accept_hotkey(false);
            o.set_connect_decline_hotkey(false);
        });
    }
}

fn receive(app: &mut App, generation: u64, invite: ReceivedInvite) {
    if generation != app.connect.service_generation
        || !app.connect.shown
        || !matches!(app.mode, Mode::Idle)
        || app.connect.pending.is_some()
        || app.config.connect.do_not_disturb
    {
        return;
    }
    let Some(contact) = app.connect.contacts.iter().find(|c| c.code.fingerprint.matches(&invite.from)) else { return };
    let label = contact.label.clone();
    app.connect.invite_serial = app.connect.invite_serial.wrapping_add(1);
    let id = app.connect.invite_serial;
    app.connect.pending = Some((invite, Instant::now()));
    if let Some(service) = &app.connect.service {
        service.set_available(false);
    }
    let ui = app.ui();
    let in_front = crate::shell::in_front(&ui);
    // The in-app dialog is already visible whenever the main window is open.
    // Merely losing focus (another app or monitor) must not spawn a duplicate.
    let desktop_popup = !ui.window().is_visible() || ui.window().is_minimized();
    let prefs = &app.config.connect;
    let bits = crate::shell::present_invite(crate::invite_popup::Request {
        id,
        sender: label.clone(),
        main: crate::shell::main_hwnd(&ui).map_or(0, |h| h.0 as isize),
        position: if desktop_popup && app.config.ui.notifications { prefs.invite_popup } else { 0 },
        hotkeys: prefs.invite_hotkeys,
        shortcuts: [app.config.ui.shortcuts.invite_accept.clone(), app.config.ui.shortcuts.invite_decline.clone()],
        size: prefs.invite_size,
        palette: crate::invite_popup::Palette::from_ui(&ui),
        preview: false,
        quiet_fullscreen: prefs.quiet_fullscreen,
        private: app.config.ui.hide_from_share,
    });
    app.orbit_set(|o| {
        o.set_connect_sender(label.as_str().into());
        o.set_connect_accept_hotkey(bits & 1 != 0);
        o.set_connect_decline_hotkey(bits & 2 != 0);
        o.set_connect_incoming(true);
    });
    if prefs.invite_sound {
        app.sound(crate::app::SoundKind::Invite);
    }
    if !in_front && app.config.ui.notifications {
        crate::shell::flash(&ui);
    }
    slint::Timer::single_shot(Duration::from_secs(60), move || {
        crate::app::with_app(|app| {
            if app.connect.service_generation == generation
                && app.connect.invite_serial == id
                && app.connect.pending.is_some()
            {
                answer(app, false);
            }
        });
    });
}

/// Native buttons and global shortcuts are tied to exactly the displayed offer.
pub fn answer_serial(app: &mut App, id: u64, accept: bool) {
    if app.connect.invite_serial == id && app.connect.pending.is_some() {
        answer(app, accept);
    }
}

pub fn answer(app: &mut App, accept: bool) {
    let Some((invite, at)) = app.connect.pending.take() else { return };
    crate::shell::dismiss_invite();
    app.orbit_set(|o| {
        o.set_connect_incoming(false);
        o.set_connect_sender("".into());
        o.set_connect_accept_hotkey(false);
        o.set_connect_decline_hotkey(false);
    });
    if !accept || !matches!(app.mode, Mode::Idle) || at.elapsed() >= Duration::from_secs(60) {
        availability(app);
        return;
    }
    // Explicit accept is allowed to restore Orbit, unlike merely receiving an invite.
    app.show_window();
    app.navigate(Screen::JoinRoom);
    app.orbit_set(|o| o.set_join_invite(invite.invite.into()));
    if app.config.profile.display_name.is_some() {
        crate::viewer::join(app);
    }
    availability(app);
}

#[cfg(test)]
mod tests {
    #[test]
    fn contact_consent_is_bound_to_peer_nonce_and_expiry() {
        let code = ContactCode {
            fingerprint: orbit_security::Fingerprint([3; 32]),
            address: std::net::Ipv4Addr::new(26, 1, 2, 3),
        };
        let mut p = PairPending { id: 1, code, name: "Peer".into(), token: [7; 16], at: Instant::now() };
        assert!(p.matches(code, [7; 16]));
        assert!(!p.matches(code, [8; 16]));
        assert!(!p.matches(ContactCode { address: std::net::Ipv4Addr::new(26, 1, 2, 4), ..code }, [7; 16]));
        p.at -= PAIR_TIMEOUT;
        assert!(!p.matches(code, [7; 16]));
    }

    use super::*;
    #[test]
    fn contact_edit_keeps_the_pinned_identity() {
        let old =
            ContactCode { fingerprint: orbit_security::Fingerprint([1; 32]), address: "26.1.2.3".parse().unwrap() };
        let new_route = ContactCode { address: "26.1.2.4".parse().unwrap(), ..old };
        let other_id = ContactCode { fingerprint: orbit_security::Fingerprint([2; 32]), ..new_route };
        let mut contact = Contact { label: "Friend".into(), code: old };
        assert!(update_existing_contact(&mut contact, "Renamed".into(), new_route));
        assert_eq!(contact.code, new_route);
        assert_eq!(contact.label, "Renamed");
        assert!(!update_existing_contact(&mut contact, "Impostor".into(), other_id));
        assert_eq!(contact.code, new_route);
        assert_eq!(contact.label, "Renamed");
    }

    #[test]
    fn contact_storage_rejects_corruption_duplicates_and_controls() {
        let code =
            ContactCode { fingerprint: orbit_security::Fingerprint([1; 32]), address: "26.1.2.3".parse().unwrap() };
        let entry = format!("Amigos\t{}\n", code.encode());
        assert_eq!(parse_contacts(entry.as_bytes()).unwrap().len(), 1);
        assert!(parse_contacts(format!("{entry}{entry}").as_bytes()).is_err());
        assert!(parse_contacts(b"broken").is_err());
        assert!(!valid_label("bad\tname"));
    }
}

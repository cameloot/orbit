//! The host side of a room: admission, membership and the media relay.
//!
//! Every participant (the host included) may share one screen. A screen's
//! id is its presenter's participant id (0 = host). Presenters upload once to
//! the host; the host forwards each screen only to the participants that
//! subscribed to it, choosing per participant between the main and the light
//! encode (link quality and the participant's own choice). The host asks each
//! presenter for exactly the encodes somebody needs, so nothing is encoded or
//! uploaded for nobody.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use bytes::Bytes;
use orbit_core::{Demand, DisplayName, EncodedAudioPacket, EncodedVideoFrame, StreamInfo, Tier};
use orbit_network::{
    ClientMessage, CloseCode, HostMessage, MAX_INVITE_LEN, MAX_STREAMS, MAX_SUBSCRIPTIONS, PROTOCOL_VERSION, PeerInfo,
    RejectReason, Subscription, TransportTuning, ViewerReport, decode_audio_datagram, encode_audio_datagram,
    read_message, read_video_frame_tracked, restamp_audio_datagram, stream_info_valid, write_message,
};
use orbit_security::{
    AUTH_TAG_LEN, AdmissionLimiter, EXPORTER_LABEL, HostIdentity, Invite, RoomId, RoomSecret, SessionToken,
    verify_auth_tag,
};
use tokio::runtime::Handle;
use tokio::sync::mpsc;
use tokio::time::timeout;

use crate::link::{LITE_MAX_KBPS, LITE_MIN_KBPS, Link};
use crate::reorder::{Reorder, Step};
use crate::router::{Delivery, MediaRouter};
use crate::sender::{Flow, Outgoing, lock_link, run_sender};
use crate::{EventSink, unix_now};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(8);
const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
/// Frames queued between the relay and a viewer's sender task.
const VIDEO_QUEUE: usize = 12;
/// Departed viewers may resume their identity within this window.
const RESUME_WINDOW: Duration = Duration::from_secs(120);
const BAN_DURATION: Duration = Duration::from_secs(24 * 3600);
const CONTROL_QUEUE: usize = 64;
const HOST_ID: u32 = 0;
/// Light-encode budget for a screen someone watches as a small tile.
const TILE_KBPS: u32 = 4000;
/// Keyframe requests toward one presenter encode are spaced at least this far.
const KEYFRAME_REQUEST_GAP: Duration = Duration::from_millis(250);
const PRESENT_GAP: Duration = Duration::from_millis(800);
const UPLOAD_REORDER_TICK: Duration = Duration::from_millis(20);

#[derive(Debug, thiserror::Error)]
pub enum HostError {
    #[error("could not create room credentials")]
    Credentials,
    #[error(transparent)]
    Endpoint(#[from] orbit_network::EndpointError),
}

#[derive(Debug, Clone)]
pub struct HostSettings {
    pub bind: SocketAddr,
    pub host_name: DisplayName,
    pub max_viewers: u8,
    pub invite_lifetime: Duration,
    pub idle_timeout: Duration,
    /// Whether participants may share their own screen.
    pub allow_presenting: bool,
    /// The host's own PC decodes HEVC (it watches other screens too).
    pub hevc: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaveReason {
    Left,
    Removed,
    ConnectionLost,
}

#[derive(Debug, Clone)]
pub struct ViewerStat {
    pub id: u32,
    pub name: String,
    pub rtt_ms: u32,
    pub loss_pct: f32,
    pub send_mbps: f32,
    /// Frames dropped for this viewer during the last interval (congestion).
    pub dropped_frames: u64,
    pub report: Option<ViewerReport>,
    /// The link cannot carry the main encodes: everything goes light.
    pub lite: bool,
    pub lite_kbps: u32,
    /// Main bitrate this link carries, when lowered below the configured one.
    pub main_kbps: Option<u32>,
    /// Average time for a frame to be fully acknowledged (ms).
    pub delay_ms: u32,
    /// Screens this participant receives.
    pub watching: usize,
}

#[derive(Debug, Clone)]
pub enum HostEvent {
    Roster(Vec<PeerInfo>),
    Joined {
        id: u32,
        name: String,
    },
    Left {
        id: u32,
        name: String,
        reason: LeaveReason,
    },
    Stats(Vec<ViewerStat>),
    InviteChanged {
        invite: String,
        expires_unix: u64,
    },
    /// A participant's screen became available (never the host's own).
    StreamStarted {
        stream: u32,
        name: String,
        info: StreamInfo,
    },
    StreamStopped {
        stream: u32,
    },
    /// Whether every participant decodes HEVC changed.
    RoomCodecs {
        hevc: bool,
    },
    /// A participant asked to take over opened its room (handover).
    HandoverReady {
        from: u32,
        invite: String,
    },
    /// A participant asked to take over could not.
    HandoverFailed {
        from: u32,
    },
}

/// A shared screen.
struct StreamEntry {
    info: StreamInfo,
    /// The presenter can only upload the light encode right now.
    lite_only: bool,
    /// Last demand sent to a remote presenter.
    demand_sent: Option<Demand>,
    keyframe_asked: [Option<Instant>; 2],
}

struct Viewer {
    name: DisplayName,
    token: SessionToken,
    ip: IpAddr,
    secret_epoch: usize,
    conn: quinn::Connection,
    control: mpsc::Sender<HostMessage>,
    video: mpsc::Sender<Outgoing>,
    link: Arc<Mutex<Link>>,
    flow: Arc<Flow>,
    /// Mirrors the link's tier.
    lite: bool,
    subs: HashMap<u32, Subscription>,
    /// Screens waiting for a keyframe before frames may flow again.
    waiting: HashSet<u32>,
    presenting: bool,
    present_at: Option<Instant>,
    /// Decodes HEVC in hardware.
    hevc: bool,
    dropped_total: Arc<AtomicUsize>,
    report: Option<ViewerReport>,
    last_tx_bytes: u64,
    last_lost: u64,
    last_sent: u64,
    last_dropped: usize,
}

/// The host's own player (screens of other participants shown locally).
struct LocalWatch {
    router: Arc<MediaRouter>,
    subs: HashMap<u32, Subscription>,
    waiting: HashSet<u32>,
}

struct Departed {
    id: u32,
    secret_epoch: usize,
    at: Instant,
}

struct HostState {
    /// Index = secret epoch. Only the last one admits new viewers.
    secrets: Vec<RoomSecret>,
    invite: String,
    invite_expires_unix: u64,
    next_id: u32,
    viewers: BTreeMap<u32, Viewer>,
    departed: HashMap<[u8; 16], Departed>,
    removed_tokens: HashSet<[u8; 16]>,
    limiter: AdmissionLimiter,
    streams: BTreeMap<u32, StreamEntry>,
    local: Option<LocalWatch>,
    allow_presenting: bool,
    /// Last announced room-wide HEVC capability.
    room_hevc: bool,
    closed: bool,
}

struct Shared {
    settings: HostSettings,
    room_id: RoomId,
    identity: HostIdentity,
    local_addr: SocketAddr,
    state: Mutex<HostState>,
    /// Keyframe requests for the host's own encodes, by `Tier::index()`.
    keyframe_wanted: [AtomicBool; 2],
    on_event: EventSink<HostEvent>,
    endpoint: quinn::Endpoint,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, HostState> {
        // A panic while holding the lock leaves consistent-enough state for
        // shutdown; never propagate poisoning into the media path.
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn roster(&self, st: &HostState) -> Vec<PeerInfo> {
        let mut v = vec![PeerInfo {
            id: HOST_ID,
            name: self.settings.host_name.to_string(),
            is_host: true,
            presenting: st.streams.contains_key(&HOST_ID),
        }];
        v.extend(st.viewers.iter().map(|(id, w)| PeerInfo {
            id: *id,
            name: w.name.to_string(),
            is_host: false,
            presenting: w.presenting,
        }));
        v
    }

    fn broadcast_roster(&self, st: &HostState) {
        let roster = self.roster(st);
        for v in st.viewers.values() {
            let _ = v.control.try_send(HostMessage::Roster(roster.clone()));
        }
        (self.on_event)(HostEvent::Roster(roster));
    }

    fn make_invite(&self, secret: &RoomSecret, expires_unix: u64) -> String {
        Invite {
            addr: self.local_addr,
            room_id: self.room_id,
            fingerprint: self.identity.fingerprint,
            secret: secret.clone(),
            expires_unix,
        }
        .encode()
    }

    fn name_of(&self, st: &HostState, id: u32) -> String {
        if id == HOST_ID {
            self.settings.host_name.to_string()
        } else {
            st.viewers.get(&id).map(|v| v.name.to_string()).unwrap_or_default()
        }
    }

    /// Recomputes whether everyone decodes HEVC; tells everyone on change.
    fn update_codecs(&self, st: &mut HostState) {
        let hevc = self.settings.hevc && st.viewers.values().all(|v| v.hevc);
        if hevc == st.room_hevc {
            return;
        }
        st.room_hevc = hevc;
        for v in st.viewers.values() {
            let _ = v.control.try_send(HostMessage::RoomCodecs { hevc });
        }
        tracing::info!(hevc, "room codecs changed");
        (self.on_event)(HostEvent::RoomCodecs { hevc });
    }

    /// Asks a screen's source for a keyframe of one encode.
    fn request_keyframe(&self, st: &mut HostState, stream: u32, tier: Tier) {
        if stream == HOST_ID {
            self.keyframe_wanted[tier.index()].store(true, Ordering::Relaxed);
            return;
        }
        let Some(s) = st.streams.get_mut(&stream) else { return };
        let asked = &mut s.keyframe_asked[tier.index()];
        if asked.is_some_and(|t| t.elapsed() < KEYFRAME_REQUEST_GAP) {
            return;
        }
        *asked = Some(Instant::now());
        if let Some(p) = st.viewers.get(&stream) {
            let _ = p.control.try_send(HostMessage::KeyframeRequest { lite: tier == Tier::Lite });
        }
    }

    /// Announces a new or restarted screen to everyone but its presenter.
    fn announce_stream(&self, st: &mut HostState, stream: u32, info: StreamInfo) {
        let fresh = !st.streams.contains_key(&stream);
        let entry = st.streams.entry(stream).or_insert(StreamEntry {
            info,
            lite_only: false,
            demand_sent: None,
            keyframe_asked: [None, None],
        });
        entry.info = info;
        for (id, v) in st.viewers.iter_mut() {
            if *id == stream {
                continue;
            }
            let _ = v.control.try_send(HostMessage::StreamStarted { stream, info });
            // A restarted screen begins with a keyframe for everyone watching.
            if v.subs.contains_key(&stream) {
                v.waiting.insert(stream);
            }
        }
        if let Some(l) = st.local.as_mut()
            && l.subs.contains_key(&stream)
        {
            l.waiting.insert(stream);
        }
        if stream != HOST_ID {
            let name = self.name_of(st, stream);
            (self.on_event)(HostEvent::StreamStarted { stream, name, info });
        }
        if fresh {
            self.broadcast_roster(st);
        }
        self.update_demand(st, stream, true);
    }

    fn end_stream(&self, st: &mut HostState, stream: u32) {
        if st.streams.remove(&stream).is_none() {
            return;
        }
        for (id, v) in st.viewers.iter_mut() {
            v.subs.remove(&stream);
            v.waiting.remove(&stream);
            if *id != stream {
                let _ = v.control.try_send(HostMessage::StreamStopped { stream });
            }
        }
        if let Some(l) = st.local.as_mut() {
            l.subs.remove(&stream);
            l.waiting.remove(&stream);
        }
        if stream != HOST_ID {
            (self.on_event)(HostEvent::StreamStopped { stream });
        }
        self.broadcast_roster(st);
    }

    /// Main and light encodes the room currently needs from `stream`. The
    /// main bitrate follows the weakest link that receives it (each link
    /// lowers it only down to its profile's floor, then goes light).
    fn demand(&self, st: &HostState, stream: u32) -> Demand {
        let Some(entry) = st.streams.get(&stream) else { return Demand::NONE };
        let configured = entry.info.kbps;
        let mut main: Option<u32> = None;
        let mut lite: Option<u32> = None;
        let lower = |slot: &mut Option<u32>, k: u32| *slot = Some(slot.map_or(k, |s| s.min(k)));
        for (id, v) in &st.viewers {
            if *id == stream {
                continue;
            }
            let Some(sub) = v.subs.get(&stream) else { continue };
            if effective_tier(v.lite, sub, entry) == Tier::Main {
                lower(&mut main, lock_link(&v.link).scaled_main(configured));
                continue;
            }
            // Split the viewer's light budget over its light screens.
            let n = v
                .subs
                .iter()
                .filter(|(s, sub)| st.streams.get(s).is_some_and(|e| effective_tier(v.lite, sub, e) == Tier::Lite));
            let n = n.count().max(1) as u32;
            let total = if v.lite { lock_link(&v.link).lite_kbps() } else { LITE_MAX_KBPS };
            let share = (total / n).max(LITE_MIN_KBPS);
            lower(&mut lite, if sub.light { share.min(TILE_KBPS) } else { share });
        }
        if let Some(l) = &st.local
            && let Some(sub) = l.subs.get(&stream)
        {
            if effective_tier(false, sub, entry) == Tier::Main {
                lower(&mut main, configured);
            } else {
                lower(&mut lite, TILE_KBPS);
            }
        }
        let lite_cap = (configured * 6 / 10).max(LITE_MIN_KBPS);
        Demand { main_kbps: main, lite_kbps: lite.map(|l| l.min(lite_cap)) }
    }

    /// Sends a remote presenter its demand when it changed meaningfully.
    fn update_demand(&self, st: &mut HostState, stream: u32, force: bool) {
        if stream == HOST_ID {
            return; // the host's pipeline polls `MediaSink::demand`
        }
        let d = self.demand(st, stream);
        let Some(entry) = st.streams.get_mut(&stream) else { return };
        if !force && entry.demand_sent.is_some_and(|s| !s.differs(d)) {
            return;
        }
        entry.demand_sent = Some(d);
        if let Some(p) = st.viewers.get(&stream) {
            let _ = p.control.try_send(HostMessage::Demand(d));
        }
    }

    fn update_all_demands(&self, st: &mut HostState) {
        let ids: Vec<u32> = st.streams.keys().copied().collect();
        for s in ids {
            self.update_demand(st, s, false);
        }
    }

    /// Forwards one frame of `stream`/`tier` to every subscriber that
    /// receives that encode.
    fn relay_video(&self, st: &mut HostState, stream: u32, tier: Tier, frame: EncodedVideoFrame) {
        let Some(entry) = st.streams.get(&stream) else { return };
        if frame.epoch != entry.info.epoch {
            return;
        }
        let mut wanted: Vec<Tier> = Vec::new();
        for (id, v) in st.viewers.iter_mut() {
            if *id == stream {
                continue;
            }
            let Some(sub) = v.subs.get(&stream) else { continue };
            if effective_tier(v.lite, sub, entry) != tier {
                continue;
            }
            if v.waiting.contains(&stream) {
                if !frame.keyframe {
                    continue;
                }
                v.waiting.remove(&stream);
            }
            let out = Outgoing { lane: stream, stream, tier, frame: frame.clone() };
            if v.video.try_send(out).is_err() {
                v.waiting.insert(stream);
                v.dropped_total.fetch_add(1, Ordering::Relaxed);
                lock_link(&v.link).skipped();
                wanted.push(tier);
            }
        }
        if let Some(l) = st.local.as_mut()
            && let Some(sub) = l.subs.get(&stream)
            && effective_tier(false, sub, entry) == tier
        {
            let pass = !l.waiting.contains(&stream) || frame.keyframe;
            if pass {
                l.waiting.remove(&stream);
                if l.router.video(stream, frame) == Delivery::Full {
                    l.waiting.insert(stream);
                    wanted.push(tier);
                }
            }
        }
        for t in wanted {
            self.request_keyframe(st, stream, t);
        }
    }

    fn relay_audio(&self, st: &HostState, stream: u32, datagram: &Bytes, packet: EncodedAudioPacket) {
        for (id, v) in &st.viewers {
            if *id != stream && v.subs.get(&stream).is_some_and(|s| s.audio) {
                // Datagrams are dropped (not queued) when the path is saturated.
                let _ = v.conn.send_datagram(datagram.clone());
            }
        }
        if let Some(l) = &st.local
            && l.subs.get(&stream).is_some_and(|s| s.audio)
        {
            l.router.audio(stream, packet);
        }
    }
}

fn effective_tier(link_lite: bool, sub: &Subscription, entry: &StreamEntry) -> Tier {
    if link_lite || sub.light || entry.lite_only { Tier::Lite } else { Tier::Main }
}

/// Keeps only screens that exist (any number of them may carry audio).
fn sanitize_subscriptions(st: &HostState, own: u32, list: Vec<Subscription>) -> HashMap<u32, Subscription> {
    // Several screens may play audio at once (each with its own volume on
    // the participant's side).
    list.into_iter()
        .take(MAX_SUBSCRIPTIONS)
        .filter(|s| s.stream != own && st.streams.contains_key(&s.stream))
        .map(|s| (s.stream, s))
        .collect()
}

/// A live room. Dropping it closes the room.
pub struct HostRoom {
    shared: Arc<Shared>,
    rt: Handle,
}

impl HostRoom {
    pub fn start(rt: &Handle, settings: HostSettings, on_event: EventSink<HostEvent>) -> Result<Self, HostError> {
        let identity = HostIdentity::generate().map_err(|_| HostError::Credentials)?;
        let room_id = RoomId::generate().map_err(|_| HostError::Credentials)?;
        let secret = RoomSecret::generate().map_err(|_| HostError::Credentials)?;
        let tuning = TransportTuning { idle_timeout: settings.idle_timeout };
        let endpoint = {
            let _guard = rt.enter();
            orbit_network::server_endpoint(settings.bind, &identity, tuning)?
        };
        let local_addr = endpoint.local_addr().unwrap_or(settings.bind);
        let expires = unix_now() + settings.invite_lifetime.as_secs();
        let allow_presenting = settings.allow_presenting;
        let host_hevc = settings.hevc;

        let shared = Arc::new(Shared {
            settings,
            room_id,
            identity,
            local_addr,
            state: Mutex::new(HostState {
                secrets: Vec::new(),
                invite: String::new(),
                invite_expires_unix: expires,
                next_id: HOST_ID + 1,
                viewers: BTreeMap::new(),
                departed: HashMap::new(),
                removed_tokens: HashSet::new(),
                limiter: AdmissionLimiter::new(),
                streams: BTreeMap::new(),
                local: None,
                allow_presenting,
                room_hevc: host_hevc,
                closed: false,
            }),
            keyframe_wanted: [AtomicBool::new(false), AtomicBool::new(false)],
            on_event,
            endpoint,
        });
        {
            let mut st = shared.lock();
            st.invite = shared.make_invite(&secret, expires);
            st.secrets.push(secret);
        }
        tracing::info!(addr = %local_addr, room = ?room_id, "room listening");

        rt.spawn(accept_loop(shared.clone()));
        rt.spawn(stats_loop(shared.clone()));
        Ok(Self { shared, rt: rt.clone() })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.shared.local_addr
    }

    /// Current invite text and its expiry (unix seconds). Contains the secret:
    /// display it to the host, never log it.
    pub fn invite(&self) -> (String, u64) {
        let st = self.shared.lock();
        (st.invite.clone(), st.invite_expires_unix)
    }

    /// Revokes the current invite for new joins and issues a new one.
    /// Connected viewers are unaffected.
    pub fn regenerate_invite(&self) -> Result<(), HostError> {
        let secret = RoomSecret::generate().map_err(|_| HostError::Credentials)?;
        let expires = unix_now() + self.shared.settings.invite_lifetime.as_secs();
        let invite = self.shared.make_invite(&secret, expires);
        {
            let mut st = self.shared.lock();
            st.secrets.push(secret);
            st.invite = invite.clone();
            st.invite_expires_unix = expires;
        }
        (self.shared.on_event)(HostEvent::InviteChanged { invite, expires_unix: expires });
        Ok(())
    }

    /// Removes a viewer for the rest of the room's life (token and address banned).
    pub fn remove(&self, id: u32) {
        let mut st = self.shared.lock();
        let Some(v) = st.viewers.remove(&id) else { return };
        st.removed_tokens.insert(v.token.0);
        st.limiter.ban(v.ip, Instant::now(), BAN_DURATION);
        let _ = v.control.try_send(HostMessage::Removed);
        let conn = v.conn.clone();
        self.rt.spawn(async move {
            // Give the Removed message a moment to flush before closing.
            tokio::time::sleep(Duration::from_millis(150)).await;
            conn.close(CloseCode::Removed.varint(), b"removed");
        });
        let name = v.name.to_string();
        self.shared.end_stream(&mut st, id);
        self.shared.broadcast_roster(&st);
        self.shared.update_codecs(&mut st);
        drop(st);
        (self.shared.on_event)(HostEvent::Left { id, name, reason: LeaveReason::Removed });
    }

    /// Stops one participant's screen sharing.
    pub fn stop_presenter(&self, id: u32) {
        let mut st = self.shared.lock();
        if let Some(v) = st.viewers.get_mut(&id)
            && v.presenting
        {
            v.presenting = false;
            let _ = v.control.try_send(HostMessage::PresentStopped);
        }
        self.shared.end_stream(&mut st, id);
    }

    /// Allows or forbids participants to share; forbidding stops current sharing.
    pub fn set_presenting_allowed(&self, allowed: bool) {
        let mut st = self.shared.lock();
        st.allow_presenting = allowed;
        let presenters: Vec<u32> = st.viewers.iter().filter(|(_, v)| v.presenting).map(|(id, _)| *id).collect();
        for v in st.viewers.values() {
            let _ = v.control.try_send(HostMessage::PresentPolicy { allowed });
        }
        drop(st);
        if !allowed {
            for id in presenters {
                self.stop_presenter(id);
            }
        }
    }

    /// Delivers other participants' screens to the host's own player.
    pub fn watch(&self, router: Arc<MediaRouter>) {
        self.shared.lock().local = Some(LocalWatch { router, subs: HashMap::new(), waiting: HashSet::new() });
    }

    /// Screens the host itself wants to see (replaces the previous set).
    pub fn set_local_subscriptions(&self, list: Vec<Subscription>) {
        let mut st = self.shared.lock();
        let subs = sanitize_subscriptions(&st, HOST_ID, list);
        let Some(local) = st.local.as_mut() else { return };
        let added: Vec<(u32, bool)> =
            subs.iter().filter(|(s, _)| !local.subs.contains_key(s)).map(|(s, sub)| (*s, sub.light)).collect();
        local.waiting.retain(|s| subs.contains_key(s));
        local.subs = subs;
        for (s, light) in added {
            if let Some(l) = st.local.as_mut() {
                l.waiting.insert(s);
            }
            let lite_only = st.streams.get(&s).is_some_and(|e| e.lite_only);
            self.shared.request_keyframe(&mut st, s, if light || lite_only { Tier::Lite } else { Tier::Main });
        }
        self.shared.update_all_demands(&mut st);
    }

    /// For the host's own player: asks a screen's source for a keyframe
    /// (decoder lost sync). Callable from any thread.
    pub fn local_keyframe_fn(&self) -> Arc<dyn Fn(u32) + Send + Sync> {
        let shared = self.shared.clone();
        Arc::new(move |stream| {
            let mut st = shared.lock();
            let lite_only = st.streams.get(&stream).is_some_and(|e| e.lite_only);
            let Some(l) = st.local.as_mut() else { return };
            let Some(sub) = l.subs.get(&stream).copied() else { return };
            l.waiting.insert(stream);
            let tier = if sub.light || lite_only { Tier::Lite } else { Tier::Main };
            shared.request_keyframe(&mut st, stream, tier);
        })
    }

    pub fn media(&self) -> MediaSink {
        MediaSink { shared: self.shared.clone() }
    }

    pub fn viewer_count(&self) -> usize {
        self.shared.lock().viewers.len()
    }

    /// Handover, step 1: asks participant `id` to open a room at the address
    /// the host reaches it at. Returns false if it is gone.
    pub fn hand_over(&self, id: u32) -> bool {
        let st = self.shared.lock();
        let Some(v) = st.viewers.get(&id) else { return false };
        v.control.try_send(HostMessage::HandOver { address: v.ip }).is_ok()
    }

    /// Withdraws a handover request (the participant closes its new room).
    pub fn cancel_handover(&self, id: u32) {
        if let Some(v) = self.shared.lock().viewers.get(&id) {
            let _ = v.control.try_send(HostMessage::HandoverCancel);
        }
    }

    /// Handover, last step: everyone moves to `invite` and this room closes.
    pub fn close_moved(&self, invite: String) {
        self.close_with(HostMessage::Moved { invite });
    }

    /// Notifies viewers and closes the endpoint. Returns once close frames are sent.
    pub fn close(&self) {
        self.close_with(HostMessage::Closing);
    }

    fn close_with(&self, farewell: HostMessage) {
        let viewers: Vec<(mpsc::Sender<HostMessage>, quinn::Connection)> = {
            let mut st = self.shared.lock();
            if st.closed {
                return;
            }
            st.closed = true;
            st.secrets.clear();
            st.local = None;
            std::mem::take(&mut st.viewers).into_values().map(|v| (v.control, v.conn)).collect()
        };
        for (control, _) in &viewers {
            let _ = control.try_send(farewell.clone());
        }
        let endpoint = self.shared.endpoint.clone();
        self.rt.spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            for (_, conn) in viewers {
                conn.close(CloseCode::RoomClosed.varint(), b"room closed");
            }
            endpoint.close(CloseCode::RoomClosed.varint(), b"room closed");
            let _ = timeout(Duration::from_secs(1), endpoint.wait_idle()).await;
        });
        tracing::info!("room closed");
    }
}

impl Drop for HostRoom {
    fn drop(&mut self) {
        self.close();
    }
}

/// The host's own screen: cloneable handle used by capture/encode threads.
/// Never blocks.
#[derive(Clone)]
pub struct MediaSink {
    shared: Arc<Shared>,
}

impl MediaSink {
    pub fn start_stream(&self, info: StreamInfo) {
        let mut st = self.shared.lock();
        for k in &self.shared.keyframe_wanted {
            k.store(true, Ordering::Relaxed);
        }
        self.shared.announce_stream(&mut st, HOST_ID, info);
    }

    pub fn stop_stream(&self) {
        let mut st = self.shared.lock();
        self.shared.end_stream(&mut st, HOST_ID);
    }

    pub fn send_video(&self, tier: Tier, frame: EncodedVideoFrame) {
        let mut st = self.shared.lock();
        self.shared.relay_video(&mut st, HOST_ID, tier, frame);
    }

    pub fn send_audio(&self, packet: &EncodedAudioPacket) {
        let datagram = encode_audio_datagram(HOST_ID, packet);
        let st = self.shared.lock();
        self.shared.relay_audio(&st, HOST_ID, &datagram, packet.clone());
    }

    /// True once per pending request (new viewer, congestion recovery, viewer ask).
    pub fn take_keyframe_request(&self, tier: Tier) -> bool {
        self.shared.keyframe_wanted[tier.index()].swap(false, Ordering::Relaxed)
    }

    /// Encodes the room needs from the host's screen: main, and the light
    /// bitrate (weakest light subscriber), or nothing when nobody watches.
    pub fn demand(&self) -> Demand {
        let st = self.shared.lock();
        self.shared.demand(&st, HOST_ID)
    }

    pub fn viewer_count(&self) -> usize {
        self.shared.lock().viewers.len()
    }

    /// Every participant decodes HEVC.
    pub fn hevc_allowed(&self) -> bool {
        self.shared.lock().room_hevc
    }
}

async fn accept_loop(shared: Arc<Shared>) {
    while let Some(incoming) = shared.endpoint.accept().await {
        let ip = incoming.remote_address().ip();
        let allowed = {
            let mut st = shared.lock();
            !st.closed && st.limiter.allow(ip, Instant::now())
        };
        if !allowed {
            tracing::debug!("connection attempt refused by admission limiter");
            incoming.refuse();
            continue;
        }
        tokio::spawn(admit(shared.clone(), incoming));
    }
}

fn fail(shared: &Shared, ip: IpAddr) {
    shared.lock().limiter.record_failure(ip, Instant::now());
}

async fn reject(conn: &quinn::Connection, send: &mut quinn::SendStream, reason: RejectReason) {
    let _ = write_message(send, &HostMessage::Reject(reason)).await;
    let _ = send.finish();
    tokio::time::sleep(Duration::from_millis(100)).await;
    conn.close(CloseCode::Rejected.varint(), b"rejected");
}

async fn admit(shared: Arc<Shared>, incoming: quinn::Incoming) {
    let ip = incoming.remote_address().ip();
    let conn = match incoming.accept() {
        Ok(connecting) => match timeout(HANDSHAKE_TIMEOUT, connecting).await {
            Ok(Ok(c)) => c,
            _ => return fail(&shared, ip),
        },
        Err(_) => return,
    };
    let (mut send, mut recv) = match timeout(HELLO_TIMEOUT, conn.accept_bi()).await {
        Ok(Ok(s)) => s,
        _ => {
            conn.close(CloseCode::ProtocolError.varint(), b"");
            return fail(&shared, ip);
        }
    };
    let hello = match timeout(HELLO_TIMEOUT, read_message::<ClientMessage>(&mut recv)).await {
        Ok(Ok(m)) => m,
        _ => {
            conn.close(CloseCode::ProtocolError.varint(), b"");
            return fail(&shared, ip);
        }
    };
    let ClientMessage::Hello { protocol, room_id, auth, name, resume, hevc } = hello else {
        conn.close(CloseCode::ProtocolError.varint(), b"");
        return fail(&shared, ip);
    };
    if protocol != PROTOCOL_VERSION {
        return reject(&conn, &mut send, RejectReason::UnsupportedVersion).await;
    }
    if room_id != shared.room_id.0 {
        fail(&shared, ip);
        return reject(&conn, &mut send, RejectReason::BadCredentials).await;
    }
    let mut exporter = [0u8; AUTH_TAG_LEN];
    if conn.export_keying_material(&mut exporter, EXPORTER_LABEL, &shared.room_id.0).is_err() {
        conn.close(CloseCode::ProtocolError.varint(), b"");
        return;
    }
    let Ok(name) = DisplayName::parse(&name) else {
        return reject(&conn, &mut send, RejectReason::InvalidName).await;
    };

    // Decide admission under the lock; perform I/O after releasing it.
    let decision = {
        let mut st = shared.lock();
        decide(&shared, &mut st, &exporter, &auth, resume, ip, name.clone(), hevc, &conn)
    };
    let admitted = match decision {
        Err(reason) => {
            if reason == RejectReason::BadCredentials {
                fail(&shared, ip);
            }
            tracing::info!(?reason, "join rejected");
            return reject(&conn, &mut send, reason).await;
        }
        Ok(a) => a,
    };

    shared.lock().limiter.record_success(ip);
    let id = admitted.id;
    tracing::info!(id, resumed = admitted.resumed, "viewer admitted");

    // Control messages must never wait behind video.
    let _ = send.set_priority(i32::MAX);
    let can_present = shared.lock().allow_presenting;
    let welcome = HostMessage::Welcome { participant_id: id, session_token: admitted.token.0, can_present };
    if write_message(&mut send, &welcome).await.is_err() {
        return;
    }
    {
        let mut st = shared.lock();
        // Codec capability first: a presenter joining picks its codec from it.
        shared.update_codecs(&mut st);
        let _ = admitted.control_tx_clone.try_send(HostMessage::RoomCodecs { hevc: st.room_hevc });
        // Roster first, so screens arrive with their presenter's name known.
        shared.broadcast_roster(&st);
        for (stream, s) in &st.streams {
            if *stream != id {
                let _ =
                    admitted.control_tx_clone.try_send(HostMessage::StreamStarted { stream: *stream, info: s.info });
            }
        }
        shared.update_all_demands(&mut st);
    }
    if !admitted.resumed {
        (shared.on_event)(HostEvent::Joined { id, name: name.to_string() });
    }

    tokio::spawn(control_writer(send, admitted.control_rx));
    let hook_shared = shared.clone();
    let hook: crate::sender::KeyframeHook = Arc::new(move |stream, tier| {
        let mut st = hook_shared.lock();
        hook_shared.request_keyframe(&mut st, stream, tier);
    });
    tokio::spawn(run_sender(conn.clone(), admitted.video_rx, admitted.link, admitted.flow, hook, admitted.dropped));
    tokio::spawn(uplink_video(shared.clone(), id, conn.clone()));
    tokio::spawn(uplink_audio(shared.clone(), id, conn.clone()));
    control_reader(shared.clone(), id, conn.clone(), recv).await;

    // Connection ended: remove unless it was already replaced by a resume or removed.
    let mut st = shared.lock();
    let still_ours = st.viewers.get(&id).is_some_and(|v| v.conn.stable_id() == conn.stable_id());
    if still_ours && let Some(v) = st.viewers.remove(&id) {
        let reason = match conn.close_reason() {
            Some(quinn::ConnectionError::ApplicationClosed(c))
                if CloseCode::from_varint(c.error_code) == Some(CloseCode::Normal) =>
            {
                LeaveReason::Left
            }
            _ => LeaveReason::ConnectionLost,
        };
        if reason == LeaveReason::ConnectionLost {
            st.departed.insert(v.token.0, Departed { id, secret_epoch: v.secret_epoch, at: Instant::now() });
        }
        shared.end_stream(&mut st, id);
        shared.broadcast_roster(&st);
        shared.update_all_demands(&mut st);
        shared.update_codecs(&mut st);
        drop(st);
        tracing::info!(id, ?reason, "viewer left");
        (shared.on_event)(HostEvent::Left { id, name: v.name.to_string(), reason });
    }
}

struct Admitted {
    id: u32,
    token: SessionToken,
    resumed: bool,
    control_rx: mpsc::Receiver<HostMessage>,
    control_tx_clone: mpsc::Sender<HostMessage>,
    video_rx: mpsc::Receiver<Outgoing>,
    link: Arc<Mutex<Link>>,
    flow: Arc<Flow>,
    dropped: Arc<AtomicUsize>,
}

#[allow(clippy::too_many_arguments)]
fn decide(
    shared: &Shared,
    st: &mut HostState,
    exporter: &[u8],
    auth: &[u8; 32],
    resume: Option<[u8; 16]>,
    ip: IpAddr,
    name: DisplayName,
    hevc: bool,
    conn: &quinn::Connection,
) -> Result<Admitted, RejectReason> {
    if st.closed {
        return Err(RejectReason::BadCredentials);
    }
    let epoch =
        st.secrets.iter().position(|s| verify_auth_tag(s, exporter, auth)).ok_or(RejectReason::BadCredentials)?;
    let current_epoch = st.secrets.len() - 1;

    if let Some(t) = resume
        && st.removed_tokens.contains(&t)
    {
        return Err(RejectReason::Removed);
    }

    // Resume: same token, matching secret epoch. Allowed even after the
    // invite expired or was regenerated, so short outages never evict anyone.
    st.departed.retain(|_, d| d.at.elapsed() < RESUME_WINDOW);
    let resumed_id = resume.and_then(|t| {
        if let Some((id, v)) = st.viewers.iter().find(|(_, v)| v.token.0 == t) {
            return (v.secret_epoch == epoch).then_some(*id);
        }
        st.departed.get(&t).filter(|d| d.secret_epoch == epoch).map(|d| d.id)
    });

    if resumed_id.is_none() {
        if epoch != current_epoch {
            return Err(RejectReason::BadCredentials);
        }
        if unix_now() >= st.invite_expires_unix {
            return Err(RejectReason::Expired);
        }
        if st.viewers.len() >= usize::from(shared.settings.max_viewers) {
            return Err(RejectReason::RoomFull);
        }
    }

    let (id, token, resumed) = match resumed_id {
        Some(id) => {
            let t = SessionToken(resume.expect("resumed implies token"));
            st.departed.remove(&t.0);
            if let Some(old) = st.viewers.remove(&id) {
                old.conn.close(CloseCode::Normal.varint(), b"replaced");
            }
            // A resumed presenter re-announces its screen.
            shared.end_stream(st, id);
            (id, t, true)
        }
        None => {
            let id = st.next_id;
            st.next_id += 1;
            (id, SessionToken::generate().map_err(|_| RejectReason::BadCredentials)?, false)
        }
    };

    let (control_tx, control_rx) = mpsc::channel(CONTROL_QUEUE);
    let (video_tx, video_rx) = mpsc::channel(VIDEO_QUEUE);
    let dropped = Arc::new(AtomicUsize::new(0));
    let link = Arc::new(Mutex::new(Link::new(Instant::now())));
    let flow = Arc::new(Flow::default());
    let stats = conn.stats();
    st.viewers.insert(
        id,
        Viewer {
            name,
            token,
            ip,
            secret_epoch: epoch,
            conn: conn.clone(),
            control: control_tx.clone(),
            video: video_tx,
            link: link.clone(),
            flow: flow.clone(),
            lite: false,
            subs: HashMap::new(),
            waiting: HashSet::new(),
            presenting: false,
            present_at: None,
            hevc,
            dropped_total: dropped.clone(),
            report: None,
            last_tx_bytes: stats.udp_tx.bytes,
            last_lost: stats.path.lost_packets,
            last_sent: stats.path.sent_packets,
            last_dropped: 0,
        },
    );
    Ok(Admitted { id, token, resumed, control_rx, control_tx_clone: control_tx, video_rx, link, flow, dropped })
}

async fn control_writer(mut send: quinn::SendStream, mut rx: mpsc::Receiver<HostMessage>) {
    while let Some(msg) = rx.recv().await {
        let last = matches!(msg, HostMessage::Closing | HostMessage::Removed);
        if write_message(&mut send, &msg).await.is_err() || last {
            break;
        }
    }
    let _ = send.finish();
}

async fn control_reader(shared: Arc<Shared>, id: u32, conn: quinn::Connection, mut recv: quinn::RecvStream) {
    loop {
        match read_message::<ClientMessage>(&mut recv).await {
            Ok(ClientMessage::RequestKeyframe { stream }) => {
                let mut st = shared.lock();
                let lite_only = st.streams.get(&stream).is_some_and(|e| e.lite_only);
                let Some(v) = st.viewers.get_mut(&id) else { continue };
                let Some(sub) = v.subs.get(&stream).copied() else { continue };
                v.waiting.insert(stream);
                let tier = if v.lite || sub.light || lite_only { Tier::Lite } else { Tier::Main };
                shared.request_keyframe(&mut st, stream, tier);
            }
            Ok(ClientMessage::Report(r)) => {
                if let Some(v) = shared.lock().viewers.get_mut(&id) {
                    v.report = Some(r);
                }
            }
            Ok(ClientMessage::Subscribe(list)) => {
                let mut st = shared.lock();
                let subs = sanitize_subscriptions(&st, id, list);
                let mut asks = Vec::new();
                if let Some(v) = st.viewers.get_mut(&id) {
                    for (s, sub) in &subs {
                        let changed = v.subs.get(s).is_none_or(|old| old.light != sub.light);
                        if changed {
                            v.waiting.insert(*s);
                            asks.push((*s, v.lite || sub.light));
                        }
                    }
                    v.waiting.retain(|s| subs.contains_key(s));
                    v.subs = subs;
                }
                for (s, lite) in asks {
                    let lite_only = st.streams.get(&s).is_some_and(|e| e.lite_only);
                    shared.request_keyframe(&mut st, s, if lite || lite_only { Tier::Lite } else { Tier::Main });
                }
                shared.update_all_demands(&mut st);
            }
            Ok(ClientMessage::Present(Some(info))) => {
                if !stream_info_valid(&info) {
                    conn.close(CloseCode::ProtocolError.varint(), b"");
                    break;
                }
                let mut st = shared.lock();
                let allowed = st.allow_presenting;
                let full = !st.streams.contains_key(&id) && st.streams.len() >= MAX_STREAMS;
                let Some(v) = st.viewers.get_mut(&id) else { continue };
                if !allowed || full || v.present_at.is_some_and(|t| t.elapsed() < PRESENT_GAP) {
                    let _ = v.control.try_send(HostMessage::PresentDenied);
                    continue;
                }
                v.present_at = Some(Instant::now());
                v.presenting = true;
                tracing::info!(id, w = info.width, h = info.height, fps = info.fps, "participant started sharing");
                shared.announce_stream(&mut st, id, info);
            }
            Ok(ClientMessage::Present(None)) => {
                let mut st = shared.lock();
                if let Some(v) = st.viewers.get_mut(&id) {
                    v.presenting = false;
                }
                shared.end_stream(&mut st, id);
                shared.update_all_demands(&mut st);
            }
            Ok(ClientMessage::UploadLimited(limited)) => {
                let mut st = shared.lock();
                let Some(e) = st.streams.get_mut(&id) else { continue };
                if e.lite_only == limited {
                    continue;
                }
                e.lite_only = limited;
                // Everyone watching this screen moves to the other encode.
                let tier = if limited { Tier::Lite } else { Tier::Main };
                for v in st.viewers.values_mut() {
                    if v.subs.contains_key(&id) {
                        v.waiting.insert(id);
                    }
                }
                if let Some(l) = st.local.as_mut()
                    && l.subs.contains_key(&id)
                {
                    l.waiting.insert(id);
                }
                shared.update_demand(&mut st, id, true);
                shared.request_keyframe(&mut st, id, tier);
            }
            Ok(ClientMessage::HandoverReady { invite }) => {
                let valid = invite.len() <= MAX_INVITE_LEN && orbit_security::Invite::decode(&invite).is_ok();
                (shared.on_event)(if valid {
                    HostEvent::HandoverReady { from: id, invite }
                } else {
                    HostEvent::HandoverFailed { from: id }
                });
            }
            Ok(ClientMessage::HandoverFailed) => (shared.on_event)(HostEvent::HandoverFailed { from: id }),
            Ok(ClientMessage::Leave) => {
                conn.close(CloseCode::Normal.varint(), b"bye");
                break;
            }
            Ok(ClientMessage::Hello { .. }) => {
                conn.close(CloseCode::ProtocolError.varint(), b"");
                break;
            }
            Err(_) => break,
        }
    }
    // Wait for the connection itself to finish so the close reason is known.
    let _ = conn.closed().await;
}

enum Upload {
    Started { tier: Tier, epoch: u32, seq: u64 },
    Failed { tier: Tier, seq: u64 },
    Frame(Tier, EncodedVideoFrame),
}

/// Receives a presenter's frames, restores their order per encode, and
/// relays them. Frames from a participant that is not presenting are dropped.
async fn uplink_video(shared: Arc<Shared>, id: u32, conn: quinn::Connection) {
    let (tx, mut rx) = mpsc::channel::<Upload>(256);
    let reader = {
        let conn = conn.clone();
        tokio::spawn(async move {
            while let Ok(stream) = conn.accept_uni().await {
                let tx = tx.clone();
                tokio::spawn(async move {
                    let mut started = None;
                    let r = read_video_frame_tracked(stream, |_, tier, epoch, seq| {
                        started = Some((tier, seq));
                        let _ = tx.try_send(Upload::Started { tier, epoch, seq });
                    })
                    .await;
                    match r {
                        Ok(u) => {
                            let _ = tx.send(Upload::Frame(u.tier, u.frame)).await;
                        }
                        Err(_) => {
                            if let Some((tier, seq)) = started {
                                let _ = tx.send(Upload::Failed { tier, seq }).await;
                            }
                        }
                    }
                });
            }
        })
    };
    let mut order = [Reorder::new(), Reorder::new()];
    let mut steps = Vec::new();
    let mut tick = tokio::time::interval(UPLOAD_REORDER_TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            m = rx.recv() => {
                let Some(m) = m else { break };
                match m {
                    Upload::Started { tier, epoch, seq } => order[tier.index()].started(epoch, seq),
                    Upload::Failed { tier, seq } => order[tier.index()].failed(seq),
                    Upload::Frame(tier, f) => {
                        order[tier.index()].push(f, Instant::now(), &mut steps);
                        flush_uplink(&shared, id, tier, &mut steps);
                    }
                }
            }
            _ = tick.tick() => {
                for t in [Tier::Main, Tier::Lite] {
                    order[t.index()].tick(Instant::now(), &mut steps);
                    flush_uplink(&shared, id, t, &mut steps);
                }
            }
        }
    }
    reader.abort();
}

fn flush_uplink(shared: &Shared, id: u32, tier: Tier, steps: &mut Vec<Step>) {
    if steps.is_empty() {
        return;
    }
    let mut st = shared.lock();
    let presenting = st.viewers.get(&id).is_some_and(|v| v.presenting);
    for s in steps.drain(..) {
        match s {
            Step::Deliver(f) if presenting => shared.relay_video(&mut st, id, tier, f),
            Step::Deliver(_) => {}
            Step::NeedKeyframe => {
                if let Some(e) = st.streams.get_mut(&id) {
                    e.keyframe_asked[tier.index()] = None;
                }
                shared.request_keyframe(&mut st, id, tier);
            }
        }
    }
}

/// Relays a presenter's audio datagrams (stamped with its own id, so a
/// participant can never speak for another screen).
async fn uplink_audio(shared: Arc<Shared>, id: u32, conn: quinn::Connection) {
    while let Ok(d) = conn.read_datagram().await {
        let Ok((_, packet)) = decode_audio_datagram(d.clone()) else { continue };
        let st = shared.lock();
        let Some(e) = st.streams.get(&id) else { continue };
        if packet.epoch != e.info.epoch {
            continue;
        }
        let d = restamp_audio_datagram(&d, id);
        shared.relay_audio(&st, id, &d, packet);
    }
}

async fn stats_loop(shared: Arc<Shared>) {
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        let mut st = shared.lock();
        if st.closed {
            return;
        }
        let now = Instant::now();
        let mut stats = Vec::with_capacity(st.viewers.len());
        let mut asks: Vec<(u32, Tier)> = Vec::new();
        let lite_only: HashSet<u32> = st.streams.iter().filter(|(_, e)| e.lite_only).map(|(s, _)| *s).collect();
        let full: HashMap<u32, StreamInfo> =
            st.streams.iter().filter(|(_, e)| !e.lite_only).map(|(s, e)| (*s, e.info)).collect();
        for (id, v) in st.viewers.iter_mut() {
            let s = v.conn.stats();
            let tx = s.udp_tx.bytes - v.last_tx_bytes.min(s.udp_tx.bytes);
            let sent = s.path.sent_packets.saturating_sub(v.last_sent);
            let lost = s.path.lost_packets.saturating_sub(v.last_lost);
            let dropped = v.dropped_total.load(Ordering::Relaxed);
            // The link adapts the main stream this participant watches
            // (the largest one when several are shown in full quality).
            let main = v
                .subs
                .iter()
                .filter(|(_, sub)| !sub.light)
                .filter_map(|(s, _)| full.get(s).copied())
                .max_by_key(|i| i.kbps);
            let (tick, lite_kbps, main_kbps) = {
                let mut l = lock_link(&v.link);
                if let Some(i) = main {
                    l.set_main(i.kbps, i.profile);
                }
                (l.tick(now), l.lite_kbps(), l.main_kbps())
            };
            if let Some(tier) = tick.switched {
                v.lite = tier == Tier::Lite;
                // The old encode's queued frames are useless now.
                v.flow.abandon(&v.link);
                for (stream, sub) in &v.subs {
                    v.waiting.insert(*stream);
                    let t = if v.lite || sub.light || lite_only.contains(stream) { Tier::Lite } else { Tier::Main };
                    asks.push((*stream, t));
                }
                tracing::info!(
                    viewer = *id,
                    lite = v.lite,
                    lite_kbps,
                    throughput_kbps = tick.throughput_kbps,
                    delay_ms = tick.delay_ms,
                    "viewer quality tier changed"
                );
            }
            stats.push(ViewerStat {
                id: *id,
                name: v.name.to_string(),
                rtt_ms: v.conn.rtt().as_millis() as u32,
                loss_pct: if sent > 0 { lost as f32 * 100.0 / sent as f32 } else { 0.0 },
                send_mbps: tx as f32 * 8.0 / 1_000_000.0,
                dropped_frames: (dropped - v.last_dropped.min(dropped)) as u64,
                report: v.report,
                lite: v.lite,
                lite_kbps,
                main_kbps: main_kbps.filter(|k| !v.lite && main.is_some_and(|i| *k < i.kbps)),
                delay_ms: tick.delay_ms,
                watching: v.subs.len(),
            });
            v.last_tx_bytes = s.udp_tx.bytes;
            v.last_sent = s.path.sent_packets;
            v.last_lost = s.path.lost_packets;
            v.last_dropped = dropped;
        }
        for (s, t) in asks {
            shared.request_keyframe(&mut st, s, t);
        }
        shared.update_all_demands(&mut st);
        drop(st);
        (shared.on_event)(HostEvent::Stats(stats));
    }
}

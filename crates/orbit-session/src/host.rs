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
use std::net::{IpAddr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use bytes::Bytes;
use orbit_core::{CodecSet, Demand, DisplayName, EncodedAudioPacket, EncodedVideoFrame, StreamInfo, Tier};
use orbit_network::internet::{self, AccessStatus, RouterAccess};
use orbit_network::{
    ClientMessage, CloseCode, ContactPeer, HostMessage, MAX_INVITE_LEN, MAX_STREAMS, MAX_SUBSCRIPTIONS,
    PROTOCOL_VERSION, PeerInfo, RejectReason, Subscription, TransportTuning, ViewerReport, decode_audio_datagram,
    encode_audio_datagram, read_message, read_video_frame_tracked, restamp_audio_datagram, stream_info_valid,
    write_message,
};
use orbit_security::{
    AUTH_TAG_LEN, AdmissionLimiter, ContactCode, EXPORTER_LABEL, HostIdentity, Invite, RoomId, RoomSecret, SavedRoom,
    SessionToken, verify_auth_tag,
};
use tokio::runtime::Handle;
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::time::timeout;

use crate::link::{LITE_MAX_KBPS, LITE_MIN_KBPS, Link};
use crate::receive::receive_video_streams;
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
/// Internet rooms: invites never last longer than this.
const INTERNET_INVITE_MAX: Duration = Duration::from_secs(60 * 60);
/// Internet rooms: connection attempts being worked on at once.
const MAX_PUBLIC_HANDSHAKES: usize = 8;
/// Internet rooms: failed attempts from the internet before the room stops
/// accepting any more from there (the people already in stay).
const PUBLIC_FAILURE_LIMIT: u32 = 30;
/// Join requests waiting for the host at once.
const MAX_PENDING: usize = 3;
/// How long a join request waits for the host's answer.
const APPROVAL_TIMEOUT: Duration = Duration::from_secs(90);
/// Pointer marks per participant: at most one per this interval.
const POINT_INTERVAL: Duration = Duration::from_millis(800);

#[derive(Debug, thiserror::Error)]
pub enum HostError {
    #[error("could not create room credentials")]
    Credentials,
    #[error("room is closed or not accepting invitations")]
    NotAccepting,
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
    /// Codecs the host's own PC decodes (it watches other screens too).
    pub codecs: CodecSet,
    /// Also reachable from the internet (opt-in per room). Joins arriving
    /// that way need the host's approval.
    pub internet: bool,
    /// "Sala fixa": reuse this certificate and secret so the invite stays
    /// the same, without expiry. Private network only (ignored with
    /// `internet`).
    pub saved: Option<Arc<SavedRoom>>,
    /// New participants need the host's approval on the private network
    /// too (a leaked invite alone isn't enough).
    pub approve_all: bool,
}

/// How an internet room can be reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InternetStatus {
    /// Asking the router.
    Preparing,
    Ready {
        /// Public IPv4 (router mapping, or this PC has one itself).
        ipv4: bool,
        /// This PC has a public IPv6 (inbound may still be blocked upstream).
        ipv6: bool,
        /// The router opened IPv6 for us too.
        ipv6_opened: bool,
        /// Port mapped without expiry (the router allows nothing else).
        permanent_port: Option<u16>,
    },
    /// No way in from the internet; only the private network works.
    Unavailable {
        /// The router itself is behind the operator's NAT (CGNAT).
        cgnat: bool,
    },
    /// Too many failed attempts from the internet: no more are accepted.
    Locked,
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
    pub recv_mbps: f32,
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
    /// Came in over the internet (not the private network).
    pub internet: bool,
    /// Screens this participant receives.
    pub watching: usize,
}

#[derive(Debug, Clone)]
pub enum HostEvent {
    Roster(Vec<PeerInfo>),
    ContactPeers {
        room: RoomId,
        peers: Vec<ContactPeer>,
    },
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
    /// The router gave the room a new internet address or port on renewal:
    /// the invite changed, and the old one no longer works for new joiners.
    InternetAddressMoved,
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
    /// What every participant decodes changed.
    RoomCodecs {
        codecs: CodecSet,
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
    /// Internet rooms: how the room can be reached changed.
    Internet(InternetStatus),
    /// Someone wants in over the internet; answer with [`HostRoom::answer_join`].
    JoinRequest {
        req: u64,
        name: String,
    },
    /// A join request went away unanswered (gave up or timed out).
    JoinRequestGone {
        req: u64,
    },
    /// Someone marked a point on a screen the host watches or shares.
    Pointed {
        stream: u32,
        from: u32,
        x: u16,
        y: u16,
    },
    /// A participant allowed or blocked pointing at their screen.
    Pointing {
        stream: u32,
        allowed: bool,
    },
}

/// Limits apply per IPv4 address and per IPv6 /64: one home network gets
/// a whole /64, so per-address limits would be trivial to dodge.
fn admission_key(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => {
                let s = v6.segments();
                IpAddr::V6(Ipv6Addr::new(s[0], s[1], s[2], s[3], 0, 0, 0, 0))
            }
        },
        v4 => v4,
    }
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
    point_at: Option<Instant>,
    contact_at: Option<Instant>,
    contact_capable: bool,
    contact_code: Option<ContactCode>,
    /// Decodes in hardware besides H.264.
    codecs: CodecSet,
    dropped_total: Arc<AtomicUsize>,
    report: Option<ViewerReport>,
    last_tx_bytes: u64,
    last_rx_bytes: u64,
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
    /// Stable secret epochs. Only the newest admits new viewers; retain older
    /// keys only while an active or resumable participant needs them.
    secrets: BTreeMap<usize, RoomSecret>,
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
    admissions_locked: bool,
    single_use_invites: bool,
    contact_scope: Option<orbit_network::connect::PrivateScope>,
    host_contact: Option<ContactCode>,
    /// Last announced room-wide decode capability.
    room_codecs: CodecSet,
    closed: bool,
    /// Addresses in the invite, best first.
    addrs: Vec<SocketAddr>,
    /// Router mapping held while the room lives.
    mapping: Option<RouterAccess>,
    public_failures: u32,
    public_locked: bool,
    pending: HashMap<u64, oneshot::Sender<bool>>,
    next_req: u64,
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
    endpoint: Mutex<Option<quinn::Endpoint>>,
    /// Internet-facing endpoints (internet rooms only).
    public: Mutex<Vec<quinn::Endpoint>>,
    stop_router_renewal: Notify,
    public_inflight: AtomicUsize,
    /// Internet join attempts that reached Orbit, and of those, the ones
    /// that answered the address check (diagnostics only).
    public_seen: [AtomicUsize; 2],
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

    /// Called only when contact presence changes or a participant leaves.
    /// Never broadcast persistent contact identities to public or legacy peers.
    fn broadcast_contact_peers(&self, st: &HostState) {
        let mut peers = Vec::new();
        if let Some(code) = st.host_contact {
            peers.push(ContactPeer { participant_id: HOST_ID, code: code.encode() });
        }
        for (&id, v) in &st.viewers {
            if let Some(code) = v.contact_code {
                peers.push(ContactPeer { participant_id: id, code: code.encode() });
            }
        }
        for v in st.viewers.values().filter(|v| v.contact_capable) {
            let list = if v.contact_code.is_some() { peers.clone() } else { Vec::new() };
            let _ = v.control.try_send(HostMessage::ContactPeers(list));
        }
        if st.host_contact.is_some() {
            (self.on_event)(HostEvent::ContactPeers { room: self.room_id, peers });
        } else {
            (self.on_event)(HostEvent::ContactPeers { room: self.room_id, peers: Vec::new() });
        }
    }

    fn broadcast_roster(&self, st: &HostState) {
        let roster = self.roster(st);
        for v in st.viewers.values() {
            let _ = v.control.try_send(HostMessage::Roster(roster.clone()));
        }
        (self.on_event)(HostEvent::Roster(roster));
    }

    fn make_invite(&self, addrs: &[SocketAddr], secret: &RoomSecret) -> String {
        Invite { addrs: addrs.to_vec(), pin: self.identity.pin(), secret: secret.clone() }.encode()
    }

    /// All changes to the invite, key epoch, and expiry happen together
    /// under the admission lock. No background task can publish a stale key.
    fn rotate_invite(&self, st: &mut HostState, secret: RoomSecret) {
        let epoch = st.secrets.last_key_value().map_or(0, |(&epoch, _)| epoch + 1);
        let expires =
            if st.invite_expires_unix == u64::MAX { u64::MAX } else { unix_now() + self.invite_lifetime().as_secs() };
        st.invite = self.make_invite(&st.addrs, &secret);
        st.invite_expires_unix = expires;
        st.secrets.insert(epoch, secret);
        prune_secrets(st);
        (self.on_event)(HostEvent::InviteChanged { invite: st.invite.clone(), expires_unix: expires });
    }

    fn invite_lifetime(&self) -> Duration {
        if self.settings.internet {
            self.settings.invite_lifetime.min(INTERNET_INVITE_MAX)
        } else {
            self.settings.invite_lifetime
        }
    }

    /// Counts a failed attempt; from the internet, too many close that door.
    fn fail(&self, ip: IpAddr, public: bool) {
        let mut st = self.lock();
        st.limiter.record_failure(admission_key(ip), Instant::now());
        if !public || st.public_locked {
            return;
        }
        st.public_failures += 1;
        if st.public_failures >= PUBLIC_FAILURE_LIMIT {
            st.public_locked = true;
            drop(st);
            tracing::warn!("too many failed attempts from the internet; no longer accepting from there");
            (self.on_event)(HostEvent::Internet(InternetStatus::Locked));
        }
    }

    fn name_of(&self, st: &HostState, id: u32) -> String {
        if id == HOST_ID {
            self.settings.host_name.to_string()
        } else {
            st.viewers.get(&id).map(|v| v.name.to_string()).unwrap_or_default()
        }
    }

    /// A presenter changed whether others may point at its screen.
    fn set_pointing(&self, st: &mut HostState, stream: u32, allowed: bool) {
        let Some(e) = st.streams.get_mut(&stream) else { return };
        if e.info.pointing == allowed {
            return;
        }
        e.info.pointing = allowed;
        for (id, v) in &st.viewers {
            if *id != stream {
                let _ = v.control.try_send(HostMessage::Pointing { stream, allowed });
            }
        }
        if stream != HOST_ID {
            (self.on_event)(HostEvent::Pointing { stream, allowed });
        }
    }

    /// Relays a mark on `stream` to everyone watching it and to its
    /// presenter, never back to whoever made it.
    fn point(&self, st: &HostState, stream: u32, from: u32, x: u16, y: u16) {
        // Enforced here, not only in the presenter's UI.
        let Some(e) = st.streams.get(&stream) else { return };
        if !e.info.pointing && from != stream {
            return;
        }
        let msg = HostMessage::Pointed { stream, from, x, y };
        for (id, v) in &st.viewers {
            if *id != from && (*id == stream || v.subs.contains_key(&stream)) {
                let _ = v.control.try_send(msg.clone());
            }
        }
        let host_sees = stream == 0 || st.local.as_ref().is_some_and(|l| l.subs.contains_key(&stream));
        if from != 0 && host_sees {
            (self.on_event)(HostEvent::Pointed { stream, from, x, y });
        }
    }

    /// Recomputes what everyone decodes; tells everyone on change.
    fn update_codecs(&self, st: &mut HostState) {
        let codecs = st.viewers.values().fold(self.settings.codecs, |acc, v| acc.and(v.codecs));
        if codecs == st.room_codecs {
            return;
        }
        st.room_codecs = codecs;
        for v in st.viewers.values() {
            let _ = v.control.try_send(HostMessage::RoomCodecs { codecs });
        }
        tracing::info!(?codecs, "room codecs changed");
        (self.on_event)(HostEvent::RoomCodecs { codecs });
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
    pub fn start(rt: &Handle, mut settings: HostSettings, on_event: EventSink<HostEvent>) -> Result<Self, HostError> {
        let saved = settings.saved.take().filter(|_| !settings.internet).map(Arc::unwrap_or_clone);
        let fixed = saved.is_some();
        let (identity, secret) = match saved {
            Some(SavedRoom { identity, secret }) => (identity, secret),
            None => (
                HostIdentity::generate().map_err(|_| HostError::Credentials)?,
                RoomSecret::generate().map_err(|_| HostError::Credentials)?,
            ),
        };
        // Derived from the certificate pin, so the invite need not carry it.
        let room_id = identity.pin().room_id();
        let tuning = TransportTuning { idle_timeout: settings.idle_timeout };
        let (endpoint, public) = {
            let _guard = rt.enter();
            let endpoint = orbit_network::server_endpoint(settings.bind, &identity, tuning)?;
            let public = if settings.internet { bind_public(&identity, tuning) } else { PublicBind::default() };
            (endpoint, public)
        };
        let local_addr = endpoint.local_addr().unwrap_or(settings.bind);
        let mut addrs = vec![local_addr];
        addrs.extend(public.v6.map(SocketAddr::V6));
        // A PC with a public IPv4 of its own needs no router mapping.
        let lan = public.v4.filter(|a| {
            let direct = internet::is_public_v4(*a.ip());
            if direct {
                addrs.push(SocketAddr::V4(*a));
            }
            !direct
        });
        let lifetime = if settings.internet {
            settings.invite_lifetime.min(INTERNET_INVITE_MAX)
        } else {
            settings.invite_lifetime
        };
        let expires = if fixed { u64::MAX } else { unix_now() + lifetime.as_secs() };
        let internet = settings.internet;
        let v6 = public.v6;
        let allow_presenting = settings.allow_presenting;
        let host_codecs = settings.codecs;

        let shared = Arc::new(Shared {
            settings,
            room_id,
            identity,
            local_addr,
            state: Mutex::new(HostState {
                secrets: BTreeMap::new(),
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
                admissions_locked: false,
                single_use_invites: false,
                contact_scope: None,
                host_contact: None,
                room_codecs: host_codecs,
                closed: false,
                addrs,
                mapping: None,
                public_failures: 0,
                public_locked: false,
                pending: HashMap::new(),
                next_req: 0,
            }),
            keyframe_wanted: [AtomicBool::new(false), AtomicBool::new(false)],
            on_event,
            endpoint: Mutex::new(Some(endpoint.clone())),
            public: Mutex::new(public.endpoints.clone()),
            stop_router_renewal: Notify::new(),
            public_inflight: AtomicUsize::new(0),
            public_seen: [AtomicUsize::new(0), AtomicUsize::new(0)],
        });
        {
            let mut st = shared.lock();
            st.invite = shared.make_invite(&st.addrs, &secret);
            st.secrets.insert(0, secret);
        }
        tracing::info!(addr = %local_addr, room = ?room_id, internet, "room listening");

        rt.spawn(accept_loop(shared.clone(), endpoint, false));
        for ep in public.endpoints {
            rt.spawn(accept_loop(shared.clone(), ep, true));
        }
        if internet {
            rt.spawn(internet_task(shared.clone(), lan, v6));
        }
        rt.spawn(stats_loop(shared.clone()));
        Ok(Self { shared, rt: rt.clone() })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.shared.local_addr
    }

    /// The host marks a point on a screen (x, y in 0..=65535).
    pub fn point(&self, stream: u32, x: u16, y: u16) {
        let st = self.shared.lock();
        self.shared.point(&st, stream, 0, x, y);
    }

    /// "Sala fixa": the invite never expires and survives restarts.
    pub fn fixed(&self) -> bool {
        self.shared.lock().invite_expires_unix == u64::MAX
    }

    /// The fixed room's certificate and current secret, to keep (secret
    /// bytes: store encrypted). `None` for ordinary rooms.
    pub fn saved_room(&self) -> Option<Vec<u8>> {
        let st = self.shared.lock();
        if st.invite_expires_unix != u64::MAX {
            return None;
        }
        st.secrets.last_key_value().map(|(_, s)| SavedRoom::encode(&self.shared.identity, s))
    }

    /// The room also accepts joins from the internet.
    pub fn internet(&self) -> bool {
        self.shared.settings.internet
    }

    pub fn presenting_allowed(&self) -> bool {
        self.shared.lock().allow_presenting
    }

    /// Internet join attempts so far: (reached Orbit, answered the address
    /// check). Both zero after someone tried means nothing gets through.
    pub fn internet_attempts(&self) -> (usize, usize) {
        let [a, b] = &self.shared.public_seen;
        (a.load(Ordering::Relaxed), b.load(Ordering::Relaxed))
    }

    /// Answers a [`HostEvent::JoinRequest`].
    pub fn answer_join(&self, req: u64, accept: bool) {
        if let Some(tx) = self.shared.lock().pending.remove(&req) {
            let _ = tx.send(accept);
        }
    }

    pub fn room_id(&self) -> RoomId {
        self.shared.room_id
    }

    /// The desktop supplies an actual VPN adapter scope, never wildcard.
    /// A host need not enable Connect to relay presence for opted-in guests.
    pub fn set_contact_scope(&self, scope: Option<orbit_network::connect::PrivateScope>, own: Option<ContactCode>) {
        let mut st = self.shared.lock();
        let scope = scope.filter(|s| s.is_vpn() && IpAddr::V4(s.local) == self.shared.local_addr.ip());
        st.contact_scope = scope;
        st.host_contact = own.filter(|c| scope.is_some_and(|s| s.local == c.address));
        for v in st.viewers.values_mut() {
            if !scope.is_some_and(|s| v.contact_code.is_some_and(|c| s.allows(c.address))) {
                v.contact_code = None;
            }
        }
        self.shared.broadcast_contact_peers(&st);
    }

    /// Admission policy applies under the same lock as credential validation.
    /// Existing session tokens still resume normally, even after rotation.
    pub fn admission_policy(&self) -> (bool, bool, bool) {
        let st = self.shared.lock();
        (st.admissions_locked, st.single_use_invites, st.invite_expires_unix == u64::MAX)
    }

    pub fn set_admissions_locked(&self, locked: bool) {
        self.shared.lock().admissions_locked = locked;
    }

    pub fn set_single_use_invites(&self, enabled: bool) {
        let mut st = self.shared.lock();
        st.single_use_invites = enabled && st.invite_expires_unix != u64::MAX;
    }

    /// Current invite text and its expiry (unix seconds). Contains the secret:
    /// display it to the host, never log it.
    pub fn invite(&self) -> (String, u64) {
        let st = self.shared.lock();
        (st.invite.clone(), st.invite_expires_unix)
    }

    /// Snapshot for copying/sending: renew an expired temporary invite only
    /// when someone actually needs it. Never serve credentials for a closed
    /// or locked room, and serialize refresh with single-use admissions.
    pub fn invite_for_share(&self) -> Result<(String, u64), HostError> {
        let mut st = self.shared.lock();
        if st.closed || st.admissions_locked {
            return Err(HostError::NotAccepting);
        }
        if unix_now() >= st.invite_expires_unix {
            let secret = RoomSecret::generate().map_err(|_| HostError::Credentials)?;
            self.shared.rotate_invite(&mut st, secret);
        }
        Ok((st.invite.clone(), st.invite_expires_unix))
    }

    /// Revokes the current invite for new joins and issues a new one.
    /// Connected or resumable viewers are unaffected.
    pub fn regenerate_invite(&self, persist_fixed: impl FnOnce(Vec<u8>) -> bool) -> Result<(), HostError> {
        let secret = RoomSecret::generate().map_err(|_| HostError::Credentials)?;
        let mut st = self.shared.lock();
        if st.closed {
            return Err(HostError::NotAccepting);
        }
        // Persist before revoking the old credential. If disk/DPAPI fails,
        // restarting must not silently revive a credential revoked in memory.
        if st.invite_expires_unix == u64::MAX && !persist_fixed(SavedRoom::encode(&self.shared.identity, &secret)) {
            return Err(HostError::Credentials);
        }
        self.shared.rotate_invite(&mut st, secret);
        Ok(())
    }

    /// Removes a viewer for the rest of the room's life (token and address banned).
    pub fn remove(&self, id: u32) {
        let mut st = self.shared.lock();
        let Some(v) = st.viewers.remove(&id) else { return };
        st.removed_tokens.insert(v.token.0);
        st.limiter.ban(admission_key(v.ip), Instant::now(), BAN_DURATION);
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
        self.shared.broadcast_contact_peers(&st);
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
            st.invite.clear();
            st.invite_expires_unix = 0;
            st.local = None;
            st.departed.clear();
            st.streams.clear();
            // Unanswered join requests end with the room.
            st.pending.clear();
            self.shared.stop_router_renewal.notify_one();
            if let Some(m) = st.mapping.take() {
                m.close();
            }
            std::mem::take(&mut st.viewers).into_values().map(|v| (v.control, v.conn)).collect()
        };
        for (control, _) in &viewers {
            let _ = control.try_send(farewell.clone());
        }
        // Drop the endpoint out of Shared immediately. Background router
        // discovery/renewal can outlive the room and must not retain its port.
        let mut endpoints: Vec<_> =
            self.shared.endpoint.lock().unwrap_or_else(|p| p.into_inner()).take().into_iter().collect();
        endpoints.extend(self.shared.public.lock().unwrap_or_else(|p| p.into_inner()).drain(..));
        self.rt.spawn(async move {
            if !viewers.is_empty() {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            for (_, conn) in viewers {
                conn.close(CloseCode::RoomClosed.varint(), b"room closed");
            }
            for endpoint in &endpoints {
                endpoint.close(CloseCode::RoomClosed.varint(), b"room closed");
            }
            for endpoint in endpoints {
                let _ = timeout(Duration::from_secs(1), endpoint.wait_idle()).await;
            }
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

    /// The host lets others point at its screen, or stops it.
    pub fn allow_pointing(&self, allowed: bool) {
        let mut st = self.shared.lock();
        self.shared.set_pointing(&mut st, HOST_ID, allowed);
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

    /// Number of remote peers with a subscription to the host's screen.
    pub fn host_screen_watchers(&self) -> usize {
        self.shared.lock().viewers.values().filter(|v| v.subs.contains_key(&HOST_ID)).count()
    }

    /// Codecs every participant decodes.
    pub fn room_codecs(&self) -> CodecSet {
        self.shared.lock().room_codecs
    }
}

/// Internet-facing sockets of a room.
#[derive(Default)]
struct PublicBind {
    endpoints: Vec<quinn::Endpoint>,
    /// LAN address mapped on the router (or this PC's own public IPv4).
    v4: Option<SocketAddrV4>,
    v6: Option<SocketAddrV6>,
}

/// Binds the internet endpoints on the adapters that face the internet, on a
/// random port (the same for IPv4 and IPv6). Never on every interface.
fn bind_public(identity: &HostIdentity, tuning: TransportTuning) -> PublicBind {
    let v4 = internet::route_source_v4();
    let v6 = internet::route_source_v6();
    // A port in use, or inside a range Windows reserves (Hyper-V and WinNAT
    // do: "access denied", os error 10013), just means trying another one.
    let unusable =
        |e: &std::io::Error| matches!(e.kind(), std::io::ErrorKind::AddrInUse | std::io::ErrorKind::PermissionDenied);
    for _ in 0..12 {
        let port = internet::random_port();
        let mut out = PublicBind::default();
        let mut taken = false;
        if let Some(ip) = v4 {
            match orbit_network::public_endpoint(SocketAddr::from((ip, port)), identity, tuning) {
                Ok(ep) => {
                    out.endpoints.push(ep);
                    out.v4 = Some(SocketAddrV4::new(ip, port));
                }
                Err(orbit_network::EndpointError::Bind(e)) if unusable(&e) => taken = true,
                Err(e) => tracing::info!(error = %e, "no internet endpoint on IPv4"),
            }
        }
        if let Some(ip) = v6
            && !taken
        {
            match orbit_network::public_endpoint(SocketAddr::from((ip, port)), identity, tuning) {
                Ok(ep) => {
                    out.endpoints.push(ep);
                    out.v6 = Some(SocketAddrV6::new(ip, port, 0, 0));
                }
                Err(orbit_network::EndpointError::Bind(e)) if unusable(&e) => taken = true,
                Err(e) => tracing::info!(error = %e, "no internet endpoint on IPv6"),
            }
        }
        if !taken {
            return out;
        }
    }
    tracing::info!("no usable port for internet access");
    PublicBind::default()
}

/// Internet rooms: asks the router for a way in, adds it to the invite,
/// keeps the lease alive while the room lives.
async fn internet_task(shared: Arc<Shared>, lan: Option<SocketAddrV4>, v6: Option<SocketAddrV6>) {
    (shared.on_event)(HostEvent::Internet(InternetStatus::Preparing));
    let opened = tokio::task::spawn_blocking(move || internet::open(lan, v6)).await.ok();
    let (access, cgnat) = opened.map_or((None, false), |(access, cgnat)| (Some(access), cgnat));
    let mut mapped = access.as_ref().and_then(RouterAccess::status);
    let status = {
        let mut st = shared.lock();
        if st.closed {
            if let Some(access) = access {
                access.close();
            }
            return;
        }
        st.mapping = access.clone();
        let status = publish_access(&shared, &mut st, None, mapped, cgnat);
        // Sockets nobody outside can reach would only widen what the LAN sees.
        let mut public = shared.public.lock().unwrap_or_else(|p| p.into_inner());
        public.retain(|ep| {
            let keep = ep.local_addr().is_ok_and(
                |a| matches!(status, InternetStatus::Ready { ipv4, ipv6, .. } if if a.is_ipv4() { ipv4 } else { ipv6 }),
            );
            if !keep {
                ep.close(CloseCode::RoomClosed.varint(), b"");
            }
            keep
        });
        status
    };
    tracing::info!(?status, "internet access");
    (shared.on_event)(HostEvent::Internet(status));
    let Some(access) = access else { return };
    while let Some(delay) = access.renew_after() {
        tokio::select! {
            biased;
            () = shared.stop_router_renewal.notified() => return,
            () = tokio::time::sleep(delay) => {}
        }
        let renewal = access.clone();
        let Ok(current) = tokio::task::spawn_blocking(move || {
            renewal.renew();
            renewal.status()
        })
        .await
        else {
            return;
        };
        let mut st = shared.lock();
        if st.closed {
            return;
        }
        if current != mapped {
            let status = publish_access(&shared, &mut st, mapped, current, cgnat);
            if !st.public_locked {
                (shared.on_event)(HostEvent::Internet(status));
            }
            let (before, after) = (mapped.and_then(|s| s.ipv4), current.and_then(|s| s.ipv4));
            if before.is_some() && after.is_some() && before != after {
                (shared.on_event)(HostEvent::InternetAddressMoved);
            }
        }
        mapped = current;
    }
}

fn publish_access(
    shared: &Shared,
    st: &mut HostState,
    previous: Option<AccessStatus>,
    current: Option<AccessStatus>,
    cgnat: bool,
) -> InternetStatus {
    if let Some(old) = previous.and_then(|s| s.ipv4).map(SocketAddr::V4) {
        st.addrs.retain(|a| *a != old);
    }
    if let Some(new) = current.and_then(|s| s.ipv4).map(SocketAddr::V4) {
        st.addrs.push(new);
    }
    // The PC's own public addresses (no IPv4 mapping needed) are already listed.
    let ipv4 = st.addrs.iter().skip(1).any(|a| a.is_ipv4());
    let ipv6 = st.addrs.iter().any(|a| a.is_ipv6());
    if let Some((_, secret)) = st.secrets.last_key_value() {
        let invite = shared.make_invite(&st.addrs, secret);
        if invite != st.invite {
            st.invite = invite;
            (shared.on_event)(HostEvent::InviteChanged {
                invite: st.invite.clone(),
                expires_unix: st.invite_expires_unix,
            });
        }
    }
    if ipv4 || ipv6 {
        InternetStatus::Ready {
            ipv4,
            ipv6,
            ipv6_opened: current.is_some_and(|s| s.ipv6_opened),
            permanent_port: current.and_then(|s| s.permanent_port),
        }
    } else {
        InternetStatus::Unavailable { cgnat }
    }
}

/// Decrements the count of internet handshakes in progress when dropped.
struct Inflight<'a>(Option<&'a AtomicUsize>);

impl Drop for Inflight<'_> {
    fn drop(&mut self) {
        if let Some(n) = self.0 {
            n.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

async fn accept_loop(shared: Arc<Shared>, endpoint: quinn::Endpoint, public: bool) {
    // Diagnostics for "nobody gets in over the internet": whether attempts
    // reach Orbit at all (if not, the router or a firewall stops them).
    // Rate-limited, and never with the address.
    let mut noted: [Option<Instant>; 2] = [None, None];
    let mut note = |i: usize, msg: &str| {
        if noted[i].is_none_or(|t| t.elapsed() > Duration::from_secs(30)) {
            noted[i] = Some(Instant::now());
            tracing::info!("{msg}");
        }
    };
    while let Some(incoming) = endpoint.accept().await {
        if public {
            shared.public_seen[usize::from(incoming.remote_address_validated())].fetch_add(1, Ordering::Relaxed);
            note(
                usize::from(incoming.remote_address_validated()),
                if incoming.remote_address_validated() {
                    "internet join attempt answered the address check"
                } else {
                    "internet join attempt reached Orbit"
                },
            );
            let shut = {
                let st = shared.lock();
                st.closed || st.public_locked
            };
            if shut {
                incoming.ignore();
                continue;
            }
            // Prove the source address first (stateless Retry, one extra
            // round trip at join only): spoofed floods cost nothing and
            // can't get someone else's address blocked.
            if !incoming.remote_address_validated() {
                if incoming.may_retry() {
                    let _ = incoming.retry();
                } else {
                    incoming.ignore();
                }
                continue;
            }
            if shared.public_inflight.load(Ordering::Relaxed) >= MAX_PUBLIC_HANDSHAKES {
                incoming.ignore();
                continue;
            }
        }
        let ip = incoming.remote_address().ip();
        let allowed = {
            let mut st = shared.lock();
            !st.closed && st.limiter.allow(admission_key(ip), Instant::now())
        };
        if !allowed {
            tracing::debug!("connection attempt refused by admission limiter");
            incoming.refuse();
            continue;
        }
        if public {
            shared.public_inflight.fetch_add(1, Ordering::Relaxed);
        }
        tokio::spawn(admit(shared.clone(), incoming, public));
    }
}

/// Internet joins wait here for the host. Returns whether to let them in.
async fn approve(
    shared: &Shared,
    conn: &quinn::Connection,
    send: &mut quinn::SendStream,
    name: &DisplayName,
    ip: IpAddr,
) -> bool {
    let (tx, rx) = oneshot::channel();
    let req = {
        let mut st = shared.lock();
        (!st.closed && st.pending.len() < MAX_PENDING).then(|| {
            let req = st.next_req;
            st.next_req += 1;
            st.pending.insert(req, tx);
            req
        })
    };
    let Some(req) = req else {
        reject(conn, send, RejectReason::RoomFull).await;
        return false;
    };
    if write_message(send, &HostMessage::Waiting).await.is_err() {
        shared.lock().pending.remove(&req);
        return false;
    }
    tracing::info!(req, "join request waiting for the host");
    (shared.on_event)(HostEvent::JoinRequest { req, name: name.to_string() });
    let accepted = tokio::select! {
        r = timeout(APPROVAL_TIMEOUT, rx) => matches!(r, Ok(Ok(true))),
        _ = conn.closed() => false,
    };
    if shared.lock().pending.remove(&req).is_some() {
        (shared.on_event)(HostEvent::JoinRequestGone { req });
    }
    if !accepted {
        tracing::info!(req, "join request declined");
        // Cancelling a join or closing a room is not a failed credential.
        // Do not punish a user who backs out and immediately tries again.
        if conn.close_reason().is_none() && !shared.lock().closed {
            shared.lock().limiter.record_failure(admission_key(ip), Instant::now());
            reject(conn, send, RejectReason::Denied).await;
        }
    }
    accepted
}

async fn reject(conn: &quinn::Connection, send: &mut quinn::SendStream, reason: RejectReason) {
    let _ = write_message(send, &HostMessage::Reject(reason)).await;
    let _ = send.finish();
    tokio::time::sleep(Duration::from_millis(100)).await;
    conn.close(CloseCode::Rejected.varint(), b"rejected");
}

async fn admit(shared: Arc<Shared>, incoming: quinn::Incoming, public: bool) {
    let _inflight = Inflight(public.then_some(&shared.public_inflight));
    let ip = incoming.remote_address().ip();
    let fail = |shared: &Shared| shared.fail(ip, public);
    let conn = match incoming.accept() {
        Ok(connecting) => match timeout(HANDSHAKE_TIMEOUT, connecting).await {
            Ok(Ok(c)) => c,
            _ => return fail(&shared),
        },
        Err(_) => return,
    };
    let (mut send, mut recv) = match timeout(HELLO_TIMEOUT, conn.accept_bi()).await {
        Ok(Ok(s)) => s,
        // A viewer trying several addresses hangs up on the slower ones.
        Ok(Err(quinn::ConnectionError::ApplicationClosed(_))) => return,
        _ => {
            conn.close(CloseCode::ProtocolError.varint(), b"");
            return fail(&shared);
        }
    };
    let hello = match timeout(HELLO_TIMEOUT, read_message::<ClientMessage>(&mut recv)).await {
        Ok(Ok(m)) => m,
        _ => {
            conn.close(CloseCode::ProtocolError.varint(), b"");
            return fail(&shared);
        }
    };
    let ClientMessage::Hello { protocol, room_id, auth, name, resume, codecs } = hello else {
        conn.close(CloseCode::ProtocolError.varint(), b"");
        return fail(&shared);
    };
    if protocol != PROTOCOL_VERSION {
        return reject(&conn, &mut send, RejectReason::UnsupportedVersion).await;
    }
    if room_id != shared.room_id.0 {
        fail(&shared);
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

    // From the internet (or always, if the host asked), a new member (not
    // someone coming back) needs the host's yes. Checked first so a bad
    // invite never bothers the host.
    if public || shared.settings.approve_all {
        let new_member = {
            let mut st = shared.lock();
            validate(&mut st, &exporter, &auth, resume).and_then(|(_, resumed)| {
                let full = st.viewers.len() >= usize::from(shared.settings.max_viewers);
                if resumed.is_none() && full { Err(RejectReason::RoomFull) } else { Ok(resumed.is_none()) }
            })
        };
        match new_member {
            Err(reason) => {
                if reason == RejectReason::BadCredentials {
                    fail(&shared);
                }
                return reject(&conn, &mut send, reason).await;
            }
            Ok(true) => {
                if !approve(&shared, &conn, &mut send, &name, ip).await {
                    return;
                }
            }
            Ok(false) => {}
        }
    }

    // Decide admission under the lock; perform I/O after releasing it.
    let decision = {
        let mut st = shared.lock();
        decide(&shared, &mut st, &exporter, &auth, resume, ip, name.clone(), codecs, &conn, public)
    };
    let admitted = match decision {
        Err(reason) => {
            if reason == RejectReason::BadCredentials {
                fail(&shared);
            }
            tracing::info!(?reason, "join rejected");
            return reject(&conn, &mut send, reason).await;
        }
        Ok(a) => a,
    };

    shared.lock().limiter.record_success(admission_key(ip));
    let id = admitted.id;
    tracing::info!(id, resumed = admitted.resumed, "viewer admitted");

    // Control messages must never wait behind video.
    let _ = send.set_priority(i32::MAX);
    let can_present = shared.lock().allow_presenting;
    let welcome = HostMessage::Welcome { participant_id: id, session_token: admitted.token.0, can_present };
    if write_message(&mut send, &welcome).await.is_err() {
        conn.close(CloseCode::Normal.varint(), b"join cancelled");
        remove_connection(&shared, id, &conn, false, admitted.resumed);
        return;
    }
    {
        let mut st = shared.lock();
        // The room may have closed, or this connection may have been replaced
        // while Welcome was being written.
        if st.closed || !st.viewers.get(&id).is_some_and(|v| v.conn.stable_id() == conn.stable_id()) {
            return;
        }
        // Codec capability first: a presenter joining picks its codec from it.
        shared.update_codecs(&mut st);
        let _ = admitted.control_tx_clone.try_send(HostMessage::RoomCodecs { codecs: st.room_codecs });
        // Roster first, so screens arrive with their presenter's name known.
        shared.broadcast_roster(&st);
        if admitted.resumed {
            shared.broadcast_contact_peers(&st);
        }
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

    remove_connection(&shared, id, &conn, true, true);
}

/// Release a reserved slot on every exit, even if Welcome never arrived.
/// Stable connection IDs ensure an old connection cannot evict a resumed one.
fn remove_connection(shared: &Shared, id: u32, conn: &quinn::Connection, announced: bool, resumable: bool) {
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
        if resumable && (!announced || reason == LeaveReason::ConnectionLost) {
            st.departed.insert(v.token.0, Departed { id, secret_epoch: v.secret_epoch, at: Instant::now() });
        }
        shared.end_stream(&mut st, id);
        shared.broadcast_roster(&st);
        shared.broadcast_contact_peers(&st);
        shared.update_all_demands(&mut st);
        shared.update_codecs(&mut st);
        drop(st);
        tracing::info!(id, ?reason, "viewer left");
        if announced {
            (shared.on_event)(HostEvent::Left { id, name: v.name.to_string(), reason });
        }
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

/// Keep only the current key and keys needed to resume live/recent peers.
fn prune_secrets(st: &mut HostState) {
    st.departed.retain(|_, d| d.at.elapsed() < RESUME_WINDOW);
    if st.secrets.len() <= 1 {
        return;
    }
    let Some((&current, _)) = st.secrets.last_key_value() else { return };
    let (viewers, departed) = (&st.viewers, &st.departed);
    st.secrets.retain(|epoch, _| {
        *epoch == current
            || viewers.values().any(|v| v.secret_epoch == *epoch)
            || departed.values().any(|d| d.secret_epoch == *epoch)
    });
}

/// Validates the current invite or the exact key associated with a resume
/// token. There is no linear scan of all previously generated invitations.
fn validate(
    st: &mut HostState,
    exporter: &[u8],
    auth: &[u8; 32],
    resume: Option<[u8; 16]>,
) -> Result<(usize, Option<u32>), RejectReason> {
    if st.closed {
        return Err(RejectReason::BadCredentials);
    }
    let (&current_epoch, current) = st.secrets.last_key_value().ok_or(RejectReason::BadCredentials)?;
    st.departed.retain(|_, d| d.at.elapsed() < RESUME_WINDOW);
    let resumed = resume.and_then(|t| {
        st.viewers
            .iter()
            .find(|(_, v)| v.token.0 == t)
            .map(|(id, v)| (*id, v.secret_epoch))
            .or_else(|| st.departed.get(&t).map(|d| (d.id, d.secret_epoch)))
    });
    if let Some((id, epoch)) = resumed
        && st.secrets.get(&epoch).is_some_and(|s| verify_auth_tag(s, exporter, auth))
    {
        if resume.is_some_and(|t| st.removed_tokens.contains(&t)) {
            return Err(RejectReason::Removed);
        }
        // A valid resumption is unaffected by expiry, rotation or room lock.
        return Ok((epoch, Some(id)));
    }
    if !verify_auth_tag(current, exporter, auth) {
        return Err(RejectReason::BadCredentials);
    }
    if resume.is_some_and(|t| st.removed_tokens.contains(&t)) {
        return Err(RejectReason::Removed);
    }
    if st.admissions_locked {
        return Err(RejectReason::Denied);
    }
    if unix_now() >= st.invite_expires_unix {
        return Err(RejectReason::Expired);
    }
    Ok((current_epoch, None))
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
    codecs: CodecSet,
    conn: &quinn::Connection,
    public: bool,
) -> Result<Admitted, RejectReason> {
    let (epoch, resumed_id) = validate(st, exporter, auth, resume)?;
    if resumed_id.is_none() && st.viewers.len() >= usize::from(shared.settings.max_viewers) {
        return Err(RejectReason::RoomFull);
    }

    // Reserve the next secret before admitting anybody. Concurrent new
    // connections cannot consume the same code; both validation and rotation
    // occur under HostState's existing admission lock. No per-frame changes.
    let next_secret = if resumed_id.is_none() && st.single_use_invites {
        Some(RoomSecret::generate().map_err(|_| RejectReason::Denied)?)
    } else {
        None
    };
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
            point_at: None,
            contact_at: None,
            contact_capable: !public && orbit_network::contact_extension(conn),
            contact_code: None,
            codecs,
            dropped_total: dropped.clone(),
            report: None,
            last_tx_bytes: stats.udp_tx.bytes,
            last_rx_bytes: stats.udp_rx.bytes,
            last_lost: stats.path.lost_packets,
            last_sent: stats.path.sent_packets,
            last_dropped: 0,
        },
    );
    if let Some(secret) = next_secret {
        shared.rotate_invite(st, secret);
    }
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
        let message = read_message::<ClientMessage>(&mut recv).await;
        let mut st = shared.lock();
        if st.closed || !st.viewers.get(&id).is_some_and(|v| v.conn.stable_id() == conn.stable_id()) {
            break;
        }
        match message {
            Ok(ClientMessage::RequestKeyframe { stream }) => {
                let lite_only = st.streams.get(&stream).is_some_and(|e| e.lite_only);
                let Some(v) = st.viewers.get_mut(&id) else { continue };
                let Some(sub) = v.subs.get(&stream).copied() else { continue };
                v.waiting.insert(stream);
                let tier = if v.lite || sub.light || lite_only { Tier::Lite } else { Tier::Main };
                shared.request_keyframe(&mut st, stream, tier);
            }
            Ok(ClientMessage::Report(r)) => {
                if let Some(v) = st.viewers.get_mut(&id) {
                    v.report = Some(r);
                }
            }
            Ok(ClientMessage::Subscribe(list)) => {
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
                if let Some(v) = st.viewers.get_mut(&id) {
                    v.presenting = false;
                }
                shared.end_stream(&mut st, id);
                shared.update_all_demands(&mut st);
            }
            Ok(ClientMessage::UploadLimited(limited)) => {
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
            Ok(ClientMessage::AllowPointing(allowed)) => {
                shared.set_pointing(&mut st, id, allowed);
            }
            Ok(ClientMessage::Point { stream, x, y }) => {
                let Some(v) = st.viewers.get_mut(&id) else { continue };
                if v.point_at.is_some_and(|t| t.elapsed() < POINT_INTERVAL) {
                    continue;
                }
                v.point_at = Some(Instant::now());
                shared.point(&st, stream, id, x, y);
            }
            Ok(ClientMessage::ContactPresence(raw)) => {
                let scope = st.contact_scope;
                let host_contact = st.host_contact;
                let Some(v) = st.viewers.get(&id) else { continue };
                if !v.contact_capable || v.conn.stable_id() != conn.stable_id() || conn.remote_address().ip() != v.ip {
                    continue;
                }
                if raw.is_none() && v.contact_code.is_none() {
                    continue;
                }
                if raw.is_some() && v.contact_at.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) {
                    continue;
                }
                // Check the route against the transport's observed address.
                // Do not let one participant impersonate another's code.
                let code = raw
                    .as_deref()
                    .filter(|s| s.len() <= 96)
                    .and_then(ContactCode::decode)
                    .filter(|c| IpAddr::V4(c.address) == v.ip && scope.is_some_and(|s| s.allows(c.address)))
                    .filter(|c| {
                        !host_contact.is_some_and(|h| h.fingerprint.matches(&c.fingerprint))
                            && !st.viewers.iter().any(|(&other, p)| {
                                other != id && p.contact_code.is_some_and(|x| x.fingerprint.matches(&c.fingerprint))
                            })
                    });
                let Some(v) = st.viewers.get_mut(&id) else { continue };
                if raw.is_some() {
                    v.contact_at = Some(Instant::now());
                }
                v.contact_code = code;
                shared.broadcast_contact_peers(&st);
            }
            Ok(ClientMessage::Hello { .. }) => {
                conn.close(CloseCode::ProtocolError.varint(), b"");
                break;
            }
            Err(_) => break,
        }
    }
    // A peer can end its control stream without closing QUIC. Do not keep
    // its room slot and media tasks alive indefinitely in that case.
    if conn.close_reason().is_none() {
        conn.close(CloseCode::ProtocolError.varint(), b"control stream ended");
    }
    let _ = conn.closed().await;
}

enum Upload {
    Started { tier: Tier, epoch: u32, seq: u64 },
    Failed { tier: Tier, epoch: u32, seq: u64 },
    Frame(Tier, EncodedVideoFrame),
}

/// Receives a presenter's frames, restores their order per encode, and
/// relays them. Frames from a participant that is not presenting are dropped.
async fn uplink_video(shared: Arc<Shared>, id: u32, conn: quinn::Connection) {
    let (tx, mut rx) = mpsc::channel::<Upload>(32);
    let reader = tokio::spawn(receive_video_streams(conn.clone(), move |stream| {
        let tx = tx.clone();
        async move {
            let mut started = None;
            let r = read_video_frame_tracked(stream, |_, tier, epoch, seq| {
                started = Some((tier, epoch, seq));
                let _ = tx.try_send(Upload::Started { tier, epoch, seq });
            })
            .await;
            match r {
                Ok(u) => {
                    let _ = tx.send(Upload::Frame(u.tier, u.frame)).await;
                }
                Err(_) => {
                    if let Some((tier, epoch, seq)) = started {
                        let _ = tx.send(Upload::Failed { tier, epoch, seq }).await;
                    }
                }
            }
        }
    }));
    let mut order = [Reorder::new(), Reorder::new()];
    let mut steps = Vec::new();
    loop {
        let deadline = order.iter().filter_map(Reorder::deadline).min();
        tokio::select! {
            m = rx.recv() => {
                let Some(m) = m else { break };
                match m {
                    Upload::Started { tier, epoch, seq } => {
                        if current_upload(&shared, id, &conn, epoch) {
                            order[tier.index()].started(epoch, seq);
                        }
                    }
                    Upload::Failed { tier, epoch, seq } => order[tier.index()].failed(epoch, seq),
                    Upload::Frame(tier, f) => {
                        if !current_upload(&shared, id, &conn, f.epoch) { continue; }
                        order[tier.index()].push(f, Instant::now(), &mut steps);
                        flush_uplink(&shared, id, &conn, tier, &mut steps);
                    }
                }
            }
            _ = conn.closed() => break,
            _ = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline.unwrap_or_else(Instant::now))), if deadline.is_some() => {
                let now = Instant::now();
                for t in [Tier::Main, Tier::Lite] {
                    let r = &mut order[t.index()];
                    if r.epoch().is_some_and(|e| !current_upload(&shared, id, &conn, e)) {
                        // A stopped presentation must not retain a gap and
                        // keep asking for keyframes after its epoch ended.
                        *r = Reorder::new();
                        continue;
                    }
                    r.tick(now, &mut steps);
                    flush_uplink(&shared, id, &conn, t, &mut steps);
                }
            }
        }
    }
    reader.abort();
}

fn current_upload(shared: &Shared, id: u32, conn: &quinn::Connection, epoch: u32) -> bool {
    let st = shared.lock();
    st.viewers.get(&id).is_some_and(|v| v.presenting && v.conn.stable_id() == conn.stable_id())
        && st.streams.get(&id).is_some_and(|s| s.info.epoch == epoch)
}

fn flush_uplink(shared: &Shared, id: u32, conn: &quinn::Connection, tier: Tier, steps: &mut Vec<Step>) {
    if steps.is_empty() {
        return;
    }
    let mut st = shared.lock();
    let presenting = st.viewers.get(&id).is_some_and(|v| v.presenting && v.conn.stable_id() == conn.stable_id());
    if !presenting {
        steps.clear();
        return;
    }
    for s in steps.drain(..) {
        match s {
            Step::Deliver(f) => shared.relay_video(&mut st, id, tier, f),
            Step::NeedKeyframe => shared.request_keyframe(&mut st, id, tier),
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
        if !st.viewers.get(&id).is_some_and(|v| v.presenting && v.conn.stable_id() == conn.stable_id())
            || packet.epoch != e.info.epoch
            || e.info.audio.is_none()
        {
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
        prune_secrets(&mut st);
        let now = Instant::now();
        let mut stats = Vec::with_capacity(st.viewers.len());
        let mut asks: Vec<(u32, Tier)> = Vec::new();
        let lite_only: HashSet<u32> = st.streams.iter().filter(|(_, e)| e.lite_only).map(|(s, _)| *s).collect();
        let full: HashMap<u32, StreamInfo> =
            st.streams.iter().filter(|(_, e)| !e.lite_only).map(|(s, e)| (*s, e.info)).collect();
        for (id, v) in st.viewers.iter_mut() {
            let s = v.conn.stats();
            let tx = s.udp_tx.bytes - v.last_tx_bytes.min(s.udp_tx.bytes);
            let rx = s.udp_rx.bytes.saturating_sub(v.last_rx_bytes);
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
                recv_mbps: rx as f32 * 8.0 / 1_000_000.0,
                dropped_frames: (dropped - v.last_dropped.min(dropped)) as u64,
                report: v.report,
                lite: v.lite,
                lite_kbps,
                main_kbps: main_kbps.filter(|k| !v.lite && main.is_some_and(|i| *k < i.kbps)),
                delay_ms: tick.delay_ms,
                internet: v.conn.local_ip().is_some_and(|ip| ip != shared.local_addr.ip()),
                watching: v.subs.len(),
            });
            v.last_tx_bytes = s.udp_tx.bytes;
            v.last_rx_bytes = s.udp_rx.bytes;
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

#[cfg(test)]
mod tests {
    use super::*;
    use orbit_security::auth_tag;

    fn settings() -> HostSettings {
        HostSettings {
            bind: "127.0.0.1:0".parse().unwrap(),
            host_name: DisplayName::parse("Host").unwrap(),
            max_viewers: 4,
            invite_lifetime: Duration::from_secs(60),
            idle_timeout: Duration::from_secs(10),
            allow_presenting: true,
            codecs: CodecSet::NONE,
            internet: false,
            saved: None,
            approve_all: false,
        }
    }

    fn start(settings: HostSettings) -> HostRoom {
        HostRoom::start(&Handle::current(), settings, Arc::new(|_| {})).unwrap()
    }

    // A new invite must not accept an old code, but the people already in
    // the room must still be able to resume using their own session tokens.
    #[tokio::test]
    async fn rotation_keeps_only_resumable_secrets() {
        let room = start(settings());
        let old = Invite::decode(&room.invite().0).unwrap();
        let exporter = [7u8; AUTH_TAG_LEN];
        let old_auth = auth_tag(&old.secret, &exporter);
        let token = [9u8; 16];
        {
            let mut st = room.shared.lock();
            assert_eq!(validate(&mut st, &exporter, &old_auth, None), Ok((0, None)));
            st.departed.insert(token, Departed { id: 2, secret_epoch: 0, at: Instant::now() });
        }
        room.regenerate_invite(|_| unreachable!("temporary room")).unwrap();
        let new = Invite::decode(&room.invite().0).unwrap();
        let new_auth = auth_tag(&new.secret, &exporter);
        {
            let mut st = room.shared.lock();
            assert_eq!(validate(&mut st, &exporter, &old_auth, None), Err(RejectReason::BadCredentials));
            assert_eq!(validate(&mut st, &exporter, &new_auth, None), Ok((1, None)));
            st.admissions_locked = true;
            assert_eq!(validate(&mut st, &exporter, &old_auth, Some(token)), Ok((0, Some(2))));
            assert_eq!(validate(&mut st, &exporter, &new_auth, None), Err(RejectReason::Denied));
            st.departed.clear();
            prune_secrets(&mut st);
            assert_eq!(st.secrets.len(), 1);
            assert_eq!(validate(&mut st, &exporter, &old_auth, Some(token)), Err(RejectReason::BadCredentials));
        }
    }

    #[tokio::test]
    async fn copying_expired_invite_renews_once_and_close_invalidates_it() {
        let room = start(settings());
        let previous = room.invite().0;
        room.shared.lock().invite_expires_unix = 0;
        let fresh = room.invite_for_share().unwrap();
        assert_ne!(fresh.0, previous);
        assert!(fresh.1 > unix_now());
        assert_eq!(room.invite_for_share().unwrap(), fresh);
        room.set_admissions_locked(true);
        assert!(matches!(room.invite_for_share(), Err(HostError::NotAccepting)));
        room.close();
        assert!(matches!(room.invite_for_share(), Err(HostError::NotAccepting)));
        assert!(room.shared.lock().secrets.is_empty());
    }

    #[tokio::test]
    async fn cloned_fixed_credentials_survive_and_rotation_is_transactional() {
        let saved = Arc::new(SavedRoom::generate().unwrap());
        let mut config = settings();
        config.saved = Some(saved.clone());
        let first = start(config.clone());
        let other = start(config);
        assert!(first.fixed() && other.fixed());
        let old = Invite::decode(&first.invite().0).unwrap();
        let repeated = Invite::decode(&other.invite().0).unwrap();
        assert_eq!(old.pin, repeated.pin);
        let exporter = [8u8; AUTH_TAG_LEN];
        assert_eq!(auth_tag(&old.secret, &exporter), auth_tag(&repeated.secret, &exporter));
        let before = first.invite();
        assert!(
            first
                .regenerate_invite(|mut bytes| {
                    bytes.fill(0);
                    false
                })
                .is_err()
        );
        assert_eq!(first.invite(), before);
        let mut persisted = None;
        first
            .regenerate_invite(|mut bytes| {
                persisted = SavedRoom::from_bytes(&bytes);
                bytes.fill(0);
                persisted.is_some()
            })
            .unwrap();
        let updated = Invite::decode(&first.invite().0).unwrap();
        let persisted = persisted.unwrap();
        assert_eq!(updated.pin, persisted.identity.pin());
        assert_eq!(auth_tag(&updated.secret, &exporter), auth_tag(&persisted.secret, &exporter));
        assert_ne!(first.invite().0, before.0);
    }

    #[tokio::test]
    async fn a_closed_room_releases_its_port_even_with_a_retained_media_handle() {
        let old = start(settings());
        let mut next = settings();
        next.bind = old.local_addr();
        let previous_invite = old.invite().0;
        let retained = old.media();
        old.close();
        drop(old);
        let reopened = timeout(Duration::from_secs(4), async {
            loop {
                match HostRoom::start(&Handle::current(), next.clone(), Arc::new(|_| {})) {
                    Ok(room) => break room,
                    Err(HostError::Endpoint(orbit_network::EndpointError::Bind(e)))
                        if e.kind() == std::io::ErrorKind::AddrInUse =>
                    {
                        tokio::time::sleep(Duration::from_millis(40)).await;
                    }
                    Err(e) => panic!("unexpected room start failure: {e}"),
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(reopened.local_addr(), next.bind);
        assert_ne!(reopened.invite().0, previous_invite);
        drop(retained);
    }

    #[tokio::test]
    async fn cancelling_pending_approval_releases_room_slot() {
        use crate::viewer::{EndReason, ViewerEvent, ViewerSession, ViewerSettings};
        let mut config = settings();
        config.approve_all = true;
        let room = start(config);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let viewer = ViewerSession::start(
            &Handle::current(),
            ViewerSettings {
                invite: Invite::decode(&room.invite().0).unwrap(),
                name: DisplayName::parse("Viewer").unwrap(),
                connect_timeout: Duration::from_secs(3),
                idle_timeout: Duration::from_secs(10),
                codecs: CodecSet::NONE,
            },
            MediaRouter::new(),
            Arc::new(move |e| {
                let _ = tx.send(e);
            }),
        );
        timeout(Duration::from_secs(8), async {
            loop {
                match rx.recv().await.unwrap() {
                    ViewerEvent::Waiting => break,
                    ViewerEvent::Ended(reason) => panic!("unexpected join end: {reason:?}"),
                    _ => {}
                }
            }
        })
        .await
        .unwrap();
        viewer.leave();
        timeout(Duration::from_secs(3), async {
            loop {
                if let ViewerEvent::Ended(reason) = rx.recv().await.unwrap() {
                    assert_eq!(reason, EndReason::Left);
                    break;
                }
            }
            while !room.shared.lock().pending.is_empty() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(room.viewer_count(), 0);
    }
}

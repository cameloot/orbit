//! A participant's session: joins a room, receives the screens it subscribed
//! to, optionally shares its own screen (uploaded once to the host), and
//! survives network interruptions by resuming its identity.

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use orbit_core::{Demand, DisplayName, EncodedAudioPacket, EncodedVideoFrame, StreamInfo, Tier};
use orbit_network::{
    ClientMessage, CloseCode, ContactPeer, HostMessage, MAX_INVITE_LEN, MAX_STREAMS, PROTOCOL_VERSION, PeerInfo,
    RejectReason, Subscription, TransportTuning, ViewerReport, decode_audio_datagram, encode_audio_datagram,
    read_message, read_video_frame_tracked, stream_info_valid, write_message,
};
use orbit_security::{AUTH_TAG_LEN, CertPin, EXPORTER_LABEL, Invite, auth_tag};
use tokio::runtime::Handle;
use tokio::sync::{Notify, mpsc};
use tokio::task::JoinHandle;
use tokio::time::timeout;

use crate::EventSink;
use crate::link::{LITE_MAX_KBPS, LITE_MIN_KBPS, Link};
use crate::receive::receive_video_streams;
use crate::reorder::{Reorder, Step};
use crate::router::{Delivery, MediaRouter};
use crate::sender::{Flow, Outgoing, lock_link, run_sender};

const RECONNECT_BACKOFF: [u64; 6] = [500, 1_000, 2_000, 3_000, 5_000, 8_000];
const RECONNECT_BUDGET: Duration = Duration::from_secs(60);
const WELCOME_TIMEOUT: Duration = Duration::from_secs(6);
/// Waiting for the host to accept a join from the internet.
const APPROVAL_WAIT: Duration = Duration::from_secs(100);
/// Delay between trying one invite address and the next.
const ADDRESS_STAGGER: Duration = Duration::from_millis(300);
/// Frames queued between the presenter's encoder and its upload task.
const UPLOAD_QUEUE: usize = 8;

#[derive(Debug, Clone)]
pub struct ViewerSettings {
    pub invite: Invite,
    pub name: DisplayName,
    pub connect_timeout: Duration,
    pub idle_timeout: Duration,
    /// Codecs this PC decodes in hardware besides H.264.
    pub codecs: orbit_core::CodecSet,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct NetStats {
    pub rtt_ms: u32,
    pub loss_pct: f32,
    pub recv_mbps: f32,
    /// Upload while sharing.
    pub send_mbps: f32,
    /// Sharing: the upload only carries the light encode.
    pub upload_limited: bool,
    pub upload_kbps: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EndReason {
    Left,
    RoomClosed,
    Removed,
    Rejected(RejectReason),
    Expired,
    /// The host never answered (firewall, different VPN, room closed).
    Timeout,
    /// TLS failed: the invite does not match the room at that address.
    WrongRoom,
    Unreachable,
    ConnectionLost,
    /// The host handed the room over: it continues at this invite.
    Moved(String),
}

#[derive(Debug, Clone)]
pub enum ViewerEvent {
    Connecting {
        attempt: u32,
    },
    Joined {
        participant_id: u32,
        resumed: bool,
        can_present: bool,
    },
    Roster(Vec<PeerInfo>),
    ContactPeers {
        peers: Vec<ContactPeer>,
        remote: std::net::Ipv4Addr,
    },
    StreamStarted {
        stream: u32,
        info: StreamInfo,
    },
    StreamStopped {
        stream: u32,
    },
    Stats(NetStats),
    /// The host refused this participant's sharing.
    PresentDenied,
    /// The host stopped this participant's sharing.
    PresentStopped,
    PresentPolicy {
        allowed: bool,
    },
    /// What every participant decodes (choose the share codec).
    RoomCodecs {
        codecs: orbit_core::CodecSet,
    },
    /// The host is leaving and asks this participant to take the room over:
    /// open a room at `address` and answer with the invite.
    HandOver {
        address: std::net::IpAddr,
    },
    /// The host withdrew its handover request.
    HandoverCancel,
    /// Joining over the internet: waiting for the host to accept.
    Waiting,
    /// Someone marked a point on a screen this participant watches or shares.
    Pointed {
        stream: u32,
        from: u32,
        x: u16,
        y: u16,
    },
    /// The presenter of `stream` allowed or blocked pointing at it.
    Pointing {
        stream: u32,
        allowed: bool,
    },
    Ended(EndReason),
}

enum Command {
    RequestKeyframe(u32),
    Report(ViewerReport),
    Subscribe(Vec<Subscription>),
    Present(Option<StreamInfo>),
    UploadLimited(bool),
    HandoverReady(String),
    HandoverFailed,
    Leave,
    Point(u32, u16, u16),
    AllowPointing(bool),
    ContactPresence(Option<(orbit_security::ContactCode, orbit_network::connect::PrivateScope)>),
}

/// Cheap handle for decode/playback threads and the UI.
#[derive(Clone)]
pub struct ViewerCommandHandle {
    tx: mpsc::UnboundedSender<Command>,
}

impl ViewerCommandHandle {
    pub fn request_keyframe(&self, stream: u32) {
        let _ = self.tx.send(Command::RequestKeyframe(stream));
    }

    pub fn report(&self, r: ViewerReport) {
        let _ = self.tx.send(Command::Report(r));
    }

    /// Screens to receive (replaces the previous set; kept across reconnects).
    pub fn subscribe(&self, list: Vec<Subscription>) {
        let _ = self.tx.send(Command::Subscribe(list));
    }

    /// Answer to a handover request: the invite of the room opened here.
    pub fn handover_ready(&self, invite: String) {
        let _ = self.tx.send(Command::HandoverReady(invite));
    }

    pub fn handover_failed(&self) {
        let _ = self.tx.send(Command::HandoverFailed);
    }
}

struct UplinkShared {
    me: AtomicU32,
    info: Mutex<Option<StreamInfo>>,
    queue: Mutex<Option<mpsc::Sender<Outgoing>>>,
    conn: Mutex<Option<quinn::Connection>>,
    /// Per encode: frames are held back until the next keyframe.
    wait_key: [AtomicBool; 2],
    keyframe: [AtomicBool; 2],
    /// What the host asks for (before this upload's own limits).
    demand: Mutex<Demand>,
    link: Arc<Mutex<Link>>,
    flow: Arc<Flow>,
    limited: AtomicBool,
    room_codecs: AtomicU8,
    dropped: Arc<AtomicUsize>,
    cmd: mpsc::UnboundedSender<Command>,
}

/// The participant's own screen: used by its capture/encode threads exactly
/// like the host's `MediaSink`. Never blocks.
#[derive(Clone)]
pub struct Uplink {
    inner: Arc<UplinkShared>,
}

/// Upload controller for the screen being shared (adapts its main bitrate).
fn upload_link(info: Option<StreamInfo>) -> Link {
    let mut l = Link::uplink(Instant::now());
    if let Some(i) = info {
        l.set_main(i.kbps, i.profile);
    }
    l
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl Uplink {
    /// Starts (`Some`) or stops (`None`) sharing. Kept across reconnects.
    pub fn present(&self, info: Option<StreamInfo>) {
        let u = &self.inner;
        *lock(&u.info) = info;
        *lock(&u.demand) = Demand::NONE;
        for i in 0..2 {
            u.wait_key[i].store(true, Ordering::Relaxed);
            u.keyframe[i].store(true, Ordering::Relaxed);
        }
        u.limited.store(false, Ordering::Relaxed);
        *lock_link(&u.link) = upload_link(info);
        let _ = u.cmd.send(Command::Present(info));
    }

    /// Lets others point at the shared screen, or stops it (no restart).
    pub fn allow_pointing(&self, allowed: bool) {
        let u = &self.inner;
        if let Some(i) = lock(&u.info).as_mut() {
            i.pointing = allowed;
        }
        let _ = u.cmd.send(Command::AllowPointing(allowed));
    }

    pub fn send_video(&self, tier: Tier, frame: EncodedVideoFrame) {
        let u = &self.inner;
        let me = u.me.load(Ordering::Relaxed);
        if me == u32::MAX || lock(&u.info).is_none_or(|i| i.epoch != frame.epoch) {
            return;
        }
        let i = tier.index();
        if u.wait_key[i].load(Ordering::Relaxed) && !frame.keyframe {
            return;
        }
        let keyframe = frame.keyframe;
        let sent = lock(&u.queue)
            .as_ref()
            .is_some_and(|q| q.try_send(Outgoing { lane: i as u32, stream: me, tier, frame }).is_ok());
        if sent {
            if keyframe {
                u.wait_key[i].store(false, Ordering::Relaxed);
            }
        } else {
            u.wait_key[i].store(true, Ordering::Relaxed);
            u.keyframe[i].store(true, Ordering::Relaxed);
            u.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn send_audio(&self, packet: &EncodedAudioPacket) {
        let u = &self.inner;
        let me = u.me.load(Ordering::Relaxed);
        if me == u32::MAX || lock(&u.info).is_none_or(|i| i.epoch != packet.epoch) {
            return;
        }
        if let Some(c) = lock(&u.conn).as_ref() {
            let _ = c.send_datagram(encode_audio_datagram(me, packet));
        }
    }

    pub fn take_keyframe_request(&self, tier: Tier) -> bool {
        self.inner.keyframe[tier.index()].swap(false, Ordering::Relaxed)
    }

    /// Encodes the room needs from this screen, limited by the upload.
    pub fn demand(&self) -> Demand {
        let u = &self.inner;
        let host = *lock(&u.demand);
        let Some(info) = *lock(&u.info) else { return Demand::NONE };
        let lite_cap = (info.kbps * 6 / 10).max(LITE_MIN_KBPS);
        let link = lock_link(&u.link);
        if u.limited.load(Ordering::Relaxed) {
            if host == Demand::NONE {
                return Demand::NONE;
            }
            let lite = host.lite_kbps.unwrap_or(LITE_MAX_KBPS).min(link.lite_kbps()).min(lite_cap);
            return Demand { main_kbps: None, lite_kbps: Some(lite) };
        }
        Demand {
            main_kbps: host.main_kbps.map(|m| m.min(link.scaled_main(info.kbps))),
            lite_kbps: host.lite_kbps.map(|l| l.min(lite_cap)),
        }
    }

    /// Codecs every participant decodes.
    pub fn room_codecs(&self) -> orbit_core::CodecSet {
        orbit_core::CodecSet(self.inner.room_codecs.load(Ordering::Relaxed))
    }

    fn presenting(&self) -> bool {
        lock(&self.inner.info).is_some()
    }
}

pub struct ViewerSession {
    tx: mpsc::UnboundedSender<Command>,
    uplink: Uplink,
    _task: JoinHandle<()>,
    closing: Arc<Notify>,
}

impl ViewerSession {
    pub fn start(
        rt: &Handle,
        settings: ViewerSettings,
        router: Arc<MediaRouter>,
        on_event: EventSink<ViewerEvent>,
    ) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let uplink = Uplink {
            inner: Arc::new(UplinkShared {
                me: AtomicU32::new(u32::MAX),
                info: Mutex::new(None),
                queue: Mutex::new(None),
                conn: Mutex::new(None),
                wait_key: [AtomicBool::new(true), AtomicBool::new(true)],
                keyframe: [AtomicBool::new(false), AtomicBool::new(false)],
                demand: Mutex::new(Demand::NONE),
                link: Arc::new(Mutex::new(Link::new(Instant::now()))),
                flow: Arc::new(Flow::default()),
                limited: AtomicBool::new(false),
                room_codecs: AtomicU8::new(0),
                dropped: Arc::new(AtomicUsize::new(0)),
                cmd: tx.clone(),
            }),
        };
        let closing = Arc::new(Notify::new());
        let task = rt.spawn(run(settings, router, uplink.clone(), on_event, rx, closing.clone()));
        Self { tx, uplink, _task: task, closing }
    }

    pub fn commands(&self) -> ViewerCommandHandle {
        ViewerCommandHandle { tx: self.tx.clone() }
    }

    /// The participant's own screen sharing.
    pub fn set_contact_presence(
        &self,
        route: Option<(orbit_security::ContactCode, orbit_network::connect::PrivateScope)>,
    ) {
        let _ = self.tx.send(Command::ContactPresence(route));
    }

    pub fn uplink(&self) -> Uplink {
        self.uplink.clone()
    }

    /// Leaves gracefully; the session ends with [`EndReason::Left`].
    pub fn leave(&self) {
        self.closing.notify_one();
        let _ = self.tx.send(Command::Leave);
    }

    /// Marks a point on a screen for everyone watching it (x, y in 0..=65535).
    pub fn point(&self, stream: u32, x: u16, y: u16) {
        let _ = self.tx.send(Command::Point(stream, x, y));
    }
}

impl Drop for ViewerSession {
    fn drop(&mut self) {
        // Also cancels a pending handshake or approval, before the normal
        // room command loop exists.
        self.leave();
    }
}

async fn run(
    settings: ViewerSettings,
    router: Arc<MediaRouter>,
    uplink: Uplink,
    on_event: EventSink<ViewerEvent>,
    mut commands: mpsc::UnboundedReceiver<Command>,
    closing: Arc<Notify>,
) {
    let mut subs: Vec<Subscription> = Vec::new();
    let mut token: Option<[u8; 16]> = None;
    let mut attempt = 0u32;
    let mut lost_at: Option<Instant> = None;
    let mut preferred = None;
    let reason = loop {
        on_event(ViewerEvent::Connecting { attempt });
        let outcome = session(
            &settings,
            &router,
            &uplink,
            &on_event,
            &mut commands,
            &mut token,
            &mut subs,
            &mut preferred,
            &closing,
        )
        .await;
        let timed_out = matches!(outcome, Outcome::TimedOut);
        let outcome = if timed_out { Outcome::Retry { connected: false } } else { outcome };
        match outcome {
            Outcome::Ended(r) => break r,
            Outcome::TimedOut => unreachable!("mapped above"),
            Outcome::Retry { connected } => {
                if connected {
                    attempt = 0;
                    lost_at = Some(Instant::now());
                }
                let since = *lost_at.get_or_insert_with(Instant::now);
                // Never connected at all and no token: unreachable, do not loop forever.
                if token.is_none() && attempt >= 1 {
                    break if timed_out { EndReason::Timeout } else { EndReason::Unreachable };
                }
                if since.elapsed() > RECONNECT_BUDGET {
                    break if token.is_some() { EndReason::ConnectionLost } else { EndReason::Unreachable };
                }
                let wait = RECONNECT_BACKOFF[(attempt as usize).min(RECONNECT_BACKOFF.len() - 1)];
                attempt += 1;
                // Honor Leave during backoff.
                let slept = timeout(Duration::from_millis(wait), async {
                    loop {
                        match commands.recv().await {
                            Some(Command::Leave) | None => return,
                            // Remember the latest choice for the reconnection.
                            Some(Command::Subscribe(s)) => subs = s,
                            Some(_) => {}
                        }
                    }
                })
                .await;
                if slept.is_ok() {
                    break EndReason::Left;
                }
            }
        }
    };
    on_event(ViewerEvent::Ended(reason));
}

enum Outcome {
    Ended(EndReason),
    Retry {
        connected: bool,
    },
    /// Could not reach the host: no answer at all.
    TimedOut,
}

#[allow(clippy::too_many_arguments)]
async fn session(
    settings: &ViewerSettings,
    router: &Arc<MediaRouter>,
    uplink: &Uplink,
    on_event: &EventSink<ViewerEvent>,
    commands: &mut mpsc::UnboundedReceiver<Command>,
    token: &mut Option<[u8; 16]>,
    subs: &mut Vec<Subscription>,
    preferred: &mut Option<std::net::SocketAddr>,
    closing: &Notify,
) -> Outcome {
    let inv = &settings.invite;
    let tuning = TransportTuning { idle_timeout: settings.idle_timeout };
    // The address that worked last time goes first on reconnection.
    let mut addrs = inv.addrs.clone();
    // Public IPv6 addresses can't be reached without IPv6 here: trying them
    // only burns the connect timeout.
    if orbit_network::internet::route_source_v6().is_none() {
        let reachable: Vec<_> = addrs
            .iter()
            .copied()
            .filter(|a| match a.ip() {
                std::net::IpAddr::V6(ip) => !orbit_network::internet::is_public_v6(ip),
                std::net::IpAddr::V4(_) => true,
            })
            .collect();
        if !reachable.is_empty() {
            addrs = reachable;
        }
    }
    if let Some(i) = addrs.iter().position(|a| Some(*a) == *preferred) {
        addrs[..=i].rotate_right(1);
    }
    let connected = tokio::select! {
        biased;
        () = closing.notified() => return Outcome::Ended(EndReason::Left),
        result = connect_any(&addrs, inv.pin, tuning, settings.connect_timeout) => result,
    };
    let (endpoint, conn) = match connected {
        Ok(c) => c,
        Err(None) => return Outcome::Ended(EndReason::Unreachable),
        Err(Some(quinn::ConnectionError::TimedOut)) => return Outcome::TimedOut,
        Err(Some(e)) => {
            tracing::info!(error = %e, "connection failed");
            return outcome_from_close(&e, false);
        }
    };
    *preferred = Some(conn.remote_address());
    let via = match conn.remote_address().ip() {
        // 26.x is Radmin VPN's range, public on paper.
        std::net::IpAddr::V4(ip) if orbit_network::internet::is_public_v4(ip) && ip.octets()[0] != 26 => {
            "internet (IPv4)"
        }
        std::net::IpAddr::V6(ip) if orbit_network::internet::is_public_v6(ip) => "internet (IPv6)",
        _ => "private network",
    };
    tracing::info!(via, rtt_ms = conn.rtt().as_millis() as u64, "connected to the host");

    let opened = tokio::select! {
        biased;
        () = closing.notified() => {
            endpoint.close(CloseCode::Normal.varint(), b"join cancelled");
            return Outcome::Ended(EndReason::Left);
        }
        result = conn.open_bi() => result,
    };
    let Ok((mut send, mut recv)) = opened else {
        return Outcome::Retry { connected: false };
    };
    let mut exporter = [0u8; AUTH_TAG_LEN];
    let room_id = inv.room_id();
    if conn.export_keying_material(&mut exporter, EXPORTER_LABEL, &room_id.0).is_err() {
        return Outcome::Ended(EndReason::Unreachable);
    }
    let hello = ClientMessage::Hello {
        protocol: PROTOCOL_VERSION,
        room_id: room_id.0,
        auth: auth_tag(&inv.secret, &exporter),
        name: settings.name.to_string(),
        resume: *token,
        codecs: settings.codecs,
    };
    let sent = tokio::select! {
        biased;
        () = closing.notified() => {
            endpoint.close(CloseCode::Normal.varint(), b"join cancelled");
            return Outcome::Ended(EndReason::Left);
        }
        result = write_message(&mut send, &hello) => result,
    };
    if sent.is_err() {
        return Outcome::Retry { connected: false };
    }
    let resumed = token.is_some();
    let mut wait = WELCOME_TIMEOUT;
    let welcome = loop {
        let reply = tokio::select! {
            biased;
            () = closing.notified() => {
                endpoint.close(CloseCode::Normal.varint(), b"join cancelled");
                return Outcome::Ended(EndReason::Left);
            }
            result = timeout(wait, read_message::<HostMessage>(&mut recv)) => result,
        };
        match reply {
            Ok(Ok(HostMessage::Waiting)) => {
                on_event(ViewerEvent::Waiting);
                wait = APPROVAL_WAIT;
            }
            other => break other,
        }
    };
    match welcome {
        Ok(Ok(HostMessage::Welcome { participant_id, session_token, can_present })) => {
            *token = Some(session_token);
            uplink.inner.me.store(participant_id, Ordering::Relaxed);
            on_event(ViewerEvent::Joined { participant_id, resumed, can_present });
        }
        Ok(Ok(HostMessage::Reject(RejectReason::Expired))) => return Outcome::Ended(EndReason::Expired),
        Ok(Ok(HostMessage::Reject(RejectReason::Removed))) => return Outcome::Ended(EndReason::Removed),
        Ok(Ok(HostMessage::Reject(r))) => return Outcome::Ended(EndReason::Rejected(r)),
        _ => {
            return match conn.close_reason() {
                Some(r) => outcome_from_close(&r, resumed),
                None => Outcome::Retry { connected: false },
            };
        }
    }

    // --- Joined: run media and control until the connection ends. ---
    let (frames_tx, frames_rx) = mpsc::channel::<Incoming>(64);
    let keyframes = Arc::new(KeyframeRequests::default());
    let epochs: Arc<Mutex<HashMap<u32, u32>>> = Arc::new(Mutex::new(HashMap::new()));

    // Upload path (used only while sharing).
    let (up_tx, up_rx) = mpsc::channel::<Outgoing>(UPLOAD_QUEUE);
    *lock(&uplink.inner.queue) = Some(up_tx);
    *lock(&uplink.inner.conn) = Some(conn.clone());
    *lock_link(&uplink.inner.link) = upload_link(*lock(&uplink.inner.info));
    let hook_up = uplink.clone();
    let hook: crate::sender::KeyframeHook = Arc::new(move |_, tier| {
        hook_up.inner.keyframe[tier.index()].store(true, Ordering::Relaxed);
        hook_up.inner.wait_key[tier.index()].store(true, Ordering::Relaxed);
    });

    let tasks = [
        tokio::spawn(accept_video(conn.clone(), frames_tx)),
        tokio::spawn(reorder_task(frames_rx, router.clone(), keyframes.clone(), epochs.clone())),
        tokio::spawn(accept_audio(conn.clone(), router.clone(), epochs.clone())),
        tokio::spawn(stats_loop(conn.clone(), uplink.clone(), on_event.clone())),
        tokio::spawn(run_sender(
            conn.clone(),
            up_rx,
            uplink.inner.link.clone(),
            uplink.inner.flow.clone(),
            hook,
            uplink.inner.dropped.clone(),
        )),
    ];

    // Restore this participant's choices on the (re)joined connection.
    let mut ok = write_message(&mut send, &ClientMessage::Subscribe(subs.clone())).await.is_ok();
    let info = *lock(&uplink.inner.info);
    if ok && let Some(info) = info {
        for i in 0..2 {
            uplink.inner.wait_key[i].store(true, Ordering::Relaxed);
            uplink.inner.keyframe[i].store(true, Ordering::Relaxed);
        }
        ok = write_message(&mut send, &ClientMessage::Present(Some(info))).await.is_ok();
    }

    let mut ended: Option<EndReason> = None;
    let contact_remote = match conn.remote_address().ip() {
        std::net::IpAddr::V4(ip) if orbit_network::contact_extension(&conn) => Some(ip),
        _ => None,
    };
    let mut reader = Box::pin(control_reader(recv, on_event.clone(), epochs.clone(), uplink.clone(), contact_remote));
    if ok {
        loop {
            tokio::select! {
                () = closing.notified() => {
                    conn.close(CloseCode::Normal.varint(), b"bye");
                    ended = Some(EndReason::Left);
                    break;
                }
                r = &mut reader => {
                    if let Some(r) = r { ended = Some(r); }
                    break;
                }
                cmd = commands.recv() => {
                    let msg = match cmd {
                        Some(Command::RequestKeyframe(stream)) => ClientMessage::RequestKeyframe { stream },
                        Some(Command::Report(r)) => ClientMessage::Report(r),
                        Some(Command::Subscribe(s)) => {
                            *subs = s.clone();
                            ClientMessage::Subscribe(s)
                        }
                        Some(Command::Present(info)) => ClientMessage::Present(info),
                        Some(Command::UploadLimited(b)) => ClientMessage::UploadLimited(b),
                        Some(Command::HandoverReady(invite)) => ClientMessage::HandoverReady { invite },
                        Some(Command::HandoverFailed) => ClientMessage::HandoverFailed,
                        Some(Command::Point(stream, x, y)) => ClientMessage::Point { stream, x, y },
                        Some(Command::ContactPresence(code)) => {
                            if !orbit_network::contact_extension(&conn) { continue; }
                            // Never disclose a persistent Connect identity to a
                            // room reached outside the user's selected VPN.
                            let code = code.filter(|(code, scope)| {
                                code.address == scope.local && scope.is_vpn()
                                && matches!(conn.remote_address().ip(), std::net::IpAddr::V4(ip) if scope.allows(ip))
                            }).map(|(code, _)| code.encode());
                            ClientMessage::ContactPresence(code)
                        },
                        Some(Command::AllowPointing(b)) => ClientMessage::AllowPointing(b),
                        Some(Command::Leave) | None => {
                            let _ = write_message(&mut send, &ClientMessage::Leave).await;
                            conn.close(CloseCode::Normal.varint(), b"bye");
                            ended = Some(EndReason::Left);
                            break;
                        }
                    };
                    if write_message(&mut send, &msg).await.is_err() { break; }
                }
                stream = keyframes.recv() => {
                    let msg = ClientMessage::RequestKeyframe { stream };
                    if write_message(&mut send, &msg).await.is_err() { break; }
                }
            }
        }
    }
    for t in tasks {
        t.abort();
    }
    *lock(&uplink.inner.queue) = None;
    *lock(&uplink.inner.conn) = None;
    if let Some(r) = ended {
        endpoint.close(CloseCode::Normal.varint(), b"");
        return Outcome::Ended(r);
    }
    // A control stream can finish or be malformed while QUIC itself remains
    // alive. Close it so the reconnect loop never waits indefinitely.
    if conn.close_reason().is_none() {
        conn.close(CloseCode::ProtocolError.varint(), b"control stream ended");
    }
    let close = conn.closed().await;
    outcome_from_close(&close, true)
}

fn outcome_from_close(err: &quinn::ConnectionError, connected: bool) -> Outcome {
    match err {
        quinn::ConnectionError::ApplicationClosed(c) => match CloseCode::from_varint(c.error_code) {
            Some(CloseCode::RoomClosed) => Outcome::Ended(EndReason::RoomClosed),
            Some(CloseCode::Removed) => Outcome::Ended(EndReason::Removed),
            Some(CloseCode::Rejected) => Outcome::Ended(EndReason::Rejected(RejectReason::BadCredentials)),
            _ => Outcome::Retry { connected },
        },
        quinn::ConnectionError::ConnectionClosed(_) | quinn::ConnectionError::TransportError(_) if !connected => {
            // Handshake failure: almost always a certificate pin mismatch,
            // i.e. an invite for a different (older) room at that address.
            Outcome::Ended(EndReason::WrongRoom)
        }
        quinn::ConnectionError::TimedOut if !connected => Outcome::TimedOut,
        _ => Outcome::Retry { connected },
    }
}

/// Returns `Some(reason)` for definitive endings signalled by the host.
async fn control_reader(
    mut recv: quinn::RecvStream,
    on_event: EventSink<ViewerEvent>,
    epochs: Arc<Mutex<HashMap<u32, u32>>>,
    uplink: Uplink,
    contact_remote: Option<std::net::Ipv4Addr>,
) -> Option<EndReason> {
    loop {
        match read_message::<HostMessage>(&mut recv).await {
            Ok(HostMessage::Roster(r)) => on_event(ViewerEvent::Roster(r)),
            Ok(HostMessage::ContactPeers(peers)) => {
                // At most the room's bounded participant count.
                if let Some(remote) = contact_remote
                    && peers.len() <= 9
                    && peers.iter().all(|p| p.code.len() <= 96)
                {
                    on_event(ViewerEvent::ContactPeers { peers, remote });
                }
            }
            Ok(HostMessage::StreamStarted { stream, info }) => {
                {
                    let mut live = lock(&epochs);
                    if !stream_info_valid(&info) || (!live.contains_key(&stream) && live.len() >= MAX_STREAMS) {
                        return None;
                    }
                    live.insert(stream, info.epoch);
                }
                on_event(ViewerEvent::StreamStarted { stream, info });
            }
            Ok(HostMessage::StreamStopped { stream }) => {
                lock(&epochs).remove(&stream);
                on_event(ViewerEvent::StreamStopped { stream });
            }
            Ok(HostMessage::Demand(new)) => {
                let new = Demand {
                    main_kbps: new.main_kbps.map(|k| k.clamp(LITE_MIN_KBPS, orbit_core::VideoBitrate::MAX_KBPS)),
                    lite_kbps: new.lite_kbps.map(|k| k.clamp(LITE_MIN_KBPS, LITE_MAX_KBPS)),
                };
                let mut d = lock(&uplink.inner.demand);
                // Newly needed encodes start with a keyframe.
                if new.main_kbps.is_some() && d.main_kbps.is_none() {
                    uplink.inner.keyframe[0].store(true, Ordering::Relaxed);
                }
                if new.lite_kbps.is_some() && d.lite_kbps.is_none() {
                    uplink.inner.keyframe[1].store(true, Ordering::Relaxed);
                }
                *d = new;
            }
            Ok(HostMessage::KeyframeRequest { lite }) => {
                uplink.inner.keyframe[usize::from(lite)].store(true, Ordering::Relaxed);
            }
            Ok(HostMessage::PresentDenied) => {
                *lock(&uplink.inner.info) = None;
                on_event(ViewerEvent::PresentDenied);
            }
            Ok(HostMessage::PresentStopped) => {
                *lock(&uplink.inner.info) = None;
                on_event(ViewerEvent::PresentStopped);
            }
            Ok(HostMessage::PresentPolicy { allowed }) => on_event(ViewerEvent::PresentPolicy { allowed }),
            Ok(HostMessage::RoomCodecs { codecs }) => {
                uplink.inner.room_codecs.store(codecs.0, Ordering::Relaxed);
                on_event(ViewerEvent::RoomCodecs { codecs });
            }
            Ok(HostMessage::HandOver { address }) => on_event(ViewerEvent::HandOver { address }),
            Ok(HostMessage::HandoverCancel) => on_event(ViewerEvent::HandoverCancel),
            Ok(HostMessage::Moved { invite }) if invite.len() <= MAX_INVITE_LEN => {
                return Some(EndReason::Moved(invite));
            }
            Ok(HostMessage::Moved { .. }) => return Some(EndReason::RoomClosed),
            Ok(HostMessage::Pointed { stream, from, x, y }) => on_event(ViewerEvent::Pointed { stream, from, x, y }),
            Ok(HostMessage::Pointing { stream, allowed }) => on_event(ViewerEvent::Pointing { stream, allowed }),
            Ok(HostMessage::Removed) => return Some(EndReason::Removed),
            Ok(HostMessage::Closing) => return Some(EndReason::RoomClosed),
            Ok(HostMessage::Welcome { .. } | HostMessage::Reject(_) | HostMessage::Waiting) => return None,
            Err(_) => return None,
        }
    }
}

enum Incoming {
    Started { stream: u32, epoch: u32, seq: u64 },
    Failed { stream: u32, epoch: u32, seq: u64 },
    Frame(u32, EncodedVideoFrame),
}

async fn accept_video(conn: quinn::Connection, frames: mpsc::Sender<Incoming>) {
    receive_video_streams(conn, move |stream| {
        let frames = frames.clone();
        async move {
            let mut started = None;
            let r = read_video_frame_tracked(stream, |stream, _, epoch, seq| {
                started = Some((stream, epoch, seq));
                let _ = frames.try_send(Incoming::Started { stream, epoch, seq });
            })
            .await;
            match r {
                Ok(u) => {
                    let _ = frames.send(Incoming::Frame(u.stream, u.frame)).await;
                }
                Err(e) => {
                    tracing::debug!(error = %e, "video frame discarded");
                    if let Some((stream, epoch, seq)) = started {
                        let _ = frames.send(Incoming::Failed { stream, epoch, seq }).await;
                    }
                }
            }
        }
    })
    .await;
}

/// One outstanding repair request per live screen, even when control writes
/// stall. On the receiving side only one task waits on this notification.
#[derive(Default)]
struct KeyframeRequests {
    pending: Mutex<BTreeSet<u32>>,
    ready: Notify,
}

impl KeyframeRequests {
    fn request(&self, stream: u32, epochs: &Mutex<HashMap<u32, u32>>) {
        let live = lock(epochs);
        if !live.contains_key(&stream) {
            return;
        }
        let mut pending = lock(&self.pending);
        pending.retain(|id| live.contains_key(id));
        if pending.insert(stream) {
            self.ready.notify_one();
        }
    }

    async fn recv(&self) -> u32 {
        loop {
            let stream = { lock(&self.pending).pop_first() };
            if let Some(stream) = stream {
                return stream;
            }
            self.ready.notified().await;
        }
    }
}

/// Restores order per screen and hands frames to the router.
async fn reorder_task(
    mut rx: mpsc::Receiver<Incoming>,
    router: Arc<MediaRouter>,
    kf: Arc<KeyframeRequests>,
    epochs: Arc<Mutex<HashMap<u32, u32>>>,
) {
    let mut order: HashMap<u32, Reorder> = HashMap::new();
    let mut steps = Vec::new();
    loop {
        let deadline = order.values().filter_map(Reorder::deadline).min();
        let mut touched: Option<u32> = None;
        tokio::select! {
            m = rx.recv() => {
                let Some(m) = m else { return };
                match m {
                    Incoming::Started { stream, epoch, seq } => {
                        let live = lock(&epochs);
                        if live.get(&stream) == Some(&epoch) {
                            if !order.contains_key(&stream) {
                                order.retain(|id, _| live.contains_key(id));
                            }
                            order.entry(stream).or_insert_with(Reorder::new).started(epoch, seq);
                        }
                        continue;
                    }
                    Incoming::Failed { stream, epoch, seq } => {
                        if let Some(r) = order.get_mut(&stream) { r.failed(epoch, seq); }
                        continue;
                    }
                    Incoming::Frame(stream, f) => {
                        // Frames of a screen that stopped (or restarted) are ignored.
                        let live = lock(&epochs);
                        if live.get(&stream) != Some(&f.epoch) { continue; }
                        if !order.contains_key(&stream) {
                            order.retain(|id, _| live.contains_key(id));
                        }
                        drop(live);
                        order.entry(stream).or_insert_with(Reorder::new).push(f, Instant::now(), &mut steps);
                        touched = Some(stream);
                    }
                }
            }
            _ = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline.unwrap_or_else(Instant::now))), if deadline.is_some() => {
                {
                    let live = lock(&epochs);
                    order.retain(|s, r| live.get(s).is_some_and(|e| r.epoch().is_none_or(|old| old == *e)));
                }
                let now = Instant::now();
                for (stream, r) in order.iter_mut() {
                    r.tick(now, &mut steps);
                    deliver(&router, &kf, &epochs, *stream, r, &mut steps);
                }
            }
        }
        if let Some(stream) = touched
            && let Some(r) = order.get_mut(&stream)
        {
            deliver(&router, &kf, &epochs, stream, r, &mut steps);
        }
    }
}

fn deliver(
    router: &MediaRouter,
    kf: &KeyframeRequests,
    epochs: &Mutex<HashMap<u32, u32>>,
    stream: u32,
    r: &mut Reorder,
    steps: &mut Vec<Step>,
) {
    for s in steps.drain(..) {
        match s {
            Step::Deliver(f) => match router.video(stream, f) {
                Delivery::Delivered | Delivery::Unrouted => {}
                Delivery::Full => {
                    // Decoder is behind: resync on a keyframe instead of queueing.
                    r.note_decoder_lost_sync();
                    kf.request(stream, epochs);
                    // Frames later in this batch depend on the dropped frame.
                    // Dropping the Drain discards them; wait for a new keyframe.
                    break;
                }
            },
            Step::NeedKeyframe => {
                kf.request(stream, epochs);
            }
        }
    }
}

async fn accept_audio(conn: quinn::Connection, router: Arc<MediaRouter>, epochs: Arc<Mutex<HashMap<u32, u32>>>) {
    while let Ok(d) = conn.read_datagram().await {
        let Ok((stream, p)) = decode_audio_datagram(d) else { continue };
        if lock(&epochs).get(&stream) != Some(&p.epoch) {
            continue;
        }
        router.audio(stream, p);
    }
}

async fn stats_loop(conn: quinn::Connection, uplink: Uplink, on_event: EventSink<ViewerEvent>) {
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    let s = conn.stats();
    let (mut rx, mut tx, mut lost, mut sent) =
        (s.udp_rx.bytes, s.udp_tx.bytes, s.path.lost_packets, s.path.sent_packets);
    loop {
        tick.tick().await;
        let s = conn.stats();
        let d_sent = s.path.sent_packets.saturating_sub(sent);
        let d_lost = s.path.lost_packets.saturating_sub(lost);
        // Upload control while sharing: same controller the host uses
        // toward viewers, applied to this participant's own upload.
        let u = &uplink.inner;
        let mut upload_kbps = 0;
        if uplink.presenting() {
            let (tick, kbps) = {
                let mut l = lock_link(&u.link);
                let tick = l.tick(Instant::now());
                let kbps = if l.tier() == Tier::Lite { l.lite_kbps() } else { l.main_kbps().unwrap_or(0) };
                (tick, kbps)
            };
            upload_kbps = kbps;
            if let Some(tier) = tick.switched {
                let limited = tier == Tier::Lite;
                u.limited.store(limited, Ordering::Relaxed);
                u.flow.abandon(&u.link);
                u.keyframe[tier.index()].store(true, Ordering::Relaxed);
                u.wait_key[tier.index()].store(true, Ordering::Relaxed);
                let _ = u.cmd.send(Command::UploadLimited(limited));
                tracing::info!(limited, kbps, throughput_kbps = tick.throughput_kbps, "upload quality changed");
            }
        }
        on_event(ViewerEvent::Stats(NetStats {
            rtt_ms: conn.rtt().as_millis() as u32,
            loss_pct: if d_sent > 0 { d_lost as f32 * 100.0 / d_sent as f32 } else { 0.0 },
            recv_mbps: s.udp_rx.bytes.saturating_sub(rx) as f32 * 8.0 / 1_000_000.0,
            send_mbps: s.udp_tx.bytes.saturating_sub(tx) as f32 * 8.0 / 1_000_000.0,
            upload_limited: u.limited.load(Ordering::Relaxed),
            upload_kbps,
        }));
        rx = s.udp_rx.bytes;
        tx = s.udp_tx.bytes;
        lost = s.path.lost_packets;
        sent = s.path.sent_packets;
    }
}

/// Tries the invite's addresses, best first, each [`ADDRESS_STAGGER`] after
/// the previous one. The first handshake to complete wins; any other that
/// completes later is hung up politely (the host then doesn't count it as
/// a failed attempt). Returns the endpoint too: it must outlive the
/// connection. `Err(None)` means no address was usable at all.
async fn connect_any(
    addrs: &[std::net::SocketAddr],
    pin: CertPin,
    tuning: TransportTuning,
    wait: Duration,
) -> Result<(quinn::Endpoint, quinn::Connection), Option<quinn::ConnectionError>> {
    let done = Arc::new(AtomicBool::new(false));
    let mut set = tokio::task::JoinSet::new();
    for (i, addr) in addrs.iter().copied().enumerate() {
        let done = done.clone();
        set.spawn(async move {
            tokio::time::sleep(ADDRESS_STAGGER * i as u32).await;
            if done.load(Ordering::Relaxed) {
                return Err(None);
            }
            let endpoint = orbit_network::client_endpoint(addr, pin, tuning).map_err(|_| None)?;
            let name = orbit_security::server_name();
            let connecting = endpoint.connect(addr, &name.to_str()).map_err(|_| None)?;
            match timeout(wait, connecting).await {
                Ok(Ok(conn)) => Ok((endpoint, conn)),
                Ok(Err(e)) => Err(Some(e)),
                Err(_) => Err(Some(quinn::ConnectionError::TimedOut)),
            }
        });
    }
    let mut error: Option<quinn::ConnectionError> = None;
    while let Some(joined) = set.join_next().await {
        match joined {
            Ok(Ok(won)) => {
                done.store(true, Ordering::Relaxed);
                tokio::spawn(async move {
                    while let Some(late) = set.join_next().await {
                        if let Ok(Ok((endpoint, conn))) = late {
                            conn.close(CloseCode::Normal.varint(), b"");
                            endpoint.close(CloseCode::Normal.varint(), b"");
                        }
                    }
                });
                return Ok(won);
            }
            // A timeout says less than a real answer (e.g. a wrong room).
            Ok(Err(Some(e))) if error.is_none() || matches!(error, Some(quinn::ConnectionError::TimedOut)) => {
                error = Some(e);
            }
            _ => {}
        }
    }
    Err(error)
}

/// Checks that a room accepts connections from here (handover): completes
/// the encrypted handshake with the invite's address and certificate, then
/// hangs up without joining. Calls `done` with the result.
pub fn probe_room(rt: &Handle, invite: Invite, wait: Duration, done: impl FnOnce(bool) + Send + 'static) {
    rt.spawn(async move {
        let tuning = TransportTuning { idle_timeout: wait };
        let ok = match connect_any(&invite.addrs, invite.pin, tuning, wait).await {
            Ok((endpoint, conn)) => {
                conn.close(CloseCode::Normal.varint(), b"probe");
                endpoint.close(CloseCode::Normal.varint(), b"probe");
                true
            }
            Err(_) => false,
        };
        done(ok);
    });
}

#[cfg(test)]
mod keyframe_request_tests {
    use super::*;

    #[tokio::test]
    async fn duplicate_repair_requests_are_coalesced() {
        let requests = KeyframeRequests::default();
        let epochs = Mutex::new(HashMap::from([(1, 1), (2, 1)]));
        requests.request(1, &epochs);
        requests.request(1, &epochs);
        requests.request(2, &epochs);
        assert_eq!(lock(&requests.pending).len(), 2);
        assert_eq!(requests.recv().await, 1);
        assert_eq!(requests.recv().await, 2);
        assert!(lock(&requests.pending).is_empty());
        requests.request(1, &epochs);
        lock(&epochs).remove(&1);
        requests.request(2, &epochs);
        assert_eq!(requests.recv().await, 2);
        assert!(lock(&requests.pending).is_empty());
    }
}

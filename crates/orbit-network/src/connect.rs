//! Orbit Connect: private, authenticated control traffic only. Never opens a
//! router mapping, never contacts a public directory and never scans subnets.
//! Uses the existing Tokio runtime and QUIC/TLS stack, a single bounded
//! listener, one request per authenticated connection, no keepalive.
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use orbit_security::{AdmissionLimiter, CONNECT_PORT, ContactCode, Fingerprint, HostIdentity, Invite, MAX_CONTACTS};
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};

const DEADLINE: Duration = Duration::from_secs(3);
const MAX_REQUEST: usize = 257;
const PROBE: u8 = 0;
const INVITE: u8 = 1;
const PAIR_REQUEST: u8 = 2;
const PAIR_ACCEPT: u8 = 3;
const PAIR_DECLINE: u8 = 4;
const MAX_INFLIGHT: usize = 4;

#[derive(Clone, Copy, Debug)]
pub struct PrivateScope {
    pub local: Ipv4Addr,
    prefix: u8,
    vpn: bool,
}

impl PrivateScope {
    pub fn for_adapter(adapter: &crate::NetAdapter) -> Option<Self> {
        let IpAddr::V4(local) = adapter.ip else { return None };
        // LAN must be RFC1918. An approved VPN may have a non-RFC1918 virtual
        // range (Radmin is an example); scope is its exact on-link prefix.
        if !local.is_private() && adapter.kind != crate::AdapterKind::PrivateVpn {
            return None;
        }
        let prefix = crate::adapters::prefix_v4(local, &adapter.name)?;
        if !(8..=31).contains(&prefix) {
            return None;
        }
        Some(Self { local, prefix, vpn: adapter.kind == crate::AdapterKind::PrivateVpn })
    }

    pub fn is_vpn(self) -> bool {
        self.vpn
    }

    pub fn allows(self, remote: Ipv4Addr) -> bool {
        if remote == self.local
            || remote.is_unspecified()
            || remote.is_loopback()
            || remote.is_multicast()
            || remote.is_broadcast()
            || remote.is_link_local()
        {
            return false;
        }
        let mask = u32::MAX << (32 - self.prefix);
        let net = u32::from(self.local) & mask;
        let addr = u32::from(remote);
        addr & mask == net && (self.prefix == 31 || (addr != net && addr != (net | !mask)))
    }
}

pub struct ReceivedInvite {
    pub from: Fingerprint,
    pub invite: String,
}

/// Pairing is intentionally separate from invitation permission. A room
/// route may request/answer a contact exchange, but cannot invite until saved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairAction {
    Request,
    Accept,
    Decline,
}

impl PairAction {
    fn wire(self) -> u8 {
        match self {
            Self::Request => PAIR_REQUEST,
            Self::Accept => PAIR_ACCEPT,
            Self::Decline => PAIR_DECLINE,
        }
    }
    fn parse(value: u8) -> Option<Self> {
        match value {
            PAIR_REQUEST => Some(Self::Request),
            PAIR_ACCEPT => Some(Self::Accept),
            PAIR_DECLINE => Some(Self::Decline),
            _ => None,
        }
    }
}

pub struct ReceivedPair {
    pub from: ContactCode,
    pub action: PairAction,
    pub token: [u8; 16],
    pub reply: tokio::sync::oneshot::Sender<bool>,
}

#[derive(Default)]
struct Routes {
    contacts: Vec<ContactCode>,
    pairing: Vec<ContactCode>,
}

impl Routes {
    fn permits(known: &[ContactCode], address: Ipv4Addr, fingerprint: Fingerprint) -> Option<ContactCode> {
        known.iter().find(|c| c.address == address && c.fingerprint.matches(&fingerprint)).copied()
    }

    fn new(scope: PrivateScope, contacts: Vec<ContactCode>, pairing: Vec<ContactCode>) -> Self {
        Self {
            contacts: contacts.into_iter().filter(|c| scope.allows(c.address)).take(MAX_CONTACTS).collect(),
            pairing: pairing.into_iter().filter(|c| scope.is_vpn() && scope.allows(c.address)).take(8).collect(),
        }
    }
}

fn server_config(identity: &HostIdentity, routes: &Routes) -> Result<quinn::ServerConfig, String> {
    let tls = orbit_security::connect_server_config(
        identity,
        routes.contacts.iter().chain(&routes.pairing).map(|c| c.fingerprint).collect(),
    )
    .map_err(|e| e.to_string())?;
    let crypto = QuicServerConfig::try_from(tls).map_err(|e| e.to_string())?;
    let mut server = quinn::ServerConfig::with_crypto(Arc::new(crypto));
    server.transport_config(transport());
    server.migration(false);
    server.max_incoming(16);
    server.incoming_buffer_size(8192);
    server.incoming_buffer_size_total(128 * 1024);
    Ok(server)
}

#[derive(Clone)]
pub struct ConnectClient {
    endpoint: quinn::Endpoint,
    identity: Arc<HostIdentity>,
    scope: PrivateScope,
}

pub struct ConnectService {
    client: ConnectClient,
    accept_task: tokio::task::JoinHandle<()>,
    available: Arc<AtomicBool>,
    routes: Arc<Mutex<Routes>>,
}

impl Drop for ConnectService {
    fn drop(&mut self) {
        self.available.store(false, Ordering::Relaxed);
        self.client.endpoint.close(0u32.into(), b"connect closed");
        self.accept_task.abort();
    }
}

fn transport() -> Arc<quinn::TransportConfig> {
    let mut t = quinn::TransportConfig::default();
    t.max_idle_timeout(quinn::IdleTimeout::try_from(DEADLINE).ok());
    t.max_concurrent_bidi_streams(1u32.into());
    t.max_concurrent_uni_streams(0u32.into());
    t.stream_receive_window(2048u32.into());
    t.receive_window(4096u32.into());
    t.send_window(4096);
    t.datagram_receive_buffer_size(None);
    // No keepalive; every request closes immediately.
    Arc::new(t)
}

impl ConnectService {
    #[allow(clippy::too_many_arguments)] // Explicit identity, scope, contacts and two event sinks.
    pub fn start(
        rt: &tokio::runtime::Handle,
        scope: PrivateScope,
        identity: Arc<HostIdentity>,
        contacts: Vec<ContactCode>,
        pairing: Vec<ContactCode>,
        available: bool,
        on_invite: Arc<dyn Fn(ReceivedInvite) + Send + Sync>,
        on_pair: Arc<dyn Fn(ReceivedPair) + Send + Sync>,
    ) -> Result<Self, String> {
        let routes = Routes::new(scope, contacts, pairing);
        if routes.contacts.is_empty() && routes.pairing.is_empty() {
            return Err("no contacts or authorized room peers".into());
        }
        let server = server_config(&identity, &routes)?;
        let routes = Arc::new(Mutex::new(routes));
        let addr = SocketAddr::from((scope.local, CONNECT_PORT));
        let _enter = rt.enter();
        // Only this adapter; never wildcard or public-port mapping.
        let socket = std::net::UdpSocket::bind(addr).map_err(|e| e.to_string())?;
        let endpoint =
            quinn::Endpoint::new(quinn::EndpointConfig::default(), Some(server), socket, Arc::new(quinn::TokioRuntime))
                .map_err(|e| e.to_string())?;
        let available = Arc::new(AtomicBool::new(available));
        let accept_task =
            rt.spawn(accept_loop(endpoint.clone(), scope, routes.clone(), available.clone(), on_invite, on_pair));
        Ok(Self { client: ConnectClient { endpoint, identity, scope }, accept_task, available, routes })
    }

    /// Replace temporary room routes (and saved routes) without another
    /// listener, socket, task, or interrupting an in-progress authenticated reply.
    /// The fresh TLS config is used on future handshakes only, and every RPC
    /// also checks current routes after its handshake.
    pub fn set_routes(&self, contacts: Vec<ContactCode>, pairing: Vec<ContactCode>) -> Result<(), String> {
        let updated = Routes::new(self.client.scope, contacts, pairing);
        let mut routes = self.routes.lock().map_err(|_| "routes unavailable".to_owned())?;
        if routes.contacts == updated.contacts && routes.pairing == updated.pairing {
            return Ok(());
        }
        let server = server_config(&self.client.identity, &updated)?;
        *routes = updated;
        self.client.endpoint.set_server_config(Some(server));
        Ok(())
    }

    pub fn client(&self) -> ConnectClient {
        self.client.clone()
    }

    pub fn set_available(&self, yes: bool) {
        self.available.store(yes, Ordering::Relaxed);
    }
}

impl ConnectClient {
    /// A probe is a single mutually authenticated TLS connection to an
    /// explicitly imported route. No timer, broadcast, or address scan.
    pub async fn probe(&self, contact: ContactCode) -> bool {
        self.request(contact, &[PROBE]).await
    }

    pub async fn send_invite(&self, contact: ContactCode, invite: &str) -> bool {
        let Some(invite) = local_invite(invite, self.scope.local) else { return false };
        let mut request = Vec::with_capacity(1 + invite.len());
        request.push(INVITE);
        request.extend_from_slice(invite.as_bytes());
        let result = self.request(contact, &request).await;
        request.fill(0);
        result
    }

    pub async fn send_pair(&self, contact: ContactCode, action: PairAction, token: [u8; 16]) -> bool {
        if !self.scope.is_vpn() {
            return false;
        }
        let mut message = [0u8; 17];
        message[0] = action.wire();
        message[1..].copy_from_slice(&token);
        self.request(contact, &message).await
    }

    async fn request(&self, contact: ContactCode, request: &[u8]) -> bool {
        if !self.scope.allows(contact.address) || request.len() > MAX_REQUEST {
            return false;
        }
        let result = tokio::time::timeout(DEADLINE, async {
            let tls = orbit_security::connect_client_config(&self.identity, contact.fingerprint).ok()?;
            let crypto = QuicClientConfig::try_from(tls).ok()?;
            let mut cfg = quinn::ClientConfig::new(Arc::new(crypto));
            cfg.transport_config(transport());
            let conn = self
                .endpoint
                .connect_with(cfg, (contact.address, CONNECT_PORT).into(), "orbit.room")
                .ok()?
                .await
                .ok()?;
            let (mut send, mut recv) = conn.open_bi().await.ok()?;
            send.write_all(request).await.ok()?;
            send.finish().ok()?;
            let answer = recv.read_to_end(1).await.ok()?;
            conn.close(0u32.into(), b"done");
            Some(answer == [1])
        })
        .await;
        matches!(result, Ok(Some(true)))
    }
}

/// Return a normal room invite, stripped to the exact private sender
/// address. The room still enforces its existing secret/expiry/admission.
fn local_invite(value: &str, address: Ipv4Addr) -> Option<String> {
    let mut invite = Invite::decode(value).ok()?;
    invite.addrs.retain(|a| a.ip() == IpAddr::V4(address));
    invite.addrs.truncate(1);
    if invite.addrs.is_empty() {
        return None;
    }
    Some(invite.encode())
}

async fn accept_loop(
    endpoint: quinn::Endpoint,
    scope: PrivateScope,
    routes: Arc<Mutex<Routes>>,
    available: Arc<AtomicBool>,
    on_invite: Arc<dyn Fn(ReceivedInvite) + Send + Sync>,
    on_pair: Arc<dyn Fn(ReceivedPair) + Send + Sync>,
) {
    let gate = Arc::new(tokio::sync::Semaphore::new(MAX_INFLIGHT));
    let limiter = Arc::new(Mutex::new(AdmissionLimiter::new()));
    let last_invites = Arc::new(Mutex::new(Vec::<(Fingerprint, Instant)>::new()));
    while let Some(incoming) = endpoint.accept().await {
        let ip = incoming.remote_address().ip();
        let IpAddr::V4(address) = ip else {
            incoming.refuse();
            continue;
        };
        if !scope.allows(address)
            || !routes.lock().is_ok_and(|r| r.contacts.iter().chain(&r.pairing).any(|c| c.address == address))
        {
            incoming.refuse();
            continue;
        }
        if !incoming.remote_address_validated() {
            if incoming.may_retry() {
                let _ = incoming.retry();
            } else {
                incoming.ignore();
            }
            continue;
        }
        let allowed = limiter.lock().is_ok_and(|mut l| l.allow(ip, Instant::now()));
        let Ok(permit) = gate.clone().try_acquire_owned() else {
            incoming.refuse();
            continue;
        };
        if !allowed {
            incoming.refuse();
            continue;
        }
        let (routes, available, on_invite, on_pair, last_invites, limiter) = (
            routes.clone(),
            available.clone(),
            on_invite.clone(),
            on_pair.clone(),
            last_invites.clone(),
            limiter.clone(),
        );
        tokio::spawn(async move {
            let _permit = permit;
            let result = tokio::time::timeout(DEADLINE, async {
                let conn = incoming.await.ok()?;
                // TLS already validates the certificate and signature. Check
                // the full identity/address pair again before any operation.
                let peer = conn.peer_identity()?.downcast::<Vec<rustls::pki_types::CertificateDer<'static>>>().ok()?;
                let fingerprint = Fingerprint::of(peer.first()?.as_ref());
                let (mut send, mut recv) = conn.accept_bi().await.ok()?;
                let mut request = recv.read_to_end(MAX_REQUEST).await.ok()?;
                // Re-check the current route AFTER TLS, including removals
                // or room departure while a connection was being established.
                let (known, pair) = {
                    let r = routes.lock().ok()?;
                    (
                        Routes::permits(&r.contacts, address, fingerprint),
                        Routes::permits(&r.pairing, address, fingerprint),
                    )
                };
                if known.is_none() && pair.is_none() {
                    conn.close(1u32.into(), b"unauthorized");
                    return None;
                }
                let answer = match request.split_first() {
                    Some((&PROBE, [])) => known.is_some() && available.load(Ordering::Relaxed),
                    Some((&INVITE, value)) if known.is_some() && available.load(Ordering::Relaxed) => {
                        let value = std::str::from_utf8(value).ok().and_then(|s| local_invite(s, address));
                        let allow_invite = value.is_some()
                            && last_invites.lock().is_ok_and(|mut last| {
                                let now = Instant::now();
                                last.retain(|(_, t)| now.duration_since(*t) < Duration::from_secs(15));
                                if last.iter().any(|(id, _)| id.matches(&fingerprint)) || last.len() >= MAX_CONTACTS {
                                    return false;
                                }
                                last.push((fingerprint, now));
                                true
                            });
                        // Reserve the one pending invitation before enqueueing the UI event.
                        if allow_invite
                            && let Some(invite) = value
                            && available.compare_exchange(true, false, Ordering::AcqRel, Ordering::Acquire).is_ok()
                        {
                            on_invite(ReceivedInvite { from: fingerprint, invite });
                            true
                        } else {
                            false
                        }
                    }
                    Some((&kind, value)) => {
                        if let (Some(from), Some(action), Ok(token)) = (pair, PairAction::parse(kind), value.try_into())
                        {
                            let (reply, answer) = tokio::sync::oneshot::channel();
                            on_pair(ReceivedPair { from, action, token, reply });
                            // Never holds the route lock while waiting for the UI.
                            answer.await.unwrap_or(false)
                        } else {
                            false
                        }
                    }
                    _ => false,
                };
                request.fill(0);
                send.write_all(&[u8::from(answer)]).await.ok()?;
                send.finish().ok()?;
                let _ = send.stopped().await;
                conn.close(0u32.into(), b"done");
                Some(())
            })
            .await;
            if let Ok(mut limiter) = limiter.lock() {
                if matches!(result, Ok(Some(()))) {
                    limiter.record_success(ip);
                } else {
                    limiter.record_failure(ip, Instant::now());
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_never_widens_to_internet_or_broadcast() {
        let scope = PrivateScope { local: Ipv4Addr::new(26, 12, 8, 2), prefix: 8, vpn: true };
        assert!(scope.allows(Ipv4Addr::new(26, 8, 9, 10)));
        assert!(!scope.allows(Ipv4Addr::new(27, 8, 9, 10)));
        assert!(!scope.allows(Ipv4Addr::new(26, 255, 255, 255)));
        assert!(!scope.allows(scope.local));
        let lan = PrivateScope { local: Ipv4Addr::new(192, 168, 1, 10), prefix: 24, vpn: false };
        assert!(lan.allows(Ipv4Addr::new(192, 168, 1, 20)));
        assert!(!lan.allows(Ipv4Addr::new(192, 168, 2, 20)));
        assert!(!lan.allows(Ipv4Addr::new(8, 8, 8, 8)));
    }

    #[test]
    fn room_routes_are_vpn_only_and_never_invitation_permissions() {
        let remote = ContactCode { fingerprint: Fingerprint([7; 32]), address: Ipv4Addr::new(26, 8, 9, 10) };
        let outside = ContactCode { address: Ipv4Addr::new(27, 8, 9, 10), ..remote };
        let scope = PrivateScope { local: Ipv4Addr::new(26, 12, 8, 2), prefix: 8, vpn: true };
        let routes = Routes::new(scope, Vec::new(), vec![remote, outside]);
        assert_eq!(routes.pairing, vec![remote]);
        assert!(Routes::permits(&routes.contacts, remote.address, remote.fingerprint).is_none());
        assert_eq!(Routes::permits(&routes.pairing, remote.address, remote.fingerprint), Some(remote));
        assert!(Routes::permits(&routes.pairing, remote.address, Fingerprint([8; 32])).is_none());
        let lan = PrivateScope { vpn: false, ..scope };
        assert!(Routes::new(lan, vec![remote], vec![remote]).pairing.is_empty());
        for action in [PairAction::Request, PairAction::Accept, PairAction::Decline] {
            assert_eq!(PairAction::parse(action.wire()), Some(action));
        }
        assert_eq!(PairAction::parse(INVITE), None);
        assert_eq!(PairAction::parse(PROBE), None);
    }

    #[test]
    fn contact_invite_does_not_use_public_fallback() {
        let identity = HostIdentity::generate().unwrap();
        let private = Ipv4Addr::new(26, 12, 8, 2);
        let invite = Invite {
            addrs: vec![(private, 47800).into(), "203.0.113.1:47800".parse().unwrap()],
            pin: identity.pin(),
            secret: orbit_security::RoomSecret::generate().unwrap(),
        }
        .encode();
        let filtered = Invite::decode(&local_invite(&invite, private).unwrap()).unwrap();
        assert_eq!(filtered.addrs, vec![SocketAddr::from((private, 47800))]);
        assert!(local_invite(&invite, Ipv4Addr::new(26, 1, 1, 1)).is_none());
    }
}

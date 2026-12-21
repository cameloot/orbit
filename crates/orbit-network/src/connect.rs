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
const MAX_INFLIGHT: usize = 4;

#[derive(Clone, Copy, Debug)]
pub struct PrivateScope {
    pub local: Ipv4Addr,
    prefix: u8,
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
        Some(Self { local, prefix })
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
    pub fn start(
        rt: &tokio::runtime::Handle,
        scope: PrivateScope,
        identity: Arc<HostIdentity>,
        contacts: Vec<ContactCode>,
        available: bool,
        on_invite: Arc<dyn Fn(ReceivedInvite) + Send + Sync>,
    ) -> Result<Self, String> {
        let contacts: Vec<_> = contacts.into_iter().filter(|c| scope.allows(c.address)).take(MAX_CONTACTS).collect();
        if contacts.is_empty() {
            return Err("no contacts on selected network".into());
        }
        let tls = orbit_security::connect_server_config(&identity, contacts.iter().map(|c| c.fingerprint).collect())
            .map_err(|e| e.to_string())?;
        let crypto = QuicServerConfig::try_from(tls).map_err(|e| e.to_string())?;
        let mut server = quinn::ServerConfig::with_crypto(Arc::new(crypto));
        server.transport_config(transport());
        server.migration(false);
        server.max_incoming(16);
        server.incoming_buffer_size(8192);
        server.incoming_buffer_size_total(128 * 1024);
        let addr = SocketAddr::from((scope.local, CONNECT_PORT));
        let _enter = rt.enter();
        // Only this adapter; never wildcard or public-port mapping.
        let socket = std::net::UdpSocket::bind(addr).map_err(|e| e.to_string())?;
        let endpoint =
            quinn::Endpoint::new(quinn::EndpointConfig::default(), Some(server), socket, Arc::new(quinn::TokioRuntime))
                .map_err(|e| e.to_string())?;
        let available = Arc::new(AtomicBool::new(available));
        let accept_task = rt.spawn(accept_loop(endpoint.clone(), scope, contacts, available.clone(), on_invite));
        Ok(Self { client: ConnectClient { endpoint, identity, scope }, accept_task, available })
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
    contacts: Vec<ContactCode>,
    available: Arc<AtomicBool>,
    on_invite: Arc<dyn Fn(ReceivedInvite) + Send + Sync>,
) {
    let contacts = Arc::new(contacts);
    let gate = Arc::new(tokio::sync::Semaphore::new(MAX_INFLIGHT));
    let limiter = Arc::new(Mutex::new(AdmissionLimiter::new()));
    let last_invites = Arc::new(Mutex::new(Vec::<(Fingerprint, Instant)>::new()));
    while let Some(incoming) = endpoint.accept().await {
        let ip = incoming.remote_address().ip();
        let IpAddr::V4(address) = ip else {
            incoming.refuse();
            continue;
        };
        if !scope.allows(address) || !contacts.iter().any(|c| c.address == address) {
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
        let (contacts, available, on_invite, last_invites, limiter) =
            (contacts.clone(), available.clone(), on_invite.clone(), last_invites.clone(), limiter.clone());
        tokio::spawn(async move {
            let _permit = permit;
            let result = tokio::time::timeout(DEADLINE, async {
                let conn = incoming.await.ok()?;
                // TLS already validates the certificate and signature. Check
                // the full identity/address pair again before any operation.
                let peer = conn.peer_identity()?.downcast::<Vec<rustls::pki_types::CertificateDer<'static>>>().ok()?;
                let fingerprint = Fingerprint::of(peer.first()?.as_ref());
                if !contacts.iter().any(|c| c.address == address && c.fingerprint.matches(&fingerprint)) {
                    conn.close(1u32.into(), b"unauthorized");
                    return None;
                }
                let (mut send, mut recv) = conn.accept_bi().await.ok()?;
                let mut request = recv.read_to_end(MAX_REQUEST).await.ok()?;
                let answer = match request.split_first() {
                    Some((&PROBE, [])) => available.load(Ordering::Relaxed),
                    Some((&INVITE, value)) if available.load(Ordering::Relaxed) => {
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
        let scope = PrivateScope { local: Ipv4Addr::new(26, 12, 8, 2), prefix: 8 };
        assert!(scope.allows(Ipv4Addr::new(26, 8, 9, 10)));
        assert!(!scope.allows(Ipv4Addr::new(27, 8, 9, 10)));
        assert!(!scope.allows(Ipv4Addr::new(26, 255, 255, 255)));
        assert!(!scope.allows(scope.local));
        let lan = PrivateScope { local: Ipv4Addr::new(192, 168, 1, 10), prefix: 24 };
        assert!(lan.allows(Ipv4Addr::new(192, 168, 1, 20)));
        assert!(!lan.allows(Ipv4Addr::new(192, 168, 2, 20)));
        assert!(!lan.allows(Ipv4Addr::new(8, 8, 8, 8)));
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

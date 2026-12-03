use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use orbit_security::{CertPin, HostIdentity, TlsError};
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};

#[derive(Debug, thiserror::Error)]
pub enum EndpointError {
    #[error(transparent)]
    Tls(#[from] TlsError),
    #[error("QUIC crypto configuration: {0}")]
    Crypto(String),
    #[error("could not bind UDP socket: {0}")]
    Bind(#[from] std::io::Error),
}

/// Transport parameters sized for high-bitrate, low-latency video.
#[derive(Debug, Clone, Copy)]
pub struct TransportTuning {
    pub idle_timeout: Duration,
}

fn transport(t: TransportTuning) -> quinn::TransportConfig {
    let mut c = quinn::TransportConfig::default();
    c.max_idle_timeout(quinn::IdleTimeout::try_from(t.idle_timeout).ok());
    c.keep_alive_interval(Some(Duration::from_millis(1_000)));
    // Each video frame is its own short-lived stream.
    c.max_concurrent_uni_streams(quinn::VarInt::from_u32(256));
    c.max_concurrent_bidi_streams(quinn::VarInt::from_u32(2));
    // ~300 ms of data at 100 Mbps per stream/connection keeps the pipe full on
    // VPN paths without allowing unbounded buffering.
    c.stream_receive_window(quinn::VarInt::from_u32(8 * 1024 * 1024));
    c.receive_window(quinn::VarInt::from_u32(32 * 1024 * 1024));
    c.send_window(32 * 1024 * 1024);
    c.datagram_receive_buffer_size(Some(256 * 1024));
    c.datagram_send_buffer_size(64 * 1024);
    c.initial_rtt(Duration::from_millis(40));
    // Tailscale's MTU is 1280; start conservative, discovery raises it.
    c.initial_mtu(1200);
    c
}

/// OS receive buffer per UDP socket. Windows starts with 64 KB, which a
/// keyframe burst fills in a few milliseconds whenever the network thread is
/// a bit late; every packet dropped there costs a retransmission and a hitch.
const RECEIVE_BUFFER: usize = 4 * 1024 * 1024;

fn udp_socket(addr: SocketAddr) -> std::io::Result<std::net::UdpSocket> {
    let s = std::net::UdpSocket::bind(addr)?;
    // The system may cap it; whatever it grants is still an improvement.
    // The send buffer keeps Windows' default on purpose: a big one queues
    // packets the link can't carry yet without ever dropping them, so
    // congestion control never notices and delay climbs to seconds.
    let _ = socket2::SockRef::from(&s).set_recv_buffer_size(RECEIVE_BUFFER);
    Ok(s)
}

fn endpoint(server: Option<quinn::ServerConfig>, addr: SocketAddr) -> std::io::Result<quinn::Endpoint> {
    quinn::Endpoint::new(quinn::EndpointConfig::default(), server, udp_socket(addr)?, Arc::new(quinn::TokioRuntime))
}

/// Host endpoint bound to one specific adapter address.
pub fn server_endpoint(
    bind: SocketAddr,
    identity: &HostIdentity,
    tuning: TransportTuning,
) -> Result<quinn::Endpoint, EndpointError> {
    let tls = orbit_security::server_config(identity)?;
    let crypto = QuicServerConfig::try_from(tls).map_err(|e| EndpointError::Crypto(e.to_string()))?;
    let mut cfg = quinn::ServerConfig::with_crypto(Arc::new(crypto));
    cfg.transport_config(Arc::new(transport(tuning)));
    // Address validation (Retry) is unnecessary on private networks and costs an RTT.
    cfg.migration(false);
    Ok(endpoint(Some(cfg), bind)?)
}

/// Host endpoint facing the internet (rooms that opt in). Same transport as
/// the private one, so streams are just as good; only admission is stricter:
/// the caller validates addresses with Retry before doing any work, and the
/// queue of unanswered connection attempts is kept small.
pub fn public_endpoint(
    bind: SocketAddr,
    identity: &HostIdentity,
    tuning: TransportTuning,
) -> Result<quinn::Endpoint, EndpointError> {
    let tls = orbit_security::server_config(identity)?;
    let crypto = QuicServerConfig::try_from(tls).map_err(|e| EndpointError::Crypto(e.to_string()))?;
    let mut cfg = quinn::ServerConfig::with_crypto(Arc::new(crypto));
    cfg.transport_config(Arc::new(transport(tuning)));
    cfg.migration(false);
    cfg.max_incoming(64);
    cfg.incoming_buffer_size(64 * 1024);
    cfg.incoming_buffer_size_total(2 * 1024 * 1024);
    cfg.retry_token_lifetime(Duration::from_secs(10));
    Ok(endpoint(Some(cfg), bind)?)
}

/// Viewer endpoint pinned to the host certificate.
pub fn client_endpoint(
    remote: SocketAddr,
    pinned: CertPin,
    tuning: TransportTuning,
) -> Result<quinn::Endpoint, EndpointError> {
    let tls = orbit_security::client_config(pinned)?;
    let crypto = QuicClientConfig::try_from(tls).map_err(|e| EndpointError::Crypto(e.to_string()))?;
    let mut cfg = quinn::ClientConfig::new(Arc::new(crypto));
    cfg.transport_config(Arc::new(transport(tuning)));
    let local: SocketAddr = match remote.ip() {
        IpAddr::V4(_) => (Ipv4Addr::UNSPECIFIED, 0).into(),
        IpAddr::V6(_) => (Ipv6Addr::UNSPECIFIED, 0).into(),
    };
    // Ephemeral client port: outbound only, no listener exposed.
    let mut ep = endpoint(None, local)?;
    ep.set_default_client_config(cfg);
    Ok(ep)
}

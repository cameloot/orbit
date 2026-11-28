//! Making a room reachable from the internet, for rooms that opt in.
//!
//! Nothing here runs unless the host asked for it. The pieces:
//! - which local addresses face the internet (the route to a public address,
//!   found without sending anything),
//! - a UPnP port mapping on the home router for IPv4, always with a lease,
//!   renewed while the room lives and deleted when it closes,
//! - an IPv6 firewall pinhole on the router when it offers one (IGDv2).
//!
//! All calls here block (SOAP over HTTP to the router) and belong on a
//! blocking thread.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6, UdpSocket};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use igd_next::{AddPortError, Gateway, PortMappingProtocol, SearchOptions};

/// Lease asked from the router. Renewed well before it runs out, so a
/// crashed Orbit leaves nothing open for longer than this.
pub const LEASE: Duration = Duration::from_secs(60 * 60);
/// How often a live mapping is renewed.
pub const RENEW_EVERY: Duration = Duration::from_secs(20 * 60);
const SEARCH_TIMEOUT: Duration = Duration::from_millis(2_500);
const DESCRIPTION: &str = "Orbit";

/// Ports picked for internet rooms: the dynamic range, chosen at random per
/// room so scanners can't learn a fixed Orbit port.
const PORT_RANGE: std::ops::RangeInclusive<u16> = 49_152..=65_535;

static CLEANUPS: AtomicUsize = AtomicUsize::new(0);

/// A random port in the dynamic range. Not a secret, just not predictable.
pub fn random_port() -> u16 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
    let span = u64::from(PORT_RANGE.end() - PORT_RANGE.start()) + 1;
    PORT_RANGE.start() + (h.finish() % span) as u16
}

/// Local IPv4 the system would use to reach the internet. A UDP `connect`
/// only picks a route; no packet is sent.
pub fn route_source_v4() -> Option<Ipv4Addr> {
    let s = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    s.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    let ip = match s.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_unspecified() && !ip.is_loopback() => ip,
        _ => return None,
    };
    // A full-tunnel VPN as the default route is not the way in from the internet.
    let vpn = crate::list_adapters().iter().any(|a| a.ip == IpAddr::V4(ip) && a.kind == crate::AdapterKind::PrivateVpn);
    (!vpn).then_some(ip)
}

/// Local global IPv6 the system would use to reach the internet (usually
/// the temporary privacy address), if this PC has one.
pub fn route_source_v6() -> Option<Ipv6Addr> {
    let s = UdpSocket::bind((Ipv6Addr::UNSPECIFIED, 0)).ok()?;
    s.connect((Ipv6Addr::new(0x2606, 0x4700, 0x4700, 0, 0, 0, 0, 0x1111), 9)).ok()?;
    match s.local_addr().ok()?.ip() {
        IpAddr::V6(ip) if is_public_v6(ip) => Some(ip),
        _ => None,
    }
}

/// Reachable from the internet as far as the address itself tells: not
/// private, shared (CGNAT), loopback, link-local or reserved.
pub fn is_public_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_multicast()
        || o[0] == 0
        || o[0] >= 240
        || (o[0] == 100 && (o[1] & 0xC0) == 64)
        || (o[0] == 192 && o[1] == 0 && o[2] == 0)
        || (o[0] == 198 && (o[1] & 0xFE) == 18))
}

/// Global unicast, leaving out tunnels that would expose this PC through a
/// third party (Teredo, 6to4) and the documentation range.
pub fn is_public_v6(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    (s[0] & 0xE000) == 0x2000 && !(s[0] == 0x2001 && (s[1] == 0 || s[1] == 0x0db8)) && s[0] != 0x2002
}

fn search_options(local: Ipv4Addr) -> SearchOptions {
    let mut o = SearchOptions::default();
    // Ask only on the internet-facing adapter, never on VPN adapters.
    o.bind_addr = SocketAddr::V4(SocketAddrV4::new(local, 0));
    o.timeout = Some(SEARCH_TIMEOUT);
    o.single_search_timeout = Some(SEARCH_TIMEOUT);
    o.gateway_ip_version = igd_next::GatewayIpVersion::V4;
    o
}

/// How the router was asked.
#[derive(Clone)]
enum Via {
    Upnp(Box<Gateway>),
    /// NAT-PMP (RFC 6886; PCP routers answer it too), at the gateway.
    NatPmp(Ipv4Addr),
}

/// What the router gave us.
#[derive(Clone)]
pub struct Mapping {
    via: Via,
    local: SocketAddrV4,
    /// Port opened on the router (may differ from ours when ours was taken).
    pub external_port: u16,
    /// The router's public address and the mapped port.
    pub public: Option<SocketAddrV4>,
    /// The router only accepts mappings without expiry: delete it on close
    /// and on the next start after a crash.
    pub permanent: bool,
    pinhole: Option<u16>,
}

/// Outcome of asking the router.
pub enum Opened {
    Mapped(Box<Mapping>),
    /// The router has neither UPnP nor NAT-PMP (or they're off).
    NoGateway,
    /// The router is itself behind another NAT (CGNAT): mapping is useless.
    NotPublic,
    /// The router refused.
    Refused,
}

/// Asks the router for an IPv4 mapping to `local` (and an IPv6 pinhole to
/// `v6` if the router can): UPnP first, then NAT-PMP. Blocks for a few
/// seconds at most.
pub fn open(local: SocketAddrV4, v6: Option<SocketAddrV6>) -> Opened {
    match open_upnp(local, v6) {
        Opened::NoGateway | Opened::Refused => {}
        done => return done,
    }
    let Some(gw) = crate::gateway_v4(*local.ip()) else { return Opened::NoGateway };
    match natpmp::external(local, gw) {
        None => Opened::NoGateway,
        Some(ext) if !is_public_v4(ext) => {
            tracing::info!("router is behind another NAT; not mapping");
            Opened::NotPublic
        }
        Some(ext) => match natpmp::map(local, gw, local.port(), LEASE.as_secs() as u32) {
            Some((port, _)) => {
                tracing::info!("NAT-PMP mapping opened");
                Opened::Mapped(Box::new(Mapping {
                    via: Via::NatPmp(gw),
                    local,
                    external_port: port,
                    public: Some(SocketAddrV4::new(ext, port)),
                    permanent: false,
                    pinhole: None,
                }))
            }
            None => Opened::Refused,
        },
    }
}

fn open_upnp(local: SocketAddrV4, v6: Option<SocketAddrV6>) -> Opened {
    let gateway = match igd_next::search_gateway(search_options(*local.ip())) {
        Ok(g) => g,
        Err(e) => {
            tracing::info!(error = %e, "no UPnP gateway");
            return Opened::NoGateway;
        }
    };
    let external = match gateway.get_external_ip() {
        Ok(IpAddr::V4(ip)) => ip,
        Ok(IpAddr::V6(_)) => return Opened::NotPublic,
        Err(e) => {
            tracing::info!(error = %e, "UPnP gateway has no external address");
            return Opened::Refused;
        }
    };
    if !is_public_v4(external) {
        // Mapping would only open the router to the operator's network.
        tracing::info!("router is behind another NAT; not mapping");
        return Opened::NotPublic;
    }
    let lease = LEASE.as_secs() as u32;
    let add =
        |lease: u32| match gateway.add_port(PortMappingProtocol::UDP, local.port(), local.into(), lease, DESCRIPTION) {
            Ok(()) => Ok(local.port()),
            Err(AddPortError::PortInUse) => gateway
                .add_any_port(PortMappingProtocol::UDP, local.into(), lease, DESCRIPTION)
                .map_err(|e| tracing::info!(error = %e, "UPnP mapping refused")),
            Err(AddPortError::OnlyPermanentLeasesSupported) => Err(()),
            Err(e) => {
                tracing::info!(error = %e, "UPnP mapping refused");
                Err(())
            }
        };
    let (external_port, permanent) = match add(lease) {
        Ok(p) => (p, false),
        Err(()) => match add(0) {
            Ok(p) => (p, true),
            Err(()) => return Opened::Refused,
        },
    };
    let pinhole = v6.and_then(|v6| {
        let id = gateway.add_pinhole(PortMappingProtocol::UDP, v6, lease).ok()?;
        tracing::info!("IPv6 pinhole opened");
        Some(id)
    });
    tracing::info!(permanent, "UPnP mapping opened");
    Opened::Mapped(Box::new(Mapping {
        public: Some(SocketAddrV4::new(external, external_port)),
        via: Via::Upnp(Box::new(gateway)),
        local,
        external_port,
        permanent,
        pinhole,
    }))
}

impl Mapping {
    pub fn has_pinhole(&self) -> bool {
        self.pinhole.is_some()
    }

    /// Extends the lease (re-adding the same mapping is how both renew).
    pub fn renew(&self) {
        if self.permanent {
            return;
        }
        let lease = LEASE.as_secs() as u32;
        match &self.via {
            Via::Upnp(g) => {
                if let Err(e) =
                    g.add_port(PortMappingProtocol::UDP, self.external_port, self.local.into(), lease, DESCRIPTION)
                {
                    tracing::info!(error = %e, "UPnP renewal failed");
                }
                if let Some(id) = self.pinhole {
                    let _ = g.update_pinhole(id, lease);
                }
            }
            Via::NatPmp(gw) => {
                if natpmp::map(self.local, *gw, self.local.port(), lease).is_none() {
                    tracing::info!("NAT-PMP renewal failed");
                }
            }
        }
    }

    /// Deletes the mapping on a background thread; see [`wait_cleanups`].
    pub fn close(self) {
        CLEANUPS.fetch_add(1, Ordering::SeqCst);
        let spawned = std::thread::Builder::new().name("orbit-upnp-close".into()).spawn(move || {
            match &self.via {
                Via::Upnp(g) => {
                    if let Some(id) = self.pinhole {
                        let _ = g.remove_pinhole(id);
                    }
                    match g.remove_port(PortMappingProtocol::UDP, self.external_port) {
                        Ok(()) => tracing::info!("UPnP mapping removed"),
                        Err(e) => tracing::info!(error = %e, "UPnP mapping removal failed"),
                    }
                }
                Via::NatPmp(gw) => {
                    // Lifetime 0 deletes the mapping.
                    let _ = natpmp::map(self.local, *gw, self.local.port(), 0);
                    tracing::info!("NAT-PMP mapping removed");
                }
            }
            CLEANUPS.fetch_sub(1, Ordering::SeqCst);
        });
        if spawned.is_err() {
            CLEANUPS.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// Minimal NAT-PMP client (RFC 6886): just the two requests Orbit needs.
mod natpmp {
    use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
    use std::time::Duration;

    const PORT: u16 = 5351;

    /// Sends `req` to the gateway and returns its answer, retrying with the
    /// RFC's doubling timeout (250 ms, 500 ms, 1 s).
    fn ask(local: SocketAddrV4, gw: Ipv4Addr, req: &[u8], want: usize) -> Option<Vec<u8>> {
        let sock = UdpSocket::bind(SocketAddrV4::new(*local.ip(), 0)).ok()?;
        sock.connect(SocketAddrV4::new(gw, PORT)).ok()?;
        let mut buf = [0u8; 16];
        for wait in [250, 500, 1_000] {
            sock.set_read_timeout(Some(Duration::from_millis(wait))).ok()?;
            sock.send(req).ok()?;
            // Only answers from the gateway reach a connected socket.
            if let Ok(n) = sock.recv(&mut buf)
                && n >= want
                && buf[0] == 0
                && buf[1] == req[1] + 128
            {
                return (u16::from_be_bytes([buf[2], buf[3]]) == 0).then(|| buf[..n].to_vec());
            }
        }
        None
    }

    /// The router's public IPv4.
    pub fn external(local: SocketAddrV4, gw: Ipv4Addr) -> Option<Ipv4Addr> {
        let r = ask(local, gw, &[0, 0], 12)?;
        Some(Ipv4Addr::new(r[8], r[9], r[10], r[11]))
    }

    /// Maps UDP `port` for `lifetime` seconds (0 deletes). Returns the
    /// external port and the granted lifetime.
    pub fn map(local: SocketAddrV4, gw: Ipv4Addr, port: u16, lifetime: u32) -> Option<(u16, u32)> {
        let mut req = [0u8; 12];
        req[1] = 1;
        req[4..6].copy_from_slice(&port.to_be_bytes());
        req[6..8].copy_from_slice(&(if lifetime == 0 { 0 } else { port }).to_be_bytes());
        req[8..12].copy_from_slice(&lifetime.to_be_bytes());
        let r = ask(local, gw, &req, 16)?;
        let external = u16::from_be_bytes([r[10], r[11]]);
        let granted = u32::from_be_bytes([r[12], r[13], r[14], r[15]]);
        (lifetime == 0 || external != 0).then_some((external, granted))
    }
}

/// Removes a permanent mapping left behind by a crash. Blocks.
pub fn remove_leftover(external_port: u16) {
    let Some(v4) = route_source_v4() else { return };
    let options = search_options(v4);
    if let Ok(g) = igd_next::search_gateway(options) {
        let _ = g.remove_port(PortMappingProtocol::UDP, external_port);
        tracing::info!("leftover UPnP mapping removed");
    }
}

/// Gives pending mapping removals up to `limit` to finish (on exit).
pub fn wait_cleanups(limit: Duration) {
    let start = Instant::now();
    while CLEANUPS.load(Ordering::SeqCst) > 0 && start.elapsed() < limit {
        std::thread::sleep(Duration::from_millis(25));
    }
}

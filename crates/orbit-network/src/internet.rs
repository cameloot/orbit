//! Making a room reachable from the internet, for rooms that opt in.
//!
//! Nothing here runs unless the host asked for it. The pieces:
//! - which local addresses face the internet (the route to a public address,
//!   found without sending anything),
//! - a UPnP, PCP or NAT-PMP port mapping on the home router for IPv4,
//!   renewed while the room lives and deleted when it closes,
//! - an IPv6 firewall pinhole on the router when it offers one (IGDv2).
//!
//! All calls here block (SOAP over HTTP to the router) and belong on a
//! blocking thread.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6, UdpSocket};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use igd_next::{AddPortError, Gateway, PortMappingProtocol, SearchOptions};

mod pcp;

/// Lease asked from the router. Renewed well before it runs out, so a
/// crashed Orbit leaves nothing open for longer than this.
pub const LEASE: Duration = Duration::from_secs(60 * 60);
/// Upper bound on how long to wait before renewing a live lease.
const RENEW_EVERY: Duration = Duration::from_secs(20 * 60);
const RENEW_RETRY: Duration = Duration::from_secs(5);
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
enum Via {
    Upnp(Box<Gateway>),
    Pcp { gateway: Ipv4Addr, nonce: [u8; 12] },
    NatPmp(Ipv4Addr),
}

/// What the router gave us.
struct Mapping {
    via: Via,
    local: SocketAddrV4,
    /// The router's public address and the mapped port.
    public: SocketAddrV4,
    /// The router only accepts mappings without expiry: delete it on close
    /// and on the next start after a crash.
    permanent: bool,
    next_renewal: Option<Instant>,
    valid_until: Option<Instant>,
}

struct Pinhole {
    gateway: igd_next::Ipv6FirewallGateway,
    local: SocketAddrV6,
    id: u16,
    next_renewal: Instant,
    valid_until: Instant,
}

#[derive(Clone)]
pub struct RouterAccess(Arc<Mutex<Option<Leases>>>);

struct Leases {
    ipv4: Option<Mapping>,
    ipv6: Option<Pinhole>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct AccessStatus {
    pub ipv4: Option<SocketAddrV4>,
    pub ipv6_opened: bool,
    pub permanent_port: Option<u16>,
}

/// Outcome of asking the router.
enum Opened {
    Mapped(Box<Mapping>),
    /// No supported port mapping protocol answered.
    NoGateway,
    /// The router is itself behind another NAT (CGNAT): mapping is useless.
    NotPublic,
    /// The router refused.
    Refused,
}

/// Asks the router for a way in: an IPv4 mapping for `local` and an IPv6
/// pinhole for `v6`, both at once (each can take a few seconds when nothing
/// answers). Also says whether the router sits behind CGNAT.
pub fn open(local: Option<SocketAddrV4>, v6: Option<SocketAddrV6>) -> (RouterAccess, bool) {
    let (ipv6, opened) = std::thread::scope(|s| {
        let pinhole = s.spawn(|| v6.and_then(|addr| open_ipv6(addr, local.map(|a| *a.ip()).or_else(route_source_v4))));
        let opened = local.map_or(Opened::NoGateway, open_ipv4);
        (pinhole.join().ok().flatten(), opened)
    });
    let cgnat = matches!(opened, Opened::NotPublic);
    let ipv4 = match opened {
        Opened::Mapped(mapping) => Some(*mapping),
        _ => None,
    };
    (RouterAccess(Arc::new(Mutex::new(Some(Leases { ipv4, ipv6 })))), cgnat)
}

fn open_ipv6(local: SocketAddrV6, v4: Option<Ipv4Addr>) -> Option<Pinhole> {
    if let Some(v4) = v4
        && let Ok(gateway) = igd_next::search_ipv6_firewall_gateway(search_options(v4))
        && let Some(pinhole) = Pinhole::open(gateway, local)
    {
        return Some(pinhole);
    }
    let scope = crate::adapters::interface_v6(*local.ip())?;
    let mut options = SearchOptions::ipv6(scope);
    options.timeout = Some(SEARCH_TIMEOUT);
    options.single_search_timeout = Some(SEARCH_TIMEOUT);
    Pinhole::open(igd_next::search_ipv6_firewall_gateway(options).ok()?, local)
}

fn open_ipv4(local: SocketAddrV4) -> Opened {
    let upnp = open_upnp(local);
    if matches!(upnp, Opened::Mapped(_)) {
        return upnp;
    }
    let Some(gw) = crate::gateway_v4(*local.ip()) else { return upnp };
    let mut not_public = matches!(upnp, Opened::NotPublic);
    if let Ok(nonce) = orbit_security::random_bytes::<12>()
        && let Some((public, granted)) = pcp::map(local, gw, nonce, None, LEASE.as_secs() as u32)
    {
        if is_public_v4(*public.ip()) {
            tracing::info!("PCP mapping opened");
            return Opened::Mapped(Box::new(Mapping {
                via: Via::Pcp { gateway: gw, nonce },
                local,
                public,
                permanent: false,
                next_renewal: Some(next_renewal(granted)),
                valid_until: Some(lease_end(granted)),
            }));
        }
        let _ = pcp::map(local, gw, nonce, Some(public), 0);
        not_public = true;
    }
    match natpmp::external(local, gw) {
        None if not_public => Opened::NotPublic,
        None => upnp,
        Some(ext) if !is_public_v4(ext) => {
            tracing::info!("router is behind another NAT; not mapping");
            Opened::NotPublic
        }
        Some(ext) => match natpmp::map(local, gw, local.port(), LEASE.as_secs() as u32) {
            Some((port, granted)) => {
                tracing::info!("NAT-PMP mapping opened");
                Opened::Mapped(Box::new(Mapping {
                    via: Via::NatPmp(gw),
                    local,
                    public: SocketAddrV4::new(ext, port),
                    permanent: false,
                    next_renewal: Some(next_renewal(granted)),
                    valid_until: Some(lease_end(granted)),
                }))
            }
            None => Opened::Refused,
        },
    }
}

fn open_upnp(local: SocketAddrV4) -> Opened {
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
    tracing::info!(permanent, "UPnP mapping opened");
    Opened::Mapped(Box::new(Mapping {
        public: SocketAddrV4::new(external, external_port),
        via: Via::Upnp(Box::new(gateway)),
        local,
        permanent,
        next_renewal: (!permanent).then(|| Instant::now() + RENEW_EVERY),
        valid_until: (!permanent).then(|| lease_end(lease)),
    }))
}

impl Pinhole {
    fn open(gateway: igd_next::Ipv6FirewallGateway, local: SocketAddrV6) -> Option<Self> {
        let id = gateway.add_pinhole(PortMappingProtocol::UDP, local, LEASE.as_secs() as u32).ok()?;
        tracing::info!("IPv6 pinhole opened");
        Some(Self {
            gateway,
            local,
            id,
            next_renewal: Instant::now() + RENEW_EVERY,
            valid_until: lease_end(LEASE.as_secs() as u32),
        })
    }

    fn renew(&mut self) {
        use igd_next::PinholeError;

        let lease = LEASE.as_secs() as u32;
        let renewed = match self.gateway.update_pinhole(self.id, lease) {
            Err(PinholeError::NoSuchEntry) => {
                self.valid_until = Instant::now();
                self.gateway.add_pinhole(PortMappingProtocol::UDP, self.local, lease).map(|id| self.id = id)
            }
            result => result,
        };
        self.next_renewal = Instant::now() + RENEW_EVERY;
        match renewed {
            Ok(()) => self.valid_until = lease_end(lease),
            Err(e) => {
                tracing::info!(error = %e, "IPv6 pinhole renewal failed");
                self.next_renewal = Instant::now() + RENEW_RETRY;
            }
        }
    }
}

fn next_renewal(granted: u32) -> Instant {
    Instant::now() + RENEW_EVERY.min(Duration::from_secs(u64::from(granted)) / 2)
}

fn lease_end(granted: u32) -> Instant {
    Instant::now() + Duration::from_secs(u64::from(granted))
}

impl Mapping {
    fn renew(&mut self) {
        self.next_renewal = Some(Instant::now() + RENEW_RETRY);
        let lease = LEASE.as_secs() as u32;
        match &self.via {
            Via::Upnp(g) => {
                if let Err(e) =
                    g.add_port(PortMappingProtocol::UDP, self.public.port(), self.local.into(), lease, DESCRIPTION)
                {
                    tracing::info!(error = %e, "UPnP renewal failed");
                } else {
                    self.next_renewal = Some(Instant::now() + RENEW_EVERY);
                    self.valid_until = Some(lease_end(lease));
                }
            }
            Via::Pcp { gateway, nonce } => match pcp::map(self.local, *gateway, *nonce, Some(self.public), lease) {
                Some((public, granted)) => {
                    self.public = public;
                    self.next_renewal = Some(next_renewal(granted));
                    self.valid_until = Some(lease_end(granted));
                }
                None => tracing::info!("PCP renewal failed"),
            },
            Via::NatPmp(gw) => match natpmp::map(self.local, *gw, self.public.port(), lease) {
                Some((port, granted)) => {
                    self.public.set_port(port);
                    self.next_renewal = Some(next_renewal(granted));
                    self.valid_until = Some(lease_end(granted));
                }
                None => tracing::info!("NAT-PMP renewal failed"),
            },
        }
    }

    fn close(self) {
        match &self.via {
            Via::Upnp(g) => {
                if let Err(e) = g.remove_port(PortMappingProtocol::UDP, self.public.port()) {
                    tracing::info!(error = %e, "UPnP mapping removal failed");
                }
            }
            Via::Pcp { gateway, nonce } => {
                let _ = pcp::map(self.local, *gateway, *nonce, Some(self.public), 0);
            }
            Via::NatPmp(gw) => {
                let _ = natpmp::map(self.local, *gw, self.local.port(), 0);
            }
        }
    }
}

impl RouterAccess {
    pub fn status(&self) -> Option<AccessStatus> {
        let state = self.0.lock().unwrap_or_else(|p| p.into_inner());
        let leases = state.as_ref()?;
        Some(AccessStatus {
            ipv4: leases
                .ipv4
                .as_ref()
                .filter(|m| m.valid_until.is_none_or(|expiry| expiry > Instant::now()) && is_public_v4(*m.public.ip()))
                .map(|m| m.public),
            ipv6_opened: leases.ipv6.as_ref().is_some_and(|p| p.valid_until > Instant::now()),
            permanent_port: leases.ipv4.as_ref().filter(|m| m.permanent).map(|m| m.public.port()),
        })
    }

    pub fn renew_after(&self) -> Option<Duration> {
        let state = self.0.lock().unwrap_or_else(|p| p.into_inner());
        let leases = state.as_ref()?;
        let ipv4 = leases.ipv4.as_ref().and_then(|m| m.next_renewal);
        let ipv6 = leases.ipv6.as_ref().map(|p| p.next_renewal);
        ipv4.into_iter().chain(ipv6).min().map(|at| at.saturating_duration_since(Instant::now()))
    }

    pub fn renew(&self) {
        let mut state = self.0.lock().unwrap_or_else(|p| p.into_inner());
        let Some(leases) = state.as_mut() else { return };
        if let Some(mapping) = &mut leases.ipv4
            && mapping.next_renewal.is_some_and(|at| at <= Instant::now())
        {
            mapping.renew();
        }
        if let Some(pinhole) = &mut leases.ipv6
            && pinhole.next_renewal <= Instant::now()
        {
            pinhole.renew();
        }
    }

    pub fn close(self) {
        CLEANUPS.fetch_add(1, Ordering::SeqCst);
        let spawned = std::thread::Builder::new().name("orbit-router-close".into()).spawn(move || {
            let leases = self.0.lock().unwrap_or_else(|p| p.into_inner()).take();
            if let Some(leases) = leases {
                if let Some(pinhole) = leases.ipv6 {
                    let _ = pinhole.gateway.remove_pinhole(pinhole.id);
                }
                if let Some(mapping) = leases.ipv4 {
                    mapping.close();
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
    pub fn map(local: SocketAddrV4, gw: Ipv4Addr, suggested: u16, lifetime: u32) -> Option<(u16, u32)> {
        let mut req = [0u8; 12];
        req[1] = 1;
        req[4..6].copy_from_slice(&local.port().to_be_bytes());
        req[6..8].copy_from_slice(&(if lifetime == 0 { 0 } else { suggested }).to_be_bytes());
        req[8..12].copy_from_slice(&lifetime.to_be_bytes());
        let r = ask(local, gw, &req, 16)?;
        let external = u16::from_be_bytes([r[10], r[11]]);
        let granted = u32::from_be_bytes([r[12], r[13], r[14], r[15]]);
        (r[8..10] == local.port().to_be_bytes() && (lifetime == 0 || (external != 0 && granted != 0)))
            .then_some((external, granted))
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

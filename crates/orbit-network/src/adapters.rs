//! Local network adapter discovery, used by the host to pick which address
//! (e.g. the Radmin VPN or Tailscale adapter) a room listens on.

use std::net::{IpAddr, Ipv4Addr};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum AdapterKind {
    /// Known private-network overlay (Radmin VPN, Tailscale, ZeroTier, Hamachi).
    PrivateVpn,
    /// Physical or other virtual LAN adapter.
    Lan,
    Loopback,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetAdapter {
    pub name: String,
    pub ip: IpAddr,
    pub kind: AdapterKind,
}

const VPN_MARKERS: [&str; 5] = ["radmin", "tailscale", "zerotier", "hamachi", "wireguard"];

fn classify(name: &str, description: &str, ip: Ipv4Addr) -> AdapterKind {
    if ip.is_loopback() {
        return AdapterKind::Loopback;
    }
    let text = format!("{name} {description}").to_lowercase();
    // Tailscale uses the CGNAT range 100.64.0.0/10.
    let tailscale_range = ip.octets()[0] == 100 && (ip.octets()[1] & 0xC0) == 64;
    if tailscale_range || VPN_MARKERS.iter().any(|m| text.contains(m)) {
        AdapterKind::PrivateVpn
    } else {
        AdapterKind::Lan
    }
}

/// Up adapters with an IPv4 address, private VPNs first.
/// The IPv4 default gateway of the adapter that has `local` (the home
/// router, for NAT-PMP).
pub fn gateway_v4(local: Ipv4Addr) -> Option<Ipv4Addr> {
    platform::gateway(local)
}

pub(crate) fn interface_v6(local: std::net::Ipv6Addr) -> Option<u32> {
    platform::interface_v6(local)
}

/// Current IPv4 prefix of the exact approved interface, not inferred from
/// a public IP or assumed to be /24.
pub(crate) fn prefix_v4(local: Ipv4Addr, adapter_name: &str) -> Option<u8> {
    platform::prefix(local, adapter_name)
}

pub fn list_adapters() -> Vec<NetAdapter> {
    let mut v = platform::list();
    v.sort_by(|a, b| a.kind.cmp(&b.kind).then_with(|| a.name.cmp(&b.name)));
    v
}

#[cfg(windows)]
mod platform {
    use super::*;
    use windows::Win32::Foundation::ERROR_BUFFER_OVERFLOW;
    use windows::Win32::NetworkManagement::IpHelper::{
        GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST,
        GetAdaptersAddresses, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows::Win32::Networking::WinSock::{AF_INET, AF_INET6, SOCKADDR_IN, SOCKADDR_IN6};

    pub fn prefix(local: Ipv4Addr, adapter_name: &str) -> Option<u8> {
        with_adapters(AF_INET.0, Default::default(), |mut head| {
            // SAFETY: walk the Windows-owned linked list inside with_adapters.
            #[allow(unsafe_code)]
            unsafe {
                while let Some(adapter) = head.as_ref() {
                    let name = adapter.FriendlyName.to_string().unwrap_or_default();
                    let description = adapter.Description.to_string().unwrap_or_default();
                    let named_vpn =
                        VPN_MARKERS.iter().any(|m| format!("{name} {description}").to_lowercase().contains(m));
                    if adapter.OperStatus == IfOperStatusUp && name == adapter_name && (local.is_private() || named_vpn)
                    {
                        let mut unicast = adapter.FirstUnicastAddress;
                        while let Some(addr) = unicast.as_ref() {
                            let sa = addr.Address.lpSockaddr;
                            if !sa.is_null() && (*sa).sa_family == AF_INET {
                                let sin = &*sa.cast::<SOCKADDR_IN>();
                                if Ipv4Addr::from(u32::from_be(sin.sin_addr.S_un.S_addr)) == local {
                                    return Some(addr.OnLinkPrefixLength);
                                }
                            }
                            unicast = addr.Next;
                        }
                    }
                    head = adapter.Next;
                }
            }
            None
        })
    }

    pub fn interface_v6(local: std::net::Ipv6Addr) -> Option<u32> {
        with_adapters(AF_INET6.0, Default::default(), |mut head| {
            // SAFETY: the API lists valid unicast addresses for each adapter;
            // check the address and family before reading it as IPv6.
            #[allow(unsafe_code)]
            unsafe {
                while let Some(adapter) = head.as_ref() {
                    let mut unicast = adapter.FirstUnicastAddress;
                    while let Some(addr) = unicast.as_ref() {
                        let sa = addr.Address.lpSockaddr;
                        if !sa.is_null()
                            && (*sa).sa_family == AF_INET6
                            && (*sa.cast::<SOCKADDR_IN6>()).sin6_addr.u.Byte == local.octets()
                        {
                            return Some(adapter.Ipv6IfIndex).filter(|index| *index != 0);
                        }
                        unicast = addr.Next;
                    }
                    head = adapter.Next;
                }
            }
            None
        })
    }

    fn with_adapters<T>(
        family: u16,
        extra_flags: windows::Win32::NetworkManagement::IpHelper::GET_ADAPTERS_ADDRESSES_FLAGS,
        inspect: impl FnOnce(*mut IP_ADAPTER_ADDRESSES_LH) -> Option<T>,
    ) -> Option<T> {
        let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER | extra_flags;
        let mut size: u32 = 16 * 1024;
        for _ in 0..3 {
            let mut buf = vec![0u64; (size as usize).div_ceil(8)];
            let head = buf.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
            // SAFETY: `head` points to `size` writable, aligned bytes; `size` is in/out.
            #[allow(unsafe_code)]
            let rc = unsafe { GetAdaptersAddresses(u32::from(family), flags, None, Some(head), &mut size) };
            if rc == ERROR_BUFFER_OVERFLOW.0 {
                continue;
            }
            if rc != 0 {
                return None;
            }
            return inspect(head);
        }
        None
    }

    pub fn gateway(local: Ipv4Addr) -> Option<Ipv4Addr> {
        with_adapters(AF_INET.0, GAA_FLAG_INCLUDE_GATEWAYS, |head| {
            let v4 = |sa: *const windows::Win32::Networking::WinSock::SOCKADDR| {
                // SAFETY: `sa` comes from the list below and is checked for
                // null and family before being read as an IPv4 address.
                #[allow(unsafe_code)]
                unsafe {
                    (!sa.is_null() && (*sa).sa_family == AF_INET).then(|| {
                        let sin = &*(sa as *const SOCKADDR_IN);
                        Ipv4Addr::from(u32::from_be(sin.sin_addr.S_un.S_addr))
                    })
                }
            };
            let mut cur = head as *const IP_ADAPTER_ADDRESSES_LH;
            // SAFETY: the API returned a valid linked list inside `buf`, alive
            // and unmodified for the whole traversal.
            #[allow(unsafe_code)]
            unsafe {
                while let Some(a) = cur.as_ref() {
                    let mut has = false;
                    let mut ua = a.FirstUnicastAddress as *const _;
                    while let Some(u) = (ua
                        as *const windows::Win32::NetworkManagement::IpHelper::IP_ADAPTER_UNICAST_ADDRESS_LH)
                        .as_ref()
                    {
                        has |= v4(u.Address.lpSockaddr) == Some(local);
                        ua = u.Next;
                    }
                    if has {
                        let mut ga = a.FirstGatewayAddress as *const _;
                        while let Some(g) = (ga
                            as *const windows::Win32::NetworkManagement::IpHelper::IP_ADAPTER_GATEWAY_ADDRESS_LH)
                            .as_ref()
                        {
                            if let Some(ip) = v4(g.Address.lpSockaddr).filter(|ip| !ip.is_unspecified()) {
                                return Some(ip);
                            }
                            ga = g.Next;
                        }
                        return None;
                    }
                    cur = a.Next;
                }
            }
            None
        })
    }

    pub fn list() -> Vec<NetAdapter> {
        let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
        let mut size: u32 = 16 * 1024;
        for _ in 0..3 {
            // u64 storage keeps the buffer aligned for IP_ADAPTER_ADDRESSES_LH.
            let mut buf = vec![0u64; (size as usize).div_ceil(8)];
            let head = buf.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
            // SAFETY: `head` points to `size` writable, aligned bytes; `size` is in/out.
            #[allow(unsafe_code)]
            let rc = unsafe { GetAdaptersAddresses(u32::from(AF_INET.0), flags, None, Some(head), &mut size) };
            if rc == ERROR_BUFFER_OVERFLOW.0 {
                continue;
            }
            if rc != 0 {
                tracing::warn!(rc, "GetAdaptersAddresses failed");
                return Vec::new();
            }
            let mut out = Vec::new();
            let mut cur = head as *const IP_ADAPTER_ADDRESSES_LH;
            // SAFETY: the API returned a valid singly linked list inside `buf`,
            // which stays alive (and unmodified) for the whole traversal.
            #[allow(unsafe_code)]
            unsafe {
                while let Some(a) = cur.as_ref() {
                    if a.OperStatus == IfOperStatusUp {
                        let name = a.FriendlyName.to_string().unwrap_or_default();
                        let desc = a.Description.to_string().unwrap_or_default();
                        let mut ua = a.FirstUnicastAddress as *const _;
                        while let Some(u) = (ua
                            as *const windows::Win32::NetworkManagement::IpHelper::IP_ADAPTER_UNICAST_ADDRESS_LH)
                            .as_ref()
                        {
                            let sa = u.Address.lpSockaddr;
                            if !sa.is_null() && (*sa).sa_family == AF_INET {
                                let sin = &*(sa as *const SOCKADDR_IN);
                                let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.S_un.S_addr));
                                if !ip.is_link_local() {
                                    out.push(NetAdapter {
                                        name: name.clone(),
                                        ip: IpAddr::V4(ip),
                                        kind: classify(&name, &desc, ip),
                                    });
                                }
                            }
                            ua = u.Next;
                        }
                    }
                    cur = a.Next;
                }
            }
            out.retain(|a| a.kind != AdapterKind::Loopback);
            return out;
        }
        Vec::new()
    }
}

#[cfg(not(windows))]
mod platform {
    use super::*;

    pub fn prefix(_local: Ipv4Addr, _adapter_name: &str) -> Option<u8> {
        None
    }

    pub fn gateway(_local: Ipv4Addr) -> Option<Ipv4Addr> {
        None
    }

    pub fn interface_v6(_local: std::net::Ipv6Addr) -> Option<u32> {
        None
    }

    /// Development fallback: loopback only.
    pub fn list() -> Vec<NetAdapter> {
        vec![NetAdapter {
            name: "Loopback".into(),
            ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            kind: classify("Loopback", "", Ipv4Addr::LOCALHOST),
        }]
    }
}

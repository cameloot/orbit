//! PCP MAP over UDP (RFC 6887), for the default gateway of the bound adapter.

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddrV4, UdpSocket};
use std::time::Duration;

const PORT: u16 = 5351;
const VERSION: u8 = 2;
const MAP: u8 = 1;
const UDP: u8 = 17;
const MAP_LEN: usize = 60;

pub(super) fn map(
    local: SocketAddrV4,
    gateway: Ipv4Addr,
    nonce: [u8; 12],
    suggested: Option<SocketAddrV4>,
    lifetime: u32,
) -> Option<(SocketAddrV4, u32)> {
    let mut request = [0; MAP_LEN];
    request[0] = VERSION;
    request[1] = MAP;
    request[4..8].copy_from_slice(&lifetime.to_be_bytes());
    request[8..24].copy_from_slice(&local.ip().to_ipv6_mapped().octets());
    request[24..36].copy_from_slice(&nonce);
    request[36] = UDP;
    request[40..42].copy_from_slice(&local.port().to_be_bytes());
    request[42..44].copy_from_slice(&suggested.map_or(local.port(), |a| a.port()).to_be_bytes());
    // No preference is the IPv4 all-zeros address (::ffff:0.0.0.0), not `::`,
    // which would ask for an IPv6 external address (RFC 6887 §11.1).
    let wanted = suggested.map_or(Ipv4Addr::UNSPECIFIED, |a| *a.ip());
    request[44..60].copy_from_slice(&wanted.to_ipv6_mapped().octets());

    let socket = UdpSocket::bind(SocketAddrV4::new(*local.ip(), 0)).ok()?;
    socket.connect(SocketAddrV4::new(gateway, PORT)).ok()?;
    let mut response = [0; 1100];
    for wait in [250, 500, 1000] {
        socket.set_read_timeout(Some(Duration::from_millis(wait))).ok()?;
        socket.send(&request).ok()?;
        if let Ok(len) = socket.recv(&mut response)
            && let Some(mapping) = parse_map(&response[..len], &request, lifetime)
        {
            return Some(mapping);
        }
    }
    None
}

fn parse_map(response: &[u8], request: &[u8; MAP_LEN], lifetime: u32) -> Option<(SocketAddrV4, u32)> {
    if response.len() < MAP_LEN
        || response[0] != VERSION
        || response[1] != (0x80 | MAP)
        || response[3] != 0
        || response[24..37] != request[24..37]
        || response[40..42] != request[40..42]
    {
        return None;
    }

    let granted = u32::from_be_bytes(response[4..8].try_into().ok()?);
    let port = u16::from_be_bytes(response[42..44].try_into().ok()?);
    if lifetime == 0 && granted == 0 {
        return Some((SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0), 0));
    }
    if lifetime == 0 || granted == 0 || port == 0 {
        return None;
    }
    let ip = Ipv6Addr::from(<[u8; 16]>::try_from(&response[44..60]).ok()?).to_ipv4_mapped()?;
    Some((SocketAddrV4::new(ip, port), granted))
}

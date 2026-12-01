use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

use crate::{CertPin, PIN_LEN, RoomId, RoomSecret, SECRET_LEN};

pub const INVITE_PREFIX: &str = "orbit://";
/// One address (private network rooms): the shortest form.
const VERSION_SINGLE: u8 = 2;
/// Several addresses (rooms also reachable over the internet).
const VERSION_MULTI: u8 = 3;
/// Same as the default in orbit-config: invites for it leave the port out.
pub const DEFAULT_PORT: u16 = 47_800;
/// Most addresses an invite carries (private network, IPv6, public IPv4, spare).
pub const MAX_ADDRS: usize = 4;
const FLAG_IPV6: u8 = 0b01;
const FLAG_PORT: u8 = 0b10;
/// Upper bound on accepted invite text before any decoding work.
const MAX_INVITE_CHARS: usize = 256;

/// Everything a viewer needs to reach and authenticate to a room, as short as
/// it can be: an IPv4 room on the default port fits in 48 characters.
///
/// Binary layout, base64url without padding after `orbit://`:
/// - v2, one address: `2<<4 | flags:u8 | ip:4|16 | [port:u16be] | pin:12 | secret:12 | check:u8`
/// - v3, several: `3<<4 | count:u8 | flags:2 bits each:u8 | (ip | [port])* | pin:12 | secret:12 | check:u8`
///
/// Addresses are in order of preference; viewers try them in that order,
/// slightly staggered. The room id is derived from the pin and the expiry is
/// enforced by the host, so neither travels in the invite.
#[derive(Debug, Clone)]
pub struct Invite {
    pub addrs: Vec<SocketAddr>,
    pub pin: CertPin,
    pub secret: RoomSecret,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InviteError {
    #[error("invite must start with orbit://")]
    Prefix,
    #[error("invite is too long")]
    TooLong,
    #[error("invite is not valid base64url")]
    Encoding,
    #[error("invite has an invalid length or structure")]
    Structure,
    #[error("invite was created by an unsupported version")]
    Version,
    #[error("invite is corrupted (checksum mismatch)")]
    Checksum,
    #[error("invite address is not usable")]
    Address,
}

fn flags_of(addr: &SocketAddr) -> u8 {
    let v6 = if addr.is_ipv6() { FLAG_IPV6 } else { 0 };
    v6 | if addr.port() != DEFAULT_PORT { FLAG_PORT } else { 0 }
}

fn put_addr(b: &mut Vec<u8>, addr: &SocketAddr) {
    match addr.ip() {
        IpAddr::V4(ip) => b.extend_from_slice(&ip.octets()),
        IpAddr::V6(ip) => b.extend_from_slice(&ip.octets()),
    }
    if addr.port() != DEFAULT_PORT {
        b.extend_from_slice(&addr.port().to_be_bytes());
    }
}

impl Invite {
    pub fn room_id(&self) -> RoomId {
        self.pin.room_id()
    }

    /// Panics if there are no addresses or more than [`MAX_ADDRS`] (a host bug).
    pub fn encode(&self) -> String {
        assert!((1..=MAX_ADDRS).contains(&self.addrs.len()), "invite needs 1..=4 addresses");
        let mut b = Vec::with_capacity(96);
        if let [addr] = self.addrs.as_slice() {
            b.push(VERSION_SINGLE << 4 | flags_of(addr));
            put_addr(&mut b, addr);
        } else {
            b.push(VERSION_MULTI << 4 | self.addrs.len() as u8);
            let flags = self.addrs.iter().enumerate().fold(0u8, |f, (i, a)| f | flags_of(a) << (2 * i));
            b.push(flags);
            for a in &self.addrs {
                put_addr(&mut b, a);
            }
        }
        b.extend_from_slice(&self.pin.0);
        b.extend_from_slice(self.secret.expose());
        b.push(checksum(&b));
        let s = format!("{INVITE_PREFIX}{}", URL_SAFE_NO_PAD.encode(&b));
        b.iter_mut().for_each(|x| *x = 0);
        s
    }

    /// Strict parser. Whitespace around the text (common when pasting) is ignored.
    pub fn decode(text: &str) -> Result<Self, InviteError> {
        let text = text.trim();
        if text.len() > MAX_INVITE_CHARS {
            return Err(InviteError::TooLong);
        }
        let body = text
            .strip_prefix(INVITE_PREFIX)
            .or_else(|| text.strip_prefix("ORBIT://"))
            .ok_or(InviteError::Prefix)?
            .trim_end_matches('/');
        let mut b = URL_SAFE_NO_PAD.decode(body).map_err(|_| InviteError::Encoding)?;
        let result = Self::parse(&b);
        b.iter_mut().for_each(|x| *x = 0);
        result
    }

    fn parse(b: &[u8]) -> Result<Self, InviteError> {
        let (&check, data) = b.split_last().ok_or(InviteError::Structure)?;
        let mut r = Reader(data);
        let head = r.u8()?;
        // Version first: an invite from another version gets its own message.
        let version = head >> 4;
        if version != VERSION_SINGLE && version != VERSION_MULTI {
            return Err(InviteError::Version);
        }
        if checksum(data) != check {
            return Err(InviteError::Checksum);
        }
        let flags: Vec<u8> = if version == VERSION_SINGLE {
            vec![head & 0x0f]
        } else {
            let count = usize::from(head & 0x0f);
            if !(2..=MAX_ADDRS).contains(&count) {
                return Err(InviteError::Structure);
            }
            let packed = r.u8()?;
            if count < MAX_ADDRS && packed >> (2 * count) != 0 {
                return Err(InviteError::Structure);
            }
            (0..count).map(|i| (packed >> (2 * i)) & 0b11).collect()
        };
        let mut addrs = Vec::with_capacity(flags.len());
        for f in flags {
            if f & !(FLAG_IPV6 | FLAG_PORT) != 0 {
                return Err(InviteError::Structure);
            }
            let ip = if f & FLAG_IPV6 != 0 {
                IpAddr::V6(Ipv6Addr::from(r.array::<16>()?))
            } else {
                IpAddr::V4(Ipv4Addr::from(r.array::<4>()?))
            };
            let port = if f & FLAG_PORT != 0 { u16::from_be_bytes(r.array()?) } else { DEFAULT_PORT };
            if ip.is_unspecified() || ip.is_multicast() || port == 0 {
                return Err(InviteError::Address);
            }
            addrs.push(SocketAddr::new(ip, port));
        }
        let pin = CertPin(r.array::<PIN_LEN>()?);
        let secret = RoomSecret::from_bytes(r.array::<SECRET_LEN>()?);
        if !r.0.is_empty() {
            return Err(InviteError::Structure);
        }
        Ok(Self { addrs, pin, secret })
    }
}

/// Typo detector only (integrity comes from TLS pinning + HMAC).
fn checksum(data: &[u8]) -> u8 {
    data.iter().fold(0x5Au8, |acc, &x| acc.rotate_left(3) ^ x)
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn u8(&mut self) -> Result<u8, InviteError> {
        Ok(self.array::<1>()?[0])
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], InviteError> {
        if self.0.len() < N {
            return Err(InviteError::Structure);
        }
        let (head, tail) = self.0.split_at(N);
        self.0 = tail;
        let mut out = [0u8; N];
        out.copy_from_slice(head);
        Ok(out)
    }
}

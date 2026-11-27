use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

use crate::{CertPin, PIN_LEN, RoomId, RoomSecret, SECRET_LEN};

pub const INVITE_PREFIX: &str = "orbit://";
const VERSION: u8 = 2;
/// Same as the default in orbit-config: invites for it leave the port out.
pub const DEFAULT_PORT: u16 = 47_800;
const FLAG_IPV6: u8 = 0b01;
const FLAG_PORT: u8 = 0b10;
/// Upper bound on accepted invite text before any decoding work.
const MAX_INVITE_CHARS: usize = 256;

/// Everything a viewer needs to reach and authenticate to a room, as short as
/// it can be: an IPv4 room on the default port fits in 48 characters.
///
/// Binary layout (v2), base64url without padding after `orbit://`:
/// `version<<4 | flags:u8 | ip:4|16 | [port:u16be] | pin:12 | secret:12 | check:u8`
///
/// The room id is derived from the pin and the expiry is enforced by the host,
/// so neither travels in the invite.
#[derive(Debug, Clone)]
pub struct Invite {
    pub addr: SocketAddr,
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

impl Invite {
    pub fn room_id(&self) -> RoomId {
        self.pin.room_id()
    }

    pub fn encode(&self) -> String {
        let mut b = Vec::with_capacity(48);
        let v6 = matches!(self.addr.ip(), IpAddr::V6(_));
        let custom_port = self.addr.port() != DEFAULT_PORT;
        let flags = if v6 { FLAG_IPV6 } else { 0 } | if custom_port { FLAG_PORT } else { 0 };
        b.push(VERSION << 4 | flags);
        match self.addr.ip() {
            IpAddr::V4(ip) => b.extend_from_slice(&ip.octets()),
            IpAddr::V6(ip) => b.extend_from_slice(&ip.octets()),
        }
        if custom_port {
            b.extend_from_slice(&self.addr.port().to_be_bytes());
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
        if head >> 4 != VERSION {
            return Err(InviteError::Version);
        }
        if checksum(data) != check {
            return Err(InviteError::Checksum);
        }
        let flags = head & 0x0f;
        if flags & !(FLAG_IPV6 | FLAG_PORT) != 0 {
            return Err(InviteError::Structure);
        }
        let ip = if flags & FLAG_IPV6 != 0 {
            IpAddr::V6(Ipv6Addr::from(r.array::<16>()?))
        } else {
            IpAddr::V4(Ipv4Addr::from(r.array::<4>()?))
        };
        let port = if flags & FLAG_PORT != 0 { u16::from_be_bytes(r.array()?) } else { DEFAULT_PORT };
        let pin = CertPin(r.array::<PIN_LEN>()?);
        let secret = RoomSecret::from_bytes(r.array::<SECRET_LEN>()?);
        if !r.0.is_empty() {
            return Err(InviteError::Structure);
        }
        if ip.is_unspecified() || ip.is_multicast() || port == 0 {
            return Err(InviteError::Address);
        }
        Ok(Self { addr: SocketAddr::new(ip, port), pin, secret })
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

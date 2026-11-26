use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

use crate::{Fingerprint, RoomId, RoomSecret};

pub const INVITE_PREFIX: &str = "orbit://";
const VERSION: u8 = 1;
/// Upper bound on accepted invite text before any decoding work.
const MAX_INVITE_CHARS: usize = 256;

/// Everything a viewer needs to reach and authenticate to a room.
///
/// Binary layout (v1), base64url without padding after `orbit://`:
/// `version:u8 | family:u8 (4|6) | ip:4|16 | port:u16be | room_id:16 |
///  fingerprint:32 | secret:32 | expires_unix:u64be | check:u8`
#[derive(Debug, Clone)]
pub struct Invite {
    pub addr: SocketAddr,
    pub room_id: RoomId,
    pub fingerprint: Fingerprint,
    pub secret: RoomSecret,
    pub expires_unix: u64,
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
    pub fn encode(&self) -> String {
        let mut b = Vec::with_capacity(112);
        b.push(VERSION);
        match self.addr.ip() {
            IpAddr::V4(ip) => {
                b.push(4);
                b.extend_from_slice(&ip.octets());
            }
            IpAddr::V6(ip) => {
                b.push(6);
                b.extend_from_slice(&ip.octets());
            }
        }
        b.extend_from_slice(&self.addr.port().to_be_bytes());
        b.extend_from_slice(&self.room_id.0);
        b.extend_from_slice(&self.fingerprint.0);
        b.extend_from_slice(self.secret.expose());
        b.extend_from_slice(&self.expires_unix.to_be_bytes());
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
        if checksum(data) != check {
            return Err(InviteError::Checksum);
        }
        let mut r = Reader(data);
        if r.u8()? != VERSION {
            return Err(InviteError::Version);
        }
        let ip = match r.u8()? {
            4 => IpAddr::V4(Ipv4Addr::from(r.array::<4>()?)),
            6 => IpAddr::V6(Ipv6Addr::from(r.array::<16>()?)),
            _ => return Err(InviteError::Structure),
        };
        let port = u16::from_be_bytes(r.array()?);
        let room_id = RoomId(r.array()?);
        let fingerprint = Fingerprint(r.array()?);
        let secret = RoomSecret::from_bytes(r.array()?);
        let expires_unix = u64::from_be_bytes(r.array()?);
        if !r.0.is_empty() {
            return Err(InviteError::Structure);
        }
        if ip.is_unspecified() || ip.is_multicast() || port == 0 {
            return Err(InviteError::Address);
        }
        Ok(Self { addr: SocketAddr::new(ip, port), room_id, fingerprint, secret, expires_unix })
    }

    pub fn is_expired(&self, now_unix: u64) -> bool {
        now_unix >= self.expires_unix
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

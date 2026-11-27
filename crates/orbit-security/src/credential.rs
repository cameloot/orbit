use std::fmt;

use ring::rand::{SecureRandom, SystemRandom};

use crate::RandomError;

/// Fills a fixed-size array from the OS CSPRNG.
pub fn random_bytes<const N: usize>() -> Result<[u8; N], RandomError> {
    let mut out = [0u8; N];
    SystemRandom::new().fill(&mut out).map_err(|_| RandomError)?;
    Ok(out)
}

/// Public room identifier (not secret). Also used as TLS exporter context.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct RoomId(pub [u8; 16]);

impl RoomId {
    pub fn generate() -> Result<Self, RandomError> {
        random_bytes().map(Self)
    }
}

impl fmt::Debug for RoomId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Short prefix only: enough to correlate logs, not to identify invites.
        write!(f, "RoomId({:02x}{:02x}..)", self.0[0], self.0[1])
    }
}

/// Bytes of the room secret (96 bits). Guessing it only works online, against
/// a host that rate-limits attempts and rotates the secret, so 96 bits is far
/// more than enough and keeps the invite short.
pub const SECRET_LEN: usize = 12;

/// Room secret. Never logged, wiped on drop.
#[derive(Clone)]
pub struct RoomSecret([u8; SECRET_LEN]);

impl RoomSecret {
    pub fn generate() -> Result<Self, RandomError> {
        random_bytes().map(Self)
    }

    pub(crate) fn from_bytes(bytes: [u8; SECRET_LEN]) -> Self {
        Self(bytes)
    }

    pub(crate) fn expose(&self) -> &[u8; SECRET_LEN] {
        &self.0
    }
}

impl Drop for RoomSecret {
    fn drop(&mut self) {
        for b in &mut self.0 {
            // Volatile write so the wipe is not optimized away.
            // SAFETY: `b` is a valid, aligned, exclusive reference.
            #[allow(unsafe_code)]
            unsafe {
                std::ptr::write_volatile(b, 0);
            }
        }
    }
}

impl fmt::Debug for RoomSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RoomSecret(<redacted>)")
    }
}

/// Opaque per-participant token issued by the host; lets a viewer resume its
/// identity after a network interruption. Not an authentication credential:
/// every connection must still prove the room secret.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct SessionToken(pub [u8; 16]);

impl SessionToken {
    pub fn generate() -> Result<Self, RandomError> {
        random_bytes().map(Self)
    }
}

impl fmt::Debug for SessionToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SessionToken(<redacted>)")
    }
}

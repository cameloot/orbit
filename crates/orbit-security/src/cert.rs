use std::fmt;

use ring::digest;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

use crate::RoomId;

/// SHA-256 of a DER certificate.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Fingerprint(pub [u8; 32]);

impl Fingerprint {
    pub fn of(der: &[u8]) -> Self {
        let d = digest::digest(&digest::SHA256, der);
        let mut out = [0u8; 32];
        out.copy_from_slice(d.as_ref());
        Self(out)
    }

    /// Branch-free equality (fingerprints are not secret, but this is cheap).
    pub fn matches(&self, other: &Fingerprint) -> bool {
        self.0.iter().zip(other.0.iter()).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
    }
}

/// Bytes of the certificate fingerprint an invite carries.
pub const PIN_LEN: usize = 12;

/// What a viewer pins: the first 96 bits of the host certificate's SHA-256.
/// Forging a certificate that matches takes about 2^96 hashing attempts
/// (a second preimage), far beyond reach during an invite's lifetime, and
/// keeps the invite short.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct CertPin(pub [u8; PIN_LEN]);

impl CertPin {
    pub fn of(fingerprint: &Fingerprint) -> Self {
        let mut out = [0u8; PIN_LEN];
        out.copy_from_slice(&fingerprint.0[..PIN_LEN]);
        Self(out)
    }

    pub fn matches_cert(&self, der: &[u8]) -> bool {
        let full = Fingerprint::of(der);
        self.0.iter().zip(full.0.iter()).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
    }

    /// Room identifier both sides derive from the pin (the certificate is
    /// fresh for every room), so the invite does not carry it.
    pub fn room_id(&self) -> RoomId {
        let mut ctx = digest::Context::new(&digest::SHA256);
        ctx.update(b"orbit-room-id-v2");
        ctx.update(&self.0);
        let d = ctx.finish();
        let mut out = [0u8; 16];
        out.copy_from_slice(&d.as_ref()[..16]);
        RoomId(out)
    }
}

impl fmt::Debug for CertPin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CertPin({:02x}{:02x}..)", self.0[0], self.0[1])
    }
}

impl fmt::Debug for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Fingerprint({:02x}{:02x}{:02x}{:02x}..)", self.0[0], self.0[1], self.0[2], self.0[3])
    }
}

/// Ephemeral host certificate (ECDSA P-256), one per room.
#[derive(Clone)]
pub struct HostIdentity {
    pub cert: CertificateDer<'static>,
    key_pkcs8: Vec<u8>,
    pub fingerprint: Fingerprint,
}

/// Name embedded in the certificate; viewers do not rely on it (pinning only).
pub(crate) const CERT_NAME: &str = "orbit.room";

impl HostIdentity {
    pub fn generate() -> Result<Self, rcgen::Error> {
        let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)?;
        let params = rcgen::CertificateParams::new(vec![CERT_NAME.to_owned()])?;
        let cert = params.self_signed(&key)?;
        let der = cert.der().clone();
        let fingerprint = Fingerprint::of(&der);
        Ok(Self { cert: der, key_pkcs8: key.serialize_der(), fingerprint })
    }

    pub fn pin(&self) -> CertPin {
        CertPin::of(&self.fingerprint)
    }

    pub fn private_key(&self) -> PrivateKeyDer<'static> {
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.key_pkcs8.clone()))
    }
}

/// A room kept between sessions ("sala fixa"): its certificate, key and
/// secret, so the invite stays the same. The bytes are secret: the app only
/// stores them encrypted for the Windows user (DPAPI).
#[derive(Clone)]
pub struct SavedRoom {
    pub identity: HostIdentity,
    pub secret: crate::RoomSecret,
}

impl fmt::Debug for SavedRoom {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SavedRoom(..)")
    }
}

const SAVED_VERSION: u8 = 1;

impl SavedRoom {
    pub fn generate() -> Option<Self> {
        Some(Self { identity: HostIdentity::generate().ok()?, secret: crate::RoomSecret::generate().ok()? })
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        Self::encode(&self.identity, &self.secret)
    }

    pub fn encode(identity: &HostIdentity, secret: &crate::RoomSecret) -> Vec<u8> {
        let (cert, key) = (identity.cert.as_ref(), &identity.key_pkcs8);
        let mut b = Vec::with_capacity(5 + cert.len() + key.len() + crate::SECRET_LEN);
        b.push(SAVED_VERSION);
        for part in [cert, key.as_slice()] {
            b.extend_from_slice(&(part.len() as u16).to_be_bytes());
            b.extend_from_slice(part);
        }
        b.extend_from_slice(secret.expose());
        b
    }

    /// Strict: anything malformed (or a key that doesn't match the
    /// certificate's use) is refused and a new room is made instead.
    pub fn from_bytes(b: &[u8]) -> Option<Self> {
        let (&version, mut rest) = b.split_first()?;
        if version != SAVED_VERSION {
            return None;
        }
        let mut take = || {
            let len = usize::from(u16::from_be_bytes(rest.get(..2)?.try_into().ok()?));
            let part = rest.get(2..2 + len)?;
            rest = &rest[2 + len..];
            Some(part.to_vec())
        };
        let (cert, key) = (take()?, take()?);
        let secret: [u8; crate::SECRET_LEN] = rest.try_into().ok()?;
        // The key must parse; rustls checks it matches the certificate.
        rcgen::KeyPair::try_from(key.as_slice()).ok()?;
        let fingerprint = Fingerprint::of(&cert);
        Some(Self {
            identity: HostIdentity { cert: CertificateDer::from(cert), key_pkcs8: key, fingerprint },
            secret: crate::RoomSecret::from_bytes(secret),
        })
    }
}

impl Drop for HostIdentity {
    fn drop(&mut self) {
        self.key_pkcs8.iter_mut().for_each(|b| *b = 0);
    }
}

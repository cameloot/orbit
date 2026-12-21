//! Security primitives for Orbit rooms.
//!
//! Trust model:
//! - The host generates a fresh certificate and a 96-bit secret per room.
//! - The invite carries 96 bits of the certificate fingerprint (pinned by
//!   viewers) and the secret. Whoever holds a valid, unexpired invite is
//!   authorized by the host, which also enforces the expiry.
//! - Viewers prove possession of the secret with an HMAC over a TLS exporter
//!   value, so the proof is bound to that TLS session and cannot be replayed
//!   or relayed. The secret itself never crosses the wire.

mod auth;
mod cert;
mod connect;
mod credential;
mod invite;
mod rate;
mod tls;
pub mod update;

pub use auth::{AUTH_TAG_LEN, EXPORTER_LABEL, auth_tag, verify_auth_tag};
pub use cert::{CertPin, Fingerprint, HostIdentity, PIN_LEN, SavedRoom};
pub use connect::{CONNECT_PORT, ContactCode, MAX_CONTACTS, connect_client_config, connect_server_config};
pub use credential::{RoomId, RoomSecret, SECRET_LEN, SessionToken, random_bytes};
pub use invite::{
    DEFAULT_PORT as DEFAULT_INVITE_PORT, INVITE_PREFIX, Invite, InviteError, MAX_ADDRS as MAX_INVITE_ADDRS,
};
pub use rate::AdmissionLimiter;
pub use tls::{ALPN, CONTACT_ALPN, TlsError, client_config, server_config, server_name};

#[derive(Debug, thiserror::Error)]
#[error("secure random number generator failure")]
pub struct RandomError;

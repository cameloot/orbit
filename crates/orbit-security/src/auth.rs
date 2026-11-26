use ring::hmac;

use crate::RoomSecret;

pub const AUTH_TAG_LEN: usize = 32;
/// RFC 5705 / RFC 8446 exporter label. The room id is the exporter context.
pub const EXPORTER_LABEL: &[u8] = b"EXPORTER-orbit-room-auth-v1";

/// `HMAC-SHA256(room_secret, exporter_value)`.
pub fn auth_tag(secret: &RoomSecret, exporter_value: &[u8]) -> [u8; AUTH_TAG_LEN] {
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.expose());
    let tag = hmac::sign(&key, exporter_value);
    let mut out = [0u8; AUTH_TAG_LEN];
    out.copy_from_slice(tag.as_ref());
    out
}

/// Constant-time verification.
pub fn verify_auth_tag(secret: &RoomSecret, exporter_value: &[u8], tag: &[u8]) -> bool {
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.expose());
    hmac::verify(&key, exporter_value, tag).is_ok()
}

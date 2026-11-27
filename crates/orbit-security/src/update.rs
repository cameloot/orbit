//! Signed update manifests.
//!
//! Each release carries `orbit-update.txt`: the version, the installer's file
//! name, its SHA-256 and an Ed25519 signature over the three. The public key
//! is built into Orbit; the private key exists only as a secret of the release
//! workflow. An installer is run only when its hash matches a manifest signed
//! by that key, so a compromised download page or GitHub account alone cannot
//! push a fake installer. The version is part of what is signed, which stops
//! an old (signed) release from being replayed as a "new" one.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ring::signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey};

use crate::random_bytes;

pub const MANIFEST_NAME: &str = "orbit-update.txt";
const CONTEXT: &str = "orbit-update-v1";
const MAX_FILE_NAME: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateInfo {
    pub version: String,
    pub file: String,
    pub sha256: [u8; 32],
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UpdateError {
    #[error("the update key is not valid")]
    Key,
    #[error("the update manifest is malformed")]
    Malformed,
    #[error("the update signature does not match")]
    Signature,
}

/// `major.minor.patch` as comparable numbers.
pub fn parse_version(v: &str) -> Option<(u32, u32, u32)> {
    let mut parts = v.trim().trim_start_matches('v').split('.');
    let out = (parts.next()?.parse().ok()?, parts.next()?.parse().ok()?, parts.next()?.parse().ok()?);
    parts.next().is_none().then_some(out)
}

pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    let d = ring::digest::digest(&ring::digest::SHA256, bytes);
    let mut out = [0u8; 32];
    out.copy_from_slice(d.as_ref());
    out
}

/// Decodes the base64 public key built into the app (empty: updates are off).
pub fn public_key(text: &str) -> Option<[u8; 32]> {
    let bytes = STANDARD.decode(text.trim()).ok()?;
    bytes.try_into().ok()
}

/// Reads a manifest and checks its signature. The caller still compares the
/// version with its own and the downloaded file with `sha256`.
pub fn read_manifest(text: &str, key: &[u8; 32]) -> Result<UpdateInfo, UpdateError> {
    let field = |name: &str| {
        text.lines().find_map(|l| l.trim().strip_prefix(name).and_then(|r| r.strip_prefix('='))).map(str::trim)
    };
    let version = field("version").ok_or(UpdateError::Malformed)?;
    let file = field("file").ok_or(UpdateError::Malformed)?;
    let hash = field("sha256").ok_or(UpdateError::Malformed)?;
    let sig = field("signature").ok_or(UpdateError::Malformed)?;
    if parse_version(version).is_none() || !safe_file_name(file) {
        return Err(UpdateError::Malformed);
    }
    let sha256 = hex32(hash).ok_or(UpdateError::Malformed)?;
    let sig = STANDARD.decode(sig).map_err(|_| UpdateError::Malformed)?;
    UnparsedPublicKey::new(&ED25519, key)
        .verify(message(version, file, hash).as_bytes(), &sig)
        .map_err(|_| UpdateError::Signature)?;
    Ok(UpdateInfo { version: version.to_owned(), file: file.to_owned(), sha256 })
}

/// A new signing key: (secret seed, public key), both base64.
pub fn generate_key() -> Result<(String, String), UpdateError> {
    let seed: [u8; 32] = random_bytes().map_err(|_| UpdateError::Key)?;
    let pair = Ed25519KeyPair::from_seed_unchecked(&seed).map_err(|_| UpdateError::Key)?;
    Ok((STANDARD.encode(seed), STANDARD.encode(pair.public_key().as_ref())))
}

/// Public key (base64) of a secret seed (base64).
pub fn public_key_of(seed: &str) -> Result<String, UpdateError> {
    Ok(STANDARD.encode(pair_from(seed)?.public_key().as_ref()))
}

/// The manifest text for an installer, signed with the secret seed (base64).
pub fn write_manifest(seed: &str, version: &str, file: &str, installer: &[u8]) -> Result<String, UpdateError> {
    if parse_version(version).is_none() || !safe_file_name(file) {
        return Err(UpdateError::Malformed);
    }
    let hash = hex(&sha256(installer));
    let sig = pair_from(seed)?.sign(message(version, file, &hash).as_bytes());
    Ok(format!("version={version}\nfile={file}\nsha256={hash}\nsignature={}\n", STANDARD.encode(sig.as_ref())))
}

fn pair_from(seed: &str) -> Result<Ed25519KeyPair, UpdateError> {
    let seed = STANDARD.decode(seed.trim()).map_err(|_| UpdateError::Key)?;
    Ed25519KeyPair::from_seed_unchecked(&seed).map_err(|_| UpdateError::Key)
}

fn message(version: &str, file: &str, hash_hex: &str) -> String {
    format!("{CONTEXT}\n{version}\n{file}\n{}\n", hash_hex.to_ascii_lowercase())
}

/// Plain file name, safe to join to a folder: letters, digits, `.-_`, `.exe`.
fn safe_file_name(name: &str) -> bool {
    name.len() <= MAX_FILE_NAME
        && name.to_ascii_lowercase().ends_with(".exe")
        && !name.starts_with('.')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn hex32(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(text.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

//! Separate, mutually pinned TLS 1.3 identity for direct contact invitations.
//! No room credential is used as a contact identity; no public directory.
use std::{net::Ipv4Addr, sync::Arc};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rustls::{
    DigitallySignedStruct, DistinguishedName, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{WebPkiSupportedAlgorithms, verify_tls13_signature},
    pki_types::{CertificateDer, ServerName, UnixTime},
    server::danger::{ClientCertVerified, ClientCertVerifier},
};

use crate::{Fingerprint, HostIdentity, TlsError};

pub const CONNECT_ALPN: &[u8] = b"orbit-connect/1";
pub const CONNECT_PORT: u16 = 47_896;
pub const MAX_CONTACTS: usize = 32;
const PREFIX: &str = "orbit/connect/";

/// Complete public contact code: SHA-256 identity + explicitly selected
/// local IPv4 address. The identity stays the same when the route changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContactCode {
    pub fingerprint: Fingerprint,
    pub address: Ipv4Addr,
}

impl ContactCode {
    pub fn encode(self) -> String {
        let mut bytes = [0; 36];
        bytes[..32].copy_from_slice(&self.fingerprint.0);
        bytes[32..].copy_from_slice(&self.address.octets());
        format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(bytes))
    }

    pub fn decode(value: &str) -> Option<Self> {
        let value = value.trim();
        let body = value.strip_prefix(PREFIX)?;
        if body.len() != 48 {
            return None;
        }
        let decoded = URL_SAFE_NO_PAD.decode(body).ok()?;
        let bytes: [u8; 36] = decoded.try_into().ok()?;
        let fingerprint = Fingerprint(bytes[..32].try_into().ok()?);
        let address = Ipv4Addr::from(<[u8; 4]>::try_from(&bytes[32..]).ok()?);
        if address.is_unspecified()
            || address.is_loopback()
            || address.is_multicast()
            || address.is_broadcast()
            || address.is_link_local()
            || address.octets()[0] == 0
            || fingerprint.0 == [0; 32]
        {
            return None;
        }
        Some(Self { fingerprint, address })
    }

    pub fn short_id(self) -> String {
        let [a, b, c, d, e, f, ..] = self.fingerprint.0;
        format!("orbit/{a:02x}{b:02x}{c:02x}_{d:02x}{e:02x}{f:02x}")
    }
}

#[derive(Debug)]
struct ExactServerPin {
    expected: Fingerprint,
    algorithms: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for ExactServerPin {
    fn verify_server_cert(
        &self,
        cert: &CertificateDer<'_>,
        chain: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if chain.is_empty() && self.expected.matches(&Fingerprint::of(cert.as_ref())) {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::InvalidCertificate(rustls::CertificateError::ApplicationVerificationFailure))
        }
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::PeerIncompatible(rustls::PeerIncompatible::Tls13RequiredForQuic))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, signature, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

#[derive(Debug)]
struct AllowedClientPins {
    allowed: Vec<Fingerprint>,
    algorithms: WebPkiSupportedAlgorithms,
}

impl ClientCertVerifier for AllowedClientPins {
    fn offer_client_auth(&self) -> bool {
        true
    }
    fn client_auth_mandatory(&self) -> bool {
        true
    }
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        cert: &CertificateDer<'_>,
        chain: &[CertificateDer<'_>],
        _: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        let fingerprint = Fingerprint::of(cert.as_ref());
        if chain.is_empty() && self.allowed.iter().any(|pin| pin.matches(&fingerprint)) {
            Ok(ClientCertVerified::assertion())
        } else {
            Err(rustls::Error::InvalidCertificate(rustls::CertificateError::ApplicationVerificationFailure))
        }
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::PeerIncompatible(rustls::PeerIncompatible::Tls13RequiredForQuic))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, signature, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

/// Unlike room TLS, both peers prove possession of an exact, full certificate
/// pin. No early-data replay, resumption or authentication by nickname/IP.
pub fn connect_server_config(
    identity: &HostIdentity,
    allowed: Vec<Fingerprint>,
) -> Result<rustls::ServerConfig, TlsError> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verifier = Arc::new(AllowedClientPins { allowed, algorithms: provider.signature_verification_algorithms });
    let mut cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_client_cert_verifier(verifier)
        .with_single_cert(vec![identity.cert.clone()], identity.private_key())?;
    cfg.alpn_protocols = vec![CONNECT_ALPN.to_vec()];
    cfg.max_early_data_size = 0;
    cfg.send_tls13_tickets = 0;
    cfg.session_storage = Arc::new(rustls::server::NoServerSessionStorage {});
    Ok(cfg)
}

pub fn connect_client_config(identity: &HostIdentity, expected: Fingerprint) -> Result<rustls::ClientConfig, TlsError> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verifier = Arc::new(ExactServerPin { expected, algorithms: provider.signature_verification_algorithms });
    let mut cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_client_auth_cert(vec![identity.cert.clone()], identity.private_key())?;
    cfg.alpn_protocols = vec![CONNECT_ALPN.to_vec()];
    cfg.enable_early_data = false;
    cfg.resumption = rustls::client::Resumption::disabled();
    Ok(cfg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contact_code_roundtrip_and_rejects_bad_addresses() {
        let code = ContactCode { fingerprint: Fingerprint([7; 32]), address: Ipv4Addr::new(26, 1, 2, 3) };
        assert_eq!(ContactCode::decode(&code.encode()), Some(code));
        assert!(ContactCode::decode("orbit/connect/a").is_none());
        let bad = ContactCode { address: Ipv4Addr::UNSPECIFIED, ..code };
        assert!(ContactCode::decode(&bad.encode()).is_none());
        let moved = ContactCode { address: Ipv4Addr::new(26, 1, 2, 4), ..code };
        assert_eq!(moved.short_id(), code.short_id());
    }

    #[test]
    fn pins_reject_unregistered_and_wrong_certificate() {
        let a = HostIdentity::generate().unwrap();
        let b = HostIdentity::generate().unwrap();
        let provider = rustls::crypto::ring::default_provider();
        let verifier =
            AllowedClientPins { allowed: vec![a.fingerprint], algorithms: provider.signature_verification_algorithms };
        assert!(verifier.verify_client_cert(&a.cert, &[], UnixTime::now()).is_ok());
        assert!(verifier.verify_client_cert(&b.cert, &[], UnixTime::now()).is_err());
        let verifier =
            ExactServerPin { expected: a.fingerprint, algorithms: provider.signature_verification_algorithms };
        assert!(verifier.verify_server_cert(&b.cert, &[], &crate::server_name(), &[], UnixTime::now()).is_err());
    }
    fn handshake(
        client_id: &HostIdentity,
        server_id: &HostIdentity,
        expected_server: Fingerprint,
        allowed: Vec<Fingerprint>,
    ) -> bool {
        let Ok(client_cfg) = connect_client_config(client_id, expected_server) else { return false };
        let Ok(server_cfg) = connect_server_config(server_id, allowed) else { return false };
        let Ok(mut client) = rustls::ClientConnection::new(Arc::new(client_cfg), crate::server_name()) else {
            return false;
        };
        let Ok(mut server) = rustls::ServerConnection::new(Arc::new(server_cfg)) else { return false };
        for _ in 0..16 {
            let mut to_server = Vec::new();
            if client.write_tls(&mut to_server).is_err() {
                return false;
            }
            if !to_server.is_empty()
                && (server.read_tls(&mut std::io::Cursor::new(to_server)).is_err()
                    || server.process_new_packets().is_err())
            {
                return false;
            }
            let mut to_client = Vec::new();
            if server.write_tls(&mut to_client).is_err() {
                return false;
            }
            if !to_client.is_empty()
                && (client.read_tls(&mut std::io::Cursor::new(to_client)).is_err()
                    || client.process_new_packets().is_err())
            {
                return false;
            }
            if !client.is_handshaking() && !server.is_handshaking() {
                return true;
            }
        }
        false
    }

    #[test]
    fn mutually_pinned_tls_handshake_requires_both_keys() {
        let a = HostIdentity::generate().unwrap();
        let b = HostIdentity::generate().unwrap();
        let unknown = HostIdentity::generate().unwrap();
        assert!(handshake(&a, &b, b.fingerprint, vec![a.fingerprint]));
        assert!(!handshake(&unknown, &b, b.fingerprint, vec![a.fingerprint]));
        assert!(!handshake(&a, &b, unknown.fingerprint, vec![a.fingerprint]));
    }
}

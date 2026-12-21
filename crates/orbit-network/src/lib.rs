//! Wire protocol and QUIC plumbing.
//!
//! Channels per connection:
//! - one bidirectional **control** stream opened by the viewer
//!   (length-prefixed postcard messages, ≤ [`MAX_CONTROL_MESSAGE`]),
//! - one unidirectional stream **per video frame**, host → viewer and
//!   presenter → host (independent loss recovery; a late frame never blocks a
//!   newer one), tagged with the shared screen's id and encode tier,
//! - QUIC **datagrams** for Opus audio, tagged with the screen's id
//!   (loss-tolerant, never queued).
//!
//! The host relays: every presenter uploads once, the host forwards to the
//! participants subscribed to that screen.

mod adapters;
pub mod connect;
mod endpoint;
mod framing;
pub mod internet;
mod protocol;

pub use adapters::{AdapterKind, NetAdapter, gateway_v4, list_adapters};
pub use endpoint::{EndpointError, TransportTuning, client_endpoint, public_endpoint, server_endpoint};
pub use framing::{
    AUDIO_HEADER_LEN, FramingError, VIDEO_HEADER_LEN, VideoUnit, decode_audio_datagram, encode_audio_datagram,
    read_message, read_video_frame_tracked, restamp_audio_datagram, write_message, write_video_frame,
};
pub use protocol::{
    ClientMessage, CloseCode, ContactPeer, HostMessage, MAX_CONTROL_MESSAGE, MAX_INVITE_LEN, MAX_STREAMS,
    MAX_SUBSCRIPTIONS, MAX_VIDEO_FRAME, PROTOCOL_VERSION, PeerInfo, RejectReason, Subscription, ViewerReport,
    stream_info_valid,
};

/// ALPN extension is negotiated by TLS, not guessed from a nickname or
/// protocol payload. Older Orbit versions keep the original orbit/1 ALPN.
pub fn contact_extension(conn: &quinn::Connection) -> bool {
    conn.handshake_data()
        .and_then(|data| data.downcast::<quinn::crypto::rustls::HandshakeData>().ok())
        .is_some_and(|data| data.protocol.as_deref() == Some(orbit_security::CONTACT_ALPN))
}

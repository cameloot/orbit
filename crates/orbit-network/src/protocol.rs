use orbit_core::{AudioFormat, CodecSet, Demand, StreamInfo};
use serde::{Deserialize, Serialize};

pub const PROTOCOL_VERSION: u16 = 12;
/// Longest invite accepted in a handover message.
pub const MAX_INVITE_LEN: usize = 1024;
/// Most concurrent shared screens in one room (host included).
pub const MAX_STREAMS: usize = 6;

/// Upper bound for a single control message (after the length prefix).
pub const MAX_CONTROL_MESSAGE: usize = 16 * 1024;
/// Upper bound for one encoded video frame. A 1080p IDR at 35 Mbps is well below 2 MiB.
pub const MAX_VIDEO_FRAME: usize = 8 * 1024 * 1024;

/// Participant → host.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ClientMessage {
    Hello {
        protocol: u16,
        room_id: [u8; 16],
        /// HMAC-SHA256(room secret, TLS exporter).
        auth: [u8; 32],
        /// Raw display name; validated by the host with `DisplayName::parse`.
        name: String,
        /// Present when resuming after a network interruption.
        resume: Option<[u8; 16]>,
        /// Codecs this participant decodes in hardware besides H.264.
        codecs: CodecSet,
    },
    /// The viewer lost sync on `stream` and needs a keyframe.
    RequestKeyframe {
        stream: u32,
    },
    Report(ViewerReport),
    /// Screens this participant wants to receive (replaces the previous set).
    Subscribe(Vec<Subscription>),
    /// Start (`Some`) or stop (`None`) sharing this participant's screen.
    Present(Option<StreamInfo>),
    /// The presenter's upload can only carry the light encode right now.
    UploadLimited(bool),
    /// Answer to [`HostMessage::HandOver`]: the room this participant opened
    /// to take over (its invite).
    HandoverReady {
        invite: String,
    },
    /// This participant could not open a room to take over.
    HandoverFailed,
    Leave,
    /// "Look here": a mark on `stream` at (x, y), 0..=65535 across the picture.
    Point {
        stream: u32,
        x: u16,
        y: u16,
    },
    /// The presenter lets others point at their screen, or stops it.
    AllowPointing(bool),
    /// Optional ALPN-negotiated feature; never send to a legacy peer.
    ContactPresence(Option<String>),
}

/// One screen a participant wants to receive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Subscription {
    /// Stream id = presenter's participant id (0 = host).
    pub stream: u32,
    /// Ask for the light encode (small tiles); otherwise the best the link allows.
    pub light: bool,
    /// Receive this screen's audio (any number of subscriptions may).
    pub audio: bool,
}

/// Upper bound on subscriptions in one message.
pub const MAX_SUBSCRIPTIONS: usize = 16;

/// Bounds a remote presenter's announced stream must respect.
pub fn stream_info_valid(info: &StreamInfo) -> bool {
    (16..=4096).contains(&info.width)
        && (16..=4096).contains(&info.height)
        && (1..=240).contains(&info.fps)
        && (orbit_core::VideoBitrate::MIN_KBPS..=orbit_core::VideoBitrate::MAX_KBPS).contains(&info.kbps)
        && info.audio.is_none_or(|format| format == AudioFormat::CONTENT)
}

/// Periodic playback health reported by a viewer (shown to the host).
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct ViewerReport {
    pub fps_x10: u16,
    pub dropped_frames: u32,
    pub decode_ms_x10: u16,
}

/// Host → participant.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum HostMessage {
    Welcome {
        participant_id: u32,
        session_token: [u8; 16],
        /// Whether participants may share their own screen.
        can_present: bool,
    },
    Reject(RejectReason),
    Roster(Vec<PeerInfo>),
    /// A participant (`stream` = its id, 0 = host) started sharing.
    StreamStarted {
        stream: u32,
        info: StreamInfo,
    },
    StreamStopped {
        stream: u32,
    },
    /// To a presenter: which encodes the room needs from it.
    Demand(Demand),
    /// To a presenter: send a keyframe on the main or light encode.
    KeyframeRequest {
        lite: bool,
    },
    /// Sharing was refused (not allowed or too many screens).
    PresentDenied,
    /// The host stopped this participant's sharing.
    PresentStopped,
    /// Whether participants may share (changed by the host).
    PresentPolicy {
        allowed: bool,
    },
    /// Codecs every participant can decode; presenters pick from these.
    RoomCodecs {
        codecs: CodecSet,
    },
    Removed,
    Closing,
    /// The host is leaving: open a room at `address` (the address the host
    /// reaches this participant at) to take the room over.
    HandOver {
        address: std::net::IpAddr,
    },
    /// The host chose someone else (or gave up): close the room opened for
    /// the takeover.
    HandoverCancel,
    /// The room continues at `invite` (the new host's room): join it.
    Moved {
        invite: String,
    },
    /// The join arrived over the internet: the host has to accept it first.
    /// Welcome or Reject follows.
    Waiting,
    /// Participant `from` marked (x, y) on `stream` (see `ClientMessage::Point`).
    Pointed {
        stream: u32,
        from: u32,
        x: u16,
        y: u16,
    },
    /// The presenter of `stream` allowed or blocked pointing at it.
    Pointing {
        stream: u32,
        allowed: bool,
    },
    /// Only opted-in peers on the room's private VPN. Public identity
    /// and route (not a secret), used to pin a separate direct TLS exchange.
    ContactPeers(Vec<ContactPeer>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RejectReason {
    BadCredentials,
    Expired,
    RoomFull,
    Removed,
    InvalidName,
    UnsupportedVersion,
    /// The host declined (or did not answer) a join that needed approval.
    Denied,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactPeer {
    pub participant_id: u32,
    pub code: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerInfo {
    pub id: u32,
    pub name: String,
    pub is_host: bool,
    /// Currently sharing a screen.
    pub presenting: bool,
}

/// QUIC application close codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum CloseCode {
    Normal = 0,
    RoomClosed = 1,
    Removed = 2,
    Rejected = 3,
    ProtocolError = 4,
}

impl CloseCode {
    pub fn varint(self) -> quinn::VarInt {
        quinn::VarInt::from_u32(self as u32)
    }

    pub fn from_varint(v: quinn::VarInt) -> Option<Self> {
        Some(match v.into_inner() {
            0 => Self::Normal,
            1 => Self::RoomClosed,
            2 => Self::Removed,
            3 => Self::Rejected,
            4 => Self::ProtocolError,
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use orbit_core::{StreamProfile, VideoCodec};

    fn info() -> StreamInfo {
        StreamInfo {
            epoch: 1,
            codec: VideoCodec::H264,
            width: 1920,
            height: 1080,
            fps: 60,
            kbps: 20_000,
            profile: StreamProfile::Balanced,
            audio: Some(AudioFormat::CONTENT),
            marks_in_stream: false,
            pointing: true,
        }
    }

    #[test]
    fn valid_stream_supports_video_and_optional_audio() {
        let mut s = info();
        assert!(stream_info_valid(&s));
        s.audio = None;
        assert!(stream_info_valid(&s));
    }

    #[test]
    fn rejects_invalid_dimensions_and_audio_format() {
        let mut s = info();
        s.width = 0;
        assert!(!stream_info_valid(&s));
        s = info();
        s.fps = 0;
        assert!(!stream_info_valid(&s));
        s = info();
        s.audio = Some(AudioFormat { sample_rate: 1, channels: 255, frame_ms: 10 });
        assert!(!stream_info_valid(&s));
    }
}

use std::time::Duration;

use bytes::{Bytes, BytesMut};
use orbit_core::{EncodedAudioPacket, EncodedVideoFrame, Tier};
use serde::{Serialize, de::DeserializeOwned};

use crate::protocol::{MAX_CONTROL_MESSAGE, MAX_VIDEO_FRAME};

#[derive(Debug, thiserror::Error)]
pub enum FramingError {
    #[error("stream closed")]
    Closed,
    #[error("message exceeds size limit")]
    TooLarge,
    #[error("video frame receive timed out")]
    TimedOut,
    #[error("malformed message")]
    Malformed,
    #[error("read error: {0}")]
    Read(#[from] quinn::ReadExactError),
    #[error("read error: {0}")]
    ReadToEnd(#[from] quinn::ReadToEndError),
    #[error("write error: {0}")]
    Write(#[from] quinn::WriteError),
    #[error("stream already finished")]
    Finished(#[from] quinn::ClosedStream),
}

/// Writes `u32be length | postcard(msg)`.
pub async fn write_message<T: Serialize>(send: &mut quinn::SendStream, msg: &T) -> Result<(), FramingError> {
    let body = postcard::to_allocvec(msg).map_err(|_| FramingError::Malformed)?;
    if body.len() > MAX_CONTROL_MESSAGE {
        return Err(FramingError::TooLarge);
    }
    let mut buf = Vec::with_capacity(4 + body.len());
    buf.extend_from_slice(&(body.len() as u32).to_be_bytes());
    buf.extend_from_slice(&body);
    send.write_all(&buf).await?;
    Ok(())
}

/// Reads one length-prefixed message. The length is checked before allocating.
pub async fn read_message<T: DeserializeOwned>(recv: &mut quinn::RecvStream) -> Result<T, FramingError> {
    let mut len = [0u8; 4];
    match recv.read_exact(&mut len).await {
        Ok(()) => {}
        Err(quinn::ReadExactError::FinishedEarly(0)) => return Err(FramingError::Closed),
        Err(e) => return Err(e.into()),
    }
    let len = u32::from_be_bytes(len) as usize;
    if len == 0 || len > MAX_CONTROL_MESSAGE {
        return Err(FramingError::TooLarge);
    }
    let mut body = vec![0u8; len];
    recv.read_exact(&mut body).await?;
    let (msg, remaining) = postcard::take_from_bytes(&body).map_err(|_| FramingError::Malformed)?;
    if !remaining.is_empty() {
        return Err(FramingError::Malformed);
    }
    Ok(msg)
}

/// `stream:u32be | epoch:u32be | seq:u64be | pts_us:i64be | flags:u8`
pub const VIDEO_HEADER_LEN: usize = 4 + 4 + 8 + 8 + 1;
const FLAG_KEYFRAME: u8 = 1;
const FLAG_DISCONTINUITY: u8 = 2;
const FLAG_LITE: u8 = 4;
const KNOWN_FLAGS: u8 = FLAG_KEYFRAME | FLAG_DISCONTINUITY | FLAG_LITE;
const FRAME_TIMEOUT: Duration = Duration::from_secs(10);

/// Media Foundation consumes 100 ns timestamps, so microseconds must be
/// representable after multiplication by ten. Leave room for clock offsets.
fn valid_pts(pts_us: i64) -> bool {
    (-(i64::MAX / 10)..=i64::MAX / 10).contains(&pts_us)
}

/// A frame on the wire: which shared screen, which encode, and the frame.
#[derive(Debug, Clone)]
pub struct VideoUnit {
    pub stream: u32,
    pub tier: Tier,
    pub frame: EncodedVideoFrame,
}

/// Sends one frame on its own unidirectional stream and finishes it.
///
/// `seq` replaces the frame's own number: senders number frames contiguously
/// per lane at send time, so a gap at the receiver always means "still in
/// transit", never "skipped". Older frames get higher stream priority so
/// retransmissions are delivered in order. The returned stream can be awaited
/// with `stopped()` to learn when the peer acknowledged the whole frame.
pub async fn write_video_frame(
    conn: &quinn::Connection,
    stream: u32,
    tier: Tier,
    frame: &EncodedVideoFrame,
    seq: u64,
) -> Result<quinn::SendStream, FramingError> {
    if frame.data.len() > MAX_VIDEO_FRAME {
        return Err(FramingError::TooLarge);
    }
    if frame.data.is_empty() || frame.pts_us < 0 || !valid_pts(frame.pts_us) || seq == u64::MAX {
        return Err(FramingError::Malformed);
    }
    let mut send = conn.open_uni().await.map_err(|_| FramingError::Closed)?;
    let _ = send.set_priority(-((seq & 0x3FFF_FFFF) as i32));
    let mut header = [0u8; VIDEO_HEADER_LEN];
    header[0..4].copy_from_slice(&stream.to_be_bytes());
    header[4..8].copy_from_slice(&frame.epoch.to_be_bytes());
    header[8..16].copy_from_slice(&seq.to_be_bytes());
    header[16..24].copy_from_slice(&frame.pts_us.to_be_bytes());
    header[24] = if frame.keyframe { FLAG_KEYFRAME } else { 0 }
        | if frame.discontinuity { FLAG_DISCONTINUITY } else { 0 }
        | if tier == Tier::Lite { FLAG_LITE } else { 0 };
    // write_all_chunks avoids copying the (shared) payload.
    let mut chunks = [Bytes::copy_from_slice(&header), frame.data.clone()];
    send.write_all_chunks(&mut chunks).await?;
    send.finish()?;
    Ok(send)
}

/// Reads a frame's header first and reports `(stream, tier, epoch, seq)`
/// through `on_header` before receiving the (possibly large) payload, so the
/// receiver knows the frame is in flight and does not give up on it.
pub async fn read_video_frame_tracked(
    recv: quinn::RecvStream,
    on_header: impl FnOnce(u32, Tier, u32, u64),
) -> Result<VideoUnit, FramingError> {
    tokio::time::timeout(FRAME_TIMEOUT, read_video_frame_inner(recv, on_header))
        .await
        .map_err(|_| FramingError::TimedOut)?
}

async fn read_video_frame_inner(
    mut recv: quinn::RecvStream,
    on_header: impl FnOnce(u32, Tier, u32, u64),
) -> Result<VideoUnit, FramingError> {
    let mut h = [0u8; VIDEO_HEADER_LEN];
    recv.read_exact(&mut h).await?;
    let stream = u32::from_be_bytes(h[0..4].try_into().expect("len checked"));
    let epoch = u32::from_be_bytes(h[4..8].try_into().expect("len checked"));
    let seq = u64::from_be_bytes(h[8..16].try_into().expect("len checked"));
    let pts_us = i64::from_be_bytes(h[16..24].try_into().expect("len checked"));
    let flags = h[24];
    if flags & !KNOWN_FLAGS != 0 || pts_us < 0 || !valid_pts(pts_us) || seq == u64::MAX {
        return Err(FramingError::Malformed);
    }
    let tier = if flags & FLAG_LITE != 0 { Tier::Lite } else { Tier::Main };
    on_header(stream, tier, epoch, seq);
    let data = recv.read_to_end(MAX_VIDEO_FRAME).await.map_err(|e| match e {
        quinn::ReadToEndError::TooLong => FramingError::TooLarge,
        other => other.into(),
    })?;
    if data.is_empty() {
        return Err(FramingError::Malformed);
    }
    Ok(VideoUnit {
        stream,
        tier,
        frame: EncodedVideoFrame {
            epoch,
            seq,
            pts_us,
            keyframe: flags & FLAG_KEYFRAME != 0,
            discontinuity: flags & FLAG_DISCONTINUITY != 0,
            data: Bytes::from(data),
        },
    })
}

/// `stream:u32be | epoch:u32be | seq:u32be | pts_us:i64be`
pub const AUDIO_HEADER_LEN: usize = 4 + 4 + 4 + 8;
/// Opus never produces more than 1275 bytes per frame.
const MAX_OPUS_PACKET: usize = 1275;

pub fn encode_audio_datagram(stream: u32, p: &EncodedAudioPacket) -> Bytes {
    let mut b = BytesMut::with_capacity(AUDIO_HEADER_LEN + p.data.len());
    b.extend_from_slice(&stream.to_be_bytes());
    b.extend_from_slice(&p.epoch.to_be_bytes());
    b.extend_from_slice(&p.seq.to_be_bytes());
    b.extend_from_slice(&p.pts_us.to_be_bytes());
    b.extend_from_slice(&p.data);
    b.freeze()
}

/// Rewrites the stream id of an encoded datagram (relay without re-encoding).
pub fn restamp_audio_datagram(d: &Bytes, stream: u32) -> Bytes {
    let mut b = BytesMut::from(&d[..]);
    b[0..4].copy_from_slice(&stream.to_be_bytes());
    b.freeze()
}

pub fn decode_audio_datagram(mut d: Bytes) -> Result<(u32, EncodedAudioPacket), FramingError> {
    if d.len() <= AUDIO_HEADER_LEN || d.len() > AUDIO_HEADER_LEN + MAX_OPUS_PACKET {
        return Err(FramingError::Malformed);
    }
    let h = d.split_to(AUDIO_HEADER_LEN);
    let stream = u32::from_be_bytes(h[0..4].try_into().expect("len checked"));
    let pts_us = i64::from_be_bytes(h[12..20].try_into().expect("len checked"));
    if !valid_pts(pts_us) {
        return Err(FramingError::Malformed);
    }
    Ok((
        stream,
        EncodedAudioPacket {
            epoch: u32::from_be_bytes(h[4..8].try_into().expect("len checked")),
            seq: u32::from_be_bytes(h[8..12].try_into().expect("len checked")),
            pts_us,
            data: d,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(pts_us: i64) -> EncodedAudioPacket {
        EncodedAudioPacket { epoch: 3, seq: 7, pts_us, data: Bytes::from_static(b"opus") }
    }

    #[test]
    fn audio_round_trip_and_relay() {
        let original = packet(456_789);
        let bytes = encode_audio_datagram(4, &original);
        let (stream, decoded) = decode_audio_datagram(restamp_audio_datagram(&bytes, 9)).unwrap();
        assert_eq!(stream, 9);
        assert_eq!(decoded.epoch, original.epoch);
        assert_eq!(decoded.seq, original.seq);
        assert_eq!(decoded.pts_us, original.pts_us);
        assert_eq!(decoded.data, original.data);
    }

    #[test]
    fn invalid_audio_lengths_and_timestamps_are_rejected() {
        for size in [0, AUDIO_HEADER_LEN, AUDIO_HEADER_LEN + MAX_OPUS_PACKET + 1] {
            assert!(decode_audio_datagram(Bytes::from(vec![0; size])).is_err());
        }
        // Audio capture's jitter allowance may legitimately start before epoch zero.
        assert_eq!(decode_audio_datagram(encode_audio_datagram(1, &packet(-20_000))).unwrap().1.pts_us, -20_000);
        for pts in [i64::MAX, i64::MIN] {
            assert!(decode_audio_datagram(encode_audio_datagram(1, &packet(pts))).is_err());
        }
    }
}

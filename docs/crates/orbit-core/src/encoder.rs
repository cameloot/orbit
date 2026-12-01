use serde::{Deserialize, Serialize};

/// User preference for the hardware encoder.
///
/// This is only a preference. The actual encoder is chosen after runtime
/// capability detection; an unavailable preference falls back to `Auto`
/// and the UI reports which encoder is really active.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EncoderPreference {
    #[default]
    Auto,
    NvidiaNvenc,
    AmdAmf,
    IntelQuickSync,
}

/// Video codec policy for this participant's shared screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodecPreference {
    /// The most efficient codec this PC encodes and every participant in
    /// the room decodes: AV1, then HEVC, then H.264.
    #[default]
    Auto,
    /// Like Auto but never AV1.
    Hevc,
    /// Always H.264 (maximum compatibility).
    H264,
}

impl CodecPreference {
    /// Codec to use given what this PC encodes and what the room decodes.
    pub fn pick(self, encode: crate::CodecSet, room: crate::CodecSet) -> crate::VideoCodec {
        let usable = encode.and(room);
        match self {
            Self::Auto => usable.best(),
            Self::Hevc => usable.and(crate::CodecSet::of(true, false)).best(),
            Self::H264 => crate::VideoCodec::H264,
        }
    }
}

impl EncoderPreference {
    pub const ALL: [EncoderPreference; 4] = [Self::Auto, Self::NvidiaNvenc, Self::AmdAmf, Self::IntelQuickSync];
}

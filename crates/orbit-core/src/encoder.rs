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
    /// HEVC (H.265) when the encoder supports it and every participant in
    /// the room can decode it; H.264 otherwise.
    #[default]
    Auto,
    /// Always H.264 (maximum compatibility).
    H264,
}

impl EncoderPreference {
    pub const ALL: [EncoderPreference; 4] = [Self::Auto, Self::NvidiaNvenc, Self::AmdAmf, Self::IntelQuickSync];
}

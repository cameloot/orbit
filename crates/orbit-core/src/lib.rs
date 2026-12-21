//! Shared, platform-independent domain types.
//!
//! Every type here validates its invariants on construction (including
//! deserialization), so downstream crates never handle out-of-range values.

mod audio;
mod display_name;
mod encoder;
mod media;
mod sync;
mod video;

pub use audio::AudioBitrate;
pub use display_name::{DisplayName, DisplayNameError};
pub use encoder::{CodecPreference, EncoderPreference};
pub use media::{AudioFormat, CodecSet, Demand, EncodedAudioPacket, EncodedVideoFrame, StreamInfo, Tier, VideoCodec};
pub use sync::{PlayoutClock, VIDEO_ONLY_DELAY, ViewportSize};
pub use video::{Crop, FrameRate, GpuBudget, RangeError, Resolution, StreamProfile, VideoBitrate};

/// Application version, taken from the workspace manifest.
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

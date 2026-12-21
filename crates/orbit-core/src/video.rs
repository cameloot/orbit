use serde::{Deserialize, Serialize};

/// Output resolution requested for the broadcast.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Resolution {
    #[serde(rename = "720p")]
    Hd720,
    #[default]
    #[serde(rename = "1080p")]
    FullHd1080,
    /// Keep the captured source size (subject to encoder limits, checked at runtime).
    Source,
}

impl Resolution {
    pub const ALL: [Resolution; 3] = [Self::Hd720, Self::FullHd1080, Self::Source];

    /// Target dimensions, or `None` for [`Resolution::Source`].
    pub fn dimensions(self) -> Option<(u32, u32)> {
        match self {
            Self::Hd720 => Some((1280, 720)),
            Self::FullHd1080 => Some((1920, 1080)),
            Self::Source => None,
        }
    }
}

/// Requested capture/encode frame rate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrameRate {
    #[serde(rename = "30")]
    Fps30,
    #[default]
    #[serde(rename = "60")]
    Fps60,
    /// Follow the source's presentation rate where the capture API supports it.
    Source,
    #[serde(rename = "120")]
    Fps120,
}

impl FrameRate {
    pub const ALL: [FrameRate; 4] = [Self::Fps30, Self::Fps60, Self::Source, Self::Fps120];

    pub fn fixed(self) -> Option<u32> {
        match self {
            Self::Fps30 => Some(30),
            Self::Fps60 => Some(60),
            Self::Fps120 => Some(120),
            Self::Source => None,
        }
    }
}

/// Local encode pacing policy, separate from the network priority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GpuBudget {
    #[default]
    Adaptive,
    Light,
    Balanced,
    Quality,
}

impl GpuBudget {
    pub const ALL: [Self; 4] = [Self::Adaptive, Self::Light, Self::Balanced, Self::Quality];

    /// Never increase the requested fixed frame rate.
    pub fn initial_rate(self, requested: FrameRate) -> FrameRate {
        match self {
            Self::Light => FrameRate::Fps30,
            Self::Balanced if requested.fixed().is_none_or(|fps| fps > 60) => FrameRate::Fps60,
            _ => requested,
        }
    }
}

/// What the stream protects first when a connection cannot carry it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamProfile {
    /// Lowers the bitrate a little, then switches weak links to the light encode.
    #[default]
    Balanced,
    /// Keeps the resolution as long as possible: lowers the bitrate further
    /// before any resolution drop and tolerates a little more delay.
    Quality,
    /// Lowest delay: reacts to congestion at once.
    Smooth,
}

impl StreamProfile {
    pub const ALL: [StreamProfile; 3] = [Self::Balanced, Self::Quality, Self::Smooth];
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("value {value} is outside the allowed range {min}..={max}")]
pub struct RangeError {
    pub value: u32,
    pub min: u32,
    pub max: u32,
}

/// Video bitrate in kilobits per second.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "u32", into = "u32")]
pub struct VideoBitrate(u32);

impl VideoBitrate {
    pub const MIN_KBPS: u32 = 2_000;
    pub const MAX_KBPS: u32 = 100_000;
    pub const PRESETS: [VideoBitrate; 3] = [Self(12_000), Self(20_000), Self(35_000)];

    pub fn from_kbps(kbps: u32) -> Result<Self, RangeError> {
        if (Self::MIN_KBPS..=Self::MAX_KBPS).contains(&kbps) {
            Ok(Self(kbps))
        } else {
            Err(RangeError { value: kbps, min: Self::MIN_KBPS, max: Self::MAX_KBPS })
        }
    }

    pub fn from_mbps(mbps: u32) -> Result<Self, RangeError> {
        Self::from_kbps(mbps.saturating_mul(1_000))
    }

    pub fn kbps(self) -> u32 {
        self.0
    }

    /// Index into [`Self::PRESETS`], or `None` for a custom value.
    pub fn preset_index(self) -> Option<usize> {
        Self::PRESETS.iter().position(|p| *p == self)
    }
}

impl Default for VideoBitrate {
    fn default() -> Self {
        Self::PRESETS[1]
    }
}

impl TryFrom<u32> for VideoBitrate {
    type Error = RangeError;
    fn try_from(value: u32) -> Result<Self, Self::Error> {
        Self::from_kbps(value)
    }
}

impl From<VideoBitrate> for u32 {
    fn from(value: VideoBitrate) -> Self {
        value.0
    }
}

/// Part of a screen to share, as fractions of its size (so it survives a
/// resolution change).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Crop {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Crop {
    /// Smallest region side, in pixels of the screen.
    pub const MIN_PX: u32 = 160;

    /// Inside the picture and not degenerate.
    pub fn valid(self) -> bool {
        let ok = |v: f32| v.is_finite() && (0.0..=1.0).contains(&v);
        ok(self.x) && ok(self.y) && ok(self.w) && ok(self.h) && self.w > 0.0 && self.h > 0.0
    }

    /// The region in pixels of a `width`×`height` picture: `(x, y, w, h)`,
    /// even-sized (encoders need it), at least [`Self::MIN_PX`] when the
    /// picture allows, always inside it.
    pub fn pixels(self, width: u32, height: u32) -> (u32, u32, u32, u32) {
        let axis = |pos: f32, len: f32, total: u32| {
            let total = total.max(2);
            let min = Self::MIN_PX.min(total) & !1;
            let mut l = ((len.clamp(0.0, 1.0) * total as f32).round() as u32).clamp(min.max(2), total) & !1;
            l = l.max(2);
            let p = ((pos.clamp(0.0, 1.0) * total as f32).round() as u32).min(total - l);
            (p, l)
        };
        let (x, w) = axis(self.x, self.w, width);
        let (y, h) = axis(self.y, self.h, height);
        (x, y, w, h)
    }
}

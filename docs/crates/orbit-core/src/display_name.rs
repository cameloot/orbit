use serde::{Deserialize, Serialize};
use std::fmt;

/// A participant's display name.
///
/// This is a label shown inside a room. It is NOT an identity and must never
/// be used for authentication or authorization decisions.
#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct DisplayName(String);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DisplayNameError {
    #[error("display name is empty")]
    Empty,
    #[error("display name exceeds {max} characters")]
    TooLong { max: usize },
    #[error("display name contains a disallowed character")]
    DisallowedCharacter,
}

impl DisplayName {
    /// Maximum length in Unicode scalar values.
    pub const MAX_CHARS: usize = 32;

    /// Normalizes (trims, collapses internal whitespace) and validates.
    pub fn parse(raw: &str) -> Result<Self, DisplayNameError> {
        let normalized = raw.split_whitespace().collect::<Vec<_>>().join(" ");
        if normalized.is_empty() {
            return Err(DisplayNameError::Empty);
        }
        if normalized.chars().count() > Self::MAX_CHARS {
            return Err(DisplayNameError::TooLong { max: Self::MAX_CHARS });
        }
        if normalized.chars().any(is_disallowed) {
            return Err(DisplayNameError::DisallowedCharacter);
        }
        Ok(Self(normalized))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Rejects control characters and invisible/bidirectional formatting
/// characters that could be used to spoof another participant's name.
fn is_disallowed(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{00AD}'                  // soft hyphen
            | '\u{200B}'..='\u{200F}'   // zero-width chars, LRM/RLM
            | '\u{202A}'..='\u{202E}'   // bidi embeddings/overrides
            | '\u{2060}'..='\u{2064}'   // word joiner, invisible operators
            | '\u{2066}'..='\u{2069}'   // bidi isolates
            | '\u{FEFF}'                // BOM / zero-width no-break space
            | '\u{FFF9}'..='\u{FFFB}'   // interlinear annotations
        )
}

impl TryFrom<String> for DisplayName {
    type Error = DisplayNameError;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<DisplayName> for String {
    fn from(value: DisplayName) -> Self {
        value.0
    }
}

impl fmt::Display for DisplayName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for DisplayName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Names are user-provided; keep them out of structured logs by default.
        f.write_str("DisplayName(..)")
    }
}

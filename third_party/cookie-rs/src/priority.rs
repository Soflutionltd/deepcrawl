//! This module contains types that represent cookie properties that are not yet
//! standardized. That is, _draft_ features.

use std::fmt;

/// The `Priority` cookie attribute.
///
/// This attribute carries browser-style eviction priority metadata for a
/// cookie. Higher priority cookies should be retained before lower priority
/// cookies when storage quotas force eviction.
///
/// **Note:** This cookie attribute is not part of RFC6265 proper and remains a
/// browser extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CookiePriority {
    /// The "Low" `Priority` attribute.
    Low,
    /// The "Medium" `Priority` attribute.
    Medium,
    /// The "High" `Priority` attribute.
    High,
}

impl CookiePriority {
    /// Parses a `Priority` attribute value.
    #[inline]
    pub fn parse(value: &str) -> Option<Self> {
        if value.eq_ignore_ascii_case("low") {
            Some(Self::Low)
        } else if value.eq_ignore_ascii_case("medium") {
            Some(Self::Medium)
        } else if value.eq_ignore_ascii_case("high") {
            Some(Self::High)
        } else {
            None
        }
    }

    /// Returns the wire-format string for this `Priority` value.
    #[inline]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "Low",
            Self::Medium => "Medium",
            Self::High => "High",
        }
    }
}

impl fmt::Display for CookiePriority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str((*self).as_str())
    }
}

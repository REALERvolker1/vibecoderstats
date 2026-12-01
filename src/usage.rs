//! The usage vocabulary every provider maps onto: windows, reset times,
//! and validated per-window rows. Provider-specific parsing and key-to-
//! window mapping live in the backend modules, not here.

use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use smallvec::SmallVec;
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Window {
    #[value(alias = "5hr", alias = "5h")]
    FiveHour,
    Weekly,
    Monthly,
}

impl Window {
    pub const ALL: [Self; 3] = [Self::FiveHour, Self::Weekly, Self::Monthly];
    pub fn label(self) -> &'static str {
        match self {
            Self::FiveHour => "5hr",
            Self::Weekly => "weekly",
            Self::Monthly => "monthly",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum Reset {
    UnixSeconds(u64),
    Timestamp(String),
}
impl fmt::Display for Reset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnixSeconds(t) => write!(f, "{t}"),
            Self::Timestamp(t) => f.write_str(t),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct UsageWindow {
    pub window: Window,
    pub name: String,
    pub used_percent: f64,
    pub resets_at: Option<Reset>,
}

/// A provider's usage windows. Almost always a handful (2–3), occasionally
/// more with model-specific limits, so the common case stays inline and
/// rare shapes spill.
pub type UsageWindows = SmallVec<[UsageWindow; 4]>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("provider returned an invalid usage percentage")]
    InvalidPercent,
}

/// Assemble one usage row, rejecting percentages no meter could honestly
/// display: negative, NaN, or infinite values.
pub(crate) fn meter(
    window: Window,
    name: String,
    used_percent: f64,
    resets_at: Option<Reset>,
) -> Result<UsageWindow, Error> {
    if !used_percent.is_finite() || used_percent < 0.0 {
        return Err(Error::InvalidPercent);
    }
    Ok(UsageWindow {
        window,
        name,
        used_percent,
        resets_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_negative_and_nonfinite_percentages() {
        assert!(meter(Window::FiveHour, "test".into(), -1.0, None).is_err());
        assert!(meter(Window::FiveHour, "test".into(), f64::NAN, None).is_err());
        assert!(meter(Window::FiveHour, "test".into(), f64::INFINITY, None).is_err());
        assert!(meter(Window::FiveHour, "test".into(), 0.0, None).is_ok());
    }
}

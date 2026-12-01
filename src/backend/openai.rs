//! Codex usage over ChatGPT's backend API, using the OAuth token Codex
//! itself saves at login.

use super::{HttpError, Init, Provider, get_json};
use crate::{
    auth::{self, codex::Credentials},
    usage::{self, Reset, UsageWindow, Window},
};
use serde::Deserialize;

const USAGE_URL: &str = "https://chatgpt.com/backend-api/wham/usage";

pub struct Codex {
    client: reqwest::Client,
    credentials: Credentials,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(
        "Codex is not installed or signed out; sign in with the Codex CLI or set CODEX_ACCESS_TOKEN"
    )]
    Absent,
    #[error(transparent)]
    Auth(#[from] auth::Error),
    #[error(transparent)]
    Http(#[from] HttpError),
    #[error(transparent)]
    Usage(#[from] usage::Error),
}

impl Provider for Codex {
    type Error = Error;
    type InitArgs = Init;

    fn is_absent(error: &Self::Error) -> bool {
        matches!(error, Error::Absent)
    }

    async fn init(init: Self::InitArgs) -> Result<Self, Self::Error> {
        let Some(credentials) = auth::codex::load(&init.env)? else {
            return Err(Error::Absent);
        };
        Ok(Self {
            client: init.client,
            credentials,
        })
    }

    async fn query_limits(&mut self) -> Result<Box<[UsageWindow]>, Self::Error> {
        let mut request = self
            .client
            .get(USAGE_URL)
            .bearer_auth(&self.credentials.token);
        if let Some(account) = &self.credentials.account {
            request = request.header("chatgpt-account-id", account);
        }
        codex(get_json(request).await?)
    }

    async fn close(&mut self) -> Result<(), Self::Error> {
        // HTTP only: nothing to shut down.
        Ok(())
    }
}

#[derive(Deserialize)]
struct CodexUsage {
    rate_limit: Option<CodexLimits>,
    #[serde(default)]
    additional_rate_limits: Option<Vec<AdditionalLimit>>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum AdditionalLimit {
    Direct(CodexAdditional),
    Wrapped { details: CodexAdditional },
}

#[derive(Deserialize)]
struct CodexAdditional {
    limit_name: String,
    rate_limit: Option<CodexLimits>,
}

#[derive(Deserialize)]
struct CodexLimits {
    primary_window: Option<CodexMeter>,
    secondary_window: Option<CodexMeter>,
}

#[derive(Deserialize)]
struct CodexMeter {
    used_percent: f64,
    limit_window_seconds: u64,
    reset_at: Option<u64>,
}

/// Classify windows by their duration, not by their primary/secondary
/// position: the account limit and model-specific limits put whichever
/// window they like in either slot.
fn window_from_seconds(seconds: u64) -> Option<Window> {
    match seconds {
        18_000 => Some(Window::FiveHour),
        604_800 => Some(Window::Weekly),
        2_419_200..=2_678_400 => Some(Window::Monthly),
        _ => None,
    }
}

fn codex(payload: CodexUsage) -> Result<Box<[UsageWindow]>, Error> {
    let mut result = Vec::new();
    let limits = std::iter::once(("account".to_owned(), payload.rate_limit)).chain(
        payload
            .additional_rate_limits
            .into_iter()
            .flatten()
            .map(|additional| {
                let additional = match additional {
                    AdditionalLimit::Direct(v) | AdditionalLimit::Wrapped { details: v } => v,
                };
                (additional.limit_name, additional.rate_limit)
            }),
    );
    for (name, limits) in limits {
        for value in limits
            .into_iter()
            .flat_map(|limits| [limits.primary_window, limits.secondary_window])
            .flatten()
        {
            if let Some(window) = window_from_seconds(value.limit_window_seconds) {
                result.push(usage::meter(
                    window,
                    name.clone(),
                    value.used_percent,
                    value.reset_at.map(Reset::UnixSeconds),
                )?);
            }
        }
    }
    Ok(result.into_boxed_slice())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn classifies_by_duration_not_primary_secondary_position() {
        let windows = codex(
            serde_json::from_value(json!({"rate_limit": {
                "primary_window": {"used_percent": 12, "limit_window_seconds": 604800, "reset_at": 123},
                "secondary_window": null
            }, "additional_rate_limits": [{"limit_name":"model","rate_limit": {
                "primary_window": {"used_percent": 0, "limit_window_seconds":18000,"reset_at":123}, "secondary_window":null
            }}]}))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].window, Window::Weekly);
        assert_eq!(windows[1].window, Window::FiveHour);
        assert!(!windows.iter().any(|w| w.window == Window::Monthly));
    }

    #[test]
    fn malformed_windows_are_rejected() {
        assert!(
            serde_json::from_value::<CodexUsage>(
                json!({"rate_limit":{"primary_window":{"used_percent":"bad"}}})
            )
            .is_err()
        );
    }
}

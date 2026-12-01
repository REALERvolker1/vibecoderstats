//! Claude Code usage over Anthropic's OAuth usage endpoint.

use super::{HttpError, Init, Provider, get_json};
use crate::{
    auth::{self, claude::Credentials},
    usage::{self, Reset, UsageWindow, Window},
};
use serde::Deserialize;
use std::collections::BTreeMap;

const USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";

pub struct Claude {
    client: reqwest::Client,
    credentials: Credentials,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(
        "Claude Code is not installed or signed out; sign in with the Claude CLI or set CLAUDE_CODE_OAUTH_TOKEN"
    )]
    Absent,
    #[error(transparent)]
    Auth(#[from] auth::claude::Error),
    #[error(transparent)]
    Http(#[from] HttpError),
    #[error(transparent)]
    Usage(#[from] usage::Error),
    #[error("invalid Claude usage window")]
    Window,
}

impl Provider for Claude {
    type Error = Error;
    type InitArgs = Init;

    fn is_absent(error: &Self::Error) -> bool {
        matches!(error, Error::Absent)
    }

    async fn init(init: Self::InitArgs) -> Result<Self, Self::Error> {
        let Some(credentials) = auth::claude::load(&init.env, &init.path).await? else {
            return Err(Error::Absent);
        };
        Ok(Self {
            client: init.client,
            credentials,
        })
    }

    async fn query_limits(&mut self) -> Result<Box<[UsageWindow]>, Self::Error> {
        let payload = get_json::<BTreeMap<String, serde_json::Value>>(
            self.client
                .get(USAGE_URL)
                .bearer_auth(&self.credentials.token)
                .header("anthropic-beta", "oauth-2025-04-20"),
        )
        .await?;
        claude(payload)
    }

    async fn close(&mut self) -> Result<(), Self::Error> {
        // HTTP only: nothing to shut down.
        Ok(())
    }
}

#[derive(Deserialize)]
struct ClaudeMeter {
    utilization: f64,
    resets_at: Option<String>,
}

/// Map the endpoint's ad-hoc keys onto windows. Model-specific weekly
/// buckets (`seven_day_sonnet`) count as weekly; unrelated keys (spend
/// tracking, feature flags) are ignored.
fn window_from_key(key: &str) -> Option<Window> {
    match key {
        "five_hour" => Some(Window::FiveHour),
        "seven_day" => Some(Window::Weekly),
        "monthly" | "thirty_day" => Some(Window::Monthly),
        key if key.starts_with("seven_day_") => Some(Window::Weekly),
        _ => None,
    }
}

fn claude(payload: BTreeMap<String, serde_json::Value>) -> Result<Box<[UsageWindow]>, Error> {
    let mut result = Vec::new();
    for (name, value) in payload {
        let Some(window) = window_from_key(&name) else {
            continue;
        };
        if value.is_null() {
            continue;
        }
        let value: ClaudeMeter = serde_json::from_value(value).map_err(|_| Error::Window)?;
        result.push(usage::meter(
            window,
            name,
            value.utilization,
            value.resets_at.map(Reset::Timestamp),
        )?);
    }
    Ok(result.into_boxed_slice())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn keeps_zero_and_model_windows_ignores_null_and_extra_spend() {
        let windows = claude(
            serde_json::from_value(json!({"five_hour":{"utilization":0,"resets_at":null},
                "seven_day":null, "seven_day_sonnet":{"utilization":40,"resets_at":"2026-11-02T00:00:00Z"},
                "extra_usage":{"is_enabled":false}}))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].used_percent, 0.0);
        assert_eq!(windows[1].window, Window::Weekly);
    }

    #[test]
    fn malformed_windows_are_rejected() {
        assert!(claude(serde_json::from_value(json!({"five_hour":{}})).unwrap()).is_err());
    }
}

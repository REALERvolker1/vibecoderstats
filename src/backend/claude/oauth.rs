//! The direct OAuth query of Anthropic's usage endpoint.
//!
//! Policy-sensitive: Anthropic's credential policy restricts third-party
//! handling of Claude subscription credentials, so this whole module —
//! credential loading, the live request, its parsing — ships only behind
//! the `claude-oauth` cargo feature. The statusline cache needs none of
//! this.

use super::super::{HttpError, get_json};
use super::window_from_key;
use crate::{
    auth::{self, Env},
    usage::{self, UsageWindows},
};
use secrecy::ExposeSecret;
use serde::Deserialize;
use std::{collections::BTreeMap, ffi::OsStr};

const USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error(transparent)]
    Auth(#[from] auth::claude::Error),
    #[error(transparent)]
    Http(#[from] HttpError),
    #[error(transparent)]
    Usage(#[from] usage::Error),
    #[error("invalid Claude usage window")]
    Window,
}

/// A live session against the usage endpoint, holding the loaded
/// subscription credentials. `Ok(None)` from init means not signed in.
pub(super) struct Session {
    client: reqwest::Client,
    max_response_bytes: usize,
    credentials: auth::claude::Credentials,
}

impl Session {
    pub(super) async fn init(
        env: &Env,
        path: &OsStr,
        client: reqwest::Client,
    ) -> Result<Option<Self>, Error> {
        Ok(auth::claude::load(env, path)
            .await?
            .map(|credentials| Self {
                client,
                max_response_bytes: env.max_response_bytes(),
                credentials,
            }))
    }

    pub(super) async fn query(&self) -> Result<UsageWindows, Error> {
        let payload = get_json::<BTreeMap<String, serde_json::Value>>(
            // The one place the Claude token is exposed: building the request.
            self.client
                .get(USAGE_URL)
                .bearer_auth(self.credentials.token.expose_secret())
                .header("anthropic-beta", "oauth-2025-04-20"),
            self.max_response_bytes,
        )
        .await?;
        claude(payload)
    }
}

#[derive(Deserialize)]
struct ClaudeMeter {
    utilization: f64,
    resets_at: Option<String>,
}

fn claude(payload: BTreeMap<String, serde_json::Value>) -> Result<UsageWindows, Error> {
    let mut result = UsageWindows::new();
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
            value.resets_at.map(crate::usage::Reset::Timestamp),
        )?);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage::Window;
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

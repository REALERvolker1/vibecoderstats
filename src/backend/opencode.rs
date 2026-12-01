//! OpenCode Go usage over OpenCode's documented usage endpoint for
//! third-party clients.

use super::{HttpError, Init, Provider, get_json};
use crate::{
    auth::{self, opencode::Credentials},
    usage::{self, Reset, UsageWindows, Window},
};
use secrecy::ExposeSecret;
use serde::Deserialize;

// The documented endpoint (OpenCode docs: "usage"); it moved here from
// `/zen/go/v1/usage`.
const USAGE_URL: &str = "https://opencode.ai/inference/go/v1/usage";

pub struct Opencode {
    client: reqwest::Client,
    credentials: Credentials,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(
        "OpenCode is not installed or signed out; sign in with the OpenCode CLI or set OPENCODE_API_KEY"
    )]
    Absent,
    #[error(transparent)]
    Auth(#[from] auth::opencode::Error),
    #[error(transparent)]
    Http(#[from] HttpError),
    #[error(transparent)]
    Usage(#[from] usage::Error),
}

impl Provider for Opencode {
    type Error = Error;
    type InitArgs = Init;

    fn is_absent(error: &Self::Error) -> bool {
        matches!(error, Error::Absent)
    }

    async fn init(init: Self::InitArgs) -> Result<Self, Self::Error> {
        let Some(credentials) = auth::opencode::load(&init.env, &init.path).await? else {
            return Err(Error::Absent);
        };
        Ok(Self {
            client: init.client,
            credentials,
        })
    }

    async fn query_limits(&mut self) -> Result<UsageWindows, Self::Error> {
        // The one place the OpenCode token is exposed: building the request.
        let mut request = self
            .client
            .get(USAGE_URL)
            .bearer_auth(self.credentials.token.expose_secret());
        if let Some(org) = &self.credentials.org {
            request = request.header("x-opencode-org-id", org);
        }
        opencode(get_json(request).await?)
    }

    async fn close(&mut self) -> Result<(), Self::Error> {
        // HTTP only: nothing to shut down.
        Ok(())
    }
}

#[derive(Deserialize)]
struct OpenUsage {
    usage: OpenWindows,
}

#[derive(Deserialize)]
struct OpenWindows {
    rolling: Option<OpenMeter>,
    weekly: Option<OpenMeter>,
    monthly: Option<OpenMeter>,
}

#[derive(Deserialize)]
struct OpenMeter {
    // Already a percentage consumed, not a fraction.
    percent: f64,
    #[serde(rename = "resetsAt")]
    resets_at: Option<String>,
}

/// OpenCode's fixed schema maps one-to-one onto windows: rolling is the
/// 5-hour allowance, and the name is always the Go plan.
fn opencode(payload: OpenUsage) -> Result<UsageWindows, Error> {
    let windows: UsageWindows = [
        (Window::FiveHour, payload.usage.rolling),
        (Window::Weekly, payload.usage.weekly),
        (Window::Monthly, payload.usage.monthly),
    ]
    .into_iter()
    .filter_map(|(window, value)| {
        value.map(|meter| {
            usage::meter(
                window,
                "Go".into(),
                meter.percent,
                meter.resets_at.map(Reset::Timestamp),
            )
        })
    })
    .collect::<Result<_, _>>()?;
    Ok(windows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn percent_is_already_a_percentage() {
        let windows = opencode(
            serde_json::from_value(json!({"usage":{
                "rolling":{"percent":0.25,"resetsAt":"2026-11-02T00:00:00Z"},
                "weekly":{"percent":50,"resetsAt":null},"monthly":{"percent":75,"resetsAt":null}
            }}))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(windows.len(), 3);
        assert_eq!(windows[0].used_percent, 0.25);
        assert_eq!(windows[2].window, Window::Monthly);
    }
}

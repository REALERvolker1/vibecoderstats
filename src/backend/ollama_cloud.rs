//! Ollama Cloud usage over Ollama's documented balance endpoint, with
//! either an API key or an SSH-signed request.

use super::{HttpError, Init, Provider, get_json};
use crate::{
    auth::{self, ollama::Credentials},
    usage::{self, Reset, UsageWindows, Window},
};
use secrecy::ExposeSecret;
use serde::Deserialize;
use smallvec::smallvec;

const BALANCE_URL: &str = "https://ollama.com/api/balance";

pub struct OllamaCloud {
    client: reqwest::Client,
    credentials: Credentials,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Ollama Cloud is not set up; set OLLAMA_API_KEY or sign in with the Ollama CLI")]
    Absent,
    #[error(transparent)]
    Auth(#[from] auth::ollama::Error),
    #[error(transparent)]
    Http(#[from] HttpError),
    #[error(transparent)]
    Usage(#[from] usage::Error),
    #[error("Ollama returned invalid credit balances")]
    Credits,
    #[error("Ollama returned an invalid remaining percentage")]
    Remaining,
}

impl Provider for OllamaCloud {
    type Error = Error;
    type InitArgs = Init;

    fn is_absent(error: &Self::Error) -> bool {
        matches!(error, Error::Absent)
    }

    async fn init(init: Self::InitArgs) -> Result<Self, Self::Error> {
        let Some(credentials) = auth::ollama::load(&init.env)? else {
            return Err(Error::Absent);
        };
        Ok(Self {
            client: init.client,
            credentials,
        })
    }

    async fn query_limits(&mut self) -> Result<UsageWindows, Self::Error> {
        let request = match &self.credentials {
            // The one place an Ollama API key is exposed: building the request.
            Credentials::Token(token) => self
                .client
                .get(BALANCE_URL)
                .bearer_auth(token.expose_secret()),
            Credentials::Key(key) => {
                let (uri, authorization) =
                    auth::ollama::authorization(key, auth::ollama::timestamp()?)?;
                tracing::debug!("using Ollama SSH authentication");
                self.client
                    .get(format!("{BALANCE_URL}{uri}"))
                    .header("Authorization", authorization)
            }
        };
        ollama(get_json(request).await?)
    }

    async fn close(&mut self) -> Result<(), Self::Error> {
        // HTTP only: nothing to shut down.
        Ok(())
    }
}

#[derive(Deserialize)]
struct OllamaBalance {
    included: Included,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Included {
    /// Current plans: a monthly credit allowance.
    Credits {
        balance_usd: f64,
        allowance_usd: f64,
        period: Period,
    },
    /// Legacy plans: session and weekly quotas, reported as remaining.
    Legacy {
        session: Remaining,
        weekly: Remaining,
    },
}

#[derive(Deserialize)]
struct Period {
    until: String,
}

#[derive(Deserialize)]
struct Remaining {
    remaining_percent: f64,
    resets_at: String,
}

fn ollama(payload: OllamaBalance) -> Result<UsageWindows, Error> {
    let windows = match payload.included {
        Included::Credits {
            balance_usd,
            allowance_usd,
            period,
        } => {
            if !balance_usd.is_finite() || !allowance_usd.is_finite() || allowance_usd < 0.0 {
                return Err(Error::Credits);
            }
            if allowance_usd == 0.0 {
                // No subscription allowance to report.
                UsageWindows::new()
            } else {
                smallvec![usage::meter(
                    Window::Monthly,
                    "included credits".into(),
                    ((allowance_usd - balance_usd) / allowance_usd * 100.0).max(0.0),
                    Some(Reset::Timestamp(period.until)),
                )?]
            }
        }
        Included::Legacy { session, weekly } => {
            [(Window::FiveHour, session), (Window::Weekly, weekly)]
                .into_iter()
                .map(|(window, value)| {
                    if !(0.0..=100.0).contains(&value.remaining_percent) {
                        return Err(Error::Remaining);
                    }
                    Ok(usage::meter(
                        window,
                        "cloud".into(),
                        100.0 - value.remaining_percent,
                        Some(Reset::Timestamp(value.resets_at)),
                    )?)
                })
                .collect::<Result<_, _>>()?
        }
    };
    Ok(windows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reports_monthly_credits_or_legacy_remaining_limits() {
        let monthly = ollama(
            serde_json::from_value(json!({"included":{"balance_usd":45,"allowance_usd":60,
            "period":{"until":"2026-12-01T00:00:00Z"}}}))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(monthly[0].window, Window::Monthly);
        assert_eq!(monthly[0].used_percent, 25.0);
        let legacy = ollama(
            serde_json::from_value(json!({"included":{
                "session":{"remaining_percent":80,"resets_at":"soon"},
                "weekly":{"remaining_percent":25,"resets_at":"later"}
            }}))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(legacy[0].used_percent, 20.0);
        assert_eq!(legacy[1].used_percent, 75.0);
    }
}

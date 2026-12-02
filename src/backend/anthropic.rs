//! Claude Code usage, two ways.
//!
//! The default, credential-free path ingests Claude Code's statusline
//! payload (`vibecoderstats ingest claude`, run from the statusline
//! command) and reads the cached windows back. It uses only data Claude
//! Code itself chooses to expose.
//!
//! The direct OAuth query of Anthropic's usage endpoint ships only behind
//! the `claude-oauth` cargo feature: Anthropic's credential policy
//! restricts third-party handling of Claude subscription credentials, so
//! that path is opt-in. When enabled it takes precedence, with the cache
//! as its fallback.

use super::{Init, Provider};
use crate::{
    auth::{self, Env},
    usage::{self, UsageWindow, UsageWindows, Window},
};
#[cfg(feature = "claude-oauth")]
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

const CACHE_DIR: &str = "vibecoderstats";
const CACHE_FILE: &str = "claude.json";

#[cfg(feature = "claude-oauth")]
const USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";

// Absence guidance depends on what this build can even attempt.
#[cfg(feature = "claude-oauth")]
const ABSENCE_GUIDANCE: &str = "Claude Code is not signed in and no statusline usage is cached; sign in with the Claude CLI, set CLAUDE_CODE_OAUTH_TOKEN, or add `vibecoderstats ingest claude` to your Claude Code statusline (see README)";
#[cfg(not(feature = "claude-oauth"))]
const ABSENCE_GUIDANCE: &str = "Claude Code statusline usage is not cached yet; add `vibecoderstats ingest claude` to your Claude Code statusline command (see README)";

pub struct Claude {
    #[cfg(feature = "claude-oauth")]
    client: reqwest::Client,
    #[cfg(feature = "claude-oauth")]
    max_response_bytes: usize,
    #[cfg(feature = "claude-oauth")]
    credentials: Option<auth::claude::Credentials>,
    cache: Option<Cache>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[cfg(feature = "claude-oauth")]
    #[error(transparent)]
    Auth(#[from] auth::claude::Error),
    #[cfg(feature = "claude-oauth")]
    #[error(transparent)]
    Http(#[from] super::HttpError),
    #[error(transparent)]
    Usage(#[from] usage::Error),
    #[cfg(feature = "claude-oauth")]
    #[error("invalid Claude usage window")]
    Window,
    #[error(transparent)]
    CacheIo(#[from] auth::Error),
    #[error("could not encode the usage cache")]
    CacheEncode,
    #[error("invalid Claude statusline payload")]
    Statusline,
    #[error("the system clock precedes the Unix epoch")]
    Clock,
}

impl Provider for Claude {
    type Error = Error;
    type InitArgs = Init;

    const ABSENT_MESSAGE: &str = ABSENCE_GUIDANCE;

    async fn init(init: Self::InitArgs) -> Result<Option<Self>, Self::Error> {
        #[cfg(feature = "claude-oauth")]
        let credentials = auth::claude::load(&init.env, &init.path).await?;
        let cache = read_cache(&init.env)?;
        // Without the OAuth feature, the cache is the only source.
        #[cfg(feature = "claude-oauth")]
        let present = cache.is_some() || credentials.is_some();
        #[cfg(not(feature = "claude-oauth"))]
        let present = cache.is_some();
        if !present {
            return Ok(None);
        }
        Ok(Some(Self {
            #[cfg(feature = "claude-oauth")]
            client: init.client,
            #[cfg(feature = "claude-oauth")]
            max_response_bytes: init.env.max_response_bytes(),
            #[cfg(feature = "claude-oauth")]
            credentials,
            cache,
        }))
    }

    async fn query_limits(&mut self) -> Result<UsageWindows, Self::Error> {
        #[cfg(feature = "claude-oauth")]
        if let Some(credentials) = self.credentials.as_ref() {
            match query_oauth(&self.client, credentials, self.max_response_bytes).await {
                Ok(windows) => return Ok(windows),
                Err(error) => {
                    if self.cache.is_none() {
                        return Err(error);
                    }
                    tracing::warn!(error = %error, "claude oauth query failed; falling back to the statusline cache");
                }
            }
        }
        let Some(cache) = self.cache.as_ref() else {
            // Unreachable: init refuses to start with neither credentials
            // nor a cache, and the OAuth failure above already propagated
            // without a cache.
            unreachable!("init guarantees a query source")
        };
        Ok(cache.windows.clone().into())
    }
}

#[cfg(feature = "claude-oauth")]
async fn query_oauth(
    client: &reqwest::Client,
    credentials: &auth::claude::Credentials,
    max_response_bytes: usize,
) -> Result<UsageWindows, Error> {
    let payload = super::get_json::<BTreeMap<String, serde_json::Value>>(
        // The one place the Claude token is exposed: building the request.
        client
            .get(USAGE_URL)
            .bearer_auth(credentials.token.expose_secret())
            .header("anthropic-beta", "oauth-2025-04-20"),
        max_response_bytes,
    )
    .await?;
    claude(payload)
}

#[cfg(feature = "claude-oauth")]
#[derive(Deserialize)]
struct ClaudeMeter {
    utilization: f64,
    resets_at: Option<String>,
}

/// Map the ad-hoc keys both Claude interfaces use onto windows.
/// Model-specific weekly buckets (`seven_day_sonnet`) count as weekly;
/// unrelated keys (spend tracking, feature flags) are ignored.
fn window_from_key(key: &str) -> Option<Window> {
    match key {
        "five_hour" => Some(Window::FiveHour),
        "seven_day" => Some(Window::Weekly),
        "monthly" | "thirty_day" => Some(Window::Monthly),
        key if key.starts_with("seven_day_") => Some(Window::Weekly),
        _ => None,
    }
}

#[cfg(feature = "claude-oauth")]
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

#[derive(Deserialize)]
struct Statusline {
    // The statusline payload carries session, model, and cost details that
    // are not ours to keep; only rate_limits is read.
    #[serde(default)]
    rate_limits: BTreeMap<String, serde_json::Value>,
}

#[derive(Deserialize)]
struct StatusLimit {
    used_percentage: f64,
    #[serde(default)]
    resets_at: Option<crate::usage::Reset>,
}

/// Parse one Claude Code statusline payload and cache the usage windows it
/// reports. The statusline only supplies these after Claude Code's own
/// first API response, so the cache lags reality; running this from the
/// statusline is what keeps it fresh.
pub fn ingest_statusline(bytes: &[u8], env: &Env) -> Result<UsageWindows, Error> {
    let payload: Statusline = serde_json::from_slice(bytes).map_err(|_| Error::Statusline)?;
    let mut result = UsageWindows::new();
    for (name, value) in payload.rate_limits {
        // Non-window entries (feature flags and the like) are skipped
        // before parsing, the same way the OAuth path does.
        if let Some(window) = window_from_key(&name) {
            let limit: StatusLimit =
                serde_json::from_value(value).map_err(|_| Error::Statusline)?;
            result.push(usage::meter(
                window,
                name,
                limit.used_percentage,
                limit.resets_at,
            )?);
        }
    }
    let windows = result;
    write_cache(env, &windows)?;
    tracing::info!(windows = windows.len(), "cached claude statusline usage");
    Ok(windows)
}

/// The cached statusline usage, with the ingestion time for staleness
/// debugging.
#[derive(Serialize, Deserialize)]
struct Cache {
    ingested_at: u64,
    windows: Vec<UsageWindow>,
}

fn cache_path(env: &Env) -> Result<PathBuf, Error> {
    let mut path = env.state()?.to_owned();
    path.push(CACHE_DIR);
    path.push(CACHE_FILE);
    Ok(path)
}

fn read_cache(env: &Env) -> Result<Option<Cache>, Error> {
    auth::read_json(env, &cache_path(env)?).map_err(Error::CacheIo)
}

fn write_cache(env: &Env, windows: &[UsageWindow]) -> Result<(), Error> {
    let path = cache_path(env)?;
    if let Some(directory) = path.parent() {
        std::fs::create_dir_all(directory).map_err(|source| auth::Error::Read {
            path: directory.to_owned(),
            source,
        })?;
    }
    let cache = Cache {
        ingested_at: now_unix()?,
        windows: windows.to_vec(),
    };
    let bytes = serde_json::to_vec(&cache).map_err(|_| Error::CacheEncode)?;
    std::fs::write(&path, bytes).map_err(|source| auth::Error::Read {
        path: path.clone(),
        source,
    })?;
    Ok(())
}

fn now_unix() -> Result<u64, Error> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|time| time.as_secs())
        .map_err(|_| Error::Clock)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::testing::TempDir;
    use serde_json::json;

    #[test]
    fn statusline_usage_round_trips_through_the_cache() {
        let root = TempDir::new("claude-statusline");
        let env = Env::isolated(root.path());
        let payload = json!({
            "session_id": "not-ours-to-keep",
            "model": {"id": "claude-opus-4"},
            "cost": {"total": 1.25},
            "rate_limits": {
                "five_hour": {"used_percentage": 23, "resets_at": 1796168094},
                "seven_day": {"used_percentage": 64, "resets_at": "1796740494"},
                "extra_usage": {"is_enabled": false}
            }
        });
        let windows = ingest_statusline(payload.to_string().as_bytes(), &env).unwrap();
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].window, Window::FiveHour);
        assert_eq!(windows[0].used_percent, 23.0);
        assert_eq!(windows[1].window, Window::Weekly);

        // The cache is exactly what the query path reads back.
        let cached = read_cache(&env).unwrap().unwrap();
        assert_eq!(cached.windows.len(), 2);
        assert_eq!(cached.windows[0], windows[0]);
        assert!(cached.ingested_at > 0);

        // Only the rate limits were kept.
        let raw = std::fs::read(cache_path(&env).unwrap()).unwrap();
        let raw = String::from_utf8(raw).unwrap();
        assert!(!raw.contains("session_id"));
        assert!(!raw.contains("opus"));
    }

    #[test]
    fn malformed_statuslines_are_rejected() {
        let root = TempDir::new("claude-statusline-bad");
        let env = Env::isolated(root.path());
        assert!(ingest_statusline(b"not json", &env).is_err());
        assert!(ingest_statusline(b"{}", &env).unwrap().is_empty());
        assert!(
            ingest_statusline(
                br#"{"rate_limits":{"five_hour":{"used_percentage":-5}}}"#,
                &env
            )
            .is_err()
        );
    }

    #[cfg(feature = "claude-oauth")]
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

    #[cfg(feature = "claude-oauth")]
    #[test]
    fn malformed_windows_are_rejected() {
        assert!(claude(serde_json::from_value(json!({"five_hour":{}})).unwrap()).is_err());
    }
}

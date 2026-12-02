//! The statusline usage cache: the credential-free Claude path.
//!
//! `vibecoderstats ingest claude` reads a Claude Code statusline payload,
//! keeps only its rate limits, and stores them under the user state
//! directory; queries read the cache back. The statusline only supplies
//! rate limits after Claude Code's own first API response, so the cache
//! lags by design — running the ingest from the statusline is what keeps
//! it fresh.

use super::window_from_key;
use crate::{
    auth::{self, Env},
    usage::{self, UsageWindow, UsageWindows},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

const CACHE_DIR: &str = "vibecoderstats";
const CACHE_FILE: &str = "claude.json";

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error(transparent)]
    CacheIo(#[from] auth::Error),
    #[error(transparent)]
    Usage(#[from] usage::Error),
    #[error("could not encode the usage cache")]
    CacheEncode,
    #[error("invalid Claude statusline payload")]
    Statusline,
    #[error("the system clock precedes the Unix epoch")]
    Clock,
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
/// reports.
pub fn ingest_statusline(bytes: &[u8], env: &Env) -> Result<UsageWindows, Error> {
    let payload: Statusline = serde_json::from_slice(bytes).map_err(|_| Error::Statusline)?;
    let mut result = UsageWindows::new();
    for (name, value) in payload.rate_limits {
        // Non-window entries (feature flags and the like) are skipped
        // before parsing, so the payload's shape can grow without breaking
        // ingestion.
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
    write_cache(env, &result)?;
    tracing::info!(windows = result.len(), "cached claude statusline usage");
    Ok(result)
}

/// The cached statusline usage, with the ingestion time for staleness
/// debugging.
#[derive(Serialize, Deserialize)]
pub(super) struct Cache {
    ingested_at: u64,
    windows: Vec<UsageWindow>,
}

impl Cache {
    pub(super) fn windows(&self) -> UsageWindows {
        self.windows.clone().into()
    }
}

fn cache_path(env: &Env) -> Result<PathBuf, Error> {
    let mut path = env.state()?.to_owned();
    path.push(CACHE_DIR);
    path.push(CACHE_FILE);
    Ok(path)
}

pub(super) fn read_cache(env: &Env) -> Result<Option<Cache>, Error> {
    Ok(auth::read_json(env, &cache_path(env)?)?)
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
    use crate::usage::Window;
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
}

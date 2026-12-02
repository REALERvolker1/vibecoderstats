//! Claude Code usage, two ways.
//!
//! The default, credential-free path reads the statusline cache built by
//! `vibecoderstats ingest claude` — data Claude Code itself chooses to
//! expose. The direct OAuth query lives in `oauth` and ships only behind
//! the `claude-oauth` cargo feature; when enabled it takes precedence,
//! with the cache as its fallback. This module owns exactly that order.

mod cache;
#[cfg(feature = "claude-oauth")]
mod oauth;

pub use cache::ingest_statusline;

use super::{Backend, Init};
use crate::usage::{UsageWindows, Window};

// Absence guidance depends on what this build can even attempt.
#[cfg(feature = "claude-oauth")]
const ABSENCE_GUIDANCE: &str = "Claude Code is not signed in and no statusline usage is cached; sign in with the Claude CLI, set CLAUDE_CODE_OAUTH_TOKEN, or add `vibecoderstats ingest claude` to your Claude Code statusline (see README)";
#[cfg(not(feature = "claude-oauth"))]
const ABSENCE_GUIDANCE: &str = "Claude Code statusline usage is not cached yet; add `vibecoderstats ingest claude` to your Claude Code statusline command (see README)";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Cache(#[from] cache::Error),
    #[cfg(feature = "claude-oauth")]
    #[error(transparent)]
    Oauth(#[from] oauth::Error),
}

pub struct Claude {
    cache: Option<cache::Cache>,
    #[cfg(feature = "claude-oauth")]
    oauth: Option<oauth::Session>,
}

impl Backend for Claude {
    type Error = Error;
    type InitArgs = Init;

    const ABSENT_MESSAGE: &str = ABSENCE_GUIDANCE;

    async fn init(init: Self::InitArgs) -> Result<Option<Self>, Self::Error> {
        // Without the OAuth feature, the cache is the only source.
        #[cfg(feature = "claude-oauth")]
        let oauth = oauth::Session::init(&init.env, &init.path, init.client).await?;
        let cache = cache::read_cache(&init.env)?;
        #[cfg(feature = "claude-oauth")]
        let present = cache.is_some() || oauth.is_some();
        #[cfg(not(feature = "claude-oauth"))]
        let present = cache.is_some();
        if !present {
            return Ok(None);
        }
        #[cfg(feature = "claude-oauth")]
        return Ok(Some(Self { cache, oauth }));
        #[cfg(not(feature = "claude-oauth"))]
        Ok(Some(Self { cache }))
    }

    async fn query_limits(&mut self) -> Result<UsageWindows, Self::Error> {
        // The live query wins when this build has it; the cache is the
        // fallback, and without the feature it is the whole story.
        #[cfg(feature = "claude-oauth")]
        if let Some(session) = self.oauth.as_ref() {
            match session.query().await {
                Ok(windows) => return Ok(windows),
                Err(error) => {
                    if self.cache.is_none() {
                        return Err(error.into());
                    }
                    tracing::warn!(error = %error, "claude oauth query failed; falling back to the statusline cache");
                }
            }
        }
        let Some(cache) = self.cache.as_ref() else {
            // Unreachable: init refuses to start with neither a session
            // nor a cache, and a failed live query already propagated
            // without one.
            unreachable!("init guarantees a query source")
        };
        Ok(cache.windows())
    }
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

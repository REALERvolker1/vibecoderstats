//! Centralized environment configuration.
//!
//! Every variable the tool honors is read here, once, with its documented
//! semantics: presence-only flags per <https://no-color.org>, and
//! parse-tolerated numbers that fall back to their defaults. `--help`'s
//! trailing section lists them; the CLI stays for arguments worth typing.

use std::{env, ffi::OsStr};

/// The environment configuration, snapshotted once at startup.
#[derive(Debug, Clone, Copy)]
pub struct Config {
    /// NO_COLOR: any nonempty value disables ANSI color in log output.
    pub no_color: bool,
    /// FORCE_COLOR: any nonempty value forces ANSI color in log output.
    pub force_color: bool,
    /// MAX_RESPONSE_BYTES: the payload cap for every bounded read.
    pub max_response_bytes: Option<usize>,
    /// TOKIO_WORKER_THREADS: honored verbatim; unset means derive from
    /// available parallelism. Only the multi-thread runtime reads it.
    #[cfg(feature = "rt-multi-thread")]
    pub worker_threads: Option<usize>,
    /// Whether RUST_LOG is present, for the debug-build filter check.
    pub rust_log: bool,
}

impl Config {
    /// Snapshot the process environment.
    pub fn from_process() -> Self {
        Self {
            no_color: present(env::var_os("NO_COLOR").as_deref()),
            force_color: present(env::var_os("FORCE_COLOR").as_deref()),
            // Unparseable values are tolerated: a broken shell profile must
            // not stop the tool, and the defaults are the safe bounds.
            max_response_bytes: env::var("MAX_RESPONSE_BYTES")
                .ok()
                .and_then(|value| value.parse().ok()),
            #[cfg(feature = "rt-multi-thread")]
            worker_threads: env::var("TOKIO_WORKER_THREADS")
                .ok()
                .and_then(|value| value.parse().ok()),
            rust_log: env::var_os("RUST_LOG").is_some(),
        }
    }
}

/// Presence-only semantics: any nonempty value counts, an empty one does
/// not (<https://no-color.org>).
fn present(value: Option<&OsStr>) -> bool {
    value.is_some_and(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presence_requires_a_nonempty_value() {
        assert!(present(Some(OsStr::new("anything"))));
        // The spec is presence, not truthiness: a value of "0" still counts.
        assert!(present(Some(OsStr::new("0"))));
        assert!(!present(Some(OsStr::new(""))));
        assert!(!present(None));
    }
}

//! One module per provider. Each owns its transport, its request and
//! response schemas, and its mapping onto the shared usage windows — all
//! behind the `Provider` interface the runtime uses. Provider-specific
//! credentials never leave their own corner of the tree: a Claude token
//! cannot reach the Ollama code, and vice versa.

pub mod anthropic;
pub mod ollama_cloud;
pub mod openai;
pub mod opencode;

use crate::{auth::Env, usage::UsageWindows};
use serde::de::DeserializeOwned;
use std::ffi::OsString;

/// Everything a backend needs to start: the shared HTTPS client, the
/// snapshotted credential environment, and `PATH` for optional CLI
/// discovery. Backends decide for themselves whether a CLI is needed at all
/// — an environment credential alone is enough to query.
#[derive(Clone)]
pub struct Init {
    pub client: reqwest::Client,
    pub env: Env,
    pub path: OsString,
}

/// Common provider interface, to be used by the runtime
pub trait Provider: Sized {
    type Error: std::error::Error;
    /// What a backend needs to start. Threading the whole context through
    /// `init` — paths, the shared client, the snapshot — keeps backends
    /// free of global state: anything they need is handed to them.
    type InitArgs;
    /// The guidance shown when `init` reports absence. Absence means there
    /// is nothing to authenticate with: CLI missing, signed out, or no
    /// statusline cache. It is skipped, not failed.
    const ABSENT_MESSAGE: &'static str;
    /// Starts provider-specific stuff. `Ok(None)` means absent; every other
    /// error is a real failure and fails the run.
    fn init(params: Self::InitArgs) -> impl Future<Output = Result<Option<Self>, Self::Error>>;
    /// Runs the limit query
    fn query_limits(&mut self) -> impl Future<Output = Result<UsageWindows, Self::Error>>;
    /// Called before the provider is dropped, to allow time to gracefully
    /// exit, deauth, etc. This cannot live in `Drop`: async code cannot run
    /// there, and spawning a task during unwinding would be irresponsible.
    /// Backends with graceful-exit needs override it; the no-op is the
    /// default.
    fn close(&mut self) -> impl Future<Output = Result<(), Self::Error>> {
        core::future::ready(Ok(()))
    }
}

/// A usage-JSON GET with credentials kept out of every error: request
/// failures are generic, HTTP failures carry only status-derived advice,
/// and response bodies are never surfaced.
#[derive(Debug, thiserror::Error)]
pub enum HttpError {
    #[error("HTTPS request failed (network, TLS, or timeout)")]
    Request(#[source] reqwest::Error),
    #[error("the usage response ({resp_partial_size}) exceeds {max_size} bytes")]
    Oversized {
        resp_partial_size: usize,
        max_size: usize,
    },
    #[error("usage endpoint returned invalid or unexpected JSON")]
    Body(#[source] serde_json::Error),
    #[error("usage request returned HTTP {status}{advice}")]
    Status {
        status: reqwest::StatusCode,
        advice: Advice,
    },
}

/// Status-derived hints. Response bodies stay out of errors: they can
/// contain account details or reflected credentials.
#[derive(Debug)]
pub(crate) enum Advice {
    None,
    MissingCredentials,
    NoSubscription,
    RateLimited,
}

impl std::fmt::Display for Advice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::None => "",
            Self::MissingCredentials => {
                "; credentials are missing or expired; sign in again or update the environment credential"
            }
            Self::NoSubscription => "; access denied or no subscription for this account/workspace",
            Self::RateLimited => "; usage endpoint rate limited; retry later",
        })
    }
}

impl From<reqwest::StatusCode> for Advice {
    fn from(status: reqwest::StatusCode) -> Self {
        match status.as_u16() {
            401 => Self::MissingCredentials,
            403 => Self::NoSubscription,
            429 => Self::RateLimited,
            _ => Self::None,
        }
    }
}

/// Send a usage request and parse its JSON body, bounded and sanitized.
pub(crate) async fn get_json<T: DeserializeOwned>(
    request: reqwest::RequestBuilder,
    max_response_bytes: usize,
) -> Result<T, HttpError> {
    let mut response = request.send().await.map_err(HttpError::Request)?;
    let status = response.status();
    if !status.is_success() {
        tracing::debug!(?status, "usage request rejected");
        return Err(HttpError::Status {
            status,
            advice: status.into(),
        });
    }
    // Start from the announced size, capped, so normal responses are read
    // into a right-sized buffer.
    let capacity = response
        .content_length()
        .unwrap_or(0)
        .min(max_response_bytes as u64) as usize;
    let mut body = Vec::with_capacity(capacity);
    while let Some(chunk) = response.chunk().await.map_err(HttpError::Request)? {
        let resp_partial_size = body.len() + chunk.len();
        if resp_partial_size > max_response_bytes {
            return Err(HttpError::Oversized {
                max_size: max_response_bytes,
                resp_partial_size,
            });
        }
        body.extend_from_slice(&chunk);
    }
    tracing::debug!(?status, bytes = body.len(), "usage response");
    serde_json::from_slice(&body).map_err(HttpError::Body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};

    /// Serve one raw HTTP response on a throwaway local port; the tool only
    /// ever talks HTTPS in production, but any client will do for asserting
    /// error hygiene.
    fn serve_once(response: &'static str) -> std::net::SocketAddr {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(&mut socket);
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap() > 0 {
                if line == "\r\n" {
                    break;
                }
                line.clear();
            }
            socket.write_all(response.as_bytes()).unwrap();
        });
        address
    }

    #[tokio::test(flavor = "current_thread")]
    async fn http_errors_do_not_echo_credentials_or_response_bodies() {
        let address = serve_once(
            "HTTP/1.1 401 Unauthorized\r\nContent-Length: 16\r\nConnection: close\r\n\r\nsensitive-detail",
        );
        let error = get_json::<serde_json::Value>(
            reqwest::Client::new()
                .get(format!("http://{address}"))
                .bearer_auth("secret-token"),
            1024 * 1024,
        )
        .await
        .unwrap_err();
        let message = error.to_string();
        assert!(message.contains("401"));
        assert!(message.contains("sign in again"));
        assert!(!message.contains("sensitive-detail"));
        assert!(!message.contains("secret-token"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn successful_responses_are_parsed() {
        let address = serve_once(
            "HTTP/1.1 200 OK\r\nContent-Length: 13\r\nConnection: close\r\n\r\n{\"value\":42}\n",
        );
        let body: serde_json::Value = get_json(
            reqwest::Client::new().get(format!("http://{address}")),
            1024 * 1024,
        )
        .await
        .unwrap();
        assert_eq!(body["value"], 42);
    }
}

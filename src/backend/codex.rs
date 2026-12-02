//! Codex usage, preferring the officially supported Codex App Server
//! (newline-delimited JSON-RPC over its stdio) so that Codex refreshes its
//! own tokens and this tool never needs to read them. The direct HTTP
//! request with Codex's saved token stays as a fallback for installations
//! without the app server.

use super::{Backend, HttpError, Init, get_json};
use crate::{
    auth::{self, codex::Credentials},
    usage::{self, Reset, UsageWindows, Window},
};
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use std::{ffi::OsStr, time::Duration};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout},
};

const USAGE_URL: &str = "https://chatgpt.com/backend-api/wham/usage";
/// The whole app-server exchange is local IPC; anything slower is broken.
const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(15);
/// Grace period for the app-server to exit on stdin close before the
/// kill-on-drop backstop takes over.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(3);

pub struct Codex {
    client: reqwest::Client,
    max_response_bytes: usize,
    credentials: Option<Credentials>,
    app_server: Option<AppServer>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Auth(#[from] auth::Error),
    #[error(transparent)]
    Http(#[from] HttpError),
    #[error(transparent)]
    Usage(#[from] usage::Error),
    #[error("codex app-server: {0}")]
    AppServer(#[from] AppServerError),
}

#[derive(Debug, thiserror::Error)]
pub enum AppServerError {
    #[error("timed out")]
    Timeout,
    #[error("connection closed unexpectedly")]
    Closed,
    #[error("malformed response")]
    Malformed,
    #[error("oversized response")]
    Oversized,
    #[error("initialization rejected")]
    Initialize,
    #[error("request rejected")]
    Request,
    #[error("unexpected rate limit shape")]
    Limits,
}

impl Backend for Codex {
    type Error = Error;
    type InitArgs = Init;

    const ABSENT_MESSAGE: &str = "Codex is not installed or signed out; sign in with the Codex CLI or set CODEX_ACCESS_TOKEN";

    async fn init(init: Self::InitArgs) -> Result<Option<Self>, Self::Error> {
        // The HTTP fallback runs on saved credentials alone; the app-server
        // needs the CLI. Either is enough.
        let credentials = auth::codex::load(&init.env)?;
        let app_server = AppServer::spawn(&init.env, &init.path).await;
        if credentials.is_none() && app_server.is_none() {
            return Ok(None);
        }
        if app_server.is_some() {
            tracing::debug!("codex app-server available");
        }
        Ok(Some(Self {
            client: init.client,
            max_response_bytes: init.env.max_response_bytes(),
            credentials,
            app_server,
        }))
    }

    async fn query_limits(&mut self) -> Result<UsageWindows, Self::Error> {
        // The app-server is the supported interface: Codex owns its
        // credential refresh and we never touch the token. The HTTP
        // endpoint remains the fallback for Codex versions without it.
        if let Some(app_server) = self.app_server.as_mut() {
            match app_server.rate_limits().await {
                Ok(windows) => return Ok(windows),
                Err(error) => {
                    if self.credentials.is_none() {
                        return Err(error);
                    }
                    tracing::warn!(error = %error, "app-server query failed; falling back to the HTTP usage endpoint");
                }
            }
        }
        let Some(credentials) = self.credentials.as_ref() else {
            // Unreachable: init refuses to start with neither an
            // app-server nor credentials, and the app-server failure above
            // already propagated without them.
            unreachable!("init guarantees a query source")
        };
        // The one place the Codex token is exposed: building the request.
        let mut request = self
            .client
            .get(USAGE_URL)
            .bearer_auth(credentials.token.expose_secret());
        if let Some(account) = &credentials.account {
            request = request.header("chatgpt-account-id", account);
        }
        codex(get_json(request, self.max_response_bytes).await?)
    }

    async fn close(&mut self) -> Result<(), Self::Error> {
        if let Some(app_server) = self.app_server.as_mut() {
            app_server.shutdown().await;
        }
        // The HTTP fallback holds nothing to shut down.
        Ok(())
    }
}

/// A running `codex app-server` child with its stdio attached.
struct AppServer {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    max_response_bytes: usize,
}

impl AppServer {
    /// Spawn the app-server with the same sanitized environment as every
    /// other credential subprocess. A spawn failure is not an error: the
    /// HTTP fallback (or absence) covers it.
    async fn spawn(env: &auth::Env, path: &OsStr) -> Option<Self> {
        let executable = auth::find_executable("codex", path)?;
        // The app-server is a credential-adjacent subprocess like any
        // other: the same sanitized environment, with only its long-lived
        // stdio plumbing owned here.
        let mut command =
            auth::sanitized_command(&executable, &["app-server"], env, path, "CODEX_");
        command
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        match command.spawn() {
            Ok(mut child) => Some(Self {
                stdin: child.stdin.take(),
                stdout: BufReader::new(child.stdout.take()?),
                max_response_bytes: env.max_response_bytes(),
                child,
            }),
            Err(error) => {
                tracing::debug!(error = %error, "could not start codex app-server");
                None
            }
        }
    }

    /// The whole exchange: initialize, confirm, then read the rate limits.
    async fn rate_limits(&mut self) -> Result<UsageWindows, Error> {
        let exchange = async {
            write_message(
                self.stdin(),
                Rpc::new(
                    "initialize",
                    Some(serde_json::json!({
                        "clientInfo": {
                            "name": env!("CARGO_PKG_NAME"),
                            "version": env!("CARGO_PKG_VERSION"),
                        }
                    })),
                )
                .line(),
            )
            .await?;
            self.wait_response(0).await?;
            // The initialized notification and the rate-limit request.
            write_message(self.stdin(), r#"{"method":"initialized"}"#).await?;
            write_message(
                self.stdin(),
                Rpc::new("account/rateLimits/read", None).line(),
            )
            .await?;
            let response = self.wait_response(1).await?;
            app_limits(rate_limits_payload(&response)?)
        };
        tokio::time::timeout(EXCHANGE_TIMEOUT, exchange)
            .await
            .map_err(|_| AppServerError::Timeout)?
    }

    fn stdin(&mut self) -> &mut ChildStdin {
        self.stdin.as_mut().expect("stdin held until shutdown")
    }

    /// Read lines until the response with `id` arrives, skipping the
    /// server's notifications and logs. JSON-RPC errors become protocol
    /// errors; payloads stay unparsed until the caller knows their shape.
    async fn wait_response(&mut self, id: u64) -> Result<serde_json::Value, AppServerError> {
        let mut message = Vec::new();
        loop {
            if !read_message(&mut self.stdout, &mut message, self.max_response_bytes).await? {
                return Err(AppServerError::Closed);
            }
            let value: serde_json::Value =
                serde_json::from_slice(&message).map_err(|_| AppServerError::Malformed)?;
            if value.get("id").and_then(serde_json::Value::as_u64) != Some(id) {
                continue;
            }
            if value.get("error").is_some() {
                return Err(match id {
                    0 => AppServerError::Initialize,
                    _ => AppServerError::Request,
                });
            }
            return Ok(value);
        }
    }

    /// Closing stdin is the documented way to ask the app-server to exit;
    /// kill-on-drop remains the backstop.
    async fn shutdown(&mut self) {
        drop(self.stdin.take());
        if tokio::time::timeout(SHUTDOWN_TIMEOUT, self.child.wait())
            .await
            .is_err()
        {
            tracing::debug!("codex app-server did not exit in time; killing");
            let _ = self.child.start_kill();
        }
    }
}

/// One JSON-RPC message. Notifications omit the id.
struct Rpc {
    line: String,
}

impl Rpc {
    fn new(method: &str, params: Option<serde_json::Value>) -> Self {
        #[derive(Serialize)]
        struct Wire<'a> {
            method: &'a str,
            id: u64,
            #[serde(skip_serializing_if = "Option::is_none")]
            params: Option<serde_json::Value>,
        }
        // Request ids only need to be unique within this short exchange.
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let line = serde_json::to_string(&Wire { method, id, params }).expect("serializable rpc");
        Self { line }
    }

    fn line(&self) -> &str {
        &self.line
    }
}

async fn write_message(stdin: &mut ChildStdin, message: &str) -> Result<(), AppServerError> {
    stdin
        .write_all(message.as_bytes())
        .await
        .map_err(|_| AppServerError::Closed)?;
    stdin
        .write_all(b"\n")
        .await
        .map_err(|_| AppServerError::Closed)?;
    stdin.flush().await.map_err(|_| AppServerError::Closed)
}

/// Read one newline-delimited message into `message`, bounded so a broken
/// server cannot stream us an unbounded line. `Ok(false)` on EOF.
async fn read_message(
    reader: &mut (impl AsyncBufRead + Unpin),
    message: &mut Vec<u8>,
    max_bytes: usize,
) -> Result<bool, AppServerError> {
    message.clear();
    loop {
        let available = reader
            .fill_buf()
            .await
            .map_err(|_| AppServerError::Closed)?;
        if available.is_empty() {
            return Ok(false);
        }
        match available.iter().position(|byte| *byte == b'\n') {
            Some(index) => {
                message.extend_from_slice(&available[..index]);
                if message.len() > max_bytes {
                    return Err(AppServerError::Oversized);
                }
                let used = index + 1;
                reader.consume(used);
                message.pop_if(|byte| *byte == b'\r');
                return Ok(true);
            }
            None => {
                let used = available.len();
                message.extend_from_slice(available);
                reader.consume(used);
                if message.len() > max_bytes {
                    return Err(AppServerError::Oversized);
                }
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AppRateLimits {
    #[serde(default)]
    limit_id: Option<String>,
    primary: Option<AppLimit>,
    secondary: Option<AppLimit>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AppLimit {
    used_percent: f64,
    window_duration_mins: u64,
    resets_at: Option<u64>,
}

/// The response envelope's rate-limits payload.
fn rate_limits_payload(response: &serde_json::Value) -> Result<AppRateLimits, AppServerError> {
    let payload = response
        .get("result")
        .and_then(|result| result.get("rateLimits"))
        .cloned()
        .ok_or(AppServerError::Limits)?;
    serde_json::from_value(payload).map_err(|_| AppServerError::Limits)
}

/// Classify windows by their duration in minutes, not by their
/// primary/secondary position.
fn window_from_minutes(mins: u64) -> Option<Window> {
    match mins {
        300 => Some(Window::FiveHour),
        10_080 => Some(Window::Weekly),
        40_320..=44_640 => Some(Window::Monthly),
        _ => None,
    }
}

fn app_limits(payload: AppRateLimits) -> Result<UsageWindows, Error> {
    let mut result = UsageWindows::new();
    // The app-server reports the account's own limits; limitId names it.
    let name = payload.limit_id.unwrap_or_else(|| "account".into());
    for value in [payload.primary, payload.secondary].into_iter().flatten() {
        if let Some(window) = window_from_minutes(value.window_duration_mins) {
            result.push(usage::meter(
                window,
                name.clone(),
                value.used_percent,
                value.resets_at.map(Reset::UnixSeconds),
            )?);
        }
    }
    Ok(result)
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

/// Classify HTTP windows by their duration in seconds, not by their
/// primary/secondary position: the account limit and model-specific limits
/// put whichever window they like in either slot.
fn window_from_seconds(seconds: u64) -> Option<Window> {
    match seconds {
        18_000 => Some(Window::FiveHour),
        604_800 => Some(Window::Weekly),
        2_419_200..=2_678_400 => Some(Window::Monthly),
        _ => None,
    }
}

fn codex(payload: CodexUsage) -> Result<UsageWindows, Error> {
    let mut result = UsageWindows::new();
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
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::io::duplex;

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
    fn app_server_limits_map_by_minutes() {
        let payload = rate_limits_payload(&json!({
            "id": 1,
            "result": {"rateLimits": {
                "limitId": "codex",
                "primary": {"usedPercent": 100, "windowDurationMins": 300, "resetsAt": 1796168094},
                "secondary": {"usedPercent": 16, "windowDurationMins": 10080, "resetsAt": 1796740494}
            }}
        }))
        .unwrap();
        let windows = app_limits(payload).unwrap();
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].window, Window::FiveHour);
        assert_eq!(windows[0].name, "codex");
        assert_eq!(windows[1].window, Window::Weekly);
        assert!(rate_limits_payload(&json!({"id": 1, "result": {}})).is_err());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn message_reads_split_on_newlines_and_are_bounded() {
        let (mut server, client) = duplex(64);
        server
            .write_all(b"{\"a\":1}\r\n{\"b\":2}\n{\"c\":3}")
            .await
            .unwrap();
        let mut reader = BufReader::new(client);
        let mut message = Vec::new();
        let cap = 1024;
        assert!(read_message(&mut reader, &mut message, cap).await.unwrap());
        assert_eq!(message, br#"{"a":1}"#);
        assert!(read_message(&mut reader, &mut message, cap).await.unwrap());
        assert_eq!(message, br#"{"b":2}"#);
        // The trailing fragment has no newline; only the writer closing ends
        // it, and the partial bytes are discarded rather than surfaced as a
        // message.
        drop(server);
        assert!(!read_message(&mut reader, &mut message, cap).await.unwrap());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn oversized_messages_are_rejected() {
        let (mut server, client) = duplex(64);
        // Non-newline bytes past the cap must be rejected without being
        // buffered whole. The writer is its own task because the duplex is
        // far smaller than the stream, so writing and reading interleave.
        let writer = tokio::spawn(async move {
            let filler = [b'x'; 128];
            server.write_all(&filler).await.unwrap();
        });
        let mut reader = BufReader::new(client);
        let mut message = Vec::new();
        assert!(matches!(
            read_message(&mut reader, &mut message, 64)
                .await
                .unwrap_err(),
            AppServerError::Oversized
        ));
        writer.abort();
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

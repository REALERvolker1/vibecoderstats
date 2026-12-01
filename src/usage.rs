use crate::auth::{self, Credentials};
use clap::ValueEnum;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{collections::BTreeMap, fmt};

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Window {
    #[value(alias = "5hr", alias = "5h")]
    FiveHour,
    Weekly,
    Monthly,
}

impl Window {
    pub const ALL: [Self; 3] = [Self::FiveHour, Self::Weekly, Self::Monthly];
    pub fn label(self) -> &'static str {
        match self {
            Self::FiveHour => "5hr",
            Self::Weekly => "weekly",
            Self::Monthly => "monthly",
        }
    }
    fn from_seconds(seconds: u64) -> Option<Self> {
        match seconds {
            18_000 => Some(Self::FiveHour),
            604_800 => Some(Self::Weekly),
            2_419_200..=2_678_400 => Some(Self::Monthly),
            _ => None,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Reset {
    UnixSeconds(u64),
    Timestamp(String),
}
impl fmt::Display for Reset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnixSeconds(t) => write!(f, "{t}"),
            Self::Timestamp(t) => f.write_str(t),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct UsageWindow {
    pub window: Window,
    pub name: String,
    pub used_percent: f64,
    pub resets_at: Option<Reset>,
}

fn meter(
    window: Window,
    name: String,
    used_percent: f64,
    resets_at: Option<Reset>,
) -> Result<UsageWindow, String> {
    if !used_percent.is_finite() || used_percent < 0.0 {
        return Err("Provider returned invalid usage percentage".into());
    }
    Ok(UsageWindow {
        window,
        name,
        used_percent,
        resets_at,
    })
}

async fn get<T: DeserializeOwned>(request: reqwest::RequestBuilder) -> Result<T, String> {
    let response = request
        .send()
        .await
        .map_err(|_| "HTTPS request failed (network, TLS, or timeout)".to_owned())?;
    let status = response.status();
    if !status.is_success() {
        let advice = match status.as_u16() {
            401 => {
                "; credentials are missing or expired; sign in again or update the environment credential"
            }
            403 => "; access denied or no subscription for this account/workspace",
            429 => "; usage endpoint rate limited; retry later",
            _ => "",
        };
        // Never include response bodies: they can contain account details or reflected credentials.
        return Err(format!("Usage request returned HTTP {status}{advice}"));
    }
    response
        .json()
        .await
        .map_err(|_| "Usage endpoint returned invalid or unexpected JSON".into())
}

pub async fn fetch(
    client: &reqwest::Client,
    credentials: &Credentials,
) -> Result<Vec<UsageWindow>, String> {
    match credentials {
        Credentials::Codex { token, account } => {
            let mut request = client
                .get("https://chatgpt.com/backend-api/wham/usage")
                .bearer_auth(token);
            if let Some(account) = account {
                request = request.header("chatgpt-account-id", account);
            }
            codex(get(request).await?)
        }
        Credentials::Claude(token) => claude(
            get(client
                .get("https://api.anthropic.com/api/oauth/usage")
                .bearer_auth(token)
                .header("anthropic-beta", "oauth-2025-04-20"))
            .await?,
        ),
        Credentials::Opencode { token, org } => {
            let mut request = client
                .get("https://opencode.ai/zen/go/v1/usage")
                .bearer_auth(token);
            if let Some(org) = org {
                request = request.header("x-opencode-org-id", org);
            }
            opencode(get(request).await?)
        }
        Credentials::OllamaToken(token) => ollama(
            get(client
                .get("https://ollama.com/api/balance")
                .bearer_auth(token))
            .await?,
        ),
        Credentials::OllamaKey(key) => {
            let (uri, authorization) = auth::ollama_authorization(key, auth::timestamp()?)?;
            ollama(
                get(client
                    .get(format!("https://ollama.com{uri}"))
                    .header("Authorization", authorization))
                .await?,
            )
        }
    }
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

fn codex(payload: CodexUsage) -> Result<Vec<UsageWindow>, String> {
    let mut limits = vec![("account".to_owned(), payload.rate_limit)];
    for additional in payload.additional_rate_limits.into_iter().flatten() {
        let additional = match additional {
            AdditionalLimit::Direct(v) | AdditionalLimit::Wrapped { details: v } => v,
        };
        limits.push((additional.limit_name, additional.rate_limit));
    }
    let mut result = Vec::new();
    for (name, limits) in limits {
        if let Some(limits) = limits {
            for value in [limits.primary_window, limits.secondary_window]
                .into_iter()
                .flatten()
            {
                if let Some(window) = Window::from_seconds(value.limit_window_seconds) {
                    result.push(meter(
                        window,
                        name.clone(),
                        value.used_percent,
                        value.reset_at.map(Reset::UnixSeconds),
                    )?);
                }
            }
        }
    }
    Ok(result)
}

#[derive(Deserialize)]
struct ClaudeMeter {
    utilization: f64,
    resets_at: Option<String>,
}
fn claude(payload: BTreeMap<String, serde_json::Value>) -> Result<Vec<UsageWindow>, String> {
    let mut result = Vec::new();
    for (name, value) in payload {
        let window = match name.as_str() {
            "five_hour" => Window::FiveHour,
            "seven_day" => Window::Weekly,
            "monthly" | "thirty_day" => Window::Monthly,
            name if name.starts_with("seven_day_") => Window::Weekly,
            _ => continue,
        };
        if value.is_null() {
            continue;
        }
        let value: ClaudeMeter =
            serde_json::from_value(value).map_err(|_| "Invalid Claude usage window".to_owned())?;
        result.push(meter(
            window,
            name,
            value.utilization,
            value.resets_at.map(Reset::Timestamp),
        )?);
    }
    Ok(result)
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
    percent: f64,
    #[serde(rename = "resetsAt")]
    resets_at: Option<String>,
}
fn opencode(payload: OpenUsage) -> Result<Vec<UsageWindow>, String> {
    [
        (Window::FiveHour, payload.usage.rolling),
        (Window::Weekly, payload.usage.weekly),
        (Window::Monthly, payload.usage.monthly),
    ]
    .into_iter()
    .filter_map(|(window, value)| {
        value.map(|v| {
            meter(
                window,
                "Go".into(),
                v.percent,
                v.resets_at.map(Reset::Timestamp),
            )
        })
    })
    .collect()
}

#[derive(Deserialize)]
struct OllamaBalance {
    included: Included,
}
#[derive(Deserialize)]
#[serde(untagged)]
enum Included {
    Credits {
        balance_usd: f64,
        allowance_usd: f64,
        period: Period,
    },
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
fn ollama(payload: OllamaBalance) -> Result<Vec<UsageWindow>, String> {
    match payload.included {
        Included::Credits {
            balance_usd,
            allowance_usd,
            period,
        } => {
            if !balance_usd.is_finite() || !allowance_usd.is_finite() || allowance_usd < 0.0 {
                return Err("Ollama returned invalid credit balances".into());
            }
            if allowance_usd == 0.0 {
                return Ok(vec![]);
            }
            Ok(vec![meter(
                Window::Monthly,
                "included credits".into(),
                ((allowance_usd - balance_usd) / allowance_usd * 100.0).max(0.0),
                Some(Reset::Timestamp(period.until)),
            )?])
        }
        Included::Legacy { session, weekly } => {
            [(Window::FiveHour, session), (Window::Weekly, weekly)]
                .into_iter()
                .map(|(window, value)| {
                    if !(0.0..=100.0).contains(&value.remaining_percent) {
                        return Err("Ollama returned invalid remaining percentage".into());
                    }
                    meter(
                        window,
                        "cloud".into(),
                        100.0 - value.remaining_percent,
                        Some(Reset::Timestamp(value.resets_at)),
                    )
                })
                .collect()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test(flavor = "current_thread")]
    async fn http_auth_errors_do_not_echo_credentials_or_response_bodies() {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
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
            socket.write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 16\r\nConnection: close\r\n\r\nsensitive-detail").unwrap();
        });
        let error = get::<serde_json::Value>(
            reqwest::Client::new()
                .get(format!("http://{address}"))
                .bearer_auth("secret-token"),
        )
        .await
        .unwrap_err();
        server.join().unwrap();
        assert!(error.contains("401"));
        assert!(!error.contains("sensitive-detail"));
        assert!(!error.contains("secret-token"));
    }

    #[test]
    fn codex_classifies_by_duration_not_primary_secondary_position() {
        let windows = codex(serde_json::from_value(json!({"rate_limit": {
            "primary_window": {"used_percent": 12, "limit_window_seconds": 604800, "reset_at": 123},
            "secondary_window": null
        }, "additional_rate_limits": [{"limit_name":"model","rate_limit": {
            "primary_window": {"used_percent": 0, "limit_window_seconds":18000,"reset_at":123}, "secondary_window":null
        }}]})).unwrap()).unwrap();
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].window, Window::Weekly);
        assert_eq!(windows[1].window, Window::FiveHour);
        assert!(!windows.iter().any(|w| w.window == Window::Monthly));
    }

    #[test]
    fn claude_keeps_zero_and_model_windows_ignores_null_and_extra_spend() {
        let windows = claude(serde_json::from_value(json!({"five_hour":{"utilization":0,"resets_at":null},
            "seven_day":null, "seven_day_sonnet":{"utilization":40,"resets_at":"2026-11-02T00:00:00Z"},
            "extra_usage":{"is_enabled":false}})).unwrap()).unwrap();
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].used_percent, 0.0);
        assert_eq!(windows[1].window, Window::Weekly);
    }

    #[test]
    fn opencode_percent_is_already_a_percentage() {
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

    #[test]
    fn ollama_reports_monthly_credits_or_legacy_remaining_limits() {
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

    #[test]
    fn malformed_and_negative_usage_is_rejected() {
        assert!(meter(Window::FiveHour, "test".into(), -1.0, None).is_err());
        assert!(meter(Window::FiveHour, "test".into(), f64::NAN, None).is_err());
        assert!(
            serde_json::from_value::<CodexUsage>(
                json!({"rate_limit":{"primary_window":{"used_percent":"bad"}}})
            )
            .is_err()
        );
        assert!(claude(serde_json::from_value(json!({"five_hour":{}})).unwrap()).is_err());
    }
}

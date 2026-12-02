//! Provider selection and report assembly, over the backend interface.

use crate::{
    backend,
    usage::{UsageWindows, Window},
};
use clap::ValueEnum;
use serde::Serialize;
use smallvec::SmallVec;
use std::error::Error as StdError;

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Provider {
    Codex,
    #[value(alias = "claude-code")]
    Claude,
    Opencode,
    #[value(alias = "ollama-cloud")]
    Ollama,
}

impl Provider {
    /// The CLI value name doubles as the executable name and the display
    /// label. Derived from the clap metadata so identity has one source of
    /// truth. Clap hands back an owned `PossibleValue`, so the name comes
    /// back owned too.
    pub fn name(self) -> String {
        self.to_possible_value()
            .expect("no provider variant is hidden")
            .get_name()
            .to_owned()
    }
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Ok,
    /// Nothing to authenticate with: the CLI is missing, or installed but
    /// signed out. Skipped without failing the run.
    Absent,
    /// Queried fine, but the account exposes none of the requested windows.
    Unavailable,
    Error,
}

#[derive(Serialize)]
pub struct Report {
    pub provider: Provider,
    pub status: Status,
    pub windows: UsageWindows,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Query every selected provider concurrently, keeping selection order.
/// One provider's failure does not prevent the others from returning
/// results.
pub async fn query_all(
    init: backend::Init,
    providers: &[Provider],
    windows: &[Window],
) -> SmallVec<[Report; 4]> {
    // Spawn every provider before awaiting any: all queries run concurrently,
    // and collecting the handles in order keeps the report order stable.
    // (tokio::join is fixed-arity; per-task spawning also isolates panics.)
    let tasks: Vec<_> = providers
        .iter()
        .map(|&provider| {
            let init = init.clone();
            // At most one entry per known window: stays inline.
            let windows = SmallVec::<[Window; 4]>::from_slice(windows);
            tokio::spawn(async move { query(init, provider, &windows).await })
        })
        .collect();
    let mut reports = SmallVec::with_capacity(tasks.len());
    for (provider, task) in providers.iter().copied().zip(tasks) {
        // A panicked task is reported generically: panic payloads can contain
        // credentials, and the sanitized panic hook installed in main keeps
        // them out of the log as well.
        reports.push(task.await.unwrap_or_else(|_| Report {
            provider,
            status: Status::Error,
            windows: UsageWindows::new(),
            message: Some("Provider query task failed".into()),
        }));
    }
    reports
}

async fn query(init: backend::Init, provider: Provider, windows: &[Window]) -> Report {
    match provider {
        Provider::Codex => run::<backend::openai::Codex>(provider, init, windows).await,
        Provider::Claude => run::<backend::anthropic::Claude>(provider, init, windows).await,
        Provider::Opencode => run::<backend::opencode::Opencode>(provider, init, windows).await,
        Provider::Ollama => {
            run::<backend::ollama_cloud::OllamaCloud>(provider, init, windows).await
        }
    }
}

/// Assemble one report from any backend: the only place failure statuses
/// are classified.
async fn run<B>(provider: Provider, init: backend::Init, windows: &[Window]) -> Report
where
    B: backend::Provider<InitArgs = backend::Init>,
{
    tracing::info!(provider = provider.name(), "querying provider");
    let mut report = Report {
        provider,
        status: Status::Ok,
        windows: UsageWindows::new(),
        message: None,
    };
    let mut backend = match B::init(init).await {
        Ok(backend) => backend,
        Err(error) => return init_failure(provider, &error, B::is_absent(&error)),
    };
    match backend.query_limits().await {
        Ok(found) => {
            // At most one row per requested window: stays inline.
            report.windows = found
                .into_iter()
                .filter(|found| windows.contains(&found.window))
                .collect();
            if report.windows.is_empty() {
                report.status = Status::Unavailable;
                report.message =
                    Some("The account exposes none of the requested usage windows".into());
            }
        }
        Err(error) => {
            tracing::warn!(provider = provider.name(), error = %error, "provider query failed");
            report.status = Status::Error;
            report.message = Some(error.to_string());
        }
    }
    // Best effort: a failed close never spoils a finished query.
    if let Err(error) = backend.close().await {
        tracing::warn!(provider = provider.name(), error = %error, "provider close failed");
    }
    report
}

fn init_failure(provider: Provider, error: &impl StdError, absent: bool) -> Report {
    // Absence is expected on machines that simply do not use a provider;
    // anything else is a real failure worth flagging.
    if absent {
        tracing::info!(provider = provider.name(), "provider absent");
    } else {
        tracing::warn!(provider = provider.name(), error = %error, "provider init failed");
    }
    Report {
        provider,
        status: if absent {
            Status::Absent
        } else {
            Status::Error
        },
        windows: UsageWindows::new(),
        message: Some(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{Env, testing::TempDir};
    use std::ffi::OsString;

    #[tokio::test(flavor = "current_thread")]
    async fn batch_preserves_order_and_reports_absent_providers() {
        // An isolated environment with no credentials: every provider is
        // absent, and no network is touched.
        let root = TempDir::new("provider-batch");
        let init = backend::Init {
            client: reqwest::Client::new(),
            env: Env::isolated(root.path()),
            path: OsString::from("/nonexistent/vibecoderstats-test"),
        };
        let providers = [Provider::Ollama, Provider::Codex, Provider::Claude];
        let reports = query_all(init, &providers, Window::value_variants()).await;
        assert_eq!(reports.len(), providers.len());
        for (report, provider) in reports.iter().zip(providers) {
            assert_eq!(report.provider, provider);
            assert!(matches!(report.status, Status::Absent));
            assert!(report.windows.is_empty());
            assert!(report.message.is_some());
        }
        let json = serde_json::to_value(&reports).unwrap();
        assert_eq!(json[0]["provider"], "ollama");
        assert_eq!(json[0]["status"], "absent");
        assert_eq!(json[0]["windows"], serde_json::json!([]));
    }
}

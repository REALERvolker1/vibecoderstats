//! Provider selection and report assembly, over the backend interface.

use crate::{
    backend,
    usage::{UsageWindows, Window},
};
use clap::ValueEnum;
use serde::Serialize;
use smallvec::SmallVec;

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
    runtime: &tokio::runtime::Handle,
) -> SmallVec<[Report; 4]> {
    // Spawn every provider before awaiting any: all queries run concurrently,
    // and collecting the handles in order keeps the report order stable.
    // (tokio::join is fixed-arity; per-task spawning also isolates panics.)
    let tasks: SmallVec<[_; 4]> = providers
        .iter()
        .map(|&provider| {
            let init = init.clone();
            // At most one entry per known window: stays inline.
            let windows = SmallVec::<[Window; 4]>::from_slice(windows);
            runtime.spawn(async move { query(init, provider, &windows).await })
        })
        .collect();
    let mut reports = SmallVec::with_capacity(tasks.len());
    for (provider, task) in providers.iter().copied().zip(tasks) {
        // A task that died without producing a report.
        reports.push(task.await.unwrap_or_else(|_| task_failure_report(provider)));
    }
    reports
}

/// A task that died without producing a report. Panic payloads can
/// contain credentials, so the report is generic by construction.
fn task_failure_report(provider: Provider) -> Report {
    Report {
        provider,
        status: Status::Error,
        windows: UsageWindows::new(),
        message: Some("Provider query task failed".into()),
    }
}

async fn query(init: backend::Init, provider: Provider, windows: &[Window]) -> Report {
    match provider {
        Provider::Codex => run::<backend::codex::Codex>(provider, init, windows).await,
        Provider::Claude => run::<backend::claude::Claude>(provider, init, windows).await,
        Provider::Opencode => run::<backend::opencode::Opencode>(provider, init, windows).await,
        Provider::Ollama => run::<backend::ollama::OllamaCloud>(provider, init, windows).await,
    }
}

/// Assemble one report from any backend: the only place failure statuses
/// are classified.
async fn run<B>(provider: Provider, init: backend::Init, windows: &[Window]) -> Report
where
    B: backend::Backend<InitArgs = backend::Init>,
{
    tracing::info!(provider = provider.name(), "querying provider");
    let mut report = Report {
        provider,
        status: Status::Ok,
        windows: UsageWindows::new(),
        message: None,
    };
    let mut backend = match B::init(init).await {
        // Absence is expected on machines that simply do not use a
        // provider; it is skipped, not failed.
        Ok(None) => {
            tracing::info!(provider = provider.name(), "provider absent");
            report.status = Status::Absent;
            report.message = Some(B::ABSENT_MESSAGE.into());
            return report;
        }
        Ok(Some(backend)) => backend,
        Err(error) => {
            tracing::warn!(provider = provider.name(), error = %error, "provider init failed");
            report.status = Status::Error;
            report.message = Some(error.to_string());
            return report;
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{Env, testing::TempDir};
    use crate::usage::UsageWindow;
    use smallvec::smallvec;
    use std::ffi::OsString;

    fn fresh_init(env: &Env) -> backend::Init {
        backend::Init {
            client: reqwest::Client::new(),
            env: env.clone(),
            path: OsString::from("/nonexistent/vibecoderstats-test"),
        }
    }

    /// A scripted failure: report assembly only needs Display.
    #[derive(Debug, thiserror::Error)]
    #[error("scripted failure")]
    struct ScriptedError;

    macro_rules! scripted {
        ($name:ident, $init:expr, $query:expr, $close:expr) => {
            struct $name;
            impl backend::Backend for $name {
                type Error = ScriptedError;
                type InitArgs = backend::Init;
                const ABSENT_MESSAGE: &str = "scripted absence";
                async fn init(_: backend::Init) -> Result<Option<Self>, Self::Error> {
                    $init
                }
                async fn query_limits(&mut self) -> Result<UsageWindows, Self::Error> {
                    $query
                }
                async fn close(&mut self) -> Result<(), Self::Error> {
                    $close
                }
            }
        };
    }

    // Each adapter is one scenario; driving run directly through the trait
    // seam needs no network, files, or subprocesses.
    scripted!(
        ScriptedOk,
        Ok(Some(Self)),
        Ok(smallvec![
            UsageWindow {
                window: Window::FiveHour,
                name: "account".into(),
                used_percent: 1.0,
                resets_at: None,
            },
            UsageWindow {
                window: Window::Weekly,
                name: "account".into(),
                used_percent: 50.0,
                resets_at: None,
            },
        ]),
        Ok(())
    );
    scripted!(ScriptedAbsent, Ok(None), unreachable!(), Ok(()));
    scripted!(ScriptedBroken, Err(ScriptedError), unreachable!(), Ok(()));
    scripted!(
        ScriptedQueryError,
        Ok(Some(Self)),
        Err(ScriptedError),
        Ok(())
    );
    scripted!(
        ScriptedUnavailable,
        Ok(Some(Self)),
        Ok(smallvec![UsageWindow {
            window: Window::FiveHour,
            name: "account".into(),
            used_percent: 1.0,
            resets_at: None,
        }]),
        Ok(())
    );
    scripted!(
        ScriptedCloseError,
        Ok(Some(Self)),
        Ok(smallvec![UsageWindow {
            window: Window::Weekly,
            name: "account".into(),
            used_percent: 1.0,
            resets_at: None,
        }]),
        Err(ScriptedError)
    );

    #[tokio::test(flavor = "current_thread")]
    async fn reports_assemble_through_the_backend_seam() {
        let root = TempDir::new("provider-scripted");
        let env = Env::isolated(root.path());

        // Ok: only the requested windows survive.
        let report = run::<ScriptedOk>(Provider::Codex, fresh_init(&env), &[Window::Weekly]).await;
        assert!(matches!(report.status, Status::Ok));
        assert_eq!(report.windows.len(), 1);
        assert_eq!(report.windows[0].window, Window::Weekly);
        assert!(report.message.is_none());

        // Absence: skipped with the backend's own guidance.
        let report =
            run::<ScriptedAbsent>(Provider::Claude, fresh_init(&env), Window::value_variants())
                .await;
        assert!(matches!(report.status, Status::Absent));
        assert_eq!(report.message.as_deref(), Some("scripted absence"));

        // Init failure: a real error, with the error's message.
        let report =
            run::<ScriptedBroken>(Provider::Ollama, fresh_init(&env), Window::value_variants())
                .await;
        assert!(matches!(report.status, Status::Error));
        assert_eq!(report.message.as_deref(), Some("scripted failure"));

        // Query failure: same classification after a successful init.
        let report =
            run::<ScriptedQueryError>(Provider::Codex, fresh_init(&env), Window::value_variants())
                .await;
        assert!(matches!(report.status, Status::Error));
        assert_eq!(report.message.as_deref(), Some("scripted failure"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn queried_but_unrequested_windows_report_unavailable() {
        let root = TempDir::new("provider-unavailable");
        let env = Env::isolated(root.path());
        // The backend answers with a five-hour limit, but only monthly was
        // requested: the account exposes none of the requested windows.
        let report =
            run::<ScriptedUnavailable>(Provider::Codex, fresh_init(&env), &[Window::Monthly]).await;
        assert!(matches!(report.status, Status::Unavailable));
        assert!(report.windows.is_empty());
        assert!(report.message.is_some());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn close_failures_never_spoil_a_finished_query() {
        let root = TempDir::new("provider-close-error");
        let env = Env::isolated(root.path());
        let report =
            run::<ScriptedCloseError>(Provider::Codex, fresh_init(&env), &[Window::Weekly]).await;
        assert!(matches!(report.status, Status::Ok));
    }

    #[test]
    fn task_failure_reports_are_generic_by_construction() {
        let report = task_failure_report(Provider::Codex);
        assert!(matches!(report.status, Status::Error));
        assert!(report.windows.is_empty());
        assert_eq!(
            report.message.as_deref(),
            Some("Provider query task failed")
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn batch_preserves_order_and_reports_absent_providers() {
        // An isolated environment with no credentials: every provider is
        // absent, and no network is touched.
        let root = TempDir::new("provider-batch");
        let init = fresh_init(&Env::isolated(root.path()));
        let providers = [Provider::Ollama, Provider::Codex, Provider::Claude];
        let reports = query_all(
            init,
            &providers,
            Window::value_variants(),
            &tokio::runtime::Handle::current(),
        )
        .await;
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

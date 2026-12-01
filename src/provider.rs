//! Installed-provider discovery and query orchestration.
use crate::{
    auth,
    usage::{self, UsageWindow, Window},
};
use clap::ValueEnum;
use serde::Serialize;
use std::{env, ffi::OsStr, path::PathBuf};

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
    pub const ALL: [Self; 4] = [Self::Codex, Self::Claude, Self::Opencode, Self::Ollama];

    pub const fn executable(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::Opencode => "opencode",
            Self::Ollama => "ollama",
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Ok,
    NotInstalled,
    Unavailable,
    Error,
}

#[derive(Serialize)]
pub struct Report {
    pub provider: Provider,
    pub status: Status,
    pub windows: Vec<UsageWindow>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Start every selected provider before awaiting results, keeping selection order.
pub async fn query_all(
    client: &reqwest::Client,
    providers: &[Provider],
    windows: &[Window],
    path: &OsStr,
) -> Vec<Report> {
    let tasks: Vec<_> = providers
        .iter()
        .map(|&provider| {
            let client = client.clone();
            let windows = windows.to_vec();
            let path = path.to_owned();
            let task = tokio::spawn(async move { query(&client, provider, &windows, &path).await });
            (provider, task)
        })
        .collect();
    let mut reports = Vec::with_capacity(tasks.len());
    // TODO: use tokio::join
    for (provider, task) in tasks {
        reports.push(task.await.unwrap_or_else(|_| Report {
            provider,
            status: Status::Error,
            windows: vec![],
            // A task's panic text could contain credentials.
            message: Some("Provider query task failed".into()),
        }));
    }
    reports
}

fn find_executable(name: &OsStr, path: &OsStr) -> Option<PathBuf> {
    env::split_paths(path).find_map(|directory| {
        let candidate = directory.join(name);
        executable_file(&candidate).then_some(candidate)
    })
}

fn executable_file(path: &std::path::Path) -> bool {
    let Ok(metadata) = path.metadata() else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        metadata.is_file()
    }
}

async fn query(
    client: &reqwest::Client,
    provider: Provider,
    windows: &[Window],
    path: &OsStr,
) -> Report {
    let mut report = Report {
        provider,
        status: Status::NotInstalled,
        windows: vec![],
        message: None,
    };
    let Some(executable) = find_executable(OsStr::new(provider.executable()), path) else {
        report.message = Some("Executable not found on PATH; skipped".into());
        return report;
    };
    let result = async {
        let credentials = auth::load(provider, &executable).await?.ok_or_else(|| {
            "No supported subscription credentials; sign in or set an environment credential"
                .to_owned()
        })?;
        usage::fetch(client, &credentials).await
    }
    .await;
    match result {
        Ok(found) => {
            report.windows = found
                .into_iter()
                .filter(|w| windows.contains(&w.window))
                .collect();
            report.status = if report.windows.is_empty() {
                report.message =
                    Some("The account exposes none of the requested usage windows".into());
                Status::Unavailable
            } else {
                Status::Ok
            };
        }
        Err(message) => {
            report.status = Status::Error;
            report.message = Some(message);
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "current_thread")]
    async fn batch_preserves_order_and_skips_missing_installations() {
        let providers = [Provider::Ollama, Provider::Codex, Provider::Claude];
        let reports = query_all(
            &reqwest::Client::new(),
            &providers,
            &Window::ALL,
            OsStr::new("/nonexistent/vibecoderstats-test"),
        )
        .await;
        assert_eq!(reports.len(), providers.len());
        for (report, provider) in reports.iter().zip(providers) {
            assert_eq!(report.provider, provider);
            assert!(matches!(report.status, Status::NotInstalled));
            assert!(report.windows.is_empty());
        }
        let json = serde_json::to_value(&reports).unwrap();
        assert_eq!(json[0]["provider"], "ollama");
        assert_eq!(json[0]["status"], "not_installed");
        assert_eq!(json[0]["windows"], serde_json::json!([]));
    }
}

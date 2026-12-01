mod auth;
#[cfg(unix)]
mod clock;
mod output;
mod provider;
mod usage;

use clap::{Parser, ValueEnum};
use provider::{Provider, Status};
use std::{env, process::ExitCode, time::Duration};
use usage::Window;

#[derive(Parser, Debug)]
#[command(
    version,
    about = "Query installed coding assistants' subscription usage limits"
)]
struct Cli {
    /// Providers to query; defaults to all. Repeat or separate with commas.
    #[arg(short, long, value_enum, value_delimiter = ',', num_args = 1..)]
    provider: Vec<Provider>,
    /// Usage windows to display; defaults to all.
    #[arg(short, long, value_enum, value_delimiter = ',', num_args = 1..)]
    window: Vec<Window>,
    #[arg(short, long, value_enum, default_value = "pretty")]
    format: Format,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum Format {
    Json,
    Pretty,
}

fn selection<T: Copy + PartialEq>(values: Vec<T>, defaults: &[T]) -> Vec<T> {
    if values.is_empty() {
        return defaults.to_vec();
    }
    let mut selected = Vec::with_capacity(values.len());
    for value in values {
        if !selected.contains(&value) {
            selected.push(value);
        }
    }
    selected
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    #[cfg(unix)]
    clock::init_locale();
    let providers = selection(cli.provider, &Provider::ALL);
    let windows = selection(cli.window, &Window::ALL);
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("vibecoderstats/", env!("CARGO_PKG_VERSION")))
        .build()
    {
        Ok(client) => client,
        Err(_) => {
            eprintln!("Could not initialize HTTPS client");
            return ExitCode::FAILURE;
        }
    };
    let path = env::var_os("PATH").unwrap_or_default();
    let reports = provider::query_all(&client, &providers, &windows, &path).await;
    match cli.format {
        Format::Json => println!(
            "{}",
            serde_json::to_string_pretty(&reports).expect("serializable reports")
        ),
        Format::Pretty => print!("{}", output::pretty(&reports, &windows)),
    }
    if reports.iter().any(|r| matches!(r.status, Status::Error)) {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_selects_providers_windows_and_json() {
        let cli = Cli::try_parse_from([
            "stats",
            "--provider",
            "claude,codex,ollama-cloud",
            "--window",
            "five-hour,monthly",
            "--format",
            "json",
        ])
        .unwrap();
        assert_eq!(
            cli.provider,
            [Provider::Claude, Provider::Codex, Provider::Ollama]
        );
        assert_eq!(cli.window, [Window::FiveHour, Window::Monthly]);
        assert!(matches!(cli.format, Format::Json));
        assert!(Cli::try_parse_from(["stats", "--provider", "unknown"]).is_err());
    }

    #[test]
    fn selections_default_or_deduplicate_without_reordering() {
        assert_eq!(selection(vec![], &Provider::ALL), Provider::ALL);
        assert_eq!(
            selection(
                vec![Provider::Ollama, Provider::Codex, Provider::Ollama],
                &Provider::ALL
            ),
            [Provider::Ollama, Provider::Codex]
        );
        assert_eq!(selection(vec![], &Window::ALL), Window::ALL);
        assert_eq!(
            selection(
                vec![Window::Weekly, Window::Monthly, Window::Weekly],
                &Window::ALL
            ),
            [Window::Weekly, Window::Monthly]
        );
    }
}

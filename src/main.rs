mod auth;
mod backend;
mod clock;
mod output;
mod provider;
mod usage;

use clap::{Parser, ValueEnum};
use provider::{Provider, Status};
use smallvec::SmallVec;
use std::{env, process::ExitCode, time::Duration};
use usage::Window;

#[derive(Parser, Debug)]
#[command(version, about, long_about = None)]
struct Cli {
    /// Providers to query; defaults to all. Repeat or separate with commas.
    #[arg(short, long, value_enum, value_delimiter = ',', num_args = 1..)]
    provider: Vec<Provider>,
    /// Usage windows to display; defaults to all.
    #[arg(short, long, value_enum, value_delimiter = ',', num_args = 1..)]
    window: Vec<Window>,
    #[arg(short, long, value_enum, default_value = "pretty")]
    format: Format,
    /// Table theme for pretty output; defaults to the terminal's likely Unicode support.
    #[arg(long, value_enum)]
    theme: Option<output::ThemeSelection>,
    /// Follow HTTP redirects when querying usage endpoints. Off by default:
    /// the custom account headers these endpoints take must not leak to a
    /// redirect target.
    #[arg(long)]
    follow_redirects: bool,
    /// Payload cap for everything read from an unbounded source: HTTP
    /// responses, credential files, subprocess output, statusline stdin.
    #[arg(
        long,
        env = "MAX_RESPONSE_BYTES",
        default_value_t = auth::DEFAULT_MAX_RESPONSE_BYTES
    )]
    max_response_bytes: usize,
    /// Disable ANSI color in log output. Any nonempty value counts
    /// (<https://no-color.org>).
    #[arg(
        long = "no-color",
        env = "NO_COLOR",
        action = clap::ArgAction::SetTrue,
        value_parser = present
    )]
    no_color: bool,
    /// Force ANSI color in log output. Any nonempty value counts
    /// (<https://force-color.org>).
    #[arg(
        long = "force-color",
        env = "FORCE_COLOR",
        action = clap::ArgAction::SetTrue,
        value_parser = present
    )]
    force_color: bool,
    /// Log filter override in tracing's EnvFilter syntax. Debug builds read
    /// it before logging starts; release builds keep their own default.
    #[arg(long = "log-filter", env = "RUST_LOG")]
    log_filter: Option<String>,
    /// Worker threads for the runtime. Reserved for the multi-threaded
    /// runtime; Tokio reads the variable directly, documented here so it is
    /// discoverable.
    #[cfg(feature = "rt-multi-thread")]
    #[arg(long = "worker-threads", env = "TOKIO_WORKER_THREADS")]
    worker_threads: Option<String>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(clap::Subcommand, Debug)]
enum Command {
    /// Cache usage from a provider payload on stdin. Intended for Claude
    /// Code's statusline, which sends rate limits it has already paid to
    /// compute — no credentials involved.
    Ingest {
        /// The provider whose payload stdin holds.
        provider: IngestProvider,
    },
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum IngestProvider {
    Claude,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum Format {
    Json,
    Pretty,
}

fn selection<T: Copy + PartialEq>(values: Vec<T>, defaults: &[T]) -> SmallVec<[T; 4]> {
    // Bounded by the known providers and windows: stays inline.
    if values.is_empty() {
        return defaults.iter().copied().collect();
    }
    let mut selected = SmallVec::with_capacity(values.len());
    for value in values {
        if !selected.contains(&value) {
            selected.push(value);
        }
    }
    selected
}

/// Value parser for presence-only environment flags: any nonempty value
/// counts, an empty one does not (<https://no-color.org>). An explicit CLI
/// flag routes through here as "true".
fn present(value: &str) -> Result<bool, String> {
    Ok(!value.is_empty())
}

fn main() -> ExitCode {
    use tracing::{debug, error, trace};
    let cli = Cli::parse();

    tracing_subscriber::fmt()
        .with_ansi(if cli.no_color {
            false // https://no-color.org
        } else if cli.force_color {
            true // https://force-color.org
        } else {
            std::io::IsTerminal::is_terminal(&std::io::stderr())
        })
        .with_writer(std::io::stderr)
        .with_span_events(tracing_subscriber::fmt::format::FmtSpan::FULL)
        .with_env_filter({
            let b = tracing_subscriber::EnvFilter::builder().with_default_directive(
                if cfg!(debug_assertions) {
                    tracing::Level::DEBUG
                } else {
                    tracing::Level::WARN
                }
                .into(),
            );
            if cfg!(debug_assertions) {
                if cli.log_filter.is_some() {
                    // ostensibly the user knows what they're doing in dev
                    b.from_env().expect("Bad user-provided level filter")
                } else {
                    // ostensibly we know what we're doing
                    b.parse(concat!("info,", env!("CARGO_PKG_NAME"), "=debug"))
                        .expect("Bad hardcoded level filter")
                }
            } else {
                b.from_env_lossy()
            }
        })
        .with_target(true)
        .with_thread_names(true)
        .with_level(true)
        .init();
    #[cfg(debug_assertions)]
    debug!("Debug build, tracing init");
    // Panic payloads can contain credentials; the default hook would print
    // them to stderr before any handler could intervene. The location is
    // reported instead. Process-global, so this belongs in the executable,
    // not in a reusable module.
    std::panic::set_hook(Box::new(|panic| {
        let location = panic
            .location()
            .map(|location| location.to_string())
            .unwrap_or_else(|| "unknown".to_owned());
        error!(location, "internal error");
    }));

    if let Some(command) = cli.command {
        return match command {
            Command::Ingest { provider } => ingest(provider, cli.max_response_bytes),
        };
    }
    let providers = selection(cli.provider, Provider::value_variants());
    let windows = selection(cli.window, Window::value_variants());
    let client = match reqwest::Client::builder()
        // The tool only ever talks to a fixed list of HTTPS endpoints.
        .https_only(true)
        .timeout(Duration::from_secs(20))
        .connect_timeout(Duration::from_secs(5))
        .redirect(if cli.follow_redirects {
            reqwest::redirect::Policy::limited(10)
        } else {
            reqwest::redirect::Policy::none()
        })
        .user_agent(concat!(
            env!("CARGO_PKG_NAME"),
            "/",
            env!("CARGO_PKG_VERSION")
        ))
        .build()
    {
        Ok(client) => client,
        Err(_) => {
            eprintln!("Could not initialize HTTPS client");
            return ExitCode::FAILURE;
        }
    };
    let path = env::var_os("PATH").unwrap_or_default();
    let init = backend::Init {
        client,
        env: auth::Env::from_process(cli.max_response_bytes),
        path,
    };

    #[cfg(feature = "rt-multi-thread")]
    let mut rt = {
        let mut rt = tokio::runtime::Builder::new_multi_thread();
        if let Some(wthreads) = cli.worker_threads {
            debug!("Detected worker threads override: {:#?}", wthreads);
        } else if let Ok(nproc) = std::thread::available_parallelism() {
            // We clamp this to be respectful to other processes on the system. Increase
            // if we start having problems
            let n_threads = nproc.get().max(2);
            debug!("Detected {nproc} cores, using {n_threads} tokio worker threads");
            rt.worker_threads(n_threads);
        }
        rt
    };
    #[cfg(not(feature = "rt-multi-thread"))]
    let mut rt = tokio::runtime::Builder::new_current_thread();

    let rt = rt.enable_all().build().expect("Tokio runtime required");
    let rt_handle = rt.handle();

    trace!("Tokio runtime init");

    let reports = rt.block_on(provider::query_all(init, &providers, &windows, rt_handle));

    match cli.format {
        Format::Json => println!(
            "{}",
            serde_json::to_string_pretty(&reports).expect("serializable reports")
        ),
        Format::Pretty => print!(
            "{}",
            output::pretty(&reports, &windows, cli.theme.unwrap_or_default())
        ),
    }
    if reports.iter().any(|r| matches!(r.status, Status::Error)) {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

/// Cache usage from a provider payload on stdin. Statusline integration:
/// Claude Code pipes its status JSON here, and only the rate limits are
/// kept.
fn ingest(provider: IngestProvider, max_response_bytes: usize) -> ExitCode {
    let bytes = match read_stdin_bounded(max_response_bytes) {
        Ok(bytes) => bytes,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    let env = auth::Env::from_process(max_response_bytes);
    let result = match provider {
        IngestProvider::Claude => backend::claude::ingest_statusline(&bytes, &env),
    };
    match result {
        Ok(windows) => {
            tracing::info!(windows = windows.len(), "ingested provider usage");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

/// Read stdin, capped: a statusline payload is a few kilobytes.
fn read_stdin_bounded(max_response_bytes: usize) -> Result<Vec<u8>, std::io::Error> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::io::stdin()
        .take(max_response_bytes as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > max_response_bytes {
        return Err(std::io::Error::other(
            "stdin payload exceeds 1 MiB; refusing to parse it",
        ));
    }
    Ok(bytes)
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
        let all = selection(vec![], Provider::value_variants());
        assert_eq!(all.as_slice(), Provider::value_variants());
        let selected = selection(
            vec![Provider::Ollama, Provider::Codex, Provider::Ollama],
            Provider::value_variants(),
        );
        assert_eq!(
            selected.as_slice(),
            [Provider::Ollama, Provider::Codex].as_slice()
        );
        let all = selection(vec![], Window::value_variants());
        assert_eq!(all.as_slice(), Window::value_variants());
        let selected = selection(
            vec![Window::Weekly, Window::Monthly, Window::Weekly],
            Window::value_variants(),
        );
        assert_eq!(
            selected.as_slice(),
            [Window::Weekly, Window::Monthly].as_slice()
        );
    }

    #[test]
    fn presence_flags_follow_nonempty_semantics() {
        assert!(present("anything").unwrap());
        assert!(present("0").unwrap());
        assert!(!present("").unwrap());
        // An explicit CLI flag routes through the parser as "true".
        assert!(present("true").unwrap());
    }
}

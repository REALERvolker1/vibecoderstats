//! Credential discovery, one submodule per provider.
//!
//! Each submodule owns its provider's sources and file formats: environment
//! overrides, saved logins, CLI credential exports. Nothing here performs
//! network requests; backends consume the resulting credentials.

pub mod codex;
// The OAuth credential paths are policy-sensitive: Anthropic restricts
// third-party handling of Claude subscription credentials, so they ship
// only when explicitly enabled.
#[cfg(feature = "claude-oauth")]
pub mod claude;
pub mod ollama;
pub mod opencode;

use serde::de::DeserializeOwned;
use std::{
    collections::BTreeMap,
    env,
    ffi::OsStr,
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::io::AsyncReadExt;

/// One payload cap for every bounded read: credential files, subprocess
/// output, HTTP bodies, the statusline cache. A payload is kilobytes, so a
/// MiB is a generous bound against corrupted or hostile sources.
/// Runtime-configurable through MAX_RESPONSE_BYTES.
pub(crate) const DEFAULT_MAX_RESPONSE_BYTES: usize = 1024 * 1024;

/// Variables a credential subprocess may see. Wrappers (PATH), XDG, locale,
/// proxy, and TLS configuration are kept so NixOS-style setups keep working;
/// every other variable — in particular other providers' API keys — stays
/// private to this process.
const SUBPROCESS_ENV: &[&str] = &[
    "HOME",
    "LANG",
    "LC_ALL",
    "LC_TIME",
    "TERM",
    "TZ",
    "XDG_CACHE_HOME",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_RUNTIME_DIR",
    "XDG_STATE_HOME",
    "http_proxy",
    "https_proxy",
    "no_proxy",
    "all_proxy",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "ALL_PROXY",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
];

/// Failures shared by every credential source. Provider-specific formats add
/// their own errors in the submodules and nest this one.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("failed to get the home directory")]
    HomeDir,
    #[error("failed to get the user data directory")]
    DataDir,
    #[error("failed to get the user state directory")]
    StateDir,
    #[error("cannot read {path}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid JSON in {path}")]
    Json { path: PathBuf },
    #[error("{path} exceeds {max} bytes")]
    Oversized { path: PathBuf, max: usize },
    #[error("credential command {command} timed out")]
    CommandTimeout { command: PathBuf },
    #[error("could not run credential command {command}")]
    Command {
        command: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("credential command {command} failed to hand over its output")]
    CommandIo {
        command: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("credential command {command} produced over {max} bytes")]
    CommandOversized { command: PathBuf, max: usize },
}

/// Credential-relevant environment: process variables and standard user
/// directories, snapshotted once at startup. Cloning shares the snapshot, so
/// every spawned provider task can own one cheaply. Tests construct fixed
/// values so they never touch real credentials or the ambient environment.
#[derive(Clone, Default)]
pub struct Env {
    inner: Arc<EnvInner>,
}

#[derive(Default)]
struct EnvInner {
    vars: BTreeMap<String, String>,
    home: Option<PathBuf>,
    data: Option<PathBuf>,
    data_local: Option<PathBuf>,
    state: Option<PathBuf>,
    max_response_bytes: usize,
}

impl Env {
    /// Snapshot the process environment, standard user directories, and the
    /// runtime payload cap.
    pub fn from_process(max_response_bytes: usize) -> Self {
        Self {
            inner: Arc::new(EnvInner {
                vars: env::vars().collect(),
                home: dirs::home_dir(),
                data: dirs::data_dir(),
                data_local: dirs::data_local_dir(),
                state: dirs::state_dir(),
                max_response_bytes,
            }),
        }
    }

    /// The payload cap for every bounded read.
    pub fn max_response_bytes(&self) -> usize {
        self.inner.max_response_bytes
    }

    /// A nonempty variable's raw value, mirroring the old "trim to test,
    /// take as-is" semantics.
    pub fn var(&self, name: &str) -> Option<&str> {
        self.inner
            .vars
            .get(name)
            .filter(|value| !value.trim().is_empty())
            .map(String::as_str)
    }

    pub fn home(&self) -> Result<&Path, Error> {
        self.inner.home.as_deref().ok_or(Error::HomeDir)
    }

    pub fn data(&self) -> Result<&Path, Error> {
        self.inner.data.as_deref().ok_or(Error::DataDir)
    }

    pub fn data_local(&self) -> Result<&Path, Error> {
        self.inner.data_local.as_deref().ok_or(Error::DataDir)
    }

    pub fn state(&self) -> Result<&Path, Error> {
        self.inner.state.as_deref().ok_or(Error::StateDir)
    }

    /// A directory override from `variable`, defaulting to `default` under
    /// the home directory.
    pub fn directory(&self, variable: &str, default: &str) -> Result<PathBuf, Error> {
        match self.inner.vars.get(variable) {
            Some(path) => Ok(PathBuf::from(path)),
            None => Ok(self.home()?.join(default)),
        }
    }

    /// The variables a credential subprocess for the provider named by
    /// `prefix` (e.g. `OPENCODE_`) may see beyond `SUBPROCESS_ENV`.
    fn subprocess_env(&self, prefix: &str) -> impl Iterator<Item = (&str, &str)> {
        self.inner
            .vars
            .iter()
            .filter(move |(name, _)| {
                SUBPROCESS_ENV.contains(&name.as_str())
                    || (!prefix.is_empty() && name.starts_with(prefix))
            })
            .map(|(name, value)| (name.as_str(), value.as_str()))
    }
}

/// The first `name` on `path` that is a regular executable file. Credential
/// CLIs are optional: an environment credential alone is enough to query.
pub(crate) fn find_executable(name: &str, path: &OsStr) -> Option<PathBuf> {
    env::split_paths(path).find_map(|directory| {
        let candidate = directory.join(name);
        executable_file(&candidate).then_some(candidate)
    })
}

fn executable_file(path: &Path) -> bool {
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

/// Read and parse a capped JSON file (credential stores, the usage cache).
/// `Ok(None)` when the file does not exist.
pub(crate) fn read_json<T: DeserializeOwned>(env: &Env, path: &Path) -> Result<Option<T>, Error> {
    let max = env.max_response_bytes();
    let mut file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(Error::Read {
                path: path.to_owned(),
                source,
            });
        }
    };
    // One byte past the cap, so oversized files are detectable without
    // buffering them whole.
    let mut bytes = Vec::new();
    file.by_ref()
        .take(max as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|source| Error::Read {
            path: path.to_owned(),
            source,
        })?;
    if bytes.len() > max {
        return Err(Error::Oversized {
            path: path.to_owned(),
            max,
        });
    }
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|_| Error::Json {
            path: path.to_owned(),
        })
}

/// A credential-adjacent subprocess: cleared environment, `PATH`
/// forwarded, and only the allowlisted variables plus `provider_prefix`'s
/// passed through. kill-on-drop, so a dropped child never outlives its
/// purpose. Callers attach their own stdio and lifecycle — this is the one
/// implementation of the sanitization invariant, so a policy change lands
/// here and only here.
pub(crate) fn sanitized_command(
    executable: &Path,
    args: &[&str],
    env: &Env,
    path: &OsStr,
    provider_prefix: &str,
) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(executable);
    command
        .args(args)
        .kill_on_drop(true)
        .env_clear()
        .env("PATH", path);
    for (name, value) in env.subprocess_env(provider_prefix) {
        command.env(name, value);
    }
    command
}

/// A credential command's captured stdout and exit status. The output is a
/// secret: it is parsed and dropped, never printed or logged.
pub(crate) struct CommandOutput {
    pub stdout: Vec<u8>,
    pub success: bool,
}

/// Run a credential command to completion: sanitized environment, no stdin,
/// stderr discarded, stdout capped at the payload cap, and a hard timeout
/// so discovery cannot hang.
pub(crate) async fn run_command(
    executable: &Path,
    args: &[&str],
    env: &Env,
    path: &OsStr,
    provider_prefix: &str,
) -> Result<CommandOutput, Error> {
    tracing::debug!(command = %executable.display(), "running credential command");
    let max = env.max_response_bytes();
    let mut command = sanitized_command(executable, args, env, path, provider_prefix);
    command
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped());
    let mut child = command.spawn().map_err(|source| Error::Command {
        command: executable.to_owned(),
        source,
    })?;
    let mut stdout = child.stdout.take().expect("stdout is piped");
    let read = async {
        let mut bytes = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            let read = stdout
                .read(&mut chunk)
                .await
                .map_err(|source| Error::CommandIo {
                    command: executable.to_owned(),
                    source,
                })?;
            if read == 0 {
                break;
            }
            if bytes.len() + read > max {
                return Err(Error::CommandOversized {
                    command: executable.to_owned(),
                    max,
                });
            }
            bytes.extend_from_slice(&chunk[..read]);
        }
        Ok(bytes)
    };
    let stdout = tokio::time::timeout(Duration::from_secs(20), read)
        .await
        .map_err(|_| Error::CommandTimeout {
            command: executable.to_owned(),
        })??;
    let success = child
        .wait()
        .await
        .map_err(|source| Error::Command {
            command: executable.to_owned(),
            source,
        })?
        .success();
    Ok(CommandOutput { stdout, success })
}

#[cfg(test)]
impl Env {
    /// An environment rooted at a test directory with no variables, so reads
    /// and writes stay hermetic.
    pub fn isolated(root: &Path) -> Self {
        let home = root.join("home");
        let data = root.join("data");
        let state = root.join("state");
        for dir in [&home, &data, &state] {
            fs::create_dir_all(dir).expect("create isolated env dir");
        }
        Self::fixed([], Some(home), Some(data), Some(state))
    }

    /// A fully specified fixed environment for tests. `data` also serves as
    /// the local data directory. The payload cap takes its default.
    pub fn fixed(
        vars: impl IntoIterator<Item = (&'static str, &'static str)>,
        home: Option<PathBuf>,
        data: Option<PathBuf>,
        state: Option<PathBuf>,
    ) -> Self {
        Self {
            inner: Arc::new(EnvInner {
                vars: vars
                    .into_iter()
                    .map(|(name, value)| (name.to_owned(), value.to_owned()))
                    .collect(),
                home,
                data_local: data.clone(),
                data,
                state,
                max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
            }),
        }
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    /// A fresh directory under the system temp root, removed on drop.
    pub struct TempDir(std::path::PathBuf);

    impl TempDir {
        pub fn new(name: &str) -> Self {
            let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "vibecoderstats-{name}-{}-{unique}",
                std::process::id()
            ));
            std::fs::create_dir_all(&path).expect("create test dir");
            Self(path)
        }

        pub fn path(&self) -> &std::path::Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

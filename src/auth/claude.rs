//! Claude Code credentials: the `CLAUDE_CODE_OAUTH_TOKEN` override, the
//! saved `.credentials.json`, or the macOS keychain.

#[cfg(target_os = "macos")]
use super::run_command;
use super::{Env, Error as AuthError, read_json};
use secrecy::SecretString;
use serde::Deserialize;
use std::ffi::OsStr;
#[cfg(target_os = "macos")]
use std::path::Path;

/// A Claude subscription OAuth token. A secret: never `Debug`, never
/// serialized, and exposing it is an explicit, searchable operation.
pub struct Credentials {
    pub token: SecretString,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Source(#[from] AuthError),
    // Constructed only by the macOS keychain path.
    #[cfg(target_os = "macos")]
    #[error("invalid Claude keychain credentials")]
    Keychain,
}

#[derive(Deserialize)]
struct ClaudeAuth {
    #[serde(rename = "claudeAiOauth")]
    oauth: Option<ClaudeOauth>,
}

#[derive(Deserialize)]
struct ClaudeOauth {
    #[serde(rename = "accessToken")]
    access_token: String,
}

pub async fn load(env: &Env, path: &OsStr) -> Result<Option<Credentials>, Error> {
    // `path` only feeds the macOS keychain tool's environment.
    #[cfg(not(target_os = "macos"))]
    let _ = path;
    if let Some(token) = env.var("CLAUDE_CODE_OAUTH_TOKEN") {
        return Ok(Some(Credentials {
            token: SecretString::from(token),
        }));
    }
    let mut config = env.directory("CLAUDE_CONFIG_DIR", ".claude")?;
    // Reuse the owned buffer rather than allocating a second path.
    config.push(".credentials.json");
    if let Some(saved) = read_json::<ClaudeAuth>(env, &config)? {
        return Ok(oauth(saved));
    }
    #[cfg(target_os = "macos")]
    return keychain(env, path).await;
    #[cfg(not(target_os = "macos"))]
    return Ok(None);
}

fn oauth(saved: ClaudeAuth) -> Option<Credentials> {
    saved
        .oauth
        .filter(|oauth| !oauth.access_token.is_empty())
        .map(|oauth| Credentials {
            token: SecretString::from(oauth.access_token),
        })
}

#[cfg(target_os = "macos")]
async fn keychain(env: &Env, path: &OsStr) -> Result<Option<Credentials>, Error> {
    let output = run_command(
        Path::new("/usr/bin/security"),
        &[
            "find-generic-password",
            "-s",
            "Claude Code-credentials",
            "-w",
        ],
        env,
        path,
        // The keychain tool needs no provider variables.
        "",
    )
    .await?;
    if !output.success {
        return Ok(None);
    }
    let saved: ClaudeAuth = serde_json::from_slice(&output.stdout).map_err(|_| Error::Keychain)?;
    Ok(oauth(saved))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::testing::TempDir;
    use secrecy::ExposeSecret;
    use std::fs;

    #[tokio::test(flavor = "current_thread")]
    async fn environment_token_takes_precedence_and_files_are_parsed() {
        let root = TempDir::new("claude-auth");
        let env = Env::fixed(
            [("CLAUDE_CODE_OAUTH_TOKEN", "env-token")],
            Some(root.path().to_owned()),
            None,
            None,
        );
        let credentials = load(&env, OsStr::new("")).await.unwrap().unwrap();
        assert_eq!(credentials.token.expose_secret(), "env-token");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn reads_the_saved_login_or_reports_absence() {
        let root = TempDir::new("claude-file");
        let env = Env::isolated(root.path());
        // Not signed in: no file, no keychain on this platform.
        assert!(load(&env, OsStr::new("")).await.unwrap().is_none());

        let mut path = env.home().unwrap().to_owned();
        path.push(".claude");
        fs::create_dir_all(&path).unwrap();
        path.push(".credentials.json");
        fs::write(&path, r#"{"claudeAiOauth":{"accessToken":"saved-token"}}"#).unwrap();
        let credentials = load(&env, OsStr::new("")).await.unwrap().unwrap();
        assert_eq!(credentials.token.expose_secret(), "saved-token");

        // An empty token counts as signed out.
        fs::write(&path, r#"{"claudeAiOauth":{"accessToken":""}}"#).unwrap();
        assert!(load(&env, OsStr::new("")).await.unwrap().is_none());
    }
}

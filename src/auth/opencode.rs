//! OpenCode credentials: the `OPENCODE_API_KEY` override, the v2 CLI's
//! `auth export`, or the v1 `auth.json` file.
//!
//! `auth export` is a documented command, but its output is a secret: it is
//! parsed and dropped here, never printed or logged.

use super::{Env, Error as AuthError, find_executable, read_json, run_command};
use secrecy::SecretString;
use serde::Deserialize;
use std::{collections::BTreeMap, ffi::OsStr};

/// An OpenCode Go access token. A secret: never `Debug`, never serialized,
/// and exposing it is an explicit, searchable operation.
pub struct Credentials {
    pub token: SecretString,
    pub org: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Source(#[from] AuthError),
    #[error("invalid OpenCode credential export")]
    Export,
}

#[derive(Deserialize)]
#[serde(tag = "type")]
enum OpenCredential {
    #[serde(rename = "oauth")]
    Oauth {
        access: String,
        #[serde(default)]
        metadata: OpenMetadata,
    },
    #[serde(rename = "api", alias = "key")]
    Key {
        key: String,
        #[serde(default)]
        metadata: OpenMetadata,
    },
    #[serde(other)]
    Other,
}

#[derive(Default, Deserialize)]
struct OpenMetadata {
    #[serde(rename = "orgID")]
    org_id: Option<String>,
}

#[derive(Deserialize)]
struct OpenEntry {
    #[serde(rename = "integrationID")]
    integration_id: String,
    active: bool,
    value: OpenCredential,
}

fn credential(value: OpenCredential) -> Option<Credentials> {
    let (token, org) = match value {
        OpenCredential::Oauth { access, metadata } => (access, metadata.org_id),
        OpenCredential::Key { key, metadata } => (key, metadata.org_id),
        OpenCredential::Other => return None,
    };
    (!token.trim().is_empty()).then_some(Credentials {
        token: SecretString::from(token),
        org,
    })
}

/// The first active, usable credential for `integration` in an export.
/// Usability is part of selection: an active entry whose value cannot be
/// used must not shadow a later usable one.
fn select(entries: Vec<OpenEntry>, integration: &str) -> Option<Credentials> {
    entries.into_iter().find_map(|entry| {
        (entry.active && entry.integration_id == integration)
            .then(|| credential(entry.value))
            .flatten()
    })
}

pub async fn load(env: &Env, path: &OsStr) -> Result<Option<Credentials>, Error> {
    if let Some(token) = env.var("OPENCODE_API_KEY") {
        return Ok(Some(Credentials {
            token: SecretString::from(token),
            org: env.var("OPENCODE_ORG_ID").map(str::to_owned),
        }));
    }
    // The v2 CLI can export its own credentials. Try both integrations, each
    // only until one yields something usable, so an unusable `opencode-go`
    // credential still falls through to `opencode`. No version sniffing: a
    // v1 CLI simply rejects `auth export` and we fall back to its file.
    if let Some(executable) = find_executable("opencode", path) {
        for integration in ["opencode-go", "opencode"] {
            let output = run_command(
                &executable,
                &["auth", "export", integration],
                env,
                path,
                "OPENCODE_",
            )
            .await?;
            if !output.success {
                continue;
            }
            let entries: Vec<OpenEntry> =
                serde_json::from_slice(&output.stdout).map_err(|_| Error::Export)?;
            if let Some(found) = select(entries, integration) {
                return Ok(Some(found));
            }
        }
    }
    // v1 file fallback. OpenCode stored it under the XDG data dir; which of
    // the two standard data directories it uses is platform-dependent, so
    // check both rather than guess.
    for directory in [env.data()?, env.data_local()?] {
        let mut auth = directory.to_owned();
        auth.push("opencode");
        auth.push("auth.json");
        if let Some(entries) = read_json::<BTreeMap<String, OpenCredential>>(env, &auth)? {
            let mut entries = entries;
            if let Some(found) = ["opencode-go", "opencode"]
                .iter()
                .find_map(|integration| entries.remove(*integration).and_then(credential))
            {
                return Ok(Some(found));
            }
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::testing::TempDir;
    use secrecy::ExposeSecret;
    use std::fs;

    #[test]
    fn export_selects_the_first_active_and_usable_console_credential() {
        let entries: Vec<OpenEntry> = serde_json::from_str(
            r#"[
                {"integrationID":"opencode","active":false,"value":{"type":"key","key":"old"}},
                {"integrationID":"opencode","active":true,"value":{"type":"oauth","access":"current","metadata":{"orgID":"workspace"}}}
            ]"#,
        )
        .unwrap();
        let found = select(entries, "opencode").unwrap();
        assert_eq!(found.token.expose_secret(), "current");
        assert_eq!(found.org.as_deref(), Some("workspace"));
    }

    #[test]
    fn export_skips_active_entries_with_unusable_values() {
        let entries: Vec<OpenEntry> = serde_json::from_str(
            r#"[
                {"integrationID":"opencode-go","active":true,"value":{"type":"key","key":"  "}},
                {"integrationID":"opencode-go","active":true,"value":{"type":"key","key":"usable"}}
            ]"#,
        )
        .unwrap();
        let found = select(entries, "opencode-go").unwrap();
        assert_eq!(found.token.expose_secret(), "usable");
        assert!(select(Vec::new(), "opencode-go").is_none());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn reads_the_v1_file_preferring_the_go_integration() {
        let root = TempDir::new("opencode-v1");
        let env = Env::isolated(root.path());
        let mut auth = env.data().unwrap().to_owned();
        auth.push("opencode");
        fs::create_dir_all(&auth).unwrap();
        auth.push("auth.json");
        fs::write(
            &auth,
            r#"{"opencode":{"type":"key","key":"console"},"opencode-go":{"type":"oauth","access":"go","metadata":{"orgID":"org"}}}"#,
        )
        .unwrap();
        let found = load(&env, OsStr::new("")).await.unwrap().unwrap();
        assert_eq!(found.token.expose_secret(), "go");
        assert_eq!(found.org.as_deref(), Some("org"));

        // Without the Go integration, the console credential is used.
        fs::write(&auth, r#"{"opencode":{"type":"key","key":"console"}}"#).unwrap();
        let found = load(&env, OsStr::new("")).await.unwrap().unwrap();
        assert_eq!(found.token.expose_secret(), "console");

        // Absent on a machine with no binary and no file.
        assert!(fs::remove_file(&auth).is_ok());
        assert!(load(&env, OsStr::new("")).await.unwrap().is_none());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn environment_key_takes_precedence_over_files() {
        let root = TempDir::new("opencode-env");
        let env = Env::fixed(
            [("OPENCODE_API_KEY", "env-key"), ("OPENCODE_ORG_ID", "org")],
            Some(root.path().to_owned()),
            Some(root.path().to_owned()),
            None,
        );
        let found = load(&env, OsStr::new("/nonexistent"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(found.token.expose_secret(), "env-key");
        assert_eq!(found.org.as_deref(), Some("org"));
    }
}

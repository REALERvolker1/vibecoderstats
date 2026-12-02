//! Codex credentials: the `CODEX_ACCESS_TOKEN` override, else the OAuth
//! token Codex itself saves in `$CODEX_HOME/auth.json`.

use super::{Env, Error, read_json};
use secrecy::SecretString;
use serde::Deserialize;

/// A ChatGPT subscription OAuth token. A secret: never `Debug`, never
/// serialized, and exposing it is an explicit, searchable operation.
pub struct Credentials {
    pub token: SecretString,
    pub account: Option<String>,
}

#[derive(Deserialize)]
struct CodexAuth {
    tokens: Option<CodexTokens>,
}

#[derive(Deserialize)]
struct CodexTokens {
    access_token: String,
    account_id: Option<String>,
}

pub fn load(env: &Env) -> Result<Option<Credentials>, Error> {
    if let Some(token) = env.var("CODEX_ACCESS_TOKEN") {
        return Ok(Some(Credentials {
            token: SecretString::from(token),
            account: env.var("CODEX_ACCOUNT_ID").map(str::to_owned),
        }));
    }
    let mut path = env.directory("CODEX_HOME", ".codex")?;
    // Reuse the owned buffer rather than allocating a second path.
    path.push("auth.json");
    Ok(read_json::<CodexAuth>(env, &path)?
        .and_then(|saved| saved.tokens)
        .filter(|tokens| !tokens.access_token.is_empty())
        .map(|tokens| Credentials {
            token: SecretString::from(tokens.access_token),
            account: tokens.account_id,
        }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::testing::TempDir;
    use secrecy::ExposeSecret;
    use std::fs;

    #[test]
    fn environment_token_takes_precedence_over_files() {
        let root = TempDir::new("codex-env");
        let env = Env::fixed(
            [
                ("CODEX_ACCESS_TOKEN", "env-token"),
                ("CODEX_ACCOUNT_ID", "account"),
            ],
            Some(root.path().to_owned()),
            None,
            None,
        );
        let credentials = load(&env).unwrap().unwrap();
        assert_eq!(credentials.token.expose_secret(), "env-token");
        assert_eq!(credentials.account.as_deref(), Some("account"));
    }

    #[test]
    fn reads_the_saved_login_when_no_environment_token_exists() {
        let root = TempDir::new("codex-file");
        let env = Env::isolated(root.path());
        let mut path = env.home().unwrap().to_owned();
        path.push(".codex");
        fs::create_dir_all(&path).unwrap();
        path.push("auth.json");
        fs::write(
            &path,
            r#"{"tokens":{"access_token":"saved","account_id":"acct"}}"#,
        )
        .unwrap();
        let credentials = load(&env).unwrap().unwrap();
        assert_eq!(credentials.token.expose_secret(), "saved");
        assert_eq!(credentials.account.as_deref(), Some("acct"));

        fs::write(&path, r#"{"tokens":{"access_token":""}}"#).unwrap();
        assert!(load(&env).unwrap().is_none());
        assert!(fs::remove_file(&path).is_ok());
        assert!(load(&env).unwrap().is_none());
    }
}

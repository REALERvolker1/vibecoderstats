use crate::provider::Provider;
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    env, fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::process::Command;

pub enum Credentials {
    Codex {
        token: String,
        account: Option<String>,
    },
    Claude(String),
    Opencode {
        token: String,
        org: Option<String>,
    },
    OllamaToken(String),
    OllamaKey(Box<ssh_key::PrivateKey>),
}

fn variable(name: &str) -> Option<String> {
    env::var(name).ok().filter(|v| !v.trim().is_empty())
}

fn home() -> Result<PathBuf, String> {
    env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .ok_or_else(|| "HOME is not set; provide credentials through the environment".into())
}

fn directory(variable: &str, default: &str) -> Result<PathBuf, String> {
    match env::var_os(variable) {
        Some(path) => Ok(PathBuf::from(path)),
        None => Ok(home()?.join(default)),
    }
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>, String> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|_| format!("Invalid credentials JSON in {}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(format!("Cannot read credentials from {}", path.display())),
    }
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

fn open_credential(value: OpenCredential) -> Option<Credentials> {
    let (token, org) = match value {
        OpenCredential::Oauth { access, metadata } => (access, metadata.org_id),
        OpenCredential::Key { key, metadata } => (key, metadata.org_id),
        OpenCredential::Other => return None,
    };
    (!token.trim().is_empty()).then_some(Credentials::Opencode { token, org })
}

async fn command_output(executable: &Path, args: &[&str]) -> Result<std::process::Output, String> {
    let mut command = Command::new(executable);
    command
        .args(args)
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null());
    tokio::time::timeout(Duration::from_secs(20), command.output())
        .await
        .map_err(|_| "Credential command timed out".to_owned())?
        .map_err(|_| "Could not run credential command".to_owned())
}

async fn opencode(executable: &Path) -> Result<Option<Credentials>, String> {
    let version = command_output(executable, &["--version"]).await?;
    let version = String::from_utf8_lossy(&version.stdout);
    let major = version
        .trim()
        .strip_prefix("opencode ")
        .unwrap_or(version.trim())
        .trim_start_matches('v')
        .split('.')
        .next();
    if major
        .and_then(|v| v.parse::<u32>().ok())
        .is_some_and(|v| v >= 2)
    {
        // Export reads v2's credential database through the CLI; never print its output or stderr.
        for integration in ["opencode-go", "opencode"] {
            let output = command_output(executable, &["auth", "export", integration]).await?;
            if !output.status.success() {
                return Err("OpenCode credential export failed; run opencode auth login".into());
            }
            let entries: Vec<OpenEntry> = serde_json::from_slice(&output.stdout)
                .map_err(|_| "Invalid OpenCode credential export".to_owned())?;
            if let Some(credential) = entries
                .into_iter()
                .find(|e| e.integration_id == integration && e.active)
                .and_then(|e| open_credential(e.value))
            {
                return Ok(Some(credential));
            }
        }
        return Ok(None);
    }
    let data = directory("XDG_DATA_HOME", ".local/share")?;
    let Some(mut entries) =
        read_json::<BTreeMap<String, OpenCredential>>(&data.join("opencode/auth.json"))?
    else {
        return Ok(None);
    };
    Ok(entries
        .remove("opencode-go")
        .or_else(|| entries.remove("opencode"))
        .and_then(open_credential))
}

pub async fn load(provider: Provider, executable: &Path) -> Result<Option<Credentials>, String> {
    match provider {
        Provider::Codex => {
            if let Some(token) = variable("CODEX_ACCESS_TOKEN") {
                return Ok(Some(Credentials::Codex {
                    token,
                    account: variable("CODEX_ACCOUNT_ID"),
                }));
            }
            let directory = directory("CODEX_HOME", ".codex")?;
            Ok(read_json::<CodexAuth>(&directory.join("auth.json"))?
                .and_then(|a| a.tokens)
                .filter(|t| !t.access_token.is_empty())
                .map(|t| Credentials::Codex {
                    token: t.access_token,
                    account: t.account_id,
                }))
        }
        Provider::Claude => {
            if let Some(token) = variable("CLAUDE_CODE_OAUTH_TOKEN") {
                return Ok(Some(Credentials::Claude(token)));
            }
            let directory = directory("CLAUDE_CONFIG_DIR", ".claude")?;
            let saved = read_json::<ClaudeAuth>(&directory.join(".credentials.json"))?;
            #[cfg(target_os = "macos")]
            let saved = match saved {
                Some(saved) => Some(saved),
                None => {
                    let output = command_output(
                        Path::new("/usr/bin/security"),
                        &[
                            "find-generic-password",
                            "-s",
                            "Claude Code-credentials",
                            "-w",
                        ],
                    )
                    .await?;
                    if output.status.success() {
                        Some(
                            serde_json::from_slice::<ClaudeAuth>(&output.stdout)
                                .map_err(|_| "Invalid Claude keychain credentials".to_owned())?,
                        )
                    } else {
                        None
                    }
                }
            };
            Ok(saved
                .and_then(|a| a.oauth)
                .filter(|a| !a.access_token.is_empty())
                .map(|a| Credentials::Claude(a.access_token)))
        }
        Provider::Opencode => {
            if let Some(token) = variable("OPENCODE_API_KEY") {
                return Ok(Some(Credentials::Opencode {
                    token,
                    org: variable("OPENCODE_ORG_ID"),
                }));
            }
            opencode(executable).await
        }
        Provider::Ollama => {
            if let Some(token) = variable("OLLAMA_API_KEY") {
                return Ok(Some(Credentials::OllamaToken(token)));
            }
            let path = home()?.join(".ollama/id_ed25519");
            if !path
                .try_exists()
                .map_err(|_| "Cannot access Ollama SSH key".to_owned())?
            {
                return Ok(None);
            }
            let pem =
                fs::read_to_string(&path).map_err(|_| "Cannot read Ollama SSH key".to_owned())?;
            let key = ollama_key(&pem)?;
            Ok(Some(Credentials::OllamaKey(Box::new(key))))
        }
    }
}

fn ollama_key(pem: &str) -> Result<ssh_key::PrivateKey, String> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    // Go's PEM encoder wraps at 64 columns; ssh-key's PEM decoder expects OpenSSH's 70.
    let body = pem
        .trim()
        .strip_prefix("-----BEGIN OPENSSH PRIVATE KEY-----")
        .and_then(|body| body.strip_suffix("-----END OPENSSH PRIVATE KEY-----"))
        .ok_or("Invalid Ollama SSH key PEM")?;
    let encoded: String = body.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    let bytes = STANDARD
        .decode(encoded)
        .map_err(|_| "Invalid Ollama SSH key Base64")?;
    ssh_key::PrivateKey::from_bytes(&bytes).map_err(|_| "Invalid Ollama SSH private key".into())
}

pub fn ollama_authorization(
    key: &ssh_key::PrivateKey,
    timestamp: u64,
) -> Result<(String, String), String> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use signature::Signer;
    let uri = format!("/api/balance?ts={timestamp}");
    let signature: ssh_key::Signature = key
        .try_sign(format!("GET,{uri}").as_bytes())
        .map_err(|_| "Cannot sign with Ollama SSH key".to_owned())?;
    let public = key
        .public_key()
        .to_openssh()
        .map_err(|_| "Cannot encode Ollama public key".to_owned())?;
    let public = public
        .split_whitespace()
        .nth(1)
        .ok_or("Invalid Ollama public key")?;
    Ok((
        uri,
        format!("{public}:{}", STANDARD.encode(signature.as_bytes())),
    ))
}

pub fn timestamp() -> Result<u64, String> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|t| t.as_secs())
        .map_err(|_| "System clock precedes Unix epoch".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{Engine, engine::general_purpose::STANDARD};
    use signature::Verifier;

    #[test]
    fn ollama_signature_matches_upstream_wire_format() {
        let keypair = ssh_key::private::Ed25519Keypair::from_seed(&[7; 32]);
        let key = ssh_key::PrivateKey::from(keypair);
        let (uri, header) = ollama_authorization(&key, 12345).unwrap();
        assert_eq!(uri, "/api/balance?ts=12345");
        let (public, encoded) = header.split_once(':').unwrap();
        assert_eq!(
            key.public_key()
                .to_openssh()
                .unwrap()
                .split_whitespace()
                .nth(1)
                .unwrap(),
            public
        );
        let signature = ssh_key::Signature::new(
            ssh_key::Algorithm::Ed25519,
            STANDARD.decode(encoded).unwrap(),
        )
        .unwrap();
        Verifier::verify(
            key.public_key(),
            format!("GET,{uri}").as_bytes(),
            &signature,
        )
        .unwrap();
    }

    #[test]
    fn ollama_accepts_go_pem_wrapping() {
        let key = ssh_key::PrivateKey::from(ssh_key::private::Ed25519Keypair::from_seed(&[7; 32]));
        let encoded = STANDARD.encode(key.to_bytes().unwrap());
        let body = encoded
            .as_bytes()
            .chunks(64)
            .map(|line| std::str::from_utf8(line).unwrap())
            .collect::<Vec<_>>()
            .join("\n");
        let decoded = ollama_key(&format!(
            "-----BEGIN OPENSSH PRIVATE KEY-----\n{body}\n-----END OPENSSH PRIVATE KEY-----\n"
        ))
        .unwrap();
        assert_eq!(decoded.public_key(), key.public_key());
        assert!(ollama_key("not a PEM key").is_err());
    }

    #[test]
    fn opencode_export_selects_active_console_credential() {
        let entries: Vec<OpenEntry> = serde_json::from_str(r#"[
            {"integrationID":"opencode","active":false,"value":{"type":"key","key":"old"}},
            {"integrationID":"opencode","active":true,"value":{"type":"oauth","access":"current","metadata":{"orgID":"workspace"}}}
        ]"#).unwrap();
        let credential = entries
            .into_iter()
            .find(|e| e.active && e.integration_id == "opencode")
            .and_then(|e| open_credential(e.value))
            .unwrap();
        assert!(
            matches!(credential, Credentials::Opencode { token, org: Some(org) } if token == "current" && org == "workspace")
        );
    }
}

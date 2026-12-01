//! Ollama credentials: the `OLLAMA_API_KEY` override, else the local
//! Ed25519 key Ollama itself uses for SSH-signed requests.

use super::{Env, Error as AuthError};
use secrecy::SecretString;
use ssh_key::private::KeypairData;

/// Ollama Cloud credentials. The token is a secret; the key stays boxed
/// since it is a signing capability, and neither is ever `Debug`.
pub enum Credentials {
    Token(SecretString),
    Key(Box<ssh_key::PrivateKey>),
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Source(#[from] AuthError),
    #[error("invalid Ollama SSH key PEM")]
    Pem,
    #[error("invalid Ollama SSH key Base64")]
    Base64,
    #[error("invalid Ollama SSH private key")]
    Key,
    #[error(
        "the Ollama SSH key must be Ed25519; it is the only algorithm whose signature format the signed request uses"
    )]
    NotEd25519,
    #[error("cannot sign with the Ollama SSH key")]
    Sign,
    #[error("cannot encode the Ollama public key")]
    PublicKey,
    #[error("the system clock precedes the Unix epoch")]
    Clock,
}

pub fn load(env: &Env) -> Result<Option<Credentials>, Error> {
    if let Some(token) = env.var("OLLAMA_API_KEY") {
        return Ok(Some(Credentials::Token(SecretString::from(token))));
    }
    let mut path = env.home()?.to_owned();
    // Reuse the owned buffer rather than allocating a second path.
    path.push(".ollama");
    path.push("id_ed25519");
    if !path.try_exists().map_err(|source| AuthError::Read {
        path: path.clone(),
        source,
    })? {
        return Ok(None);
    }
    let pem = std::fs::read_to_string(&path).map_err(|source| AuthError::Read {
        path: path.clone(),
        source,
    })?;
    Ok(Some(Credentials::Key(Box::new(ed25519_key(&pem)?))))
}

/// Parse Ollama's OpenSSH private key, restricted to Ed25519: the signed
/// request format only carries Ed25519 signature bytes.
fn ed25519_key(pem: &str) -> Result<ssh_key::PrivateKey, Error> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    // Go's PEM encoder wraps at 64 columns; ssh-key's PEM decoder expects
    // OpenSSH's 70, so the body is reassembled without whitespace first.
    let body = pem
        .trim()
        .strip_prefix("-----BEGIN OPENSSH PRIVATE KEY-----")
        .and_then(|body| body.strip_suffix("-----END OPENSSH PRIVATE KEY-----"))
        .ok_or(Error::Pem)?;
    let encoded: String = body.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    let bytes = STANDARD.decode(encoded).map_err(|_| Error::Base64)?;
    let key = ssh_key::PrivateKey::from_bytes(&bytes).map_err(|_| Error::Key)?;
    match key.key_data() {
        KeypairData::Ed25519(_) => Ok(key),
        _ => Err(Error::NotEd25519),
    }
}

/// The request URI and `public:signature` authorization pair for a balance
/// request at `timestamp`, mirroring Ollama's own SSH authentication.
pub fn authorization(key: &ssh_key::PrivateKey, timestamp: u64) -> Result<(String, String), Error> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use signature::Signer;
    let uri = format!("/api/balance?ts={timestamp}");
    let signature: ssh_key::Signature = key
        .try_sign(format!("GET,{uri}").as_bytes())
        .map_err(|_| Error::Sign)?;
    let public = key
        .public_key()
        .to_openssh()
        .map_err(|_| Error::PublicKey)?;
    let public = public.split_whitespace().nth(1).ok_or(Error::PublicKey)?;
    Ok((
        uri,
        format!("{public}:{}", STANDARD.encode(signature.as_bytes())),
    ))
}

/// Seconds since the Unix epoch, for the signed request.
pub fn timestamp() -> Result<u64, Error> {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|time| time.as_secs())
        .map_err(|_| Error::Clock)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::testing::TempDir;
    use base64::{Engine, engine::general_purpose::STANDARD};
    use secrecy::ExposeSecret;
    use signature::Verifier;
    use std::fs;

    #[test]
    fn signature_matches_upstream_wire_format() {
        let key = ssh_key::PrivateKey::from(ssh_key::private::Ed25519Keypair::from_seed(&[7; 32]));
        let (uri, header) = authorization(&key, 12345).unwrap();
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
    fn signature_matches_a_go_generated_vector() {
        // Generated with Go's crypto/ed25519 — the same library Ollama's own
        // signer uses — over the same message and seed. Ed25519 signing is
        // deterministic, so any conforming implementation must reproduce
        // this exactly, proving interoperability beyond the library that
        // produced the signature. Regenerate with:
        //
        //   seed := bytes.Repeat([]byte{7}, 32)
        //   priv := ed25519.NewKeyFromSeed(seed)
        //   blob := lengthPrefixed("ssh-ed25519") + lengthPrefixed(priv.Public())
        //   sig  := ed25519.Sign(priv, []byte("GET,/api/balance?ts=12345"))
        //
        // (both values base64 with the standard alphabet).
        const GO_PUBLIC: &str =
            "AAAAC3NzaC1lZDI1NTE5AAAAIOpKbGPinFIKvvVQexMuxfmVR3auvr57kkIe6mkURtIs";
        const GO_SIGNATURE: &str = "EmRCRhpmM6Vrl7KQ5Nk8963wJ4b/QXs+1dyr+5etJyVE1wrtmdbgPTT7nbPbSKgxKbDzXKH/tvcDYWN5UaB/Bw==";
        let key = ssh_key::PrivateKey::from(ssh_key::private::Ed25519Keypair::from_seed(&[7; 32]));
        let (uri, header) = authorization(&key, 12345).unwrap();
        assert_eq!(uri, "/api/balance?ts=12345");
        let (public, signature) = header.split_once(':').unwrap();
        assert_eq!(public, GO_PUBLIC);
        assert_eq!(signature, GO_SIGNATURE);
    }

    #[test]
    fn accepts_go_pem_wrapping() {
        let key = ssh_key::PrivateKey::from(ssh_key::private::Ed25519Keypair::from_seed(&[7; 32]));
        let encoded = STANDARD.encode(key.to_bytes().unwrap());
        let body = encoded
            .as_bytes()
            .chunks(64)
            .map(|line| std::str::from_utf8(line).unwrap())
            .collect::<Vec<_>>()
            .join("\n");
        let decoded = ed25519_key(&format!(
            "-----BEGIN OPENSSH PRIVATE KEY-----\n{body}\n-----END OPENSSH PRIVATE KEY-----\n"
        ))
        .unwrap();
        assert_eq!(decoded.public_key(), key.public_key());
        assert!(ed25519_key("not a PEM key").is_err());
    }

    #[test]
    fn environment_key_takes_precedence_over_ssh_keys() {
        let root = TempDir::new("ollama-env");
        let env = Env::fixed(
            [("OLLAMA_API_KEY", "env-token")],
            Some(root.path().to_owned()),
            None,
            None,
        );
        match load(&env).unwrap().unwrap() {
            Credentials::Token(token) => assert_eq!(token.expose_secret(), "env-token"),
            Credentials::Key(_) => panic!("environment key must win"),
        }
    }

    #[test]
    fn missing_ssh_key_reports_absence() {
        let root = TempDir::new("ollama-none");
        let env = Env::isolated(root.path());
        assert!(load(&env).unwrap().is_none());
        let mut path = env.home().unwrap().to_owned();
        path.push(".ollama");
        fs::create_dir_all(&path).unwrap();
        path.push("id_ed25519");
        fs::write(&path, "not a PEM key").unwrap();
        assert!(load(&env).is_err());
    }
}

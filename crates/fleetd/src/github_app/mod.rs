//! The fleet's GitHub App (`fleetd/github-app.md`): the App's private key,
//! the RS256 JWT it signs, and the 1 h installation tokens fleetd mints
//! with it, cached in memory ([`Tokens`]) and recorded in `fleet_events`
//! ([`App`]).
//!
//! The key comes only from `$CREDENTIALS_DIRECTORY/github-app.pem`
//! (`LoadCredential=` of `/etc/daffy/github-app.pem`, root, 0600). No byte
//! of the key or of a token is in `fleet.db`, a log line, an alert or an
//! error text: [`Key`] and [`Token`] print as `<redacted>`.

pub mod check;
mod client;
mod record;
#[cfg(test)]
pub(crate) mod tests;
mod tokens;

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine as _;
use ring::rand::SystemRandom;
use ring::signature::{RSA_PKCS1_SHA256, RsaKeyPair};

pub use client::{GitHub, MintError, REFETCH_AFTER, sole};
pub use record::{
    App, GithubMintFailed, GithubTokenMinted, MINT_FAILED, NO_KEY, Recorded, down_text,
};
pub use tokens::{FAIL_TTL, Mint, Scope, Token, Tokens, Use, perms};

/// The key's name in `$CREDENTIALS_DIRECTORY` (`LoadCredential=`).
pub const CREDENTIAL: &str = "github-app.pem";

/// Where the key is at rest on the fleet VM: root's, 0600.
pub const KEY_PATH: &str = "/etc/daffy/github-app.pem";

/// The JWT's `iat` is this far before now, for clock drift.
const IAT_BEFORE: u64 = 60;

/// The JWT's `exp` is this far after now: 9 min, under GitHub's 10.
const EXP_AFTER: u64 = 540;

/// The fleet role's `daffy.fleet.githubApp.*` options ("NixOS options").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// `appId`: the App id (6003610).
    pub app_id: u64,
    /// `apiUrl`: GitHub's REST API, no trailing `/`.
    pub api_url: String,
    /// `gitUrl`: GitHub's git host, no trailing `/`.
    pub git_url: String,
    /// `github.refresh_before`: a token with less left is not used.
    pub refresh_before: Duration,
    /// `github.gateway_permissions`: the gateway token's permissions.
    pub gateway_permissions: BTreeMap<String, String>,
    /// `github.mcp_hosts`: the hosts a `github-app` backend URL may have.
    pub mcp_hosts: Vec<String>,
    /// `$CREDENTIALS_DIRECTORY`, where systemd put the key; `None` when
    /// fleetd runs without it.
    pub credentials: Option<PathBuf>,
}

/// The App's private key. Its `Debug` shows no byte of it.
pub struct Key(RsaKeyPair);

impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Key(<redacted>)")
    }
}

/// Why there is no [`Key`]. No variant holds a byte of the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyError {
    /// fleetd runs with no `$CREDENTIALS_DIRECTORY`.
    NoCredentials,
    /// The file is missing or unreadable.
    Unreadable { path: PathBuf, error: String },
    /// The file is not one PEM block of `RSA PRIVATE KEY` or `PRIVATE KEY`.
    NotPem,
    /// ring refused the key (`InvalidEncoding`, `TooSmall`, ...).
    Rejected(String),
    /// Signing failed.
    Sign,
}

impl fmt::Display for KeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoCredentials => {
                write!(f, "no $CREDENTIALS_DIRECTORY: fleetd.service has no LoadCredential")
            }
            Self::Unreadable { path, error } => {
                write!(f, "cannot read {}: {error}", path.display())
            }
            Self::NotPem => f.write_str("the key is not an RSA private key in PEM"),
            Self::Rejected(why) => write!(f, "the key is not a usable RSA key: {why}"),
            Self::Sign => f.write_str("cannot sign the JWT"),
        }
    }
}

impl Key {
    /// The key of `pem`: PKCS#1 (`BEGIN RSA PRIVATE KEY`, GitHub's form)
    /// or PKCS#8 (`BEGIN PRIVATE KEY`), at least 2048 bits.
    ///
    /// # Errors
    ///
    /// [`KeyError::NotPem`] or [`KeyError::Rejected`].
    pub fn from_pem(pem: &str) -> Result<Self, KeyError> {
        let (label, der) = pem_der(pem).ok_or(KeyError::NotPem)?;
        let pair = match label {
            "RSA PRIVATE KEY" => RsaKeyPair::from_der(&der),
            "PRIVATE KEY" => RsaKeyPair::from_pkcs8(&der),
            _ => return Err(KeyError::NotPem),
        };
        pair.map(Self).map_err(|e| KeyError::Rejected(e.to_string()))
    }

    /// The key in the file `path`.
    ///
    /// # Errors
    ///
    /// [`KeyError::Unreadable`], or as [`Key::from_pem`].
    pub fn load(path: &Path) -> Result<Self, KeyError> {
        let pem = std::fs::read_to_string(path).map_err(|e| KeyError::Unreadable {
            path: path.to_owned(),
            error: e.kind().to_string(),
        })?;
        Self::from_pem(&pem)
    }

    /// The key systemd passed: `<credentials>/github-app.pem`.
    ///
    /// # Errors
    ///
    /// [`KeyError::NoCredentials`] when `credentials` is `None`, else as
    /// [`Key::load`].
    pub fn credential(credentials: Option<&Path>) -> Result<Self, KeyError> {
        Self::load(&credentials.ok_or(KeyError::NoCredentials)?.join(CREDENTIAL))
    }

    /// The public key, DER `RSAPublicKey`: for a check of a signature.
    #[must_use]
    pub fn public_der(&self) -> &[u8] {
        self.0.public().as_ref()
    }
}

/// The label and bytes of the first PEM block of `pem`.
fn pem_der(pem: &str) -> Option<(&str, Vec<u8>)> {
    let (_, rest) = pem.split_once("-----BEGIN ")?;
    let (label, rest) = rest.split_once("-----")?;
    let (body, _) = rest.split_once(format!("-----END {label}-----").as_str())?;
    let b64: String = body.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    let der = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
    Some((label, der))
}

/// The App's JWT at `now` (unix seconds): RS256, `iat` = now - 60 s,
/// `exp` = now + 9 min, `iss` = `app_id`. Pure but for ring's blinding.
///
/// # Errors
///
/// [`KeyError::Sign`] when ring cannot sign (no system randomness).
pub fn jwt(app_id: u64, key: &Key, now: u64) -> Result<String, KeyError> {
    let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let header = b64.encode(br#"{"alg":"RS256","typ":"JWT"}"#);
    let claims = serde_json::json!({
        "iat": now.saturating_sub(IAT_BEFORE),
        "exp": now.saturating_add(EXP_AFTER),
        "iss": app_id,
    });
    let input = format!("{header}.{}", b64.encode(claims.to_string()));
    let mut signature = vec![0; key.0.public().modulus_len()];
    key.0
        .sign(&RSA_PKCS1_SHA256, &SystemRandom::new(), input.as_bytes(), &mut signature)
        .map_err(|_| KeyError::Sign)?;
    Ok(format!("{input}.{}", b64.encode(signature)))
}

/// `text` with each of `secrets` (a token, a JWT) replaced by
/// `<redacted>`: for any text that may echo a request.
#[must_use]
pub fn redact(text: &str, secrets: &[&str]) -> String {
    secrets
        .iter()
        .filter(|s| !s.is_empty())
        .fold(text.to_owned(), |t, s| t.replace(s, "<redacted>"))
}

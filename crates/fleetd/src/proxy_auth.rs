//! The proxy secret in fleetd (`fleetd/self-hosted.md`, "Operator auth on
//! `:8000`"): [`paths`] and [`load`] read the current and the previous
//! secret at start, [`note`] gives the start a journal line during a
//! rotation.
//!
//! - The secrets come from `$CREDENTIALS_DIRECTORY/proxy-secret` and
//!   `proxy-secret.previous` (`LoadCredential=` of `/etc/daffy/proxy-secret`
//!   and `/etc/daffy/proxy-secret.previous`), or `--proxy-secret` and
//!   `--proxy-secret-previous`.
//! - A file that is absent is no secret; an existing file that cannot be
//!   read, is empty, or holds fewer than [`proxy::MIN_SECRET_BYTES`] bytes
//!   stops the start with an error that names the file and never a byte of
//!   the secret. `--operator-auth proxy` then refuses an empty
//!   [`ProxySecrets`] at startup ([`proxy::validate_proxy_startup`]).
//! - No note or error holds a byte of a secret.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use daffy_core::fleet::auth::proxy::{self, OperatorAuth, ProxySecrets};
use daffy_core::fleet::machines::DEFAULT_SKEW_SECONDS;

/// Default request body cap on `--agent-listen` (`:8081`): 16 MiB.
pub const DEFAULT_MAX_BODY_BYTES: usize = 16 * 1024 * 1024;

/// CLI flags for the self-hosted listener and proxy-auth mode
/// (`fleetd/self-hosted.md`).
#[derive(clap::Args)]
pub struct Args {
    /// The private Ed25519 agent API port (`/v1/*` and `POST /v1/enroll`)
    #[arg(long, value_name = "ADDR")]
    pub agent_listen: Option<SocketAddr>,
    /// Operator auth on `--listen`: `exe-dev` (default) or `proxy`
    #[arg(long, value_name = "MODE", default_value = "exe-dev", value_parser = operator_auth)]
    pub operator_auth: OperatorAuth,
    /// Ed25519 timestamp skew window on `--agent-listen`, in seconds
    #[arg(long, value_name = "SECONDS", default_value_t = DEFAULT_SKEW_SECONDS)]
    pub machine_skew_seconds: i64,
    /// Optional logout URL in `proxy` mode; empty omits the sign-out form
    #[arg(long, value_name = "URL")]
    pub logout_url: Option<String>,
    /// The proxy secret; default: `$CREDENTIALS_DIRECTORY/proxy-secret`
    #[arg(long, value_name = "FILE")]
    pub proxy_secret: Option<PathBuf>,
    /// The previous proxy secret; default: `$CREDENTIALS_DIRECTORY/proxy-secret.previous`
    #[arg(long, value_name = "FILE")]
    pub proxy_secret_previous: Option<PathBuf>,
}

/// Self-hosted auth settings held on [`crate::Settings`].
#[derive(Debug, Clone)]
pub struct Config {
    pub operator_auth: OperatorAuth,
    pub proxy_secrets: ProxySecrets,
    pub logout_url: Option<String>,
    pub machine_skew_seconds: i64,
    pub machine_max_body_bytes: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            operator_auth: OperatorAuth::ExeDev,
            proxy_secrets: ProxySecrets::default(),
            logout_url: None,
            machine_skew_seconds: DEFAULT_SKEW_SECONDS,
            machine_max_body_bytes: DEFAULT_MAX_BODY_BYTES,
        }
    }
}

impl Args {
    /// Loads the proxy secrets and checks startup invariants against `listen`.
    ///
    /// # Errors
    ///
    /// A secret file read/validation error, or a non-loopback `--listen` /
    /// missing secret in `proxy` mode. Never holds a byte of a secret.
    pub fn config(&self, listen: SocketAddr, credentials: Option<&Path>) -> Result<Config, String> {
        let proxy_secrets = load(&paths(
            self.proxy_secret.clone(),
            self.proxy_secret_previous.clone(),
            credentials,
        ))?;
        proxy::validate_proxy_startup(self.operator_auth, listen, &proxy_secrets)?;
        let logout_url = self.logout_url.as_deref().map(str::trim).filter(|s| !s.is_empty());
        Ok(Config {
            operator_auth: self.operator_auth,
            proxy_secrets,
            logout_url: logout_url.map(str::to_owned),
            machine_skew_seconds: self.machine_skew_seconds,
            machine_max_body_bytes: DEFAULT_MAX_BODY_BYTES,
        })
    }
}

fn operator_auth(s: &str) -> Result<OperatorAuth, String> {
    s.parse()
}

/// The two files fleetd reads: `--proxy-secret` and
/// `--proxy-secret-previous`, else those in `credentials`
/// (`$CREDENTIALS_DIRECTORY`); `None` when neither is given.
#[must_use]
pub fn paths(
    current: Option<PathBuf>,
    previous: Option<PathBuf>,
    credentials: Option<&Path>,
) -> [Option<PathBuf>; 2] {
    [
        current.or_else(|| credentials.map(|c| c.join(proxy::CREDENTIAL))),
        previous.or_else(|| credentials.map(|c| c.join(proxy::PREVIOUS_CREDENTIAL))),
    ]
}

/// The secrets of the two files. A file that is absent is no secret; one
/// that cannot be read, is empty or is shorter than
/// [`proxy::MIN_SECRET_BYTES`] bytes is an error that names the file and
/// holds no secret byte.
///
/// # Errors
///
/// The start error for a file that cannot be read or is not a valid secret.
pub fn load(paths: &[Option<PathBuf>; 2]) -> Result<ProxySecrets, String> {
    let [current, previous] = paths;
    let current = read(current.as_deref(), proxy::CREDENTIAL)?;
    let previous = read(previous.as_deref(), proxy::PREVIOUS_CREDENTIAL)?;
    Ok(ProxySecrets::new(current.as_deref(), previous.as_deref()))
}

/// The text of one secret file: `Ok(None)` when there is no path or the file
/// is absent. The error names the path and never holds a byte of the secret.
fn read(path: Option<&Path>, name: &str) -> Result<Option<String>, String> {
    let Some(path) = path else { return Ok(None) };
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            let shown = path.display();
            let min = proxy::MIN_SECRET_BYTES;
            return Err(format!(
                "fleetd: cannot read proxy secret file {shown} ({name}): {e}\nhint: make it a \
                 file fleetd can read, at least {min} bytes"
            ));
        }
    };
    if let Err(e) = proxy::validate_secret(&text) {
        let shown = path.display();
        let min = proxy::MIN_SECRET_BYTES;
        return Err(format!(
            "fleetd: bad proxy secret file {shown} ({name}): {e}\nhint: write at least {min} \
             bytes, e.g. the output of `openssl rand -hex 32`"
        ));
    }
    Ok(Some(text))
}

/// The start's journal note on `secrets`: a rotation reminder when a
/// previous secret is loaded. It holds no byte of a secret.
#[must_use]
pub fn note(secrets: &ProxySecrets) -> Option<String> {
    secrets.has_previous().then(|| {
        "fleetd: proxy secret: the current and the previous one are accepted; remove the \
         previous one once the reverse proxy has the new one"
            .to_owned()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const CUR: &str = "0123456789abcdef0123456789abcdef";
    const OLD: &str = "fedcba9876543210fedcba9876543210";

    #[test]
    fn missing_files_are_no_secret_and_no_note() {
        let dir = tempfile::tempdir().unwrap();
        let p = paths(None, None, Some(dir.path()));
        let s = load(&p).unwrap();
        assert!(s.is_empty(), "no file: no secret");
        assert_eq!(note(&s), None);
        assert!(load(&[None, None]).unwrap().is_empty(), "no credentials directory");
    }

    #[test]
    fn the_files_give_the_current_and_the_previous_secret() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(proxy::CREDENTIAL), format!("{CUR}\n")).unwrap();
        let p = paths(None, None, Some(dir.path()));
        let s = load(&p).unwrap();
        assert_eq!(s, ProxySecrets::new(Some(CUR), None));
        assert_eq!(note(&s), None, "one secret: nothing to note");
        let old = dir.path().join(proxy::PREVIOUS_CREDENTIAL);
        std::fs::write(old, format!("{OLD}\r\n")).unwrap();
        let s = load(&p).unwrap();
        assert_eq!(s, ProxySecrets::new(Some(CUR), Some(OLD)));
        assert!(s.has_previous(), "a rotation");
        let n = note(&s).unwrap();
        assert!(n.contains("previous") && !n.contains(CUR) && !n.contains(OLD), "{n}");
        let flag = dir.path().join("other");
        assert_eq!(paths(Some(flag.clone()), None, Some(dir.path()))[0], Some(flag));
    }

    #[test]
    fn a_short_empty_or_unreadable_secret_file_is_an_error_without_its_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(proxy::CREDENTIAL);
        let p = paths(None, None, Some(dir.path()));
        std::fs::write(&path, "short-secret-bytes").unwrap();
        let err = load(&p).unwrap_err();
        assert!(err.contains("bad proxy secret file") && err.contains("shorter than 32"), "{err}");
        assert!(!err.contains("short-secret-bytes"), "{err}");
        std::fs::write(&path, "\n").unwrap();
        let err = load(&p).unwrap_err();
        assert!(err.contains("empty"), "{err}");
        std::fs::write(&path, format!("{CUR}\n")).unwrap();
        std::fs::write(dir.path().join(proxy::PREVIOUS_CREDENTIAL), "tiny").unwrap();
        let err = load(&p).unwrap_err();
        assert!(err.contains(proxy::PREVIOUS_CREDENTIAL), "{err}");
        assert!(err.contains("shorter than 32"), "{err}");
        assert!(!err.contains("tiny"), "{err}");
        let unreadable = dir.path().join("dir-as-secret");
        std::fs::create_dir(&unreadable).unwrap();
        let err = load(&[Some(unreadable), None]).unwrap_err();
        assert!(err.contains("cannot read proxy secret file"), "{err}");
    }
}

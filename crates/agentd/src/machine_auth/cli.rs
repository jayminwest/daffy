//! The command-line side of machine auth: `--machine-key` and
//! `--machine-name` on agentd, `agentd enroll` and `agentd pass-bootstrap`
//! (`fleetd/self-hosted.md`, "One-time enrollment" and "Ephemeral pass
//! `user_data` schema (v1)"). No command here ever prints the join token or
//! private key bytes.

use std::ffi::OsStr;
use std::fs;
use std::io::{BufRead as _, Write};
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use clap::Args;
use daffy_core::Clock;
use daffy_core::fleet::machines::EnrollRequest;

use super::{DEFAULT_MACHINE_KEY_PATH, MachineKey, MachineSigner, bootstrap_pass, enroll};
use crate::exit;

/// How long `enroll` and `pass-bootstrap` wait for fleetd.
const TIMEOUT: Duration = Duration::from_secs(30);

/// The flags that turn on signed fleetd `:8081` requests.
#[derive(Debug, Clone, Default, Args)]
pub struct MachineArgs {
    /// Sign fleetd `:8081` requests with this machine key (`0600`, PKCS#8)
    #[arg(long, value_name = "PATH")]
    pub machine_key: Option<PathBuf>,
    /// The `X-Daffy-Machine` name; default: this host's name
    #[arg(long, value_name = "NAME")]
    pub machine_name: Option<String>,
}

impl MachineArgs {
    /// Loads the machine key and signer; `None` when `--machine-key` is
    /// not set (every request stays unsigned).
    ///
    /// # Errors
    ///
    /// The key file is missing, unreadable, not `0600` or not a key; or
    /// the machine name is empty or not printable ASCII.
    pub fn load(&self, clock: Arc<dyn Clock>) -> Result<Option<MachineSigner>, String> {
        let Some(path) = &self.machine_key else { return Ok(None) };
        let key =
            MachineKey::load(path).map_err(|e| format!("--machine-key {}: {e}", path.display()))?;
        let name = if let Some(name) = self.machine_name.as_deref() {
            name.trim().to_owned()
        } else {
            hostname()?
        };
        check_machine_name(&name)?;
        Ok(Some(MachineSigner::new(Arc::new(key), &name, clock)))
    }

    /// Adds `--machine-key` and `--machine-name` to a child agentd.
    pub fn apply(&self, cmd: &mut Command) {
        if let Some(path) = &self.machine_key {
            cmd.arg("--machine-key").arg(path);
        }
        if let Some(name) = &self.machine_name {
            cmd.arg("--machine-name").arg(name);
        }
    }
}

/// This host's name, the default `X-Daffy-Machine`.
fn hostname() -> Result<String, String> {
    let name = nix::unistd::gethostname()
        .map_err(|e| format!("--machine-name: cannot read this host's name: {e}"))?;
    Ok(name.to_string_lossy().trim().to_owned())
}

fn check_machine_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("--machine-name: the machine name is empty".to_owned());
    }
    if !name.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(format!(
            "--machine-name {name:?}: the machine name must be printable ASCII with no spaces"
        ));
    }
    Ok(())
}

fn check_fleet_url(url: &str) -> Result<(), String> {
    let parsed =
        reqwest::Url::parse(url).map_err(|e| format!("--fleet-url {url}: not a URL: {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host().is_none() {
        return Err(format!("--fleet-url {url}: give an http(s) URL with a host"));
    }
    Ok(())
}

fn runtime() -> Result<tokio::runtime::Runtime, String> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("cannot start the tokio runtime: {e}"))
}

fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| format!("cannot build the HTTP client: {e}"))
}

/// `agentd enroll`: enroll this machine with fleetd and save its key.
#[derive(Debug, Args)]
pub struct Enroll {
    /// fleetd's private `:8081` base URL
    #[arg(long, value_name = "URL")]
    pub fleet_url: String,
    /// The machine name to enroll
    #[arg(long, value_name = "NAME")]
    pub machine: String,
    /// The one-time join token
    #[arg(long, value_name = "TOKEN")]
    pub join_token: Option<String>,
    /// A file holding the join token (`-` for one line on stdin)
    #[arg(long, value_name = "PATH")]
    pub join_token_file: Option<PathBuf>,
    /// Where to write the machine key (0600)
    #[arg(long, value_name = "PATH", default_value = DEFAULT_MACHINE_KEY_PATH)]
    pub key_path: PathBuf,
}

impl Enroll {
    /// Runs `agentd enroll`; its exit code.
    pub fn run(&self, out: &mut dyn Write, err: &mut dyn Write) -> u8 {
        match self.enroll_machine(out) {
            Ok(()) => exit::OK,
            Err((code, text)) => {
                let _ = writeln!(err, "agentd: enroll: {text}");
                code
            }
        }
    }

    fn enroll_machine(&self, out: &mut dyn Write) -> Result<(), (u8, String)> {
        let token = self.token()?;
        check_machine_name(&self.machine).map_err(|e| (exit::USAGE, e))?;
        check_fleet_url(&self.fleet_url).map_err(|e| (exit::USAGE, e))?;
        let key = MachineKey::generate().map_err(|e| (exit::ERROR, e.to_string()))?;
        key.save_0600(&self.key_path).map_err(|e| (exit::ERROR, e.to_string()))?;
        let mut req = EnrollRequest {
            machine: self.machine.clone(),
            join_token: token,
            public_key: key.public_key_hex(),
        };
        let rt = runtime().map_err(|e| (exit::ERROR, e))?;
        let result = rt.block_on(async {
            let http = client().map_err(|e| (exit::ERROR, e))?;
            enroll(&http, &self.fleet_url, &req).await.map_err(|e| (exit::ERROR, e.to_string()))
        });
        req.join_token.clear();
        req.join_token.shrink_to(0);
        let enrolled = result?;
        let _ = writeln!(
            out,
            "enrolled {} ({}) at {}; key written to {}",
            enrolled.machine,
            enrolled.kind.as_str(),
            enrolled.enrolled_at,
            self.key_path.display()
        );
        Ok(())
    }

    fn token(&self) -> Result<String, (u8, String)> {
        let raw = match (&self.join_token, &self.join_token_file) {
            (Some(token), None) => token.clone(),
            (None, Some(path)) if path.as_os_str() == OsStr::new("-") => {
                let mut line = String::new();
                std::io::stdin().lock().read_line(&mut line).map_err(|e| {
                    (exit::ERROR, format!("cannot read the join token from stdin: {e}"))
                })?;
                line
            }
            (None, Some(path)) => fs::read_to_string(path)
                .map_err(|e| (exit::ERROR, format!("cannot read {}: {e}", path.display())))?,
            _ => {
                return Err((
                    exit::USAGE,
                    "give exactly one of --join-token or --join-token-file".to_owned(),
                ));
            }
        };
        let token = raw.trim();
        if token.is_empty() || !token.bytes().all(|b| b.is_ascii_graphic()) {
            return Err((
                exit::USAGE,
                "--join-token: the join token must be non-empty printable ASCII".to_owned(),
            ));
        }
        Ok(token.to_owned())
    }
}

/// `agentd pass-bootstrap`: enroll an ephemeral pass from its EC2
/// `user_data`.
#[derive(Debug, Args)]
pub struct PassBootstrap {
    /// The EC2 `user_data` JSON file (schema v1)
    #[arg(long, value_name = "PATH")]
    pub user_data: PathBuf,
    /// Where to write the machine key (0600)
    #[arg(long, value_name = "PATH", default_value = DEFAULT_MACHINE_KEY_PATH)]
    pub key_path: PathBuf,
}

impl PassBootstrap {
    /// Runs `agentd pass-bootstrap`; its exit code.
    pub fn run(&self, out: &mut dyn Write, err: &mut dyn Write) -> u8 {
        let done = runtime().and_then(|rt| {
            let http = client()?;
            let result = rt.block_on(bootstrap_pass(&http, &self.user_data, &self.key_path, true));
            result.map_err(|e| e.to_string())
        });
        match done {
            Ok((enrolled, _pass)) => {
                let _ = writeln!(
                    out,
                    "enrolled {} ({}) at {}; key written to {}; removed {}",
                    enrolled.machine,
                    enrolled.kind.as_str(),
                    enrolled.enrolled_at,
                    self.key_path.display(),
                    self.user_data.display()
                );
                exit::OK
            }
            Err(e) => {
                let _ = writeln!(err, "agentd: pass-bootstrap: {e}");
                exit::ERROR
            }
        }
    }
}

#[cfg(test)]
#[path = "cli_tests.rs"]
mod tests;

//! `daffy github` (`fleetd/github-app.md`, "Commands"): the App's status on
//! the fleet VM, and the App key's install from the operator's machine. The
//! key is read here, checked, and written to ssh's stdin: never to an
//! argument, a log line or a message.

use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use base64::Engine as _;
use clap::{Args, Subcommand};
use daffy_core::Timestamp;
use daffy_core::control::ErrorBody;
use daffy_core::timefmt::{self, Zone};
use serde_json::{Value, json};

use crate::client::Remote;
use crate::fleet::FleetClient;
use crate::output::{Ctx, Output};

/// NixOS's wrappers and profile: the VM's login shell has neither in `PATH`.
const VM_PATH: &str = "/run/wrappers/bin:/run/current-system/sw/bin";

#[derive(Subcommand)]
pub enum GithubCommand {
    /// The App's id, key, installations and cached tokens (on the fleet VM)
    Status,
    /// Install or rotate the App's private key on the fleet VM
    Key {
        #[command(subcommand)]
        command: KeyCommand,
    },
}

#[derive(Subcommand)]
pub enum KeyCommand {
    /// Write a PEM key to /etc/daffy/github-app.pem (root, 0600), restart fleetd, show status
    Install(Install),
}

#[derive(Args)]
pub struct Install {
    /// The App's private key, a PEM file (BEGIN RSA PRIVATE KEY or BEGIN PRIVATE KEY)
    file: PathBuf,
    /// The fleet VM's ssh target (`exedev@<fleet>.exe.xyz`; the short name
    /// does not resolve off the VM)
    #[arg(long, value_name = "USER@HOST", default_value = "exedev@my-fleet.exe.xyz")]
    host: String,
    /// The ssh program
    #[arg(long, value_name = "PROGRAM", default_value = "ssh")]
    ssh: PathBuf,
}

impl GithubCommand {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Status => "github status",
            Self::Key { command: KeyCommand::Install(_) } => "github key install",
        }
    }
}

/// `github status`: fleetd's answer, and the lines people read.
///
/// # Errors
///
/// fleetd's refusal, or `fleetd_down`.
pub fn status(fleet: &FleetClient) -> anyhow::Result<Output> {
    let v = fleet.call("github_status", json!({}))?;
    let human = status_text(&v);
    Ok(Output::new(v, human))
}

/// `github key install`: check `install.file`, stream it to the fleet VM's
/// `/etc/daffy/github-app.pem` over ssh's stdin, restart fleetd, then run
/// `daffy github status` there. A failed status is a warning: the key is in.
///
/// # Errors
///
/// A file that is not a readable RSA private key in PEM (`usage`, exit 2),
/// or ssh failing to install the key or restart fleetd.
pub fn install(install: &Install, ctx: &mut Ctx<'_>) -> anyhow::Result<Output> {
    let key = read_key(&install.file)?;
    let ssh = Ssh { program: install.ssh.clone(), host: install.host.clone() };
    ssh.check_host()?;
    ssh.write_key(&key)?;
    ssh.run("sudo systemctl restart fleetd")?;
    match ssh.output("daffy github status") {
        Ok(status) => {
            let human = match status.trim_end() {
                "" => "key installed; fleetd restarted".to_owned(),
                text => text.to_owned(),
            };
            let data = json!({
                "host": ssh.host,
                "installed": true,
                "status": human.clone(),
            });
            Ok(Output::new(data, human))
        }
        Err(e) => {
            let why = e.to_string();
            ctx.warn(&format!(
                "key installed and fleetd restarted, but daffy github status failed: {why}"
            ))?;
            let data = json!({
                "host": ssh.host,
                "installed": true,
                "status": Value::Null,
                "status_error": why,
            });
            Ok(Output::new(data, "key installed; fleetd restarted".to_owned()))
        }
    }
}

/// The key's bytes of `path`, after a local PEM check. No error text holds
/// a byte of the file.
fn read_key(path: &Path) -> anyhow::Result<Vec<u8>> {
    let bytes = fs::read(path).map_err(|e| {
        usage(
            format!("cannot read {}: {e}", path.display()),
            "pass the App's private key file, a PEM (BEGIN RSA PRIVATE KEY)",
        )
    })?;
    let text = std::str::from_utf8(&bytes).map_err(|_| {
        usage(
            format!("{} is not a text PEM file", path.display()),
            "pass the App's private key file GitHub gave you",
        )
    })?;
    key_pem(text).map_err(|why| {
        usage(
            format!("{}: {why}", path.display()),
            "pass the App's private key file GitHub gave you (BEGIN RSA PRIVATE KEY)",
        )
    })?;
    Ok(bytes)
}

/// Whether `text` is one PEM block of `RSA PRIVATE KEY` (`PKCS#1`, GitHub's
/// form) or `PRIVATE KEY` (`PKCS#8`), with a base64 body: what
/// `fleetd::github_app::Key::from_pem` accepts.
fn key_pem(text: &str) -> Result<(), &'static str> {
    const PKCS1: (&str, &str) =
        ("-----BEGIN RSA PRIVATE KEY-----", "-----END RSA PRIVATE KEY-----");
    const PKCS8: (&str, &str) = ("-----BEGIN PRIVATE KEY-----", "-----END PRIVATE KEY-----");
    let text = text.trim();
    let (begin, end) = if text.starts_with(PKCS1.0) {
        PKCS1
    } else if text.starts_with(PKCS8.0) {
        PKCS8
    } else {
        return Err("not an RSA private key in PEM (BEGIN RSA PRIVATE KEY or BEGIN PRIVATE KEY)");
    };
    let Some((body, _)) = text.strip_prefix(begin).and_then(|rest| rest.split_once(end)) else {
        return Err("the PEM has no END line for its BEGIN");
    };
    let body: String = body.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    let invalid = body.is_empty()
        || base64::engine::general_purpose::STANDARD.decode(body.as_bytes()).is_err();
    if invalid {
        return Err("the PEM body is not base64");
    }
    Ok(())
}

/// `daffy github status` for people: one `name: value` line per field, a
/// line per cached token.
fn status_text(v: &Value) -> String {
    let app_id = v["app_id"].as_u64().map_or_else(|| "none".to_owned(), |id| id.to_string());
    let key = if v["key_loaded"].as_bool() == Some(true) { "yes" } else { "no" };
    let installations =
        list(items(&v["installations"]), |i| format!("{} {}", text(&i["owner"]), i["id"]));
    let tokens = items(&v["tokens"]);
    let mut out = format!(
        "app id: {app_id}\nkey loaded: {key}\ninstallations: {installations}\ntokens: {}",
        tokens.len()
    );
    for token in tokens {
        let repositories = items(&token["repositories"]);
        let repos = if repositories.is_empty() {
            "all repos".to_owned()
        } else {
            list(repositories, |r| text(r).to_owned())
        };
        let _ = write!(
            out,
            "\n  {}  {}  expires {}",
            text(&token["use"]),
            repos,
            at(&token["expires_at"])
        );
    }
    let last = v["last_error"].as_str().unwrap_or("none");
    let _ = write!(out, "\nlast mint error: {last}");
    out
}

/// The array of `v`, or no items.
fn items(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}

/// `each` of `items`, comma-separated; `none` when empty.
fn list(items: &[Value], each: impl Fn(&Value) -> String) -> String {
    if items.is_empty() {
        return "none".to_owned();
    }
    items.iter().map(each).collect::<Vec<_>>().join(", ")
}

/// A JSON string, or `-`.
fn text(v: &Value) -> &str {
    v.as_str().unwrap_or("-")
}

/// A time in UTC.
fn at(v: &Value) -> String {
    v.as_i64().map_or_else(|| "-".to_owned(), |t| timefmt::absolute(Timestamp(t), &Zone::utc()))
}

/// `usage`: exit 2, with the next step.
fn usage(message: String, hint: &str) -> anyhow::Error {
    Remote(ErrorBody::new("usage", message, Some(hint.to_owned()))).into()
}

/// `internal`: exit 1, with the next step.
fn failed(message: String, hint: &str) -> anyhow::Error {
    Remote(ErrorBody::new("internal", message, Some(hint.to_owned()))).into()
}

/// The fleet VM's ssh, and the script wrapper its login shell needs.
struct Ssh {
    program: PathBuf,
    host: String,
}

impl Ssh {
    /// `host` is one ssh argument: it may not pass as an option.
    fn check_host(&self) -> anyhow::Result<()> {
        if self.host.is_empty() || self.host.starts_with('-') {
            return Err(usage(
                "the ssh target is empty or starts with '-'".to_owned(),
                "pass --host <user>@<fleet>",
            ));
        }
        Ok(())
    }

    /// `ssh` that runs `script` on the fleet VM.
    fn command(&self, script: &str) -> Command {
        let mut command = Command::new(&self.program);
        command
            .args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=15"])
            .arg(&self.host)
            .arg(on_vm(script));
        command
    }

    /// `key` to `/etc/daffy/github-app.pem` through ssh's stdin: no file
    /// on the fleet VM but that one, and no byte of the key in argv.
    fn write_key(&self, key: &[u8]) -> anyhow::Result<()> {
        const SCRIPT: &str = concat!(
            "sudo install -d -m 0755 -o root -g root /etc/daffy ",
            "&& sudo install -m 0600 -o root -g root /dev/stdin ",
            "/etc/daffy/github-app.pem",
        );
        let mut child = self
            .command(SCRIPT)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| cannot_run(&self.program, &e))?;
        let wrote = match child.stdin.take() {
            Some(mut stdin) => stdin.write_all(key).and_then(|()| stdin.flush()),
            None => Err(std::io::Error::other("ssh gave no stdin")),
        };
        let status = child.wait().map_err(|e| cannot_run(&self.program, &e))?;
        if !status.success() {
            return Err(failed(
                format!("ssh {} could not install the key ({status})", self.host),
                "check that the fleet VM is reachable and sudo works there",
            ));
        }
        wrote.map_err(|e| {
            failed(
                format!("ssh {} closed its stdin: {e}", self.host),
                "check that the fleet VM is reachable and sudo works there",
            )
        })?;
        Ok(())
    }

    /// Runs `script` with no stdin; its output is not read.
    fn run(&self, script: &str) -> anyhow::Result<()> {
        let status = self
            .command(script)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|e| cannot_run(&self.program, &e))?;
        if status.success() {
            return Ok(());
        }
        Err(failed(
            format!("ssh {}: {script} failed ({status})", self.host),
            "check the fleet VM's systemctl, then run it there by hand",
        ))
    }

    /// Runs `script` and gives its stdout.
    fn output(&self, script: &str) -> anyhow::Result<String> {
        let out = self
            .command(script)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| cannot_run(&self.program, &e))?;
        if !out.status.success() {
            return Err(failed(
                format!("ssh {}: {script} failed ({})", self.host, out.status),
                "run daffy github status on the fleet VM; the key is installed",
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }
}

/// `script` as the fleet VM's login shell runs it: NixOS's wrappers and
/// profile first in `PATH` (`docs/runbooks/github-app-deploy.md`).
fn on_vm(script: &str) -> String {
    format!("PATH={VM_PATH}:$PATH; export PATH; {script}")
}

/// ssh could not start.
fn cannot_run(program: &Path, e: &std::io::Error) -> anyhow::Error {
    failed(format!("cannot run {}: {e}", program.display()), "install ssh, or pass --ssh <program>")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_pem_takes_both_rsa_forms_and_refuses_the_rest() {
        for (begin, end) in [
            ("-----BEGIN RSA PRIVATE KEY-----", "-----END RSA PRIVATE KEY-----"),
            ("-----BEGIN PRIVATE KEY-----", "-----END PRIVATE KEY-----"),
        ] {
            assert!(key_pem(&format!("{begin}\nAAAA\n{end}\n")).is_ok(), "{begin}");
        }
        for bad in [
            "not a key",
            "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----",
            "-----BEGIN RSA PRIVATE KEY-----\n!!!!\n-----END RSA PRIVATE KEY-----",
            "-----BEGIN RSA PRIVATE KEY-----\nAAAA\n",
        ] {
            assert!(key_pem(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn status_names_the_app_the_key_the_installations_and_the_tokens() {
        let v = json!({
            "app_id": 6_003_610,
            "key_loaded": true,
            "installations": [{ "owner": "o", "id": 7 }],
            "tokens": [{
                "use": "git", "owner": "o", "repositories": ["o/r"],
                "permissions": {}, "expires_at": 1_767_225_600_000u64,
            }],
            "last_error": null,
        });
        assert_eq!(
            status_text(&v),
            "app id: 6003610\nkey loaded: yes\ninstallations: o 7\ntokens: 1\n  \
             git  o/r  expires 2026-01-01 00:00 +00:00\nlast mint error: none"
        );
        assert_eq!(
            status_text(&json!({
                "app_id": null, "key_loaded": false, "installations": [], "tokens": [],
                "last_error": null,
            })),
            "app id: none\nkey loaded: no\ninstallations: none\ntokens: 0\n\
             last mint error: none"
        );
    }
}

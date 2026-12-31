//! `daffy files` on an agent VM, through `daffy-exe-api`
//! (`fleetd/dashboard.md`, "Files"): as user `agent`, every binary by
//! absolute path (exe.dev's exec shell has no NixOS `PATH`), the path as
//! base64. exe.dev answers ndjson; the exit code is its last line, and
//! `daffy --json` puts its answer or its error in one envelope on stdout.
//!
//! Each failure is an [`ErrorBody`] for the page: `daffy files`'s own
//! (`not_found`, `invalid`, `denied`), `exe_api_down`, `vm_<state>` when
//! the command did not run because the VM is not running, else `error`.

use axum::http::StatusCode;
use daffy_core::control::ErrorBody;
use daffy_core::files::{self, Content, Listing};
use daffy_core::fleet::AgentName;
use daffy_core::fleet::supervision::status;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::Fleet;
use crate::exe_api::{ExeApi, SUDO, SW};
use crate::features::supervision;
use crate::vm_driver::{Driver, DriverError, DriverKind, VmDriver as _};

/// The user whose view the page shows: the agent's tools run as it.
const USER: &str = "agent";

/// The `status` of a VM that runs, in `ls --json`.
const RUNNING: &str = "running";

/// What a path is on the VM.
pub(super) enum Found {
    Dir(Listing),
    File(Content),
}

/// The arguments of `daffy files <verb>` for `path`, with its limit flag.
fn daffy_args(verb: &str, path: &str, limit: (&str, u64)) -> Vec<String> {
    let (flag, n) = limit;
    vec![
        verb.to_owned(),
        "--path-b64".to_owned(),
        files::encode(path),
        flag.to_owned(),
        n.to_string(),
        "--json".to_owned(),
    ]
}

/// The exe.dev command line of `daffy files <verb>` for `path` on `agent`'s
/// VM, and the arguments the VM driver's `files_command` takes.
fn call_of(agent: &AgentName, verb: &str, path: &str, limit: (&str, u64)) -> (String, Vec<String>) {
    let args = daffy_args(verb, path, limit);
    let line = format!("ssh {agent} {SUDO} -n -u {USER} {SW}/daffy files {}", args.join(" "));
    (line, args)
}

/// Why a command has no answer.
enum Failed {
    /// `daffy files` answered with an error envelope.
    Daffy(ErrorBody),
    /// `daffy-exe-api` or the VM driver did not run it.
    Api(String),
    /// It ended with no envelope: ssh, sudo or the binary failed.
    Exit { code: i64, stderr: String },
}

/// `path` on `agent`'s VM: a directory's listing, else (`ls` says it is
/// no directory) the file. Each `daffy files` call is supervision's too:
/// an outage here is the watch's, and raises `exe_api_down` once
/// (`fleetd/supervision.md`, "Failures").
pub(super) async fn look(
    exe: &ExeApi,
    fleet: &Fleet,
    agent: &AgentName,
    path: &str,
) -> Result<Found, ErrorBody> {
    let s = fleet.settings();
    let (ls, ls_args) = call_of(agent, "ls", path, ("--limit", u64::from(s.dir_max)));
    let failed = match call::<Listing>(exe, fleet, agent, &ls, &ls_args).await {
        Ok(l) => return Ok(Found::Dir(l)),
        Err(Failed::Daffy(e)) if e.code == "invalid" => {
            let (cat, cat_args) = call_of(agent, "cat", path, ("--max", s.file_max.bytes()));
            match call::<Content>(exe, fleet, agent, &cat, &cat_args).await {
                Ok(c) => return Ok(Found::File(c)),
                Err(f) => f,
            }
        }
        Err(f) => f,
    };
    Err(body(fleet, agent, failed).await)
}

/// Why a driver call did not run the command.
fn failed_driver(e: DriverError) -> Failed {
    match e {
        DriverError::Api { code, message } if code == "AgentNotFound" => {
            Failed::Exit { code: 255, stderr: message }
        }
        DriverError::Command { code, stderr } => Failed::Exit { code, stderr },
        other => Failed::Api(other.to_string()),
    }
}

async fn call<T: DeserializeOwned>(
    exe: &ExeApi,
    fleet: &Fleet,
    agent: &AgentName,
    command: &str,
    args: &[String],
) -> Result<T, Failed> {
    let (code, stdout, stderr) = match fleet.driver().as_ref() {
        Driver::ExeDev(_) => {
            let ended = exe.run(command).await.map_err(|e| Failed::Api(e.to_string()));
            // A call that did not run is an outage of `daffy-exe-api`, as the
            // watch sees it: its first failure raises `exe_api_down`.
            let ok = !matches!(&ended, Err(Failed::Api(_)));
            supervision::note_exe_api(fleet, ok).await;
            let ended = ended?;
            (ended.code, ended.stdout, ended.stderr)
        }
        Driver::Aws(_) => {
            let answer = fleet.driver().files_command(agent.as_str(), args).await;
            let ok = !matches!(&answer, Err(e) if e.is_outage());
            supervision::note_exe_api(fleet, ok).await;
            let output = answer.map_err(failed_driver)?;
            (output.code, output.stdout, output.stderr)
        }
    };
    let doc: Value = serde_json::from_str(&stdout).unwrap_or_default();
    if doc["success"] == true {
        return serde_json::from_value(doc).map_err(|e| Failed::Exit {
            code,
            stderr: format!("daffy files answered JSON fleetd cannot read: {e}"),
        });
    }
    if doc["success"] == false
        && let Some(e) = ErrorBody::of(&doc)
    {
        return Err(Failed::Daffy(e));
    }
    Err(Failed::Exit { code, stderr })
}

/// The VM's state: `ls --json` on exe.dev, or the driver's `list_agents`.
async fn vm_state(fleet: &Fleet, agent: &AgentName) -> Option<String> {
    match fleet.driver().as_ref() {
        Driver::ExeDev(_) => {
            let exe = ExeApi::new(&fleet.settings().exe_api_url);
            let text = exe.exec("ls --json").await.ok()?;
            let mut listed = status::vms(&text).ok()?;
            listed.remove(agent.as_str())
        }
        Driver::Aws(_) => {
            let agents = fleet.driver().list_agents().await.ok()?;
            agents.into_iter().find(|agent_vm| agent_vm.name == agent.as_str()).map(|vm| vm.state)
        }
    }
}

/// The page's error for `failed`. A command that did not run asks the
/// driver for the VM's state.
async fn body(fleet: &Fleet, agent: &AgentName, failed: Failed) -> ErrorBody {
    match failed {
        Failed::Daffy(e) => e,
        Failed::Api(e) => {
            let hint = match fleet.driver().kind() {
                DriverKind::ExeDev => {
                    "check the daffy-exe-api integration on the fleet VM (exe.dev integrations); \
                     the other pages work"
                }
                DriverKind::Aws => {
                    "check the fleet VM's AWS credentials, IAM role and network; the other pages \
                     work"
                }
            };
            ErrorBody::new(
                "exe_api_down",
                format!("fleetd cannot read the files of {agent}: {e}"),
                Some(hint.to_owned()),
            )
        }
        Failed::Exit { code, stderr } => match vm_state(fleet, agent).await {
            Some(state) if state != RUNNING => ErrorBody::new(
                &format!("vm_{state}"),
                format!("the VM of {agent} is {state}: fleetd cannot read its files"),
                Some("start the VM in exe.dev; the log and the inbox show the replica".into()),
            ),
            _ => {
                let why = if stderr.is_empty() { String::new() } else { format!(": {stderr}") };
                ErrorBody::new(
                    "error",
                    format!("daffy files on {agent} exited {code}{why}"),
                    Some(format!(
                        "check that {agent}'s VM runs this release of daffy (daffy-deploy)"
                    )),
                )
            }
        },
    }
}

/// The page's status for `e`.
pub(super) fn status_of(e: &ErrorBody) -> StatusCode {
    match e.code.as_str() {
        "not_found" => StatusCode::NOT_FOUND,
        "invalid" => StatusCode::BAD_REQUEST,
        "denied" => StatusCode::FORBIDDEN,
        c if c.starts_with("vm_") => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::BAD_GATEWAY,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_command_names_every_binary_by_path_and_the_path_as_base64() {
        let pm = AgentName::parse("pm").unwrap();
        let (c, args) = call_of(&pm, "ls", "/home/agent/'; rm -rf /'", ("--limit", 1000));
        let b64 = files::encode("/home/agent/'; rm -rf /'");
        assert_eq!(args.first().map(String::as_str), Some("ls"));
        assert_eq!(
            c,
            format!(
                "ssh pm /run/wrappers/bin/sudo -n -u agent /run/current-system/sw/bin/daffy \
                 files ls --path-b64 {b64} --limit 1000 --json"
            )
        );
        assert!(!c.contains('\'') && !c.contains(';'), "{c}");
    }

    #[test]
    fn each_failure_has_its_page_status() {
        let e = |code: &str| status_of(&ErrorBody::new(code, "x", None));
        assert_eq!(e("not_found"), StatusCode::NOT_FOUND);
        assert_eq!(e("invalid"), StatusCode::BAD_REQUEST);
        assert_eq!(e("denied"), StatusCode::FORBIDDEN);
        assert_eq!(e("vm_stopped"), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(e("exe_api_down"), StatusCode::BAD_GATEWAY);
        assert_eq!(e("error"), StatusCode::BAD_GATEWAY);
    }
}

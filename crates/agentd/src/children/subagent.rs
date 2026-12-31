//! A subagent's half that its parent runs (`core/children.md`,
//! "Subagent"): its data directory `<data>/children/<name>/` (`0710`,
//! `agentd/vm.md`, "Paths"), its unit `daffy-child@<name>.service` and the
//! stop of it with its subsessions, the save of its definition in fleetd,
//! and the check of `agentd --parent`. The subagent itself is a full
//! agentd on that directory.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use daffy_core::Clock;
use daffy_core::children::subagent::unit;
use daffy_core::fleet::definitions::stamp;
use daffy_core::log::Store;
use daffy_core::proxy::AGENT;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Subsessions, entries, make_dir_mode, sub_unit};
use crate::definition::Env;
use crate::exit::{self, Exit};
use crate::machine_auth::{self, MachineSigner};
use crate::startup::DB;

/// How long the save of a definition in fleetd may take.
const SAVE_TIMEOUT: Duration = Duration::from_secs(30);

impl Subsessions {
    /// `<data>/children/<name>/`: subagent `name`'s data directory.
    #[must_use]
    pub fn child_dir(&self, name: &str) -> PathBuf {
        self.data.join("children").join(name)
    }

    /// Makes [`Subsessions::child_dir`], `0710` as `agentd/vm.md` has it.
    ///
    /// # Errors
    ///
    /// The directory cannot be made.
    pub fn make_child_dir(&self, name: &str) -> std::io::Result<PathBuf> {
        let dir = self.child_dir(name);
        make_dir_mode(&dir, 0o710)?;
        Ok(dir)
    }

    /// What a subagent's definition is checked with: this process's.
    #[must_use]
    pub fn env(&self) -> &Env {
        &self.env
    }

    /// Starts subagent `name`'s unit.
    ///
    /// # Errors
    ///
    /// The units refuse.
    pub fn start_subagent(&self, name: &str) -> std::io::Result<()> {
        self.units.start_subagent(name, self.user)
    }

    /// Whether subagent `name`'s unit runs.
    ///
    /// # Errors
    ///
    /// The units cannot tell.
    pub fn subagent_runs(&self, name: &str) -> std::io::Result<bool> {
        self.runs(&unit(name))
    }

    /// Stops subagent `name`'s unit, and before it the units of its running
    /// subsessions (`core/children.md`, "Subagent", "End"): each of their
    /// data directories gets `reason`, as [`Subsessions::end`] leaves it, so
    /// that a poll of the subagent still gives its item `ended`, not `lost`.
    /// A subsession that cannot be stopped is a line, and the others still
    /// are: the subagent's own unit is stopped in any case.
    ///
    /// # Errors
    ///
    /// The units refuse the stop of its own unit.
    pub fn stop_subagent(&self, name: &str, reason: &str) -> std::io::Result<Vec<String>> {
        let notes = self.stop_subsessions(name, reason);
        self.units.stop(&unit(name), self.user)?;
        Ok(notes)
    }

    /// [`Subsessions::stop_subagent`]'s subsessions: each data directory
    /// under `<data>/children/<name>/sub/` whose unit runs. A failure is a
    /// line, and the next one is tried.
    fn stop_subsessions(&self, name: &str, reason: &str) -> Vec<String> {
        let dir = self.child_dir(name).join("sub");
        let steps = match entries(&dir) {
            Ok(steps) => steps,
            Err(e) => return vec![format!("its subsessions: {e}")],
        };
        let mut notes = Vec::new();
        for id in steps {
            let unit = sub_unit(Some(name), id);
            let ended = match self.runs(&unit) {
                Ok(true) => self.end_at(&dir.join(id.to_string()), &unit, reason),
                Ok(false) => Ok(()),
                Err(e) => Err(e),
            };
            if let Err(e) = ended {
                notes.push(format!("subsession {name}/{id}: {e}"));
            }
        }
        notes
    }

    /// Whether subagent `name`'s directory may go once fleetd has its log:
    /// it is there, its unit is gone, and none of its subsessions has a
    /// directory left.
    ///
    /// # Errors
    ///
    /// The units cannot tell, or its `sub/` is there and cannot be read
    /// (a subsession's directory may be in it).
    pub fn child_done(&self, name: &str) -> std::io::Result<bool> {
        let dir = self.child_dir(name);
        Ok(dir.is_dir() && entries(&dir.join("sub"))?.is_empty() && !self.subagent_runs(name)?)
    }
}

/// fleetd's answer to a save: the version it gave the text.
#[derive(Debug, Deserialize)]
struct Saved {
    version: u64,
}

/// Saves `text` in fleetd (`url`) as the next version of subagent `name` of
/// the VM's agent `parent` (`fleetd/definitions.md`, "Child definitions"),
/// and returns the text fleetd keeps: stamped with its version.
///
/// # Errors
///
/// The text to show: fleetd's field errors (422), or that the definition
/// was not saved.
pub fn save(
    url: &str,
    parent: &str,
    name: &str,
    text: &str,
    signer: Option<&MachineSigner>,
) -> Result<String, String> {
    let put = async {
        let http =
            reqwest::Client::builder().timeout(SAVE_TIMEOUT).build().map_err(|e| e.to_string())?;
        let url = format!("{}/v1/children/{name}/definition", url.trim_end_matches('/'));
        let body = json!({"text": text}).to_string();
        let put = http
            .put(url.as_str())
            .header(AGENT, parent)
            .header("content-type", "application/json");
        let put = machine_auth::sign(signer, put, &reqwest::Method::PUT, &url, body.as_bytes())
            .map_err(|e| e.to_string())?;
        let res = put.body(body).send().await;
        let res = res.map_err(|e| e.without_url().to_string())?;
        let status = res.status().as_u16();
        let body = res.text().await.map_err(|e| e.to_string())?;
        Ok::<_, String>((status, body))
    };
    let answer = std::thread::scope(|s| {
        s.spawn(|| {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build();
            rt.map_err(|e| e.to_string())?.block_on(put)
        })
        .join()
        .unwrap_or_else(|_| Err("the save panicked".into()))
    });
    let not_saved = |why: &str| format!("the definition was not saved: {why}. No unit started.");
    let (status, body) = answer.map_err(|e| not_saved(&format!("fleetd is unreachable: {e}")))?;
    match status {
        200 => {
            let saved: Saved = serde_json::from_str(&body)
                .map_err(|e| not_saved(&format!("fleetd's answer: {e}")))?;
            Ok(stamp(text, saved.version))
        }
        422 => Err(format!("fleetd refused the definition:\n{}", field_errors(&body))),
        other => Err(not_saved(&format!("fleetd answered {other}: {}", body.trim()))),
    }
}

/// The `errors` of a 422 body, one per line, or its `error`.
fn field_errors(body: &str) -> String {
    let v: Value = serde_json::from_str(body).unwrap_or_default();
    match v.get("errors").and_then(Value::as_array) {
        Some(errors) => errors
            .iter()
            .map(|e| {
                let field = e.get("field").and_then(Value::as_str).unwrap_or("?");
                let problem = e.get("problem").and_then(Value::as_str).unwrap_or("");
                format!("{field}: {problem}")
            })
            .collect::<Vec<_>>()
            .join("\n"),
        None => v.get("error").and_then(Value::as_str).unwrap_or(body).to_owned(),
    }
}

/// `agentd --parent <parent>` (`agentd/vm.md`, `daffy-child@.service`):
/// the log at `data` is a subagent's, and its `agent` row names `parent`.
///
/// # Errors
///
/// Exit 2 (usage) when it names another parent, or none; the log's own
/// failure.
pub fn check_parent(data: &Path, parent: &str, clock: &Arc<dyn Clock>) -> Result<(), Exit> {
    const CHECK: &str = "startup (--parent)";
    let store =
        Store::open(&data.join(DB), clock.clone()).map_err(|e| Exit::log(CHECK, &e, data))?;
    let agent = store.agent().map_err(|e| Exit::log(CHECK, &e, data))?;
    if agent.parent.as_deref() == Some(parent) {
        return Ok(());
    }
    let hint = match &agent.parent {
        Some(p) => format!("start it with --parent {p}"),
        None => "start it without --parent: it is the VM's agent".to_owned(),
    };
    let names = agent.parent.as_deref().unwrap_or("none");
    Err(Exit::new(
        exit::USAGE,
        CHECK,
        format!("{} has parent {names}, not {parent}", agent.name),
        hint,
    ))
}

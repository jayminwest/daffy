//! The built-in backend `fleet` (`fleetd/fleet-tools.md`, "Call path"): a
//! claimed call whose target is `fleetd:builtin` is answered here, by
//! fleetd itself, instead of by an MCP server. The catalog, the parse of
//! the input and the form of the output are
//! `daffy_core::fleet::gateway::builtin`; this module is the IO.
//!
//! - `fleet.status` and `fleet.children`: the views of `daffy fleet
//!   status` and `daffy fleet children` ([`supervision`]).
//! - `fleet.alerts` and `fleet.events`: the fleet's alerts and events
//!   ([`reads`]).
//! - `fleet.proc_*`: [`procs`] (`fleetd/procedures.md`, "Agent tools").
//!
//! A bad input, an unknown name or a refusal is the call's `tool_error`;
//! a `fleet.db` that cannot be read or written is `backend_failed`.

mod procs;
mod reads;

use daffy_core::control::ErrorBody;
use daffy_core::fleet::gateway::Reply;
use daffy_core::fleet::gateway::builtin::{self, Call};
use daffy_core::fleet::supervision as sup;
use serde_json::{Value, json};

use crate::features::supervision;
use crate::fleet::error_body;
use crate::{Fleet, blocking};

/// The codes of an answer that says fleetd itself failed: the call is
/// `backend_failed`, and may be made again.
const FAILED: [&str; 4] = ["error", "db_corrupt", "disk_full", "internal"];

/// Answers `tool` (the name after `fleet.`) with `args` for `caller`,
/// the call's verified path.
pub(super) async fn call(fleet: &Fleet, caller: &str, tool: &str, args: &Value) -> Reply {
    let max_rows = u64::from(fleet.settings().fleet_tools_max_rows);
    let call = match builtin::parse(tool, args, max_rows) {
        Ok(call) => call,
        Err(text) => return Reply::ToolError(text),
    };
    let done = match call {
        Call::Status { agent } => status(fleet, agent).await,
        Call::Children { agent } => children(fleet, agent).await,
        Call::Alerts { open, since, agent, limit } => {
            reads::alerts(fleet, open, since, agent, limit).await
        }
        Call::Events { agent, after, kinds, limit } => {
            reads::events(fleet, agent, after, kinds, limit).await
        }
        other => procs::call(fleet, caller, other).await,
    };
    match done {
        Ok(value) => Reply::Ok(builtin::render(value)),
        Err(e) if FAILED.contains(&e.code.as_str()) => Reply::NotSent(e.error),
        Err(e) => Reply::ToolError(text(&e)),
    }
}

/// An error as one text: what is wrong, then what to do.
fn text(e: &ErrorBody) -> String {
    match e.hint.as_deref().filter(|h| !h.is_empty()) {
        Some(hint) => format!("{}. {hint}", e.error.trim_end_matches('.')),
        None => e.error.clone(),
    }
}

/// `not_found` with the agents there are, unless `name` is one.
fn known(fleet: &Fleet, name: &str) -> Result<(), ErrorBody> {
    let db = fleet.reader().map_err(|e| error_body(&e))?;
    let agents = sup::agents(db.db()).map_err(|e| error_body(&e))?;
    if agents.iter().any(|a| a == name) {
        return Ok(());
    }
    let all = if agents.is_empty() { "none".to_owned() } else { agents.join(", ") };
    Err(ErrorBody::new("not_found", format!("no agent {name}. Agents: {all}"), None))
}

/// A view of `fleet_status` in the tool's names: `open_alerts`, and
/// `started.at`.
fn view(mut v: Value) -> Value {
    if let Some(o) = v.as_object_mut() {
        if let Some(alerts) = o.remove("alerts") {
            o.insert("open_alerts".into(), alerts);
        }
        if let Some(started) = o.get_mut("started").and_then(Value::as_object_mut)
            && let Some(ts) = started.remove("ts")
        {
            started.insert("at".into(), ts);
        }
    }
    v
}

async fn status(fleet: &Fleet, agent: Option<String>) -> Result<Value, ErrorBody> {
    let f = fleet.clone();
    blocking(move || {
        let Some(name) = agent else {
            let mut all = supervision::status_of(&f, None)?;
            all["at"] = json!(f.clock().now());
            if let Some(views) = all["agents"].as_array_mut() {
                *views = std::mem::take(views).into_iter().map(view).collect();
            }
            return Ok(all);
        };
        let root = name.split('/').next().unwrap_or(&name);
        known(&f, root)?;
        if name.contains('/') {
            return supervision::status_of(&f, Some(&name)).map_err(|mut e| {
                e.hint = Some(format!("Call fleet.children {{\"agent\":\"{root}\"}}"));
                e
            });
        }
        supervision::status_of(&f, Some(&name)).map(view)
    })
    .await
}

async fn children(fleet: &Fleet, agent: String) -> Result<Value, ErrorBody> {
    let f = fleet.clone();
    blocking(move || {
        known(&f, &agent)?;
        supervision::children_of(&f, &agent)
    })
    .await
}

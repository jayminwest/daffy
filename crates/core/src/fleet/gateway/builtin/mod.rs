//! fleetd's built-in backend `fleet` (`fleetd/fleet-tools.md`;
//! `fleetd/procedures.md`, "Agent tools"): its compiled catalog, the
//! parse of a call's input ([`parse`]) and the render of its output
//! ([`render`]). Pure, but for [`ensure`] and [`refresh`], which write the
//! backend's row and its catalog. What each [`Call`] reads or writes is
//! fleetd's (`features/gateway/fleet`).

mod lists;
mod render;
#[cfg(test)]
mod tests;

use std::time::Duration;

use rusqlite::params;
use serde_json::{Map, Value, json};

use super::ToolBackendAdded;
use super::catalog::{self, Counts, Tool};
use crate::Timestamp;
use crate::fleet::{Actor, FleetDb, FleetTx, Result};

pub use lists::READABLE_KINDS;
pub use render::render;

/// The backend's name: reserved, the prefix of its tools.
pub const NAME: &str = "fleet";
/// The backend's URL. No request goes to it: fleetd answers the call
/// itself. Only this backend may have it.
pub const URL: &str = "fleetd:builtin";
/// The most rows `fleet.proc_runs` answers. `fleet.alerts` and
/// `fleet.events` take fleetd's `fleet_tools.max_rows`, 200 by default.
pub const MAX_ROWS: u64 = 200;
/// The runs `proc_runs` answers with no `limit`.
const RUNS_LIMIT: u64 = 20;

/// A `since` of `fleet.alerts`: a time, or how far back from fleetd's
/// clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Since {
    /// An RFC 3339 time.
    At(Timestamp),
    /// How far back from fleetd's clock: a duration such as `24h`.
    Back(Duration),
}

impl Since {
    /// The time it names, `now` being fleetd's clock.
    #[must_use]
    pub fn before(self, now: Timestamp) -> Timestamp {
        match self {
            Self::At(at) => at,
            Self::Back(back) => {
                let back = i64::try_from(back.as_millis()).unwrap_or(i64::MAX);
                Timestamp(now.as_millis().saturating_sub(back))
            }
        }
    }
}

/// One call of a `fleet.*` tool, its input checked.
#[derive(Debug, Clone, PartialEq)]
pub enum Call {
    /// `fleet.status`: the fleet, one agent, or one child (a path).
    Status {
        agent: Option<String>,
    },
    /// `fleet.children`: every child of an agent.
    Children {
        agent: String,
    },
    /// `fleet.alerts`: the alerts, the open ones or those since a time.
    Alerts {
        open: bool,
        since: Since,
        agent: Option<String>,
        limit: u64,
    },
    /// `fleet.events`: `fleet_events` rows after a seq.
    Events {
        agent: Option<String>,
        after: u64,
        kinds: Vec<String>,
        limit: u64,
    },
    ProcList,
    ProcShow {
        name: String,
        version: Option<u64>,
    },
    ProcRuns {
        name: Option<String>,
        status: Option<String>,
        limit: u64,
    },
    ProcRunStatus {
        run: u64,
    },
    ProcRun {
        name: String,
        args: Value,
    },
    ProcCancel {
        run: u64,
    },
    ProcSave {
        name: String,
        text: String,
        comment: String,
    },
    ProcRevert {
        name: String,
        version: u64,
        comment: String,
    },
    ProcDelete {
        name: String,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ty {
    Text,
    Int,
    Object,
    Bool,
    Texts,
}

impl Ty {
    fn fits(self, v: &Value) -> bool {
        match self {
            Self::Text => v.is_string(),
            Self::Int => v.is_u64(),
            Self::Object => v.is_object(),
            Self::Bool => v.is_boolean(),
            Self::Texts => v.as_array().is_some_and(|a| a.iter().all(Value::is_string)),
        }
    }

    fn schema(self) -> Value {
        match self {
            Self::Text => json!({ "type": "string" }),
            Self::Int => json!({ "type": "integer" }),
            Self::Object => json!({ "type": "object" }),
            Self::Bool => json!({ "type": "boolean" }),
            Self::Texts => json!({ "type": "array", "items": { "type": "string" } }),
        }
    }

    fn noun(self) -> &'static str {
        match self {
            Self::Text => "a string",
            Self::Int => "a whole number, 0 or more",
            Self::Object => "a JSON object",
            Self::Bool => "true or false",
            Self::Texts => "a list of strings",
        }
    }
}

/// One input field of a tool.
struct Field {
    name: &'static str,
    ty: Ty,
    required: bool,
    about: &'static str,
}

const fn req(name: &'static str, ty: Ty, about: &'static str) -> Field {
    Field { name, ty, required: true, about }
}

const fn opt(name: &'static str, ty: Ty, about: &'static str) -> Field {
    Field { name, ty, required: false, about }
}

/// One tool of the compiled list.
struct Spec {
    name: &'static str,
    read_only: bool,
    about: &'static str,
    fields: &'static [Field],
}

const PROC: &str = "The procedure's name.";
const RUN: &str = "The run's number.";
const COMMENT: &str = "One line that says why.";

const TOOLS: &[Spec] = &[
    Spec {
        name: "status",
        read_only: true,
        about: "The live state of the fleet: the kill switch, the fleet budget and each agent's status, VM, replication lag, definition versions, 24 h usage and open alerts. With agent, one agent's view; with a child path (<agent>/<name>, <agent>/sub-<step_id>), that child's row and usage.",
        fields: &[opt("agent", Ty::Text, "An agent's name, or a child's path.")],
    },
    Spec {
        name: "alerts",
        read_only: true,
        about: "The fleet's alerts, newest first, each with its seq, time, agent, code, text, delivery and ack: the open alerts with no argument, of any age, or with open: false the alerts since a time, acked ones too.",
        fields: &[
            opt("open", Ty::Bool, "Only the open alerts; true with none."),
            opt(
                "since",
                Ty::Text,
                "With open: false, how far back: RFC 3339 or a duration such as 24h or 7d; 24h with none.",
            ),
            opt("agent", Ty::Text, "Only this agent's alerts, its children's included."),
            opt("limit", Ty::Int, "At most this many; 50 with none, at most fleet_tools.max_rows."),
        ],
    },
    Spec {
        name: "children",
        read_only: true,
        about: "Every subagent and subsession of an agent, at every depth: path, kind, status, model, start and end times, steps and cost.",
        fields: &[req("agent", Ty::Text, "The agent's name.")],
    },
    Spec {
        name: "events",
        read_only: true,
        about: "The fleet's events after a seq, oldest first: each with its seq, time, kind, actor, agent and payload. Never a login_refused row or a kind outside the readable list.",
        fields: &[
            opt("agent", Ty::Text, "Only this agent's events."),
            opt("after", Ty::Int, "Only rows after this seq; 0 with none."),
            opt("kinds", Ty::Texts, "Only these kinds; every readable kind with none."),
            opt("limit", Ty::Int, "At most this many; 50 with none, at most fleet_tools.max_rows."),
        ],
    },
    Spec {
        name: "proc_list",
        read_only: true,
        about: "Every procedure (a code-defined agent run on a throwaway VM): its name, latest version, whether it is enabled, its triggers, its next scheduled fire and its last run.",
        fields: &[],
    },
    Spec {
        name: "proc_show",
        read_only: true,
        about: "The text (one JS file) and the meta of a procedure's version; the latest with no version.",
        fields: &[req("name", Ty::Text, PROC), opt("version", Ty::Int, "A version number.")],
    },
    Spec {
        name: "proc_runs",
        read_only: true,
        about: "Procedure runs, newest first: run number, procedure, version, trigger, status, error, times and cost.",
        fields: &[
            opt("name", Ty::Text, "Only this procedure's runs."),
            opt(
                "status",
                Ty::Text,
                "Only runs in this status: queued, starting, running, succeeded, failed or cancelled.",
            ),
            opt("limit", Ty::Int, "At most this many; 20 with none, at most 200."),
        ],
    },
    Spec {
        name: "proc_run_status",
        read_only: true,
        about: "One procedure run: its status, error, result and cost, and its journal: each call's n, kind (agent, step, execute), name, state and outcome.",
        fields: &[req("run", Ty::Int, RUN)],
    },
    Spec {
        name: "proc_run",
        read_only: false,
        about: "Queues a run of a procedure's latest version and answers {run}. The calling agent must be in the procedure's meta trigger.agents. The script gets args as input.args.",
        fields: &[
            req("name", Ty::Text, PROC),
            opt("args", Ty::Object, "The run's input.args; {} with none."),
        ],
    },
    Spec {
        name: "proc_cancel",
        read_only: false,
        about: "Cancels a procedure run that this agent started with fleet.proc_run and that has not ended.",
        fields: &[req("run", Ty::Int, RUN)],
    },
    Spec {
        name: "proc_save",
        read_only: false,
        about: "Adds a procedure, or saves a new version of it: one JS file, a literal 'export const meta = {…}' header and then one 'export default async function (input)'. meta.name must equal name. A text that fails a check is refused with each error; a text equal to the latest saves nothing. It never changes the procedure's grants, caps, tokens or enabled.",
        fields: &[
            req("name", Ty::Text, PROC),
            req("text", Ty::Text, "The whole file."),
            opt("comment", Ty::Text, COMMENT),
        ],
    },
    Spec {
        name: "proc_revert",
        read_only: false,
        about: "Saves the text of an earlier version of a procedure as its next version.",
        fields: &[
            req("name", Ty::Text, PROC),
            req("version", Ty::Int, "The version to bring back."),
            opt("comment", Ty::Text, COMMENT),
        ],
    },
    Spec {
        name: "proc_delete",
        read_only: false,
        about: "Deletes a procedure. Refused while it has a run that has not ended. Its versions and runs stay readable, and proc_save of the name brings it back.",
        fields: &[req("name", Ty::Text, PROC)],
    },
];

fn schema(spec: &Spec) -> Value {
    let properties: Map<String, Value> = spec
        .fields
        .iter()
        .map(|f| {
            let mut schema = f.ty.schema();
            schema["description"] = json!(f.about);
            (f.name.to_owned(), schema)
        })
        .collect();
    let required: Vec<&str> = spec.fields.iter().filter(|f| f.required).map(|f| f.name).collect();
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
}

/// The compiled tool list: what a refresh of `fleet` writes.
#[must_use]
pub fn catalog() -> Vec<Tool> {
    TOOLS
        .iter()
        .map(|s| Tool {
            name: s.name.to_owned(),
            description: s.about.to_owned(),
            input_schema: schema(s),
            read_only: s.read_only,
        })
        .collect()
}

/// The fields of one call, each already checked against its [`Spec`].
struct Input<'a>(&'a Map<String, Value>);

impl Input<'_> {
    fn text(&self, name: &str) -> Option<String> {
        self.0.get(name).and_then(Value::as_str).map(str::to_owned)
    }

    fn int(&self, name: &str) -> Option<u64> {
        self.0.get(name).and_then(Value::as_u64)
    }

    fn flag(&self, name: &str) -> Option<bool> {
        self.0.get(name).and_then(Value::as_bool)
    }

    fn texts(&self, name: &str) -> Option<Vec<String>> {
        let list = self.0.get(name)?.as_array()?;
        Some(list.iter().filter_map(Value::as_str).map(str::to_owned).collect())
    }
}

/// What `fleet.<tool>` takes, for an error text.
fn takes(spec: &Spec) -> String {
    if spec.fields.is_empty() {
        return "no field".to_owned();
    }
    spec.fields.iter().map(|f| f.name).collect::<Vec<_>>().join(", ")
}

/// Checks `given` against `spec`: no unknown field, each required one
/// there, each of its type.
fn check(spec: &Spec, given: &Map<String, Value>) -> std::result::Result<(), String> {
    let tool = spec.name;
    if let Some(extra) = given.keys().find(|k| !spec.fields.iter().any(|f| f.name == *k)) {
        return Err(format!("fleet.{tool} takes {}; got {extra}", takes(spec)));
    }
    for f in spec.fields {
        match given.get(f.name) {
            None | Some(Value::Null) if f.required => {
                return Err(format!("fleet.{tool} needs {}: {}", f.name, f.about));
            }
            None | Some(Value::Null) => {}
            Some(v) if !f.ty.fits(v) => {
                return Err(format!("fleet.{tool}: {} must be {}", f.name, f.ty.noun()));
            }
            Some(_) => {}
        }
    }
    Ok(())
}

/// The [`Call`] of `tool` (the name after `fleet.`) with `args`.
/// `max_rows` is fleetd's `fleet_tools.max_rows`, the cap of a `limit`.
///
/// # Errors
///
/// The call's `tool_error` text: it names the fix.
pub fn parse(tool: &str, args: &Value, max_rows: u64) -> std::result::Result<Call, String> {
    let Some(spec) = TOOLS.iter().find(|s| s.name == tool) else {
        let all: Vec<&str> = TOOLS.iter().map(|s| s.name).collect();
        return Err(format!("fleet has no tool {tool}. Tools: {}", all.join(", ")));
    };
    let empty = Map::new();
    let given = match args {
        Value::Null => &empty,
        Value::Object(m) => m,
        _ => return Err(format!("fleet.{tool} takes a JSON object; fields: {}", takes(spec))),
    };
    check(spec, given)?;
    let i = Input(given);
    let name = || i.text("name").unwrap_or_default();
    let comment = || i.text("comment").unwrap_or_default();
    let run = || i.int("run").unwrap_or_default();
    Ok(match tool {
        "status" => Call::Status { agent: i.text("agent") },
        "children" => Call::Children { agent: i.text("agent").unwrap_or_default() },
        "alerts" => lists::alerts_call(&i, max_rows)?,
        "events" => lists::events_call(&i, max_rows)?,
        "proc_list" => Call::ProcList,
        "proc_show" => Call::ProcShow { name: name(), version: i.int("version") },
        "proc_runs" => {
            let limit = i.int("limit").unwrap_or(RUNS_LIMIT);
            if limit > MAX_ROWS {
                return Err(format!(
                    "limit {limit} is over {MAX_ROWS}. Narrow the runs with name or status"
                ));
            }
            Call::ProcRuns { name: i.text("name"), status: i.text("status"), limit }
        }
        "proc_run_status" => Call::ProcRunStatus { run: run() },
        "proc_run" => {
            let args = given.get("args").filter(|v| !v.is_null()).cloned();
            Call::ProcRun { name: name(), args: args.unwrap_or_else(|| json!({})) }
        }
        "proc_cancel" => Call::ProcCancel { run: run() },
        "proc_save" => Call::ProcSave {
            name: name(),
            text: i.text("text").unwrap_or_default(),
            comment: comment(),
        },
        "proc_revert" => Call::ProcRevert {
            name: name(),
            version: i.int("version").unwrap_or_default(),
            comment: comment(),
        },
        _ => Call::ProcDelete { name: name() },
    })
}

/// A refresh of `fleet` by `actor`: the compiled list into the catalog. No
/// request is made, so it cannot fail as a backend's refresh can.
///
/// # Errors
///
/// SQLite failures; no `fleet` row ([`ensure`] makes it at every start).
pub fn refresh(tx: &mut FleetTx<'_>, actor: &Actor) -> Result<Counts> {
    catalog::refreshed(tx, NAME, &catalog(), actor)
}

/// fleetd's start: the `fleet` backend row exists with [`URL`], and its
/// catalog is this binary's list (a tool of an older binary gets a
/// `gone_at`). A backend an operator named `fleet` before is taken over:
/// its tools go, and a `tool_backend_added` row by fleetd records it.
///
/// # Errors
///
/// SQLite failures.
pub fn ensure(db: &mut FleetDb) -> Result<Counts> {
    db.transaction(|tx| {
        let before = catalog::url(tx.db(), NAME)?;
        tx.db().execute(
            "INSERT INTO tool_backends (name, url, added_at, added_by) VALUES (?1, ?2, ?3, 'fleetd')
             ON CONFLICT(name) DO UPDATE SET url = excluded.url, removed_at = NULL,
               removed_by = NULL, error = NULL, auth = 'integration'",
            params![NAME, URL, tx.now().as_millis()],
        )?;
        if before.as_deref() != Some(URL) {
            let added = ToolBackendAdded { name: NAME.into(), url: URL.into() };
            tx.append(&Actor::Fleetd, None, &added)?;
        }
        refresh(tx, &Actor::Fleetd)
    })
}

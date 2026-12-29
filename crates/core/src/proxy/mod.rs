//! The model proxy (`spec/fleetd/model-proxy.md`): fleetd's checks of each
//! model call, its `model_calls` table, the budgets and the refusal body.
//! fleetd's `proxy` feature owns the IO: the route, the replica wait, the
//! forward to the `llm` integration and the budget task.
//!
//! - [`gate`]: checks 2 and 3 (kill switch, hold of the caller or an
//!   ancestor), on `fleet.db`.
//! - [`check`]: checks 4-6 (logged step, definition, budget), on the
//!   agent's replica and `fleet.db`, once the replica has the step.
//! - [`admit`]: [`check`] and the row of the call that passes, in one
//!   write transaction: a call in flight counts against the budgets.
//! - [`calls`]: the `model_calls` rows, [`calls::spent`], the budget waits
//!   of `limits.budget_resume = "auto"` and the fleet budget.
//! - [`provider_down`]: one outage per upstream whose calls fail in the
//!   upstream-down class (O26), one fleet `provider_down` alert per
//!   outage, and the recovery that clears both.
//! - [`Meter`]: reads `usage`, the message id, the served upstream and the
//!   type of a stream `error` event from a copy of the response stream. It
//!   never fails and never changes a byte.
//!
//! fleetd reads the body only through [`Body::parse`] and forwards the
//! original bytes (invariant 1).
//!
//! "The agent" of checks 3-6 is the caller's path, [`AGENT`] (M7, A10):
//! the VM's agent or a child of it. A hold and a budget apply to the path
//! and to each [`lineage`] ancestor; [`calls::spent`] of a path sums its
//! descendants' calls too.

pub mod calls;
mod check;
mod meter;
pub mod provider_down;
#[cfg(test)]
mod tests;

use std::fmt;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::fleet::Schema;

pub(crate) use check::held;
pub use check::{Checked, Stop, admit, check, gate, kill_switch, replicated};
pub use meter::Meter;

/// The request header with the model step's `step_id` (`core/provider.md`).
pub const STEP: &str = "x-daffy-step";
/// The request header with the `attempt` of that step's `step_started`.
pub const ATTEMPT: &str = "x-daffy-attempt";
/// The request header with the caller's path (`core/children.md`,
/// "Attribution"): the log's `agent` row name. Absent: the VM's agent.
/// It records who made a call; it proves nothing (A10, A11).
pub const AGENT: &str = "x-daffy-agent";
/// The header of every refusal.
pub const REFUSED: &str = "x-daffy-refused";
/// The header of every error that comes from the upstream path, not fleetd.
pub const UPSTREAM: &str = "x-daffy-upstream";
/// The request headers fleetd forwards; it drops every other one
/// (invariant 6).
pub const FORWARDED: [&str; 4] =
    ["content-type", "anthropic-version", "anthropic-beta", "x-openrouter-metadata"];

/// The budget window: a rolling 24 h, in ms.
pub const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// The proxy feature's tables (`fleetd/model-proxy.md`, "Calls table"). The
/// kill switch, the fleet budget and the holds are the base tables.
pub const SCHEMA: Schema = Schema {
    feature: "proxy",
    migrations: &[
        // 1: the calls, and the agents that wait for budget room (auto resume).
        "CREATE TABLE model_calls (
           id            INTEGER PRIMARY KEY,
           agent         TEXT NOT NULL,
           step_id       INTEGER NOT NULL,
           started_at    INTEGER NOT NULL,
           duration_ms   INTEGER,
           model         TEXT NOT NULL,
           request_hash  TEXT NOT NULL,
           bytes         INTEGER NOT NULL,
           status        INTEGER,
           refused       TEXT,
           upstream      TEXT,
           message_id    TEXT,
           input_tokens  INTEGER,
           output_tokens INTEGER,
           cache_read    INTEGER,
           cache_write   INTEGER,
           cost_micros   INTEGER
         );
         CREATE INDEX model_calls_agent_time ON model_calls(agent, started_at);
         CREATE INDEX model_calls_time ON model_calls(started_at);
         CREATE TABLE budget_waits (
           agent      TEXT    PRIMARY KEY,
           code       TEXT    NOT NULL,
           refused_at INTEGER NOT NULL
         );",
        // 2 (daffy-8771): a wait's `agent` is the caller's path, and
        // `budget` the path whose `limits.daily_cost` refused; NULL for the
        // fleet budget, and for a `budget` row of 1: its agent's own.
        "ALTER TABLE budget_waits ADD COLUMN budget TEXT;",
        // 3 (daffy-0f5f95): the type of a stream `error` event of a failed
        // attempt (`overloaded_error`), so an outage reads back per upstream;
        // NULL for a call that answered.
        "ALTER TABLE model_calls ADD COLUMN upstream_error TEXT;",
        // 4 (daffy-9df7da): the upstream the body pinned (`provider.order`),
        // so a failed call names the upstream that failed, and one
        // `provider_down` row per upstream whose calls are failing (O26).
        "ALTER TABLE model_calls ADD COLUMN pinned TEXT;
         CREATE TABLE provider_down (
           upstream    TEXT    PRIMARY KEY,
           since       INTEGER NOT NULL,
           alert_seq   INTEGER,
           last_status INTEGER,
           last_error  TEXT
         );",
    ],
};

/// A refusal code (`fleetd/model-proxy.md`, "Refusal"). Never rename one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Code {
    WrongAgent,
    KillSwitch,
    AgentStopped,
    /// A procedure run's call after the run ended (`fleetd/procedures.md`).
    RunEnded,
    NotLogged,
    Model,
    Upstream,
    MaxTokens,
    /// A run's agent call with a model outside its procedure's caps.
    ModelNotAllowed,
    Budget,
    FleetBudget,
    /// A run's `limits.cost` (`fleetd/procedures.md`, "Budgets").
    RunBudget,
    /// A procedure's `daily_cost` cap.
    ProcBudget,
}

impl Code {
    /// Every code, in check order.
    pub const ALL: [Self; 13] = [
        Self::WrongAgent,
        Self::KillSwitch,
        Self::AgentStopped,
        Self::RunEnded,
        Self::NotLogged,
        Self::Model,
        Self::Upstream,
        Self::MaxTokens,
        Self::ModelNotAllowed,
        Self::Budget,
        Self::FleetBudget,
        Self::RunBudget,
        Self::ProcBudget,
    ];

    /// The wire code.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WrongAgent => "wrong_agent",
            Self::KillSwitch => "kill_switch",
            Self::AgentStopped => "agent_stopped",
            Self::RunEnded => "run_ended",
            Self::NotLogged => "not_logged",
            Self::Model => "model",
            Self::Upstream => "upstream",
            Self::MaxTokens => "max_tokens",
            Self::Budget => "budget",
            Self::FleetBudget => "fleet_budget",
            Self::ModelNotAllowed => "model_not_allowed",
            Self::RunBudget => "run_budget",
            Self::ProcBudget => "proc_budget",
        }
    }

    /// True for the two budget codes of an agent's call, whose refusal
    /// `limits.budget_resume` may clear. A run's budget refusal ends the
    /// run instead (`fleet::procedures::budget::ends_run`).
    #[must_use]
    pub fn is_budget(self) -> bool {
        matches!(self, Self::Budget | Self::FleetBudget)
    }
}

impl fmt::Display for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One refusal: its code and a message that names the value that failed
/// and the fix (O12). The message starts with the code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub code: Code,
    pub message: String,
    /// `limits.budget_resume = "auto"` for a budget code: fleetd resumes
    /// the caller once the budget has room.
    pub auto_resume: bool,
    /// For `budget`: the path whose `limits.daily_cost` refused, the
    /// caller's or an ancestor's. `None` for every other code.
    pub budget: Option<String>,
}

impl Refusal {
    /// A refusal of `code`; the message is `<code>: <text>`.
    #[must_use]
    pub fn new(code: Code, text: impl fmt::Display) -> Self {
        Self { code, message: format!("{code}: {text}"), auto_resume: false, budget: None }
    }

    /// The 403 body: the Anthropic error shape with type `daffy_refused`.
    #[must_use]
    pub fn body(&self) -> Value {
        json!({
            "type": "error",
            "error": {"type": "daffy_refused", "code": self.code.as_str(), "message": self.message},
        })
    }
}

/// The fields of a request body that the checks read. Any other field, and
/// the bytes, are never touched. A body that is not JSON has none of them,
/// so check 5 refuses it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Body {
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub max_tokens: Option<u64>,
    #[serde(default)]
    pub provider: Option<Pin>,
}

/// The body's `provider` object.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Pin {
    #[serde(default)]
    pub order: Option<Vec<String>>,
    #[serde(default)]
    pub allow_fallbacks: Option<bool>,
}

impl Body {
    /// Reads the checked fields of `bytes`.
    #[must_use]
    pub fn parse(bytes: &[u8]) -> Self {
        serde_json::from_slice(bytes).unwrap_or_default()
    }
}

/// `path`, then each ancestor of it, nearest first: `pm/lead/sub-4`,
/// `pm/lead`, `pm`. A path is its parts joined by `/`
/// (`core/children.md`, "Attribution").
pub fn lineage(path: &str) -> impl Iterator<Item = &str> {
    let cuts = path.rmatch_indices('/').map(|(at, _)| &path[..at]);
    std::iter::once(path).chain(cuts)
}

/// `usage.cost` (USD) in micros, as `model_calls.cost_micros` stores it.
#[must_use]
pub fn micros(cost: f64) -> i64 {
    if !cost.is_finite() || cost <= 0.0 {
        return 0;
    }
    #[expect(clippy::cast_possible_truncation, reason = "a cost is far below i64::MAX micros")]
    let m = (cost * 1_000_000.0).round() as i64;
    m
}

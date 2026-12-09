//! The journal of a procedure run and the pure replay decision
//! (`core/procedure.md`, "The journal", "The replay decision").
//!
//! fleetd keeps the entries in `run_calls` ([`super::runs`]) and is their
//! only writer (K3). This module only decides: for call `n` that a runner
//! reports, [`decide`] says whether to run it, run it again, resend it,
//! answer it from the journal, or fail the run. [`fork`] gives a new run's
//! journal from a finished one.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::codemode::args_hash;
use crate::{Hash, Timestamp};

/// A run: `runs.id` in `fleet.db`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RunId(pub u64);

impl fmt::Display for RunId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// What a call of the script is. Its word is stored: never rename one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallKind {
    /// `agent(opts)`: one agent call in the procedure profile.
    Agent,
    /// `step(name, fn)`: one code step.
    Step,
    /// `execute(tool, args)`: one gateway call as the procedure.
    Execute,
}

impl CallKind {
    pub const ALL: [Self; 3] = [Self::Agent, Self::Step, Self::Execute];

    /// The stored word: `agent`, `step` or `execute`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Step => "step",
            Self::Execute => "execute",
        }
    }
}

impl fmt::Display for CallKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A word that is not a [`CallKind`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown call kind {0:?}: want agent, step or execute")]
pub struct UnknownKind(pub String);

impl FromStr for CallKind {
    type Err = UnknownKind;

    fn from_str(s: &str) -> Result<Self, UnknownKind> {
        Self::ALL.into_iter().find(|k| k.as_str() == s).ok_or_else(|| UnknownKind(s.to_owned()))
    }
}

/// How a call ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Outcome {
    Ok,
    /// The script's promise rejects with `ProcError{code, message}`.
    Error {
        code: String,
        message: String,
    },
}

/// A call's end: what the journal answers on every later pass.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Done {
    pub outcome: Outcome,
    /// The `AgentResult`, the step's value or the tool's result; for an
    /// error, its detail if it has one (`bad_args`: the fields).
    pub result: Option<Value>,
    pub ended_at: Timestamp,
}

/// A call as the script makes it now: what a runner reports
/// (`POST /v1/proc/calls/<n>`).
#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub n: u32,
    pub kind: CallKind,
    /// The agent call's label, the step's name, or the tool.
    pub name: String,
    /// agent: `{definition, prompt, removed}`; step: `{}`; execute: the args.
    pub args: Value,
    /// [`call_hash`] of `kind`, `name` and `args`.
    pub args_hash: Hash,
}

impl Call {
    /// Call `n`, with its hash.
    #[must_use]
    pub fn new(n: u32, kind: CallKind, name: impl Into<String>, args: Value) -> Self {
        let name = name.into();
        let args_hash = call_hash(kind, &name, &args);
        Self { n, kind, name, args, args_hash }
    }
}

/// sha256 of the canonical JSON of `[kind, name, args]`, in the canonical
/// form of codemode's [`args_hash`].
#[must_use]
pub fn call_hash(kind: CallKind, name: &str, args: &Value) -> Hash {
    args_hash(&json!([kind.as_str(), name, args]))
}

/// One call of a run's current epoch: a row of `run_calls`.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    /// 1, 2, ... in the order the script made the calls.
    pub n: u32,
    pub kind: CallKind,
    pub name: String,
    pub args: Value,
    pub args_hash: Hash,
    /// The pass that last started it; 0 for a fork's copy.
    pub pass: u32,
    /// agent: the logs made in the entry's epoch, the `k` of the last
    /// (`attribution::RunPath::Call`); else 1.
    pub tries: u32,
    pub started_at: Timestamp,
    /// `None`: `Started`, its effect may or may not have happened.
    pub done: Option<Done>,
    /// A fork's copy: the run it was copied from.
    pub copied_from: Option<RunId>,
}

impl Entry {
    /// The entry that a [`Decision::Run`] appends.
    #[must_use]
    pub fn started(call: &Call, pass: u32, at: Timestamp) -> Self {
        Self {
            n: call.n,
            kind: call.kind,
            name: call.name.clone(),
            args: call.args.clone(),
            args_hash: call.args_hash.clone(),
            pass,
            tries: 1,
            started_at: at,
            done: None,
            copied_from: None,
        }
    }

    /// The stored state: `started` or `done`.
    #[must_use]
    pub const fn state(&self) -> &'static str {
        if self.done.is_some() { "done" } else { "started" }
    }
}

/// What fleetd does with a call the runner reports
/// (`core/procedure.md`, "The replay decision").
#[derive(Debug, Clone, PartialEq)]
pub enum Decision {
    /// Not in the journal: append it `Started`, then run the call.
    Run,
    /// Not in the journal and over `limits.max_calls`: the run fails
    /// `too_many_calls`.
    TooMany(TooMany),
    /// The journal's call `n` is another call: the run fails
    /// `journal_diverged`.
    Diverged(Diverged),
    /// `Done`: its outcome and result. Nothing runs.
    Answer(Done),
    /// `Started` agent or step: run it again. An agent call gets a new log,
    /// try `tries` of call `n` of the epoch; the old log stays.
    RunAgain { tries: u32 },
    /// `Started` execute: send it again with the same key; the gateway
    /// answers from its record.
    Resend,
}

impl Decision {
    /// Its stable word on the runner API. Never rename one.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Run => "run",
            Self::TooMany(_) => "too_many",
            Self::Diverged(_) => "diverged",
            Self::Answer(_) => "answer",
            Self::RunAgain { .. } => "run_again",
            Self::Resend => "resend",
        }
    }
}

/// More calls than `limits.max_calls`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the script made more than {max} calls. Raise limits.max_calls or split the work.")]
pub struct TooMany {
    pub max: u32,
}

impl TooMany {
    /// The run's `error_code`.
    pub const CODE: &'static str = "too_many_calls";
}

/// A call as the journal names it: `<kind> <name>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Named {
    pub kind: CallKind,
    pub name: String,
}

impl fmt::Display for Named {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.kind, self.name)
    }
}

/// A replay that took another path at call `n`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diverged {
    pub n: u32,
    pub logged: Named,
    pub now: Named,
    /// The same kind and name, other args.
    pub other_args: bool,
}

impl Diverged {
    /// The run's `error_code`.
    pub const CODE: &'static str = "journal_diverged";

    /// The run's `error`, with the fork command for `run`.
    #[must_use]
    pub fn message(&self, run: RunId) -> String {
        let Self { n, logged, now, other_args } = self;
        let args = if *other_args { " with other args" } else { "" };
        format!(
            "the script took another path on replay at call {n}: logged {logged}, now {now}{args}. \
             To run the new path, fork the run at call {n}: daffy proc fork {run} --at {n}."
        )
    }
}

/// The decision for call `now`, given the journal's entry of the same `n`
/// (`None` if it has none) and the run's `limits.max_calls`. Pure.
#[must_use]
pub fn decide(logged: Option<&Entry>, now: &Call, max_calls: u32) -> Decision {
    let Some(entry) = logged else {
        return if now.n > max_calls {
            Decision::TooMany(TooMany { max: max_calls })
        } else {
            Decision::Run
        };
    };
    let same_call = entry.kind == now.kind && entry.name == now.name;
    if !same_call || entry.args_hash != now.args_hash {
        return Decision::Diverged(Diverged {
            n: now.n,
            logged: Named { kind: entry.kind, name: entry.name.clone() },
            now: Named { kind: now.kind, name: now.name.clone() },
            other_args: same_call,
        });
    }
    match (&entry.done, entry.kind) {
        (Some(done), _) => Decision::Answer(done.clone()),
        (None, CallKind::Agent) => Decision::RunAgain { tries: entry.tries.saturating_add(1) },
        (None, CallKind::Step) => Decision::RunAgain { tries: 1 },
        (None, CallKind::Execute) => Decision::Resend,
    }
}

/// A fork point that the parent's journal cannot give.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ForkError {
    #[error("--at {at} is out of range: run {run} has {last} calls; give 1 to {}", last + 1)]
    OutOfRange { run: RunId, at: u32, last: u32 },
    #[error("call {n} of run {run} is not done: only a finished run can be forked")]
    Unfinished { run: RunId, n: u32 },
    #[error("the journal of run {run} has no call {n} (procedure invariant 4)")]
    Gap { run: RunId, n: u32 },
}

impl ForkError {
    /// Stable machine-readable code. Never rename one.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::OutOfRange { .. } => "invalid",
            Self::Unfinished { .. } => "conflict",
            Self::Gap { .. } => "corrupt",
        }
    }
}

/// The journal of a fork of run `parent` at call `at`: its entries
/// `1..at-1` (`journal` is its current epoch, by `n`), each `Done`, with
/// `copied_from` set and `pass` 0. Calls from `at` run fresh.
///
/// # Errors
///
/// [`ForkError::OutOfRange`] unless `at` is 1 to the last call + 1;
/// [`ForkError::Unfinished`] for a `Started` entry before `at`;
/// [`ForkError::Gap`] for a journal whose calls are not 1, 2, ...
pub fn fork(journal: &[Entry], at: u32, parent: RunId) -> Result<Vec<Entry>, ForkError> {
    let mut last = 0;
    for entry in journal {
        if entry.n != last + 1 {
            return Err(ForkError::Gap { run: parent, n: last + 1 });
        }
        last = entry.n;
    }
    if at == 0 || at > last.saturating_add(1) {
        return Err(ForkError::OutOfRange { run: parent, at, last });
    }
    journal
        .iter()
        .take_while(|e| e.n < at)
        .map(|e| {
            if e.done.is_none() {
                return Err(ForkError::Unfinished { run: parent, n: e.n });
            }
            Ok(Entry { pass: 0, copied_from: Some(parent), ..e.clone() })
        })
        .collect()
}

#[cfg(test)]
#[path = "journal_tests.rs"]
mod tests;

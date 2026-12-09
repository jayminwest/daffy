//! The journal of one `codemode` step: its `gateway_call_started` and
//! `gateway_call_completed` events, by call number, and the pure replay
//! decision of each call the script makes (`core/codemode.md`,
//! "Functions", steps 1-3).

use std::collections::BTreeMap;

use rusqlite::{Connection, params};

use super::{CallError, CallOutcome};
use crate::log::payloads::{GatewayCallCompleted, GatewayCallStarted};
use crate::log::{EventKind, LogError, Result, read_on};
use crate::{Hash, Seq};

/// One call of the journal.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub started: GatewayCallStarted,
    /// `None`: the call was in flight at a crash.
    pub completed: Option<GatewayCallCompleted>,
}

/// A step's calls by `n`. Invariant 2 holds by construction: each `n` has
/// one `gateway_call_started`, and each `gateway_call_completed` follows
/// its own.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Journal {
    calls: BTreeMap<u32, Entry>,
}

/// What agentd does with call `n` of a run (`core/codemode.md`,
/// "Functions", step 3).
#[derive(Debug, Clone, PartialEq)]
pub enum Replay<'a> {
    /// Completed: answer the logged result. No request.
    Logged(&'a GatewayCallCompleted),
    /// Started, not completed: send it again with the same key; fleetd
    /// answers from its record.
    Resend(&'a GatewayCallStarted),
    /// Not in the journal: append `gateway_call_started`, commit, send.
    New,
    /// The journal's call `n` has another tool or args: stop the child.
    Diverged(Diverged),
}

/// A replay that took another path: the step completes `Error` with this
/// text. When only the args differ, the text says so.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "the script took another path on replay at call {n}: logged {logged}, now {now}{}.",
    other_args(.logged, .now)
)]
pub struct Diverged {
    pub n: u32,
    /// The logged call's tool.
    pub logged: String,
    /// The tool the script calls now.
    pub now: String,
}

fn other_args(logged: &str, now: &str) -> &'static str {
    if logged == now { " with other args" } else { "" }
}

/// The journal was written by another script runtime: the step completes
/// `Interrupted` with this text, and no call is sent.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "the script runtime changed from {old} to {new} since this step started. Calls that ran: {ran}. Run the rest in a new script if needed."
)]
pub struct RuntimeChanged {
    pub old: String,
    pub new: String,
    /// [`Journal::ran`].
    pub ran: String,
}

impl Journal {
    /// The journal of `events`, in seq order. Events of other kinds are
    /// skipped; the caller passes one step's events.
    ///
    /// # Errors
    ///
    /// [`LogError::Corrupt`] when the events break invariant 2.
    pub fn from_events<'a>(events: impl IntoIterator<Item = &'a EventKind>) -> Result<Self> {
        let mut journal = Self::default();
        for kind in events {
            journal.apply(kind)?;
        }
        Ok(journal)
    }

    /// The journal of step `step_id` on `db` (an agent's log or its replica).
    ///
    /// # Errors
    ///
    /// As [`Journal::from_events`]; an event this binary cannot read;
    /// SQLite failures.
    pub fn read(db: &Connection, step_id: Seq) -> Result<Self> {
        let id = i64::try_from(step_id.get())
            .map_err(|_| LogError::Storage { detail: format!("step {step_id} is out of range") })?;
        let mut stmt = db.prepare_cached(
            "SELECT seq FROM events WHERE step_id = ?1
               AND kind IN ('gateway_call_started', 'gateway_call_completed') ORDER BY seq",
        )?;
        let seqs: Vec<i64> =
            stmt.query_map(params![id], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        let mut journal = Self::default();
        for seq in seqs {
            for event in read_on(db, seq, seq)? {
                journal.apply(&event.kind)?;
            }
        }
        Ok(journal)
    }

    /// Adds one event, as agentd does after each commit. Other kinds
    /// change nothing.
    ///
    /// # Errors
    ///
    /// [`LogError::Corrupt`] for a second `gateway_call_started` or
    /// `gateway_call_completed` of one `n`, or a completed call that never
    /// started. The journal is unchanged then.
    pub fn apply(&mut self, kind: &EventKind) -> Result<()> {
        let corrupt = |n: u32, what: &str| LogError::Corrupt {
            detail: format!("gateway call {n}: {what} (codemode invariant 2)"),
        };
        match kind {
            EventKind::GatewayCallStarted(s) => {
                if self.calls.contains_key(&s.n) {
                    return Err(corrupt(s.n, "a second gateway_call_started"));
                }
                self.calls.insert(s.n, Entry { started: s.clone(), completed: None });
            }
            EventKind::GatewayCallCompleted(c) => {
                let entry = self
                    .calls
                    .get_mut(&c.n)
                    .ok_or_else(|| corrupt(c.n, "completed, never started"))?;
                if entry.completed.is_some() {
                    return Err(corrupt(c.n, "a second gateway_call_completed"));
                }
                entry.completed = Some(c.clone());
            }
            _ => {}
        }
        Ok(())
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.calls.is_empty()
    }

    /// Call `n`, if the journal has it.
    #[must_use]
    pub fn get(&self, n: u32) -> Option<&Entry> {
        self.calls.get(&n)
    }

    /// Every call, by `n`.
    pub fn entries(&self) -> impl Iterator<Item = &Entry> {
        self.calls.values()
    }

    /// The calls with no `gateway_call_completed`: in flight at a crash.
    /// Each needs one before the step completes (invariant 5).
    pub fn open(&self) -> impl Iterator<Item = &GatewayCallStarted> {
        self.calls.values().filter(|e| e.completed.is_none()).map(|e| &e.started)
    }

    /// What closes the open calls when the step completes without their
    /// answers (a stopped script, a runtime change, a poisoned step): one
    /// `gateway_call_completed{unknown}` each, with the `unknown` text, in
    /// `n` order. Appended before the step's `step_completed`, they keep
    /// invariant 5.
    #[must_use]
    pub fn close(&self) -> Vec<GatewayCallCompleted> {
        self.open()
            .map(|s| GatewayCallCompleted {
                step_id: s.step_id,
                n: s.n,
                outcome: CallOutcome::Unknown,
                result: CallError::Unknown { n: s.n, tool: s.tool.clone() }.to_string().into(),
                duration_ms: 0,
            })
            .collect()
    }

    /// Step 2: a journal with calls from another runtime than `runtime`
    /// (this binary's) does not replay.
    ///
    /// # Errors
    ///
    /// [`RuntimeChanged`], naming the first other runtime and the calls.
    pub fn check_runtime(&self, runtime: &str) -> std::result::Result<(), RuntimeChanged> {
        match self.calls.values().find(|e| e.started.runtime != runtime) {
            None => Ok(()),
            Some(e) => Err(RuntimeChanged {
                old: e.started.runtime.clone(),
                new: runtime.to_owned(),
                ran: self.ran(),
            }),
        }
    }

    /// Step 3: what to do with call `n` of `tool` with `args_hash`.
    #[must_use]
    pub fn decide(&self, n: u32, tool: &str, args_hash: &Hash) -> Replay<'_> {
        let Some(entry) = self.calls.get(&n) else { return Replay::New };
        let started = &entry.started;
        if started.tool != tool || &started.args_hash != args_hash {
            return Replay::Diverged(Diverged {
                n,
                logged: started.tool.clone(),
                now: tool.to_owned(),
            });
        }
        match &entry.completed {
            Some(c) => Replay::Logged(c),
            None => Replay::Resend(started),
        }
    }

    /// The calls as the step's texts list them: `<n> <tool> <outcome>`,
    /// joined by `, `; a call with no answer is `unknown`. `none` for no
    /// call.
    #[must_use]
    pub fn ran(&self) -> String {
        if self.calls.is_empty() {
            return "none".into();
        }
        let calls: Vec<String> = self
            .calls
            .values()
            .map(|e| {
                let outcome = e.completed.as_ref().map_or(CallOutcome::Unknown, |c| c.outcome);
                format!("{} {} {outcome}", e.started.n, e.started.tool)
            })
            .collect();
        calls.join(", ")
    }
}

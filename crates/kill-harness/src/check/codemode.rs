//! The `codemode` invariants (`core/codemode.md`, "Invariants" 1-5; M5
//! tests 1 and 4) as the log and the fake gateway show them. Invariant 1
//! is the gateway's: it checks the replica as each call arrives
//! (`crate::gateway`). Here: each `n` once per step and each completion
//! after its start (2), no call sent by an attempt that started after its
//! `gateway_call_completed` (3), each logged result the gateway's answer
//! and each script's output the one of a run with no kill, or `Revoked`
//! with no call for a step of a compaction fork (4), no call open in a
//! completed step (5), and no key or call twice at the backend
//! (`fleetd/gateway.md`, invariant 2).

use std::collections::{BTreeMap, BTreeSet};

use daffy_core::Seq;
use daffy_core::compaction::fork_of;
use daffy_core::log::payloads::{
    CallOutcome, GatewayCallCompleted, Outcome, OutputBody, StepKind, StepOutput,
};
use daffy_core::log::{Event, EventKind};

use crate::fleet::hold;
use crate::gateway::Gateway;
use crate::script::SCRIPTS;

/// The events of one `codemode` step.
#[derive(Default)]
struct Step {
    /// Its `tool_use` id.
    id: String,
    /// It is a step of a compaction fork (source `compaction:<started>`).
    fork: bool,
    /// The seq of each attempt's `step_started`, by attempt.
    attempts: BTreeMap<u32, Seq>,
    completed: Option<(Seq, Outcome, Option<String>)>,
    /// `(seq, n)` of each `gateway_call_started`.
    started: Vec<(Seq, u32)>,
    completions: Vec<(Seq, GatewayCallCompleted)>,
}

/// Checks every `codemode` step of `events`; `gateway`: the run's fake
/// gateway, when it has a fleetd. Returns how many scripts completed `Ok`
/// with every call answered by the gateway.
pub fn check(events: &[Event], gateway: Option<&Gateway>, errors: &mut Vec<String>) -> u32 {
    let steps = steps(events, errors);
    let mut scripts = 0;
    for (step_id, s) in &steps {
        let mut fail = |n: u8, what: String| {
            errors.push(format!("codemode invariant {n}: step {step_id} ({}) {what}", s.id));
        };
        let started: BTreeSet<u32> = s.started.iter().map(|(_, n)| *n).collect();
        if started.len() != s.started.len() {
            fail(2, "has two gateway_call_started of one n".into());
        }
        let mut done = BTreeSet::new();
        for (seq, c) in &s.completions {
            if !s.started.iter().any(|(at, n)| *n == c.n && at < seq) {
                fail(2, format!("completed call {} with no earlier gateway_call_started", c.n));
            }
            if !done.insert(c.n) {
                fail(2, format!("completed call {} twice", c.n));
            }
        }
        if let Some((end, outcome, output)) = &s.completed {
            let closed = s.completions.iter().filter(|(seq, _)| seq < end).count();
            if closed < s.started.len() {
                fail(
                    5,
                    format!("completed {outcome:?} with {} calls open", s.started.len() - closed),
                );
            }
            if s.fork {
                // `core/compaction.md`, "Fork tools": a fork may not call
                // `codemode`, so the step ends `Revoked` and runs no call. A
                // crash loop can poison it first.
                if !matches!(outcome, Outcome::Revoked | Outcome::Poisoned) || !s.started.is_empty()
                {
                    fail(
                        4,
                        format!(
                            "is a step of a compaction fork and ended {outcome:?} after {} calls; \
                             a fork's codemode step ends Revoked with none",
                            s.started.len()
                        ),
                    );
                }
                continue;
            }
            if gateway.is_none() {
                continue;
            }
            let want = SCRIPTS.iter().find(|c| c.id == s.id).map(|c| c.output);
            match (outcome, output) {
                (Outcome::Ok, Some(have)) if Some(have.as_str()) == want => scripts += 1,
                (Outcome::Ok, have) => {
                    fail(4, format!("output is {have:?}; a run with no kill gives {want:?}"));
                }
                // A crash loop poisons the step: no output to compare.
                (Outcome::Poisoned, _) => {}
                (other, have) => fail(
                    4,
                    format!("ended {other:?} ({have:?}); a run with no kill ends Ok with {want:?}"),
                ),
            }
        }
    }
    if let Some(gateway) = gateway {
        sent(&steps, gateway, errors);
    }
    scripts
}

/// The `codemode` steps of `events` and their gateway events, by step.
fn steps(events: &[Event], errors: &mut Vec<String>) -> BTreeMap<Seq, Step> {
    let mut steps: BTreeMap<Seq, Step> = BTreeMap::new();
    for e in events {
        let Some(step_id) = e.step_id else { continue };
        match &e.kind {
            EventKind::StepStarted(st) => {
                if let StepKind::Tool { name, call } = &st.kind
                    && name == "codemode"
                {
                    let s = steps.entry(step_id).or_default();
                    s.id.clone_from(&call.tool_use_id);
                    s.fork = fork_of(&e.source).is_some();
                    s.attempts.insert(st.attempt, e.seq);
                }
            }
            EventKind::StepCompleted(c) => {
                if let Some(s) = steps.get_mut(&step_id) {
                    let text = match &c.output {
                        StepOutput::Tool(out) => match &out.body {
                            OutputBody::Text { text } | OutputBody::Image { text, .. } => {
                                Some(text.clone())
                            }
                            OutputBody::Blob { .. } => None,
                        },
                        _ => None,
                    };
                    s.completed = Some((e.seq, c.outcome, text));
                }
            }
            EventKind::GatewayCallStarted(_) | EventKind::GatewayCallCompleted(_) => {
                let Some(s) = steps.get_mut(&step_id) else {
                    errors.push(format!(
                        "codemode invariant 2: event {} is in step {step_id}, not a codemode step",
                        e.seq
                    ));
                    continue;
                };
                match &e.kind {
                    EventKind::GatewayCallStarted(g) => s.started.push((e.seq, g.n)),
                    EventKind::GatewayCallCompleted(c) => s.completions.push((e.seq, c.clone())),
                    _ => {}
                }
            }
            _ => {}
        }
    }
    steps
}

/// Invariants 1 and 3, the logged results against the gateway's answers,
/// and the backend: no key, and no `(step, tool, args)`, twice.
fn sent(steps: &BTreeMap<Seq, Step>, gateway: &Gateway, errors: &mut Vec<String>) {
    let seen = hold(&gateway.seen);
    errors.extend(seen.errors.iter().cloned());
    for a in &seen.arrivals {
        let Some(s) = steps.get(&a.step_id) else { continue };
        let done = s.completions.iter().find(|(_, c)| c.n == a.n).map(|(seq, _)| *seq);
        let began = s.attempts.get(&a.attempt).copied();
        if let (Some(done), Some(began)) = (done, began)
            && done < began
        {
            errors.push(format!(
                "codemode invariant 3: attempt {} of step {} ({}) sent call {}, whose \
                 gateway_call_completed is event {done}",
                a.attempt, a.step_id, s.id, a.n
            ));
        }
    }
    for (step_id, s) in steps {
        // `recover()` closes a poisoned step's open calls `unknown`, though
        // the gateway may have answered one: no script gets that result.
        let poisoned = matches!(s.completed, Some((_, Outcome::Poisoned, _)));
        for (_, c) in &s.completions {
            if poisoned && c.outcome == CallOutcome::Unknown {
                continue;
            }
            if let Some(answer) = seen.answers.get(&(*step_id, c.n))
                && (answer.outcome != c.outcome || answer.value != c.result)
            {
                errors.push(format!(
                    "codemode invariant 4: call {} of step {step_id} ({}) logged {} {}; the \
                     gateway answered {} {}",
                    c.n, s.id, c.outcome, c.result, answer.outcome, answer.value
                ));
            }
        }
    }
    let mut keys = BTreeSet::new();
    let mut calls = BTreeSet::new();
    for one in &seen.sent {
        if !keys.insert(one.key.as_str()) {
            errors.push(format!("gateway invariant 2: key {} reached the backend twice", one.key));
        }
        if !calls.insert((one.step_id, one.tool.as_str(), one.args_hash.as_str())) {
            errors.push(format!(
                "gateway invariant 2: step {} sent {} with args_hash {} to the backend twice (the second \
                 as call {})",
                one.step_id, one.tool, one.args_hash, one.n
            ));
        }
    }
}

#[cfg(test)]
#[path = "codemode_tests.rs"]
mod tests;

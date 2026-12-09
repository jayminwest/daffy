//! The step invariants (`core/step.md`), the effects log, the request of
//! an in-flight model step (`build(head)`, or `fork_request` for a fork
//! step), and the files at the end of a run.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use daffy_core::definition::Definition;
use daffy_core::hooks::HookPoint;
use daffy_core::log::payloads::{ModelInput, Outcome, StepKind, StepStarted};
use daffy_core::log::{Event, EventKind, Store};
use daffy_core::provider::serialize;
use daffy_core::timefmt::Zone;
use daffy_core::{Hash, Seq};
use daffy_core::{compaction, context};
use serde_json::Value as Json;

use crate::script;

/// The files the test build writes next to the DB.
pub struct Files {
    /// `effects.log`: one `step_id` per `Surface` effect started and per
    /// `Verify` effect done.
    effects: Vec<u64>,
    /// `script.json.state` and `script.json.poisoned`: one line per model
    /// call.
    calls: Vec<Json>,
}

impl Files {
    pub fn read(root: &Path) -> Result<Self, String> {
        let text = |name: &str| match std::fs::read_to_string(root.join(name)) {
            Ok(t) => Ok(t),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
            Err(e) => Err(format!("cannot read {name}: {e}")),
        };
        let effects = text(crate::EFFECTS)?
            .lines()
            .map(|l| l.trim().parse().map_err(|_| format!("effects.log has the line {l:?}")))
            .collect::<Result<_, _>>()?;
        let mut calls = Vec::new();
        for name in [crate::STATE, crate::POISONED] {
            for l in text(name)?.lines() {
                calls.push(serde_json::from_str(l).map_err(|e| format!("{name}: {e}"))?);
            }
        }
        Ok(Self { effects, calls })
    }
}

/// Every event of one step.
#[derive(Default)]
struct Step {
    started: Vec<(Seq, StepStarted)>,
    /// The fork of a compaction step (source `compaction:<started>`).
    fork: Option<Seq>,
    completed: Vec<(Seq, Outcome)>,
    poisoned: Vec<Seq>,
    /// The hook of each `pre_step` verdict.
    pre_hooks: Vec<(Seq, String)>,
    verdicts: Vec<Seq>,
}

/// The steps of the log, by `step_id`.
pub struct Steps {
    steps: BTreeMap<Seq, Step>,
    /// The seq of each `agentd_started`.
    starts: Vec<Seq>,
}

impl Steps {
    pub fn of(events: &[Event]) -> Self {
        let mut steps: BTreeMap<Seq, Step> = BTreeMap::new();
        let mut starts = Vec::new();
        for e in events {
            let step = || e.step_id.unwrap_or(Seq(0));
            match &e.kind {
                EventKind::StepStarted(s) => {
                    let step = steps.entry(step()).or_default();
                    step.started.push((e.seq, s.clone()));
                    step.fork = compaction::fork_of(&e.source);
                }
                EventKind::StepCompleted(c) => {
                    steps.entry(step()).or_default().completed.push((e.seq, c.outcome));
                }
                EventKind::StepPoisoned(_) => steps.entry(step()).or_default().poisoned.push(e.seq),
                EventKind::HookVerdict(v) => {
                    let s = steps.entry(step()).or_default();
                    s.verdicts.push(e.seq);
                    if v.point == HookPoint::PreStep {
                        s.pre_hooks.push((e.seq, v.hook.clone()));
                    }
                }
                EventKind::AgentdStarted(_) => starts.push(e.seq),
                _ => {}
            }
        }
        Self { steps, starts }
    }

    /// Step invariants 1-9 as the log and the files show them.
    pub fn check(&self, files: &Files, errors: &mut Vec<String>) {
        for (id, s) in &self.steps {
            one(*id, s, errors);
        }
        // 6. When recover() returns (before `agentd_started`), no step is in flight.
        for start in &self.starts {
            for (id, s) in &self.steps {
                let began = s.started.first().is_some_and(|(seq, _)| seq < start);
                let ended = s.completed.first().is_some_and(|(seq, _)| seq < start);
                if began && !ended {
                    errors.push(format!(
                        "step invariant 6: step {id} is in flight at agentd_started {start}"
                    ));
                }
            }
        }
        // 1 and 3: each effect after its `step_started`; none twice.
        let mut seen = BTreeSet::new();
        for id in &files.effects {
            if !seen.insert(*id) {
                errors.push(format!("step invariant 3: the effect of step {id} ran twice"));
            }
            if self.steps.get(&Seq(*id)).is_none_or(|s| s.started.is_empty()) {
                errors
                    .push(format!("step invariant 1: step {id} had an effect and no step_started"));
            }
        }
        self.seen_results(files, errors);
    }

    /// Invariant 7: each `tool_result` a model call showed is a
    /// `step_completed` that committed before that call's `step_started`.
    fn seen_results(&self, files: &Files, errors: &mut Vec<String>) {
        let mut done: BTreeMap<&str, Seq> = BTreeMap::new();
        for s in self.steps.values() {
            if let (Some((_, st)), Some((seq, _))) = (s.started.first(), s.completed.first())
                && let StepKind::Tool { call, .. } = &st.kind
            {
                done.insert(call.tool_use_id.as_str(), *seq);
            }
        }
        for call in &files.calls {
            let id = Seq(call["step_id"].as_u64().unwrap_or(0));
            let Some((started, _)) = self.steps.get(&id).and_then(|s| s.started.last()) else {
                errors.push(format!("step invariant 1: model step {id} was called, not started"));
                continue;
            };
            for r in call["tool_results"].as_array().into_iter().flatten() {
                let r = r.as_str().unwrap_or_default();
                if done.get(r).is_none_or(|seq| seq >= started) {
                    errors.push(format!(
                        "step invariant 7: model step {id} saw result {r}, not in the log before it"
                    ));
                }
            }
        }
    }

    /// The request of an in-flight model step: `build(head)` on the DB gives
    /// the bytes the step sent before the kill (`spec/milestones.md`); for a
    /// fork step, `compaction::fork_request` of its compaction.
    pub fn request(&self, store: &Store, def: &Definition, zone: &Zone, errors: &mut Vec<String>) {
        for (id, s) in &self.steps {
            let Some((_, last)) = s.started.last() else { continue };
            if !s.completed.is_empty() || last.kind != StepKind::Model {
                continue;
            }
            let Ok(input) = serde_json::from_value::<ModelInput>(last.input.clone()) else {
                errors.push(format!("model step {id}: step_started has no request hash"));
                continue;
            };
            let (what, built) = match s.fork {
                Some(started) => (
                    format!("fork_request({started})"),
                    compaction::fork_request(store, started, def, zone).map_err(|e| e.to_string()),
                ),
                None => (
                    "build(head)".to_owned(),
                    store.head().map_err(|e| e.to_string()).and_then(|head| {
                        context::build(store, head, def.max_tokens).map_err(|e| e.to_string())
                    }),
                ),
            };
            match built.map(|req| Hash::of(&serialize(&req, &def.provider))) {
                Ok(h) if h == input.request_hash => {}
                Ok(h) => errors.push(format!(
                    "{what} for in-flight model step {id} hashes to {h}, the request before the \
                     kill to {}",
                    input.request_hash
                )),
                Err(e) => errors.push(format!("{what} for model step {id} failed: {e}")),
            }
        }
    }

    /// After a stop at the end of the run: nothing in flight, and the notes
    /// file holds what the steps that ended `Ok` wrote.
    pub fn finished(&self, home: &Path, errors: &mut Vec<String>) {
        let mut ok: BTreeMap<String, bool> = BTreeMap::new();
        for (id, s) in &self.steps {
            if s.completed.is_empty() {
                errors.push(format!("step {id} is in flight after a clean stop"));
            }
            if let Some((_, st)) = s.started.first()
                && let StepKind::Tool { call, .. } = &st.kind
            {
                let done = s.completed.first().is_some_and(|(_, o)| *o == Outcome::Ok);
                ok.insert(call.tool_use_id.clone(), done);
            }
        }
        let is_ok = |id: &str| ok.get(id).copied().unwrap_or(false);
        let want = script::notes(is_ok("t2"), &[is_ok("t5"), is_ok("t9")]);
        let have = std::fs::read_to_string(home.join(script::NOTES)).ok();
        if want.is_some() && want != have {
            errors.push(format!(
                "{} holds {have:?}; the steps that ended ok wrote {want:?}",
                script::NOTES
            ));
        }
    }
}

/// Invariants 2, 4, 5, 8 and 9 for one step.
fn one(id: Seq, s: &Step, errors: &mut Vec<String>) {
    let mut fail =
        |n: u8, what: String| errors.push(format!("step invariant {n}: step {id} {what}"));
    if s.started.is_empty() {
        fail(1, "has events and no step_started".into());
        return;
    }
    if s.completed.len() > 1 {
        fail(2, format!("has {} step_completed", s.completed.len()));
    }
    let last_start = s.started.last().map_or(Seq(0), |(seq, _)| *seq);
    let done = s.completed.first().map(|(seq, _)| *seq);
    if done.is_some_and(|d| d < last_start) {
        fail(2, "started again after its step_completed".into());
    }
    for (i, (_, st)) in s.started.iter().enumerate() {
        let first = &s.started[0].1;
        if usize::try_from(st.attempt).ok() != Some(i + 1) {
            fail(5, format!("has attempt {} as its start number {}", st.attempt, i + 1));
        }
        if st.kind != first.kind || st.input != first.input {
            fail(5, format!("attempt {} differs from attempt 1 in kind or input", st.attempt));
        }
    }
    if let Some(p) = s.poisoned.first() {
        if *p < last_start {
            fail(4, "started again after it was poisoned".into());
        }
        if s.completed.first().is_some_and(|(_, o)| *o != Outcome::Poisoned) {
            fail(4, "was poisoned but did not complete poisoned".into());
        }
    }
    if let Some(d) = done
        && s.verdicts.iter().any(|v| *v > d)
    {
        fail(8, "has a hook_verdict after its step_completed".into());
    }
    let mut hooks = BTreeSet::new();
    for (_, hook) in &s.pre_hooks {
        if !hooks.insert(hook) {
            fail(9, format!("ran pre_step hook {hook} twice"));
        }
    }
}

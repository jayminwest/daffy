//! What `next()` reads from the log: the last step, the open tool calls,
//! the turn (glossary: turn, `turn_steps`) and an unfinished compaction. One
//! pass over the tail of the head; every fact comes from the log, so a
//! restart reads the same facts.

use std::collections::BTreeSet;

use daffy_core::Seq;
use daffy_core::log::payloads::{HookPoint, Outcome, StepKind, StepOutput, ToolCall, Verdict};
use daffy_core::log::{Event, EventKind, Result, Store};
use daffy_core::step::ToolRequest;
use serde_json::Value;

/// The last non-fork step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastStep {
    pub step_id: Seq,
    /// A tool step; else a model step.
    pub tool: bool,
    /// `None` while it is in flight.
    pub outcome: Option<Outcome>,
}

/// The facts of the log at a step boundary.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Facts {
    pub last_step: Option<LastStep>,
    /// The `tool_use` blocks of the last model step with no tool step, in
    /// response order.
    pub open_calls: Vec<ToolRequest>,
    /// `turn_steps` (glossary).
    pub turn_steps: u32,
    /// Steps of the current turn after the last `agent_resumed`: what
    /// `limits.turn_steps` counts, so a resume lets the turn go on.
    pub limited_steps: u32,
    /// Whether the next model step starts a new turn.
    pub turn_ended: bool,
    /// `on_idle` `continue` verdicts in the current turn.
    pub idle_continues: u32,
    /// A `compaction_started` with no `compaction_completed` or
    /// `compaction_failed`.
    pub compaction_open: bool,
}

/// The last model step while the scan runs.
struct Model {
    step_id: Seq,
    calls: Vec<ToolRequest>,
    answered: BTreeSet<String>,
}

/// The `tool_use` blocks of a response's content.
fn tool_uses(step_id: Seq, content: &Value) -> Vec<ToolRequest> {
    let blocks = content.as_array().map(Vec::as_slice).unwrap_or_default();
    blocks
        .iter()
        .filter(|b| b["type"] == "tool_use")
        .map(|b| ToolRequest {
            name: b["name"].as_str().unwrap_or_default().to_owned(),
            input: b["input"].clone(),
            call: ToolCall {
                model_step: step_id,
                tool_use_id: b["id"].as_str().unwrap_or_default().to_owned(),
            },
        })
        .collect()
}

fn is_fork(e: &Event) -> bool {
    e.source.family() == "compaction"
}

impl Facts {
    /// Scans the tail of the head.
    ///
    /// # Errors
    ///
    /// Log failures.
    pub fn of(store: &Store) -> Result<Self> {
        let mut f = Self { turn_ended: true, ..Self::default() };
        let mut model: Option<Model> = None;
        let mut continued = false;
        for e in store.tail(store.head()?)? {
            if is_fork(&e) {
                continue;
            }
            f.apply(&e, &mut model, &mut continued);
        }
        f.turn_ended &= !continued;
        if let Some(m) = model {
            f.open_calls =
                m.calls.into_iter().filter(|c| !m.answered.contains(&c.call.tool_use_id)).collect();
        }
        Ok(f)
    }

    fn apply(&mut self, e: &Event, model: &mut Option<Model>, continued: &mut bool) {
        match &e.kind {
            EventKind::StepStarted(s) if e.step_id == Some(e.seq) => {
                let tool = match &s.kind {
                    StepKind::Model => {
                        if self.turn_ended && !*continued {
                            (self.turn_steps, self.limited_steps, self.idle_continues) = (0, 0, 0);
                        }
                        *model = Some(Model {
                            step_id: e.seq,
                            calls: Vec::new(),
                            answered: BTreeSet::new(),
                        });
                        false
                    }
                    StepKind::Tool { call, .. } => {
                        if let Some(m) = model.as_mut().filter(|m| m.step_id == call.model_step) {
                            m.answered.insert(call.tool_use_id.clone());
                        }
                        true
                    }
                };
                (self.turn_ended, *continued) = (false, false);
                self.turn_steps += 1;
                self.limited_steps += 1;
                self.last_step = Some(LastStep { step_id: e.seq, tool, outcome: None });
            }
            EventKind::StepCompleted(c) => {
                if let Some(last) = self.last_step.as_mut().filter(|l| Some(l.step_id) == e.step_id)
                {
                    last.outcome = Some(c.outcome);
                }
                if let Some(m) = model.as_mut().filter(|m| Some(m.step_id) == e.step_id) {
                    if let (Outcome::Ok, StepOutput::Model(r)) = (c.outcome, &c.output) {
                        m.calls = tool_uses(m.step_id, &r.content);
                    }
                    self.turn_ended = m.calls.is_empty();
                }
            }
            EventKind::HookVerdict(v)
                if v.point == HookPoint::OnIdle && v.verdict == Verdict::Continue =>
            {
                *continued = true;
                self.idle_continues += 1;
            }
            EventKind::AgentResumed(_) => self.limited_steps = 0,
            EventKind::CompactionStarted(_) => self.compaction_open = true,
            EventKind::CompactionCompleted(_) | EventKind::CompactionFailed(_) => {
                self.compaction_open = false;
            }
            _ => {}
        }
    }

    /// `turn_steps` of the next step: 1 if the next model step starts a turn.
    #[must_use]
    pub fn next_turn_steps(&self, model: bool) -> u32 {
        if model && self.turn_ended { 1 } else { self.turn_steps + 1 }
    }
}

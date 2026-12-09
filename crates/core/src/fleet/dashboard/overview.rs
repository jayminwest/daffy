//! The Overview's cells (`fleetd/dashboard.md`, "Overview"): each cell's
//! facts taken from its page's view, so the Overview and the pages show
//! the same values for one replica seq (invariant 13).

use std::collections::BTreeMap;

use super::context::{ContextView, HeadInfo, NextChange, StateInfo};
use super::harness::{HarnessView, Pause, VerdictAt};
use super::model::{Call, ModelView};
use super::tools::{InFlight, ToolsView};
use super::trigger::{TriggerView, Woke};
use crate::fleet::supervision::Status;
use crate::log::payloads::HookPoint;
use crate::replica::read::Timer;
use crate::units::Usd;
use crate::{Seq, Timestamp};

/// The five views of one subject.
#[derive(Debug, Clone, Copy)]
pub struct Views<'a> {
    pub context: &'a ContextView,
    pub model: &'a ModelView,
    pub trigger: &'a TriggerView,
    pub tools: &'a ToolsView,
    pub harness: &'a HarnessView,
}

/// The five cells, in the order of the menu.
#[derive(Debug, Clone, PartialEq)]
pub struct Overview {
    pub context: ContextCell,
    pub model: ModelCell,
    pub trigger: TriggerCell,
    pub tools: ToolsCell,
    pub harness: HarnessCell,
}

/// Tokens now against the thresholds, the head, `state.md`, the files in
/// view and the prefix inputs that change at the next compaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextCell {
    pub tokens: u64,
    pub compact_at: u64,
    pub max_tokens: u64,
    pub head: Option<HeadInfo>,
    pub state: Option<(Seq, Timestamp, u64)>,
    pub files: usize,
    pub next: Vec<&'static str>,
}

impl ContextCell {
    /// Tokens now as a percent of `compact_at`.
    #[must_use]
    pub fn percent(&self) -> u64 {
        (self.tokens * 100).checked_div(self.compact_at).unwrap_or(0)
    }
}

/// The model in the prefix (and the definition's if it differs), the
/// upstream, the last day's calls and cost, and the last call.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelCell {
    pub model: String,
    pub next_model: Option<String>,
    pub upstream: String,
    pub calls: u64,
    pub cache_hit: Option<f64>,
    pub cost_micros: u64,
    pub children_cost_micros: u64,
    pub daily_cost: Option<Usd>,
    pub share: Option<f64>,
    pub last_call: Option<Call>,
}

/// What woke the agent, what waits, the next timer and the channels.
#[derive(Debug, Clone, PartialEq)]
pub struct TriggerCell {
    pub woke: Option<Woke>,
    pub working: bool,
    pub waiting: u64,
    pub deferred: u64,
    pub next_timer: Option<Timer>,
    /// Each enabled family and whether it is up.
    pub channels: Vec<(String, bool)>,
}

/// Steps in flight, running jobs, the tools it has and the last day's
/// tool steps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolsCell {
    pub in_flight: Vec<InFlight>,
    pub background: usize,
    pub enabled: usize,
    pub grants: u64,
    pub day: BTreeMap<String, u64>,
}

/// The versions, agentd, the loop, the hooks, the last gate verdict, the
/// poisoned steps and the lag.
#[derive(Debug, Clone, PartialEq)]
pub struct HarnessCell {
    pub running: Option<u64>,
    pub latest: Option<u64>,
    pub loaded_at: Option<Timestamp>,
    pub agentd: Option<(Timestamp, String)>,
    pub starts: u64,
    pub status: Option<Status>,
    pub pause: Option<Pause>,
    pub turn_steps: u32,
    pub turn_limit: Option<u32>,
    pub hooks: BTreeMap<HookPoint, usize>,
    pub last_gate: Option<VerdictAt>,
    pub poisoned: usize,
    /// `agent_seq - replicated_seq`.
    pub lag: Option<u64>,
}

/// The Overview's cells from the five views.
#[must_use]
pub fn overview(v: Views<'_>) -> Overview {
    Overview {
        context: context(v.context),
        model: model(v.model),
        trigger: trigger(v.trigger),
        tools: tools(v.tools),
        harness: harness(v.harness),
    }
}

fn context(c: &ContextView) -> ContextCell {
    let state = c.state.as_ref().map(|s: &StateInfo| (s.seq, s.ts, s.size));
    ContextCell {
        tokens: c.tokens,
        compact_at: c.compact_at,
        max_tokens: c.max_tokens,
        head: c.start.clone(),
        state,
        files: c.views.len(),
        next: c.next.iter().map(|n: &NextChange| n.input).collect(),
    }
}

fn model(m: &ModelView) -> ModelCell {
    let next_model = m.prefix_model.as_ref().filter(|p| **p != m.model).map(|_| m.model.clone());
    ModelCell {
        model: m.prefix_model.clone().unwrap_or_else(|| m.model.clone()),
        next_model,
        upstream: m.upstream.clone(),
        calls: m.total.calls,
        cache_hit: m.total.cache_hit_rate(),
        cost_micros: m.total.cost_micros,
        children_cost_micros: m.children_cost(),
        daily_cost: m.budget.daily_cost,
        share: m.budget.share,
        last_call: m.calls.first().cloned(),
    }
}

fn trigger(t: &TriggerView) -> TriggerCell {
    TriggerCell {
        woke: t.woke.clone(),
        working: t.working,
        waiting: t.waiting.len() as u64,
        deferred: t.deferred,
        next_timer: t.timers.first().cloned(),
        channels: t.channels.iter().map(|c| (c.family.clone(), c.down_since.is_none())).collect(),
    }
}

fn tools(t: &ToolsView) -> ToolsCell {
    ToolsCell {
        in_flight: t.in_flight.clone(),
        background: t.background.len(),
        enabled: t.enabled.len(),
        grants: t.grants,
        day: t.day.clone(),
    }
}

fn harness(h: &HarnessView) -> HarnessCell {
    let mut hooks = BTreeMap::new();
    for row in &h.hooks {
        *hooks.entry(row.point).or_insert(0) += 1;
    }
    HarnessCell {
        running: h.running,
        latest: h.latest,
        loaded_at: h.loaded_at,
        agentd: h.agentd.clone(),
        starts: h.starts,
        status: h.status.clone(),
        pause: h.pause.clone(),
        turn_steps: h.turn_steps,
        turn_limit: h.turn_limit,
        hooks,
        last_gate: h.last_gate.clone(),
        poisoned: h.poisoned.len(),
        lag: h.replication.map(|(replicated, agent)| agent.get().saturating_sub(replicated.get())),
    }
}

//! Compaction (`spec/core/compaction.md`, M0 part): the [`Prefix`] and
//! [`run_direct`], the compaction with no fork. `agentd init` runs it with
//! [`Direct::Init`] to store the first prefix, so every agent has a
//! `compaction_completed` from its first start.
//!
//! The fork ([`fork`]): [`start`] appends `compaction_started`; [`plan`]
//! gives the fork's next action from the log alone, so `resume` after a
//! crash is the same call; the loop runs each planned step with a step
//! runner of source [`fork_source`], then [`complete`] or [`fail`] ends it.
//! [`should_compact`] and [`idle_due`] are the triggers; [`emergency`] is
//! `daffy compact --emergency`.

mod fork;
#[cfg(test)]
mod fork_tests;
mod head;
mod output;
#[cfg(test)]
mod output_tests;
#[cfg(test)]
mod tests;
mod trigger;

pub use fork::{
    Completion, Ended, Open, Plan, complete, fail, fork_of, fork_request, fork_source, open, plan,
    start, tool_uses,
};
pub use head::{choose_head, old_upstream, switched};
pub use output::{ArchiveItem, DEFAULT_PROMPT, Output, Rejected, check_output, prompt};
pub use trigger::{
    after_compaction, emergency, emergency_handoff, idle_due, rearm_at, should_compact,
};

use std::io::Write;

use crate::context::{self, Failed, Parts, Render};
use crate::definition::Definition;
use crate::log::payloads::{
    CompactionCompleted, CompactionReason, CompactionStarted, ModelId, Prefix,
};
use crate::log::{EventKind, LogError, NewEvent, Result, Store};
use crate::provider::CacheTtl;
use crate::tools::Registry;
use crate::{Seq, state};

/// A compaction with no fork.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Direct {
    /// `agentd init`: the first prefix, with an empty handoff.
    Init,
    /// `daffy compact --emergency`, with the fixed emergency handoff text
    /// ([`emergency`] makes it).
    Emergency { handoff: String },
}

impl Direct {
    fn split(self) -> (CompactionReason, String) {
        match self {
            Self::Init => (CompactionReason::Init, String::new()),
            Self::Emergency { handoff } => (CompactionReason::Emergency, handoff),
        }
    }
}

/// The identity text (`core/context.md`, "Prefix source"): the agent's
/// `name`, `role`, the enabled channel families, the operator address, the
/// allowed send addresses, with `slack` enabled the Slack user ids of the
/// agent's bot (`slack_bot`, once agentd knows it) and of the operator, and
/// the `identity` text. A subagent's identity names its parent and the cap of its
/// `send` to it (M7, A14, A22). With a spawn tool enabled, the "Choosing a
/// kind" text and the caps follow ([`children`]). Rendered once, at
/// compaction, and stored in [`Prefix::identity`].
#[must_use]
pub fn identity(def: &Definition, slack_bot: Option<&str>) -> String {
    let list = |items: &[String]| {
        if items.is_empty() { "none".to_owned() } else { items.join(", ") }
    };
    let role = if def.role.is_empty() { String::new() } else { format!("Role: {}\n", def.role) };
    let role = match subagent_of(&def.name) {
        Some((name, parent)) => format!(
            "You are subagent {name} of {parent}. You reach your parent, and through it the \
             operator, only with send to parent. Your parent reads at most {} tokens of each \
             message: put details in files and name them.\n{role}",
            def.children.result_max
        ),
        None => role,
    };
    format!(
        "You are the agent {}.\n{role}Channels: {}\nOperator address: {}\nYou can send to: {}\n{}\n{}{}",
        def.name,
        list(&def.channels.enabled),
        def.operator.address.as_deref().unwrap_or("none"),
        list(&def.channels.send_to),
        slack_ids(def, slack_bot),
        def.identity,
        children(def),
    )
}

/// The tools that start a child.
const SPAWN_TOOLS: [&str; 2] = ["spawn_subsession", "spawn_subagent"];

/// `core/children.md`, "Choosing a kind" (A18): the two kinds and the test,
/// and the caps (A21, A22), after an empty line; empty without a spawn tool
/// in `tools.enabled`. The text does not say how much to delegate: that is
/// the definition's choice, in its `identity`.
fn children(def: &Definition) -> String {
    if !def.tools.enabled.iter().any(|t| SPAWN_TOOLS.contains(&t.as_str())) {
        return String::new();
    }
    let c = &def.children;
    format!(
        "\n\nChildren: you can delegate to children that run on this VM.\n\
         - Subsession: one bounded task that ends with a result. Examples: implement one issue, \
         review a diff, answer a research question, give a second opinion. Cheap to start. A \
         lost subsession is spawned again.\n\
         - Subagent: a responsibility that outlives one task and needs its own memory. Examples: \
         lead a milestone, own an area for weeks, run a check on a timer. It has its own \
         state.md, timers and inbox, and escalates to you. You write its definition and its \
         first state.md.\n\
         - The test: must it remember anything after it reports? No: a subsession. Yes: a \
         subagent.\n\
         - Whether to delegate, and how much, is this definition's choice, not the harness's: \
         some work suits a child, some is quicker alone. The caps are the hard limit either \
         way.\n\
         Caps: {} subsessions run at once on this VM, at every depth (children.max_subsessions); \
         {} subagents (children.max_subagents). You read at most {} tokens of a child's result \
         or message (children.result_max): ask for details in files.",
        c.max_subsessions, c.max_subagents, c.result_max,
    )
}

/// The `<name>` and the parent path of a subagent's `name`.
fn subagent_of(name: &str) -> Option<(String, String)> {
    let path = crate::children::ChildPath::parse(name).ok()?;
    if path.kind() != crate::children::Kind::Subagent {
        return None;
    }
    Some((path.subagent_name()?.to_owned(), path.parent()?.to_string()))
}

/// The Slack line of the identity text, with its newline; empty without
/// `slack`.
fn slack_ids(def: &Definition, bot: Option<&str>) -> String {
    let Some(operator) = def.operator.slack.as_deref() else { return String::new() };
    if !def.channels.enabled.iter().any(|f| f == "slack") {
        return String::new();
    }
    let you = bot.map(|b| format!("yours is {b}, ")).unwrap_or_default();
    format!("Slack user ids: {you}the operator's is {operator}. Mention a user as <@id>.\n")
}

/// The prefix rendered from the current definition (its version is
/// `definition`), the current binary's tools array and the agent's Slack
/// bot user id, if known. Call it in the transaction of
/// `compaction_completed`; it stays fixed until the next one.
#[must_use]
pub fn prefix(
    def: &Definition,
    definition: &str,
    registry: &Registry,
    slack_bot: Option<&str>,
) -> Prefix {
    Prefix {
        definition: definition.to_owned(),
        model: ModelId(def.model.clone()),
        upstream: Some(def.provider.upstream.clone()),
        thinking: def.thinking.clone(),
        reasoning: def.reasoning,
        cache_ttl: CacheTtl::from_duration(def.cache_ttl).unwrap_or_default().as_str().to_owned(),
        identity: identity(def, slack_bot),
        tools: String::from_utf8_lossy(&registry.array()).into_owned(),
        system: None,
        plugin: None,
    }
}

/// The name of `reason` in a context function's input: `Threshold`.
fn reason_name(reason: CompactionReason) -> &'static str {
    match reason {
        CompactionReason::Init => "Init",
        CompactionReason::Threshold => "Threshold",
        CompactionReason::Idle => "Idle",
        CompactionReason::ModelSwitch => "ModelSwitch",
        CompactionReason::Operator => "Operator",
        CompactionReason::Emergency => "Emergency",
    }
}

/// The prefix that `render` stores for a compaction of `reason` with
/// `handoff`, the state at `state_version` and the store's time
/// (`core/context.md`, "Context function": the function runs here).
fn rendered(
    store: &Store,
    render: &Render,
    reason: CompactionReason,
    state_version: Seq,
    handoff: &str,
) -> Result<(Prefix, Option<Failed>)> {
    if render.function.is_none() {
        return Ok((render.prefix.clone(), None));
    }
    let state = state::text(store.db(), state_version)?;
    let parts =
        Parts { reason: reason_name(reason), now: store.now(), state: Some(&state), handoff };
    Ok(render.render(&parts))
}

/// `run_direct(reason, handoff)`: in one transaction, `compaction_started`,
/// then `compaction_completed` with `new_head` = the `compaction_started`
/// seq, the prefix of `prefix` (its context function's blocks, rendered
/// before the transaction), the current state version and the handoff of
/// `direct`, `context_plugin_failed` if the function failed, then
/// `gc_blobs(new_head)`. Then a WAL checkpoint, and the alert's line on
/// `stderr` (`core/log.md`, "Alerts"; a failed write is ignored).
/// Returns the new head. The caller runs `Outputs::gc` after it.
///
/// # Errors
///
/// [`LogError::Storage`] when the log has no `state_changed` yet (run
/// `state::init` first); log failures.
pub fn run_direct(
    store: &mut Store,
    direct: Direct,
    prefix: impl Into<Render>,
    stderr: &mut dyn Write,
) -> Result<Seq> {
    let render = prefix.into();
    let (reason, handoff) = direct.split();
    let old_head = store.head()?;
    let model = context::completed_at(store, old_head)?
        .map_or_else(|| render.prefix.model.clone(), |(_, c)| c.prefix.model);
    let state_version = state::last(store.db())?.ok_or_else(|| LogError::Storage {
        detail: "no state_changed in the log: state::init must run before the first compaction"
            .into(),
    })?;
    let (prefix, failed) = rendered(store, &render, reason, state_version, &handoff)?;
    let head = store.transaction(|tx| {
        let started =
            tx.append(NewEvent::new(EventKind::CompactionStarted(CompactionStarted {
                reason,
                old_head,
                model,
            })))?;
        tx.append(NewEvent::new(EventKind::CompactionCompleted(CompactionCompleted {
            started,
            new_head: started,
            prefix,
            state_version,
            handoff,
            fork_steps: 0,
            tokens: None,
        })))?;
        if let Some(f) = &failed {
            tx.raise(&f.alert(started))?;
        }
        tx.gc_blobs(started)?;
        Ok(started)
    })?;
    store.checkpoint()?;
    if let Some(f) = &failed {
        let _ = writeln!(stderr, "{}", f.alert(head).line());
    }
    Ok(head)
}

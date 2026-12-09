//! Hooks (`spec/core/hooks.md`): external executables that agentd calls at a
//! hook point. The spec puts this process IO in the core, like `bash`.
//!
//! - [`Hooks::run_gate`] runs the matching gate hooks of a point in
//!   definition order and gives a [`Gate`]: the decision, the new output of a
//!   `replace`, and one [`HookVerdict`] per hook that ran. It does not write
//!   the log: the caller appends [`Gate::events`] in the transaction that the
//!   commit order names (`core/hooks.md`, "Functions").
//! - [`logged`] finds the verdicts already in the log, so a rerun does not
//!   call a `pre_step` hook again (R13); [`Gate::from_logged`] rebuilds the
//!   decision from them.
//! - A hook table with `js` runs in the plug-in sandbox
//!   ([`Hooks::with_plugins`], `core/harness.md`); its verdict has `js` set.
//! - [`Hooks::run_notify`] starts the matching notify hooks and does not wait.
//! - [`check_paths`] is the startup check that the agent cannot write a hook.
//!
//! Build a [`Hooks`] from the definition that is loaded at each step
//! boundary (invariant 7): it holds no state between calls.

mod gate;
mod js;
mod paths;
mod run;

use std::path::PathBuf;
use std::sync::Arc;

use serde::Serialize;
use serde_json::Value;

use crate::definition::{self, Hook, HookMatch};
use crate::log::Source;
use crate::log::payloads::WakeVerdict;
use crate::{Clock, Seq};

pub use crate::log::payloads::{HookPoint, HookVerdict, Verdict};
pub use gate::{Gate, logged};
pub use paths::{Trust, check_paths};
pub use run::Notified;

/// Where a notify hook's failure goes: one line for agentd's stderr. The
/// core does no terminal IO, so the caller gives the sink.
pub type Sink = Arc<dyn Fn(&str) + Send + Sync>;

/// The hooks of one definition version, ready to run.
#[derive(Clone)]
pub struct Hooks {
    config: definition::Hooks,
    agent: String,
    workdir: PathBuf,
    home: PathBuf,
    clock: Arc<dyn Clock>,
    stderr: Sink,
    plugins: js::Plugins,
}

/// What a gate or notify point is about.
#[derive(Debug, Clone, PartialEq)]
pub enum Subject {
    /// Nothing: the notify points.
    None,
    /// A step (`pre_step`, `post_step`). `output` is the step output, for
    /// `post_step` only.
    Step { step_id: Seq, attempt: u32, step: StepInfo, output: Option<String> },
    /// An inbox item (`on_receive`). `item` is the item as a JSON object;
    /// the hook gets it with `body` and the `wake_policy` `verdict` set.
    Item { source: Source, item: Value, body: String, wake: WakeVerdict },
    /// The loop is about to go idle (`on_idle`). `continues`: the
    /// `continue` verdicts already given in this turn.
    Idle { continues: u32 },
}

/// The `step` of a hook's input. A model step never carries its request.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StepInfo {
    Tool {
        name: String,
        input: Value,
    },
    /// `tokens` is `context::size()`; `turn_steps` is in the glossary.
    Model {
        model: String,
        tokens: u64,
        turn_steps: u32,
    },
}

impl Hooks {
    /// The hooks of `config` (`def.hooks`). `workdir` is `tools.workdir`
    /// and `home` is `HOME`, both resolved. `stderr` gets notify failures.
    #[must_use]
    pub fn new(
        config: &definition::Hooks,
        agent: &str,
        workdir: PathBuf,
        home: PathBuf,
        clock: Arc<dyn Clock>,
        stderr: Sink,
    ) -> Self {
        Self {
            config: config.clone(),
            agent: agent.to_owned(),
            workdir,
            home,
            clock,
            stderr,
            plugins: js::Plugins::default(),
        }
    }

    /// The hooks of `point` that match `subject`, in definition order.
    fn matching<'a>(
        &'a self,
        point: HookPoint,
        subject: &'a Subject,
    ) -> impl Iterator<Item = &'a Hook> + 'a {
        self.config
            .points
            .get(&point)
            .into_iter()
            .flatten()
            .filter(|h| matches(&h.matcher, subject))
    }
}

/// Every filter that is set must match (`core/hooks.md`, "Match").
fn matches(m: &HookMatch, subject: &Subject) -> bool {
    let has = |list: &Option<Vec<String>>, value: Option<&str>| {
        list.as_ref().is_none_or(|l| value.is_some_and(|v| l.iter().any(|x| x == v)))
    };
    let (tool, kind, source) = match subject {
        Subject::Step { step: StepInfo::Tool { name, .. }, .. } => {
            (Some(name.as_str()), Some("tool"), None)
        }
        Subject::Step { step: StepInfo::Model { .. }, .. } => (None, Some("model"), None),
        Subject::Item { source, .. } => (None, None, Some(source.family())),
        Subject::None | Subject::Idle { .. } => (None, None, None),
    };
    has(&m.tools, tool) && has(&m.steps, kind) && has(&m.sources, source)
}

#[cfg(test)]
mod tests;

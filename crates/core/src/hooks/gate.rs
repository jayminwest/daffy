//! Gate points: the chain of hooks, its decision, and the verdicts in the log.

use super::run::Reply;
use super::{HookPoint, HookVerdict, Hooks, Subject, Verdict};
use crate::log::payloads::AlertRaised;
use crate::log::{EventKind, NewEvent, Result, StepLink, Store};
use crate::{Hash, Seq};

/// The result of a gate point.
#[derive(Debug, Clone, PartialEq)]
pub struct Gate {
    /// The decision. `Allow` when no hook changed anything. `Block` or
    /// `Drop` when a hook stopped the chain. At `on_receive`, the last of
    /// `wake`, `defer` or `drop` that a hook gave (`Allow`: keep the
    /// `wake_policy` verdict). `Continue` when an `on_idle` hook gave one.
    pub verdict: Verdict,
    /// The reason of the hook that decided; at `on_idle`, every `continue`
    /// reason, one per line.
    pub reason: String,
    /// The hook that decided, for example `blocked_by`.
    pub hook: Option<String>,
    /// The new output (`post_step`) or body (`on_receive`) after every
    /// `replace`. The caller stores only this text (invariant 5).
    pub output: Option<String>,
    /// One per hook that ran, to append with [`Gate::events`]. Empty when
    /// the gate came from the log.
    pub verdicts: Vec<HookVerdict>,
    /// `idle_continue_cap`: the `on_idle` hooks were skipped. The caller
    /// raises it (`Tx::raise`) when it goes idle.
    pub alert: Option<AlertRaised>,
}

impl Gate {
    fn allow() -> Self {
        Self {
            verdict: Verdict::Allow,
            reason: String::new(),
            hook: None,
            output: None,
            verdicts: Vec::new(),
            alert: None,
        }
    }

    /// The decision of verdicts already in the log ([`logged`]). The
    /// `output` of a `replace` is not in them: a step whose `post_step`
    /// verdict committed is complete and never reruns.
    #[must_use]
    pub fn from_logged(verdicts: &[HookVerdict]) -> Self {
        let mut gate = Self::allow();
        for v in verdicts {
            gate.decide(v);
        }
        gate
    }

    /// The `hook_verdict` events, linked to `step` (`StepLink::Of(step_id)`
    /// at `pre_step` and `post_step`, so [`logged`] finds them).
    #[must_use]
    pub fn events(&self, step: StepLink) -> Vec<NewEvent> {
        self.verdicts
            .iter()
            .map(|v| NewEvent::new(EventKind::HookVerdict(v.clone())).step(step))
            .collect()
    }

    /// Folds one verdict into the decision. `true`: the chain stops.
    fn decide(&mut self, v: &HookVerdict) -> bool {
        match v.verdict {
            Verdict::Allow | Verdict::Replace => return false,
            Verdict::Continue => {
                if !self.reason.is_empty() {
                    self.reason.push('\n');
                }
                self.reason.push_str(&v.reason);
                if self.hook.is_none() {
                    self.hook = Some(v.hook.clone());
                }
            }
            Verdict::Block | Verdict::Drop | Verdict::Wake | Verdict::Defer => {
                self.reason.clone_from(&v.reason);
                self.hook = Some(v.hook.clone());
            }
        }
        self.verdict = v.verdict;
        matches!(v.verdict, Verdict::Block | Verdict::Drop)
    }
}

impl Hooks {
    /// Runs the matching hooks of the gate `point` in definition order
    /// (`core/hooks.md`, `run_gate`). A `block` or `drop` stops the chain;
    /// a `replace` passes its output to the next hook. An error, a timeout,
    /// a non-zero exit or bad JSON gives the hook's `on_error` verdict.
    ///
    /// At `on_idle`, the hooks run only while the turn has fewer than
    /// `hooks.idle_max_continues` continues; at the cap they are skipped and
    /// the gate carries the `idle_continue_cap` alert (invariant 9).
    #[must_use]
    pub fn run_gate(&self, point: HookPoint, subject: &Subject) -> Gate {
        let mut gate = Gate::allow();
        let mut subject = subject.clone();
        let max = self.config.idle_max_continues;
        if let Subject::Idle { continues } = subject
            && continues >= max
        {
            gate.alert = Some(AlertRaised::idle_continue_cap(continues));
            return gate;
        }
        let hooks: Vec<_> = self.matching(point, &subject).cloned().collect();
        for hook in hooks {
            let start = self.clock.now();
            let (reply, js) = self.ask(point, &hook, &subject);
            let (reply, error) = match reply {
                Ok(reply) => (reply, None),
                Err(e) => {
                    let verdict = on_error(hook.on_error.as_deref());
                    let reason = format!(
                        "hook {} failed; its on_error verdict is {}",
                        hook.name,
                        verdict_name(verdict)
                    );
                    (Reply { verdict, reason, output: None }, Some(e))
                }
            };
            let replaced_hash = reply.output.and_then(|new| replace(&mut subject, new));
            let v = HookVerdict {
                point,
                hook: hook.name.clone(),
                verdict: reply.verdict,
                reason: reply.reason,
                error,
                duration_ms: u64::try_from(self.clock.now().saturating_since(start).as_millis())
                    .unwrap_or(u64::MAX),
                replaced_hash,
                js,
            };
            if v.replaced_hash.is_some() {
                gate.output = current(&subject).map(str::to_owned);
            }
            let stop = gate.decide(&v);
            gate.verdicts.push(v);
            if let Subject::Idle { continues } = &mut subject
                && gate.verdicts.last().is_some_and(|v| v.verdict == Verdict::Continue)
            {
                *continues += 1;
                if *continues >= max {
                    break;
                }
            }
            if stop {
                break;
            }
            if let (Subject::Item { wake, .. }, Some(w)) = (&mut subject, wake_of(gate.verdict)) {
                *wake = w;
            }
        }
        gate
    }
}

/// The verdicts of `point` already in the log for `step_id` (`core/hooks.md`,
/// `logged`). `pre_step` looks up by `step_id`; `post_step` by `step_id` and
/// `attempt`, the attempt of the `step_started` that comes before each
/// verdict. `None`: none logged, so the hooks run.
///
/// # Errors
///
/// As [`Store::read`].
pub fn logged(
    store: &Store,
    step_id: Seq,
    attempt: u32,
    point: HookPoint,
) -> Result<Option<Vec<HookVerdict>>> {
    let mut current = 0;
    let mut found = Vec::new();
    for e in store.read(step_id..)? {
        if e.step_id != Some(step_id) {
            continue;
        }
        match e.kind {
            EventKind::StepStarted(s) => current = s.attempt,
            EventKind::HookVerdict(v)
                if v.point == point && (point == HookPoint::PreStep || current == attempt) =>
            {
                found.push(v);
            }
            _ => {}
        }
    }
    Ok((!found.is_empty()).then_some(found))
}

/// The `on_error` verdict; a gate hook always has one (`definition`).
fn on_error(name: Option<&str>) -> Verdict {
    name.and_then(|n| serde_json::from_value(serde_json::Value::String(n.to_owned())).ok())
        .unwrap_or(Verdict::Allow)
}

fn verdict_name(v: Verdict) -> String {
    serde_json::to_value(v).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default()
}

fn wake_of(v: Verdict) -> Option<crate::log::payloads::WakeVerdict> {
    use crate::log::payloads::WakeVerdict as W;
    match v {
        Verdict::Wake => Some(W::Wake),
        Verdict::Defer => Some(W::Defer),
        Verdict::Drop => Some(W::Drop),
        _ => None,
    }
}

/// The text a `replace` changes: the step output or the item body.
fn current(subject: &Subject) -> Option<&str> {
    match subject {
        Subject::Step { output, .. } => output.as_deref(),
        Subject::Item { body, .. } => Some(body),
        Subject::None | Subject::Idle { .. } => None,
    }
}

/// Puts `new` in place of the current text; gives the hash of the old one.
fn replace(subject: &mut Subject, new: String) -> Option<Hash> {
    let slot = match subject {
        Subject::Step { output: Some(o), .. } => o,
        Subject::Item { body, .. } => body,
        _ => return None,
    };
    let old = std::mem::replace(slot, new);
    Some(Hash::of(old.as_bytes()))
}

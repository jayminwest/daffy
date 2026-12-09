//! The invariants of `core/children.md` after each stop of the agent, as
//! its log, its children's logs and units, and the fake fleetd show them:
//! each subsession has at most one `subsession_started`, at most one item
//! and at most one unit (3); its log ends where it stopped (4); the
//! agent's log holds no child's step (5); a data directory goes only once
//! fleetd has its log, or at once when it has no log (6): a kill at its
//! first commit, or a spawn step poisoned before its unit started; each
//! child names its parent (1); every request names the agent or a child
//! (8). A subsession's log is whole if it is there (`check::init`). An
//! item that is `lost` names the last committed step of the subsession's
//! log, and only a subsession whose own process was killed, or whose unit
//! never started, is lost: a kill of the agent's agentd while it runs
//! loses none.
//! After the last stop every subsession has its one item, and the
//! subagent has ended. The M1 invariants on the subagent's own log are
//! [`super::Checker::subagent`]'s.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use daffy_core::children::subsession::Summary;
use daffy_core::children::{End, Outcome, result_item};
use daffy_core::definition::Definition;
use daffy_core::log::payloads::{InboxItem, Outcome as StepOutcome, StepKind, SubsessionStarted};
use daffy_core::log::{Event, EventKind, Store};
use daffy_core::{Clock, Seq, Timestamp};

use crate::fleet::{self, CALLER};
use crate::script::{CHILD, CHILD_TOOL_IDS, END_CHILD, SPAWN_CHILD};
use crate::units::Units;

/// What the checker remembers between stops.
#[derive(Default)]
pub struct Children {
    /// The last seq of each ended subsession's log, when it was first read.
    ended: BTreeMap<Seq, Seq>,
}

/// What one stop showed.
#[derive(Default, Clone, Copy)]
pub struct Counts {
    /// Subsessions with their item.
    pub subsessions: u32,
    /// Of them, the ones that are `lost`.
    pub lost: u32,
}

/// The parent's log, as the checks need it.
#[derive(Default)]
struct Parent {
    started: BTreeMap<Seq, Vec<SubsessionStarted>>,
    items: BTreeMap<Seq, Vec<InboxItem>>,
    subagents: BTreeMap<String, (u32, u32)>,
    /// The `spawn_subagent` and `end_child` steps, and how each first
    /// completed.
    calls: BTreeMap<&'static str, (Option<Seq>, Option<StepOutcome>)>,
    /// The steps that completed `Poisoned`.
    poisoned: BTreeSet<Seq>,
}

impl Parent {
    /// Whether the step of `tool_use_id` first completed `Ok`.
    fn ok(&self, tool_use_id: &str) -> bool {
        matches!(self.calls.get(tool_use_id), Some((_, Some(StepOutcome::Ok))))
    }
}

impl Parent {
    fn of(events: &[Event], errors: &mut Vec<String>) -> Self {
        let mut p = Self::default();
        for e in events {
            match &e.kind {
                EventKind::SubsessionStarted(s) => {
                    p.started.entry(s.step_id).or_default().push(s.clone());
                }
                EventKind::InboxReceived(i) if i.source.as_str().starts_with("subsession:") => {
                    if let Some(id) = i.source.detail().and_then(|d| d.parse().ok()) {
                        p.items.entry(Seq(id)).or_default().push(i.clone());
                    }
                }
                EventKind::SubagentStarted(s) => {
                    p.subagents.entry(s.name.clone()).or_default().0 += 1;
                }
                EventKind::SubagentEnded(s) => {
                    p.subagents.entry(s.name.clone()).or_default().1 += 1;
                }
                EventKind::StepCompleted(c) => {
                    if c.outcome == StepOutcome::Poisoned
                        && let Some(id) = e.step_id
                    {
                        p.poisoned.insert(id);
                    }
                    for (id, first) in p.calls.values_mut() {
                        if first.is_none() && *id == e.step_id {
                            *first = Some(c.outcome);
                        }
                    }
                }
                EventKind::StepStarted(s) => {
                    let StepKind::Tool { call, .. } = &s.kind else { continue };
                    for name in [SPAWN_CHILD, END_CHILD] {
                        if call.tool_use_id == name {
                            p.calls.entry(name).or_insert((e.step_id, None));
                        }
                    }
                    if CHILD_TOOL_IDS.contains(&call.tool_use_id.as_str()) {
                        errors.push(format!(
                            "children invariant 5: the agent's log has step {:?} of a child \
                             ({})",
                            e.step_id, call.tool_use_id
                        ));
                    }
                }
                _ => {}
            }
        }
        p
    }
}

/// Where the checks read the children.
pub struct Ctx<'a> {
    pub root: &'a Path,
    pub units: &'a Units,
    pub def: &'a Definition,
    /// The fake fleetd's replicas of the children, in a run with one.
    pub replicas: Option<&'a fleet::Children>,
    /// Each `x-daffy-agent` the fake fleetd refused.
    pub wrong: Option<&'a std::sync::Mutex<Vec<String>>>,
}

impl Children {
    /// The checks on the agent's `events`; `finished`: the run ended.
    pub fn check(
        &mut self,
        cx: &Ctx<'_>,
        events: &[Event],
        finished: bool,
        errors: &mut Vec<String>,
    ) -> Counts {
        let p = Parent::of(events, errors);
        let mut counts = Counts::default();
        for (id, started) in &p.started {
            if started.len() > 1 {
                errors.push(format!(
                    "children invariant 3: step {id} has {} subsession_started",
                    started.len()
                ));
            }
            let unit = &started[0].unit;
            let starts = cx.units.starts(unit);
            if starts > 1 {
                errors
                    .push(format!("children invariant 3: {starts} units ran for subsession {id}"));
            }
            let items = p.items.get(id).map_or(&[][..], Vec::as_slice);
            if items.len() > 1 {
                errors.push(format!(
                    "children invariant 3: subsession {id} has {} items",
                    items.len()
                ));
            }
            match items.first() {
                Some(item) => {
                    counts.subsessions += 1;
                    // Its spawn step was poisoned before the unit started.
                    let never_ran = p.poisoned.contains(id) && cx.units.starts(unit) == 0;
                    let lost = self.item(cx, (*id, unit, never_ran), item, errors);
                    counts.lost += u32::from(lost);
                }
                None if finished => errors.push(format!(
                    "subsession {id} has no item after the run: each subsession gives one"
                )),
                None => {}
            }
        }
        if let Some(wrong) = cx.wrong {
            for w in fleet::hold(wrong).iter() {
                errors.push(format!("children invariant 8: fleetd got a request from {w}"));
            }
        }
        if finished {
            subagent(cx, &p, errors);
        }
        counts
    }

    /// The checks on the item of subsession `id`, of `unit`; whether it is
    /// `lost`. `never_ran`: its unit never started.
    #[expect(clippy::too_many_lines, reason = "subsession result invariant checks")]
    fn item(
        &mut self,
        cx: &Ctx<'_>,
        (id, unit, never_ran): (Seq, &str, bool),
        item: &InboxItem,
        errors: &mut Vec<String>,
    ) -> bool {
        let status = item.meta["status"].as_str().unwrap_or_default();
        let armed = cx.units.armed(unit);
        let dir = cx.root.join("sub").join(id.to_string());
        let path = format!("{CALLER}/sub-{id}");
        let mut fail = |what: String| errors.push(format!("subsession {id}: {what}"));
        if dir.is_dir()
            && let Err(e) = super::init::sub_none_or_whole(&dir, CALLER)
        {
            fail(e);
        }
        let mut replicas = cx.replicas.map(|r| fleet::hold(r));
        let mut owned = if dir.is_dir() { Some(open(&dir)) } else { None };
        let log: Option<&mut Store> = if let Some(log) = owned.as_mut() {
            log.as_mut()
        } else if let Some(r) = replicas.as_mut().and_then(|r| r.get_mut(&path)) {
            match r.row() {
                Ok(row) if row.replicated_seq >= row.agent_seq => {}
                Ok(row) => fail(format!(
                    "children invariant 6: its directory is gone, and fleetd has {} of \
                     its {} events",
                    row.replicated_seq, row.agent_seq
                )),
                Err(e) => fail(format!("cannot read its replica: {e}")),
            }
            Some(r.store())
        } else if never_ran || first_commit(armed.as_deref()) {
            // It never ran, or was killed at its first commit: it never had
            // a log, so agentd removed the directory at once.
            None
        } else {
            let gone = "its directory is gone, and fleetd has no replica of its log";
            fail(format!("children invariant 6: {gone}"));
            return status == "lost";
        };
        // A kill before its log was made leaves a directory with no log.
        let summary = match log {
            None => Summary::default(),
            Some(log) => {
                if let Ok(agent) = log.agent()
                    && agent.parent.as_deref() != Some(CALLER)
                {
                    fail(format!("children invariant 1: its log names parent {:?}", agent.parent));
                }
                let last = log.last_seq().unwrap_or(Seq(0));
                if let Some(seen) = self.ended.insert(id, last)
                    && seen != last
                {
                    fail(format!(
                        "children invariant 4: its log ended at {seen}, and now at {last}"
                    ));
                }
                match Summary::of(log) {
                    Ok(s) => s,
                    Err(e) => {
                        fail(format!("cannot read its log: {e}"));
                        return status == "lost";
                    }
                }
            }
        };
        let end = match status {
            "lost" if armed.is_none() && !never_ran => {
                fail(
                    "is lost, and its own process was never killed: a kill of the agent's \
                      agentd lost it"
                        .into(),
                );
                return true;
            }
            "lost" => End::Lost { last_step: summary.last_step },
            "done" => summary.done(),
            other => {
                fail(format!("ended {other}; the script's subsessions end done or lost"));
                return false;
            }
        };
        let outcome = Outcome {
            end,
            started_at: Timestamp(0),
            ended_at: Timestamp(0),
            steps: 0,
            cost_micros: 0,
            worktree: None,
            model: String::new(),
        };
        let want = result_item(id, &outcome, cx.def).body;
        if item.body != want {
            fail(format!("its {status} item says {:?}; its log gives {want:?}", item.body));
        }
        status == "lost"
    }
}

/// The subagent after the run: started if `spawn_subagent` ran, ended once
/// and its unit gone if `end_child` ran (a kill's poison or a compaction
/// can keep either from running), its unit never started before
/// `subagent_started`, and its log named for its parent.
fn subagent(cx: &Ctx<'_>, p: &Parent, errors: &mut Vec<String>) {
    let mut fail = |what: String| errors.push(format!("subagent {CHILD}: {what}"));
    let (spawned, ended) = (p.ok(SPAWN_CHILD), p.ok(END_CHILD));
    let (started, n) = p.subagents.get(CHILD).copied().unwrap_or_default();
    if started == 0 && spawned || n > 1 || ended && n == 0 || n == 1 && started == 0 {
        fail(format!(
            "(subagent_started, subagent_ended) are ({started}, {n}) after the run; the \
             steps of spawn_subagent and end_child: {:?}",
            p.calls
        ));
    }
    let unit = daffy_core::children::subagent::unit(CHILD);
    if started == 0 && cx.units.starts(&unit) > 0 {
        fail("its unit started, and the log has no subagent_started".into());
    }
    if ended && cx.units.runs(&unit) {
        fail("its unit runs after end_child".into());
    }
    let dir = cx.root.join("children").join(CHILD);
    if started == 0 || !dir.is_dir() {
        return;
    }
    let Some(log) = open(&dir) else { return fail("its log cannot be opened".into()) };
    if log.agent().ok().and_then(|a| a.parent).as_deref() != Some(CALLER) {
        fail(format!("children invariant 1: its log does not name parent {CALLER}"));
    }
}

/// Whether a subsession armed with `armed` was killed before its log was
/// whole: at the first commit of its process, of its first events, which
/// `agentd subsession` makes beside `agent.db` and renames into place
/// after it (`init::whole`).
fn first_commit(armed: Option<&str>) -> bool {
    use daffy_core::failpoint::{AFTER_COMMIT, BEFORE_COMMIT, parse};
    let at = armed.and_then(|a| parse(a.trim()));
    at == Some((BEFORE_COMMIT, 1)) || at == Some((AFTER_COMMIT, 1))
}

/// The log in `dir`, opened for reads; `None` when it has none.
fn open(dir: &Path) -> Option<Store> {
    let db = dir.join(agentd::startup::DB);
    let clock: Arc<dyn Clock> = Arc::new(daffy_core::SystemClock);
    db.exists().then(|| Store::open(&db, clock).ok()).flatten()
}

#[cfg(test)]
#[path = "children_tests.rs"]
mod tests;

//! The compaction invariants (`core/compaction.md`) that the log shows
//! after a stop: at most one compaction is in progress; each one ends once;
//! a fork writes no step after its end; a completed compaction has the
//! archive items of its final message, committed with it, and a new head at
//! a valid cut.

use std::collections::BTreeMap;

use daffy_core::Seq;
use daffy_core::compaction::{check_output, fork_of, tool_uses};
use daffy_core::definition::Definition;
use daffy_core::log::payloads::{CompactionStarted, Outcome, StepOutput};
use daffy_core::log::{Event, EventKind};
use daffy_core::timefmt::Zone;

/// One compaction as the log shows it.
struct Compaction {
    started: CompactionStarted,
    /// The seq of each `compaction_completed` or `compaction_failed`.
    ends: Vec<Seq>,
    /// The text of the fork's last final message, and its seq.
    last_final: Option<(Seq, String)>,
}

/// What the compactions of a log show the harness.
#[derive(Debug, Clone, Copy, Default)]
pub struct Forks {
    /// A compaction is in progress.
    pub open: bool,
    /// Compactions that completed after fork steps.
    pub completed: u32,
}

/// Checks the compactions of `events`, in seq order.
pub fn check(events: &[Event], def: &Definition, zone: &Zone, errors: &mut Vec<String>) -> Forks {
    let mut all: BTreeMap<Seq, Compaction> = BTreeMap::new();
    let mut open: Option<Seq> = None;
    for (i, e) in events.iter().enumerate() {
        if let Some(started) = fork_of(&e.source)
            && !matches!(e.kind, EventKind::ArchiveAdded(_))
        {
            match all.get_mut(&started) {
                None => errors.push(format!(
                    "compaction: event {} has source compaction:{started}, no such compaction",
                    e.seq
                )),
                Some(c) if !c.ends.is_empty() => errors.push(format!(
                    "compaction: fork event {} of compaction {started} is after its end",
                    e.seq
                )),
                Some(c) => {
                    if let Some(text) = final_text(e) {
                        c.last_final = Some((e.seq, text));
                    }
                }
            }
        }
        match &e.kind {
            EventKind::CompactionStarted(s) => {
                if let Some(o) = open {
                    errors.push(format!(
                        "compaction invariant 1: compaction {} starts while {o} is in progress",
                        e.seq
                    ));
                }
                open = Some(e.seq);
                let c = Compaction { started: s.clone(), ends: Vec::new(), last_final: None };
                all.insert(e.seq, c);
            }
            EventKind::CompactionFailed(f) => {
                end(&mut all, &mut open, f.started, e.seq, errors);
            }
            EventKind::CompactionCompleted(c) => {
                end(&mut all, &mut open, c.started, e.seq, errors);
                if let Some(s) = all.get(&c.started) {
                    completed(events, i, s, def, zone, errors);
                }
            }
            EventKind::ArchiveAdded(_) => {
                // Invariant 7: only in the transaction of its `compaction_completed`.
                let next = events[i + 1..]
                    .iter()
                    .find(|n| !matches!(n.kind, EventKind::ArchiveAdded(_)))
                    .map(|n| &n.kind);
                let with = match next {
                    Some(EventKind::CompactionCompleted(c)) => {
                        fork_of(&e.source) == Some(c.started)
                    }
                    _ => false,
                };
                if !with {
                    errors.push(format!(
                        "compaction invariant 7: archive_added {} is not followed by the \
                         compaction_completed of its fork",
                        e.seq
                    ));
                }
            }
            _ => {}
        }
    }
    let completed = events
        .iter()
        .filter(|e| matches!(&e.kind, EventKind::CompactionCompleted(c) if c.fork_steps > 0))
        .count();
    Forks { open: open.is_some(), completed: u32::try_from(completed).unwrap_or(u32::MAX) }
}

/// The end of the compaction that `started` began, at `seq`.
fn end(
    all: &mut BTreeMap<Seq, Compaction>,
    open: &mut Option<Seq>,
    started: Seq,
    seq: Seq,
    errors: &mut Vec<String>,
) {
    match all.get_mut(&started) {
        None => {
            errors.push(format!("compaction: event {seq} ends {started}, no compaction_started"));
        }
        Some(c) => {
            c.ends.push(seq);
            if c.ends.len() > 1 {
                errors.push(format!("compaction: {started} ended {} times", c.ends.len()));
            }
        }
    }
    if *open == Some(started) {
        *open = None;
    }
}

/// A `compaction_completed` at `events[i]`: its new head and its archive items.
fn completed(
    events: &[Event],
    i: usize,
    c: &Compaction,
    def: &Definition,
    zone: &Zone,
    errors: &mut Vec<String>,
) {
    let e = &events[i];
    let EventKind::CompactionCompleted(done) = &e.kind else { return };
    let (started, old_head, new_head) = (done.started, c.started.old_head, done.new_head);
    let mut fail = |what: String| errors.push(format!("compaction {started}: {what}"));
    // The new head: `started`, or the seq before an `inbox_delivered` in the old tail.
    let cut = new_head == started
        || (new_head >= old_head
            && new_head < started
            && events.iter().any(|n| {
                n.seq == new_head.next() && matches!(n.kind, EventKind::InboxDelivered(_))
            }));
    if !cut {
        fail(format!("new_head {new_head} is not started or a cut in {old_head}..{started}"));
    }
    if !events[..i]
        .iter()
        .any(|n| n.seq == done.state_version && matches!(n.kind, EventKind::StateChanged(_)))
    {
        fail(format!("state_version {} is not a state_changed before it", done.state_version));
    }
    // The archive items committed with it, in order, from its final message.
    let added: Vec<&str> = events[..i]
        .iter()
        .rev()
        .map_while(|n| match &n.kind {
            EventKind::ArchiveAdded(a) => Some((n, a)),
            _ => None,
        })
        .filter(|(n, _)| fork_of(&n.source) == Some(started))
        .map(|(_, a)| a.text.as_str())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let want: Vec<String> = match &c.last_final {
        None if done.fork_steps == 0 => Vec::new(), // `run_direct`: no fork.
        None => return fail("completed with no final message of its fork".into()),
        Some((_, text)) => match check_output(text, 0, &def.limits, zone) {
            Ok(out) => out.archive.into_iter().map(|a| a.text).collect(),
            Err(r) => match r.output {
                Some(out) => out.archive.into_iter().map(|a| a.text).collect(),
                None => {
                    return fail(format!("completed from a final message that fails: {}", r.error));
                }
            },
        },
    };
    if added != want {
        fail(format!("archive_added {added:?} with it; its final message has {want:?}"));
    }
}

/// The text of a final message: a model step that ended `Ok` with no tool
/// calls.
fn final_text(e: &Event) -> Option<String> {
    let EventKind::StepCompleted(c) = &e.kind else { return None };
    let StepOutput::Model(r) = &c.output else { return None };
    if c.outcome != Outcome::Ok || !tool_uses(Seq(0), &r.content).is_empty() {
        return None;
    }
    let blocks = r.content.as_array()?;
    let texts: Vec<&str> =
        blocks.iter().filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()).collect();
    Some(texts.join("\n"))
}

#[cfg(test)]
#[path = "compaction_tests.rs"]
mod tests;

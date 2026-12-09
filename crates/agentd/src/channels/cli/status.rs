//! `status` (`agentd/channels/cli.md`, "Status"): read from the log on the
//! socket's own connection, never through the writer.

use std::ops::Bound;

use daffy_core::control::{self, Activity, PausedView, Status, StepView};
use daffy_core::log::payloads::{StepKind, StepOutput};
use daffy_core::log::{Event, EventKind, LogError, Store};
use daffy_core::timefmt::{self, Zone};
use daffy_core::{Seq, Timestamp, inbox};
use rusqlite::OptionalExtension;

use super::control::since;

/// What `status` needs besides the log.
pub(super) struct Context<'a> {
    pub now: Timestamp,
    pub zone: &'a Zone,
    pub timezone: &'a str,
    pub binary: &'a str,
}

/// The status of the agent whose log is `store`.
pub(super) fn read(store: &Store, cx: &Context<'_>) -> Result<Status, LogError> {
    let paused = control::paused(store)?;
    let step = in_flight(store)?;
    let compaction =
        last_of(store, &["compaction_started", "compaction_completed", "compaction_failed"])?
            .filter(|e| matches!(e.kind, EventKind::CompactionStarted(_)))
            .map(|e| e.seq);
    // Paused wins: a paused agent needs the operator, whatever else is open.
    let activity = match (&paused, compaction, &step) {
        (Some(_), _, _) => Activity::Paused,
        (None, Some(_), _) => Activity::Compacting,
        (None, None, Some(_)) => Activity::Step,
        (None, None, None) => Activity::Idle,
    };
    let definition = match last_of(store, &["definition_loaded"])? {
        Some(Event { kind: EventKind::DefinitionLoaded(d), .. }) => Some(d.version),
        _ => None,
    };
    Ok(Status {
        agent: store.agent()?.name,
        paused: paused.map(|p| PausedView {
            by: p.by,
            reason: p.reason.clone(),
            since: since(&p, cx.now, cx.zone),
        }),
        activity,
        step: step.map(|(id, kind, ts)| view(id, &kind, ts, cx)),
        compaction,
        pending_items: u64::try_from(inbox::pending(store)?.len()).unwrap_or(u64::MAX),
        next_timer: inbox::next_fire(store)?.map(|t| timefmt::both(t, cx.now, cx.zone)),
        head: store.head()?,
        last: store.last()?.map_or(Seq(0), |e| e.seq),
        context_tokens: context_tokens(store)?,
        definition,
        binary: cx.binary.to_owned(),
        timezone: cx.timezone.to_owned(),
    })
}

fn view(step_id: Seq, kind: &StepKind, ts: Timestamp, cx: &Context<'_>) -> StepView {
    let (kind, tool) = match kind {
        StepKind::Model => ("model", None),
        StepKind::Tool { name, .. } => ("tool", Some(name.clone())),
    };
    let started = timefmt::both(ts, cx.now, cx.zone);
    StepView { step_id, kind: kind.to_owned(), tool, started }
}

fn seq_of(raw: i64) -> Result<Seq, LogError> {
    u64::try_from(raw)
        .map(Seq)
        .map_err(|_| LogError::Corrupt { detail: format!("negative seq {raw}") })
}

fn event_at(store: &Store, raw: Option<i64>) -> Result<Option<Event>, LogError> {
    let Some(raw) = raw else { return Ok(None) };
    let seq = seq_of(raw)?;
    Ok(store.read((Bound::Included(seq), Bound::Included(seq)))?.pop())
}

/// The last event of one of `kinds`.
fn last_of(store: &Store, kinds: &[&str]) -> Result<Option<Event>, LogError> {
    let list = kinds.iter().map(|k| format!("'{k}'")).collect::<Vec<_>>().join(", ");
    let sql = format!("SELECT MAX(seq) FROM events WHERE kind IN ({list})");
    let raw: Option<i64> = store.db().query_row(&sql, [], |r| r.get(0)).optional()?.flatten();
    event_at(store, raw)
}

/// The newest step with a `step_started` and no `step_completed`.
fn in_flight(store: &Store) -> Result<Option<(Seq, StepKind, Timestamp)>, LogError> {
    let raw: Option<i64> = store
        .db()
        .query_row(
            "SELECT MAX(s.seq) FROM events s WHERE s.kind = 'step_started' AND NOT EXISTS
               (SELECT 1 FROM events c WHERE c.step_id = s.step_id AND c.kind = 'step_completed')",
            [],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    Ok(match event_at(store, raw)? {
        Some(Event { kind: EventKind::StepStarted(s), step_id, seq, ts, .. }) => {
            Some((step_id.unwrap_or(seq), s.kind, ts))
        }
        _ => None,
    })
}

/// The input tokens of the last model response: its whole context.
fn context_tokens(store: &Store) -> Result<u64, LogError> {
    let raw: Option<i64> = store
        .db()
        .query_row(
            "SELECT MAX(seq) FROM events WHERE kind = 'step_completed'
               AND json_extract(payload, '$.output.type') = 'model'",
            [],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    Ok(match event_at(store, raw)? {
        Some(Event { kind: EventKind::StepCompleted(c), .. }) => match c.output {
            StepOutput::Model(r) => {
                let u = r.usage;
                u.input_tokens + u.cache_read_tokens + u.cache_write_tokens
            }
            _ => 0,
        },
        _ => 0,
    })
}

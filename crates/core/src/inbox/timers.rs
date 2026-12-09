//! Timers (`core/inbox.md`, "Timer events"): set, cancel, the items of due
//! timers, and the next fire time. A firing is an `inbox_received` with
//! source `timer`; the `timers` projection moves or closes the row from it.

use std::time::Duration;

use serde_json::json;

use crate::log::payloads::{InboxItem, TimerCancelled, TimerSet};
use crate::log::{EventKind, NewEvent, Source, StepLink, Store};
use crate::timefmt::Zone;
use crate::units::parse_duration;
use crate::{Seq, Timestamp};

use super::tables::{Timer, TimerStatus, pending_timers, timer, timer_of_step};
use super::{InboxError, Result};

const DAY_MS: u128 = 86_400_000;

/// Appends `timer_set` for the step `step_id`. If the step already set a
/// timer, returns it and appends nothing: a rerun makes no second timer.
///
/// # Errors
///
/// Log failures.
pub fn set_timer(store: &mut Store, step_id: Seq, timer: TimerSet) -> crate::log::Result<Seq> {
    store.transaction(|tx| {
        if let Some(seq) = timer_of_step(tx.db(), step_id)? {
            return Ok(seq);
        }
        tx.append(NewEvent::new(EventKind::TimerSet(timer)).step(StepLink::Of(step_id)))
    })
}

/// What [`cancel_timer`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cancel {
    /// Appended `timer_cancelled`.
    Cancelled,
    /// The timer was already fired or cancelled; nothing appended.
    Already(TimerStatus),
}

/// Appends `timer_cancelled` for a pending timer. A timer that is already
/// fired or cancelled appends nothing: a rerun gives the same result.
///
/// # Errors
///
/// [`InboxError::NoTimer`] listing the pending timers; log failures.
pub fn cancel_timer(store: &mut Store, id: Seq, reason: &str) -> Result<Cancel> {
    let out = store.transaction(|tx| {
        let Some(t) = timer(tx.db(), id)? else { return Ok(None) };
        if t.status != TimerStatus::Pending {
            return Ok(Some(Cancel::Already(t.status)));
        }
        let cancelled = TimerCancelled { timer: id, reason: reason.to_owned() };
        tx.append(NewEvent::new(EventKind::TimerCancelled(cancelled)))?;
        Ok(Some(Cancel::Cancelled))
    })?;
    if let Some(c) = out {
        return Ok(c);
    }
    let ids: Vec<String> = pending_timers(store.db())?.iter().map(|t| t.seq.to_string()).collect();
    let pending = if ids.is_empty() { "none".to_owned() } else { ids.join(", ") };
    Err(InboxError::NoTimer { timer: id, pending })
}

/// The earliest pending `fire_at`. The loop sleeps until then.
///
/// # Errors
///
/// SQLite failures.
pub fn next_fire(store: &Store) -> crate::log::Result<Option<Timestamp>> {
    Ok(pending_timers(store.db())?.first().map(|t| t.fire_at))
}

/// The first fire time after `now` of a timer first due at `anchor` that
/// repeats every `repeat`. A whole number of days repeats on the calendar
/// in `zone`, at the local time of `anchor`, so a DST change does not move
/// it; any other value repeats by elapsed time.
#[must_use]
pub fn next_occurrence(
    anchor: Timestamp,
    repeat: Duration,
    now: Timestamp,
    zone: &Zone,
) -> Timestamp {
    let period = repeat.as_millis().max(1);
    let behind = now.saturating_since(anchor).as_millis();
    let k = i64::try_from(behind / period).unwrap_or(i64::MAX);
    if !period.is_multiple_of(DAY_MS) {
        let step = i64::try_from(period).unwrap_or(i64::MAX);
        return Timestamp(
            anchor.as_millis().saturating_add(step.saturating_mul(k.saturating_add(1))),
        );
    }
    let days = i64::try_from(period / DAY_MS).unwrap_or(i64::MAX);
    let at = |k: i64| zone.add_days(anchor, k.saturating_mul(days));
    // The elapsed-time estimate is off by at most one DST shift.
    let mut k = k;
    while k > 0 && at(k - 1) > now {
        k -= 1;
    }
    while at(k) <= now {
        k += 1;
    }
    at(k)
}

/// The `timer` items of every pending timer with `fire_at <= now`, in fire
/// order. `meta` is `{timer, set_at, fire_at, reason}`, plus `next_fire_at`
/// for a repeating timer: the projection moves the row there.
pub(super) fn due(
    store: &Store,
    now: Timestamp,
    zone: &Zone,
) -> crate::log::Result<Vec<InboxItem>> {
    let mut out = Vec::new();
    for t in pending_timers(store.db())?.into_iter().filter(|t| t.fire_at <= now) {
        let Some(set) = store.read(t.seq..=t.seq)?.pop() else { continue };
        let EventKind::TimerSet(original) = &set.kind else { continue };
        let next = repeat_of(&t).map(|r| next_occurrence(original.fire_at, r, now, zone));
        let mut meta = json!({
            "timer": t.seq,
            "set_at": set.ts.as_millis(),
            "fire_at": t.fire_at.as_millis(),
            "reason": t.reason,
        });
        if let Some(next) = next {
            meta["next_fire_at"] = json!(next.as_millis());
        }
        out.push(InboxItem {
            source: Source::new("timer"),
            sender: None,
            sent_at: t.fire_at,
            dedupe_key: format!("timer:{}:{}", t.seq, t.fire_at.as_millis()),
            body: t.reason.clone(),
            meta,
            ambient: false,
        });
    }
    Ok(out)
}

/// The timer's `repeat`, if it has a valid, non-zero one.
fn repeat_of(t: &Timer) -> Option<Duration> {
    t.repeat.as_deref().and_then(|r| parse_duration(r).ok()).filter(|d| !d.is_zero())
}

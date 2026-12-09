//! `pm-nightly` (`spec/agents/pm.md`, "Tests"; M6 done-when 4): the PM
//! agent's own nightly check fires on 7 nights in a row, each on time and
//! with a report, and the operator touches none of its timers.

use std::ops::RangeInclusive;

use super::parse::{Event, clip};
use super::pm::{TURN_KINDS, log, now_ms, reach, reported, turn_of};
use super::{Check, Ctx, Fail};

const HOUR_MS: i64 = 3_600_000;
/// How late a nightly `timer` item may come.
pub const LATE_MS: i64 = 15 * 60_000;
/// One fire to the next of a `repeat = "1d"` timer: it keeps its local
/// time, so the gap is 24 h, or 23 or 25 h across a DST change. A gap in
/// this range is the next local date.
pub const NIGHT_MS: RangeInclusive<i64> = 23 * HOUR_MS..=25 * HOUR_MS;
/// The nights in a row the test wants.
pub const NIGHTS: usize = 7;

/// One `timer` item: its seq and timer, when it was due, how late it came,
/// and whether its turn sent to `operator`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Night {
    pub seq: u64,
    pub timer: u64,
    pub fire_at: i64,
    pub late: i64,
    pub sent: bool,
}

/// Each `timer` item in `items`, with its turn in `steps`.
pub fn nights(items: &[Event], steps: &[Event]) -> Vec<Night> {
    items
        .iter()
        .filter(|e| e.kind == "inbox_received" && e.payload["source"] == "timer")
        .map(|e| {
            let meta = &e.payload["meta"];
            let fire_at = meta["fire_at"].as_i64().unwrap_or(0);
            Night {
                seq: e.seq,
                timer: meta["timer"].as_u64().unwrap_or(0),
                fire_at,
                late: e.ts - fire_at,
                sent: turn_of(steps, e.seq).is_some_and(|t| reported(t, &["operator"]).is_ok()),
            }
        })
        .collect()
}

/// The runs of nights in a row: each night on time and reported, each from
/// the run's timer on the next local date. With them, why the last run
/// before the end broke, if one did.
pub fn runs(nights: &[Night]) -> (Vec<Vec<&Night>>, Option<String>) {
    let (mut runs, mut run, mut broke): (Vec<Vec<&Night>>, Vec<&Night>, _) =
        (Vec::new(), Vec::new(), None);
    for n in nights {
        let bad = if n.late > LATE_MS {
            Some(format!("item {} came {} min late", n.seq, n.late / 60_000))
        } else if !n.sent {
            Some(format!("item {} has no ok send to operator in its turn", n.seq))
        } else {
            None
        };
        let next = run
            .last()
            .map(|p| (p, n.timer == p.timer && NIGHT_MS.contains(&(n.fire_at - p.fire_at))));
        if let Some(why) = &bad {
            broke = Some(why.clone());
        } else if let Some((p, false)) = next {
            broke = Some(format!(
                "item {} (timer {}) fired {} min after item {} (timer {}), not on the next night",
                n.seq,
                n.timer,
                (n.fire_at - p.fire_at) / 60_000,
                p.seq,
                p.timer
            ));
        } else {
            run.push(n);
            continue;
        }
        if !run.is_empty() {
            runs.push(std::mem::take(&mut run));
        }
        if bad.is_none() {
            run.push(n);
        }
    }
    if !run.is_empty() {
        runs.push(run);
    }
    (runs, broke)
}

/// How timer `timer` was made: by a `set_timer` step of the agent, with
/// `repeat = "1d"` (M6 done-when 4).
///
/// # Errors
///
/// Any other way.
pub fn origin(timers: &[Event], steps: &[Event], timer: u64) -> Result<String, String> {
    let set = timers
        .iter()
        .find(|e| e.kind == "timer_set" && e.seq == timer)
        .ok_or_else(|| format!("timer {timer} has no timer_set in the log"))?;
    let step = set
        .step_id
        .ok_or_else(|| format!("timer {timer}'s timer_set belongs to no step of the agent"))?;
    let name = steps
        .iter()
        .find(|e| e.kind == "step_started" && e.seq == step)
        .and_then(|e| e.payload["kind"]["name"].as_str())
        .unwrap_or("no step_started");
    if name != "set_timer" {
        return Err(format!("timer {timer} comes from step {step} ({name}), not a set_timer step"));
    }
    let repeat = set.payload["repeat"].as_str().unwrap_or("none");
    if repeat != "1d" {
        return Err(format!("timer {timer} repeats {repeat}, not 1d"));
    }
    Ok(format!(
        "set_timer step {step}, repeat 1d, reason '{}'",
        clip(set.payload["reason"].as_str().unwrap_or(""), 40)
    ))
}

/// The `timer_set` and `timer_cancelled` events in `seqs` that have an
/// actor other than the agent: a source but `agentd`, or a set with no step.
pub fn operator_timers(timers: &[Event], seqs: RangeInclusive<u64>) -> Vec<String> {
    timers
        .iter()
        .filter(|e| seqs.contains(&e.seq) && (e.kind == "timer_set" || e.kind == "timer_cancelled"))
        .filter(|e| e.source != "agentd" || (e.kind == "timer_set" && e.step_id.is_none()))
        .map(|e| {
            format!("{} {} by {}", e.kind, e.seq, if e.source.is_empty() { "?" } else { &e.source })
        })
        .collect()
}

pub fn nightly(c: &Ctx) -> Check {
    let pm = reach(c)?;
    let now = now_ms(c, pm)?;
    let timers = log(c, pm, 0, "inbox_received,timer_set,timer_cancelled")?;
    let first =
        timers.iter().find(|e| e.kind == "inbox_received" && e.payload["source"] == "timer");
    let Some(first) = first else {
        return Err(Fail::new(format!("{pm} has no timer item"))
            .hint("identity rule 5 sets the nightly check in its first turn (spec/agents/pm.md)"));
    };
    let set_steps = timers.iter().filter(|e| e.kind == "timer_set").filter_map(|e| e.step_id);
    let from = set_steps.chain([first.seq]).min().unwrap_or(first.seq);
    let steps = log(c, pm, from.saturating_sub(1), TURN_KINDS)?;
    let all = nights(&timers, &steps);
    let (runs, broke) = runs(&all);
    let broke = broke.map_or_else(String::new, |b| format!("; the last break: {b}"));
    let Some(run) = runs.iter().rev().find(|r| r.len() >= NIGHTS).or(runs.last()) else {
        return Err(Fail::new(format!("{pm}: no night on time with a report{broke}")));
    };
    let (head, tail) = (run[0], run[run.len() - 1]);
    let made = origin(&timers, &steps, head.timer).map_err(|e| {
        Fail::new(format!("{pm}: {e}"))
            .hint("invariant 2: every timer of the agent comes from its own set_timer step")
    })?;
    let theirs = operator_timers(&timers, head.timer..=tail.seq);
    if !theirs.is_empty() {
        return Err(Fail::new(format!(
            "{pm}: the operator changed its timers: {}",
            theirs.join(", ")
        ))
        .hint("invariant 2: the operator sets no timer for it in M6; the streak starts again"));
    }
    let worst = run.iter().map(|n| n.late).max().unwrap_or(0).max(0) / 60_000;
    let n = run.len();
    if n >= NIGHTS {
        return Ok(format!(
            "{pm}: timer {} ({made}): {n} nights in a row, items {}-{}, each at most {worst} min late with an ok send to operator; no operator timer event",
            head.timer, head.seq, tail.seq
        ));
    }
    let open = all.last() == Some(tail) && now - tail.fire_at <= NIGHT_MS.end() + LATE_MS;
    if open {
        return Err(Fail::skip(format!(
            "{pm}: night {n} of {NIGHTS} in a row (timer {}, {made}){broke}",
            head.timer
        ))
        .hint(format!("run again once {} more night(s) have passed", NIGHTS - n)));
    }
    Err(Fail::new(format!(
        "{pm}: the last run is {n} night(s), not {NIGHTS}{broke}",
    ))
    .hint("a late, missed or unreported night starts the streak again (spec/agents/pm.md, \"Failures\")"))
}

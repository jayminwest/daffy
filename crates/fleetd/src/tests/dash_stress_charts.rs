//! The chart rows of the stress fixture (`fleetd/dashboard-design.md`,
//! "Stress fixture"): the history the charts of a page draw, at its
//! extremes. 39 days in which one day holds 100 times the median; model
//! calls of pm and of twelve more agents, most of the 30 with none; one
//! agent with a name of 44 characters; inbox items of nine source families,
//! one past the eight hues; alerts of 14 codes, most acknowledged after
//! seconds to days; model steps whose request bytes climb. `dash_stress`
//! builds the fleet with them.

use daffy_core::fleet::supervision::alerts;
use daffy_core::log::payloads::{
    AgentPaused, AgentResumed, AgentdStarted, AlertCode, AlertRaised, CompactionCompleted,
    CompactionReason, CompactionStarted, EffectPolicy, InboxDelivered, InboxItem, ModelId,
    ModelInput, Outcome, PauseBy, Response, StepCompleted, StepKind, StepOutput, StepStarted,
    StopReason, Usage,
};
use daffy_core::log::{EventKind, NewEvent, Source, StepLink};
use daffy_core::{Hash, Seq, Timestamp};
use serde_json::json;

use super::dash_stress::MODEL;
use crate::Fleet;

pub(super) const DAY_MS: i64 = 86_400_000;
/// The days of history.
pub(super) const DAYS: i64 = 39;
/// The day, in days before now, of the fleet's first event (an agent
/// added before any history, as on a fleet long at work): `?days=all`
/// spans 44 days, past [`DAYS`].
pub(super) const FIRST: i64 = 43;
/// The day, in days before now, that holds 100 times the median.
const BURST: i64 = 10;
/// The agent with the longest name: an identifier of 44 characters.
pub(super) const LONG: &str = "integration-reviewer-of-the-west-region-pool";
/// The agents with model calls besides pm: `code-1` to `code-12`; the
/// other 16 `code-*` have no step.
const BUSY: usize = 12;

/// `n` per day for days `DAYS` to 1 before now, `burst` on day
/// [`BURST`], and `yesterday` more on day 1: the days, oldest first.
fn per_day(n: usize, burst: usize, yesterday: usize) -> Vec<(i64, usize)> {
    (1..=DAYS)
        .rev()
        .map(|d| match d {
            BURST => (d, burst),
            1 => (d, n + yesterday),
            _ => (d, n),
        })
        .collect()
}

/// The `j`th time of day `d` before `now`: hours apart from day to day,
/// so that arrivals by weekday and hour fill their grid.
fn at(now: i64, d: i64, j: usize, of: usize) -> i64 {
    let j = i64::try_from(j).unwrap_or(0);
    let of = i64::try_from(of.max(1)).unwrap_or(1);
    let spread = if of > 24 {
        j * (DAY_MS - 60_000) / of
    } else {
        ((d * 5 + j * 7) % 24) * 3_600_000 + (j * 13 % 60) * 60_000
    };
    now - d * DAY_MS + spread
}

/// The receipt times of pm's 300 inbox items, oldest first: two a day,
/// 200 on day [`BURST`] (100 times the median), 24 more yesterday.
pub(super) fn inbox_times(now: i64) -> Vec<Timestamp> {
    let mut out: Vec<i64> = per_day(2, 200, 24)
        .into_iter()
        .flat_map(|(d, k)| (0..k).map(move |j| at(now, d, j, k)))
        .collect();
    out.sort_unstable();
    out.into_iter().map(Timestamp).collect()
}

/// A model step of pm's history: its request bytes and how long it ran.
pub(super) struct ModelStep {
    pub bytes: u64,
    pub ms: i64,
}

/// pm's model steps: three a day, the request growing 12 KB a step and
/// starting again every 20 (a compaction).
pub(super) fn model_steps(now: i64) -> Vec<(Timestamp, ModelStep)> {
    let mut out = Vec::new();
    let mut n: u64 = 0;
    for (d, _) in per_day(3, 3, 0) {
        for j in 0..3_i64 {
            let ms = 20_000 + i64::try_from(n % 7).unwrap_or(0) * 9_000;
            let step = ModelStep { bytes: 40_000 + (n % 20) * 12_000, ms };
            out.push((Timestamp(now - d * DAY_MS + (9 + 4 * j) * 3_600_000), step));
            n += 1;
        }
    }
    out
}

/// pm's compactions: one half an hour before each step whose request
/// starts again (every 20th but the first), so that the request-bytes
/// line of each range draws a rule at each (two in the default 14 days,
/// five in all 39).
pub(super) fn compactions(now: i64) -> Vec<Timestamp> {
    model_steps(now)
        .into_iter()
        .enumerate()
        .filter(|(n, _)| *n > 0 && n % 20 == 0)
        .map(|(_, (t, _))| Timestamp(t.as_millis() - 1_800_000))
        .collect()
}

/// pm's harness lanes over the range: paused by the operator 18:00 to
/// 20:00 every sixth day, and an `alert_raised` on days 3, [`BURST`] and 17.
pub(super) fn pm_harness(now: i64) -> Vec<(Timestamp, Item)> {
    let mut out = Vec::new();
    for d in (1..=DAYS).filter(|d| d % 6 == 0) {
        let paused = AgentPaused { by: PauseBy::Operator, reason: format!("review of day {d}") };
        let resumed = AgentResumed { by: PauseBy::Operator };
        let at = |h: i64| Timestamp(now - d * DAY_MS + h * 3_600_000);
        out.push((at(18), Item::Event(Box::new(NewEvent::new(EventKind::AgentPaused(paused))))));
        out.push((at(20), Item::Event(Box::new(NewEvent::new(EventKind::AgentResumed(resumed))))));
    }
    for d in [3, BURST, 17] {
        let a =
            AlertRaised { code: AlertCode::ChannelDown, text: format!("slack down on day {d}") };
        let t = Timestamp(now - d * DAY_MS + 15 * 3_600_000);
        out.push((t, Item::Event(Box::new(NewEvent::new(EventKind::AlertRaised(a))))));
    }
    out
}

/// One of an event: a plain event, a model step that becomes its start
/// and its completion, or a compaction that becomes its
/// `compaction_started` and the `compaction_completed` the function makes
/// from the started seq (its `new_head` is the started's `old_head`).
pub(super) enum Item {
    Event(Box<NewEvent>),
    Model(ModelStep),
    Compaction(fn(Seq) -> CompactionCompleted),
}

/// `items` in the order of their times, a model step as its start and its
/// completion, a compaction as its start and its completion a minute
/// later; `first` is the seq the first one gets. A time is never
/// before the one ahead of it.
pub(super) fn timeline(
    first: u64,
    mut items: Vec<(Timestamp, Item)>,
) -> Vec<(Timestamp, NewEvent)> {
    items.sort_by_key(|(t, _)| t.as_millis());
    let mut out: Vec<(Timestamp, NewEvent)> = Vec::with_capacity(items.len());
    for (t, item) in items {
        let t =
            Timestamp(out.last().map_or(t.as_millis(), |(l, _)| l.as_millis().max(t.as_millis())));
        match item {
            Item::Event(e) => out.push((t, *e)),
            Item::Model(m) => {
                let seq = first + out.len() as u64;
                out.push((t, model_started(m.bytes)));
                out.push((Timestamp(t.as_millis() + m.ms), model_completed(seq, m.ms)));
            }
            Item::Compaction(done) => {
                let done = done(Seq(first + out.len() as u64));
                let started = CompactionStarted {
                    reason: CompactionReason::Threshold,
                    old_head: done.new_head,
                    model: ModelId(MODEL.into()),
                };
                out.push((t, NewEvent::new(EventKind::CompactionStarted(started))));
                let done = NewEvent::new(EventKind::CompactionCompleted(done));
                out.push((Timestamp(t.as_millis() + 60_000), done));
            }
        }
    }
    out
}

fn model_started(bytes: u64) -> NewEvent {
    let input = ModelInput {
        model: ModelId(MODEL.into()),
        reasoning: None,
        request_hash: Hash::of(&bytes.to_be_bytes()),
        bytes,
    };
    let started = StepStarted {
        kind: StepKind::Model,
        input: serde_json::to_value(input).unwrap(),
        policy: EffectPolicy::Rerun,
        attempt: 1,
    };
    NewEvent::new(EventKind::StepStarted(started)).step(StepLink::This)
}

fn model_completed(step: u64, ms: i64) -> NewEvent {
    let response = Response {
        id: format!("msg_{step}"),
        content: json!([{"type": "text", "text": "done"}]),
        stop_reason: StopReason::EndTurn,
        usage: Usage {
            input_tokens: 2311,
            output_tokens: 1204,
            cache_read_tokens: 158_904,
            cache_write_tokens: 2000,
            cost: None,
        },
        upstream: None,
    };
    let done = StepCompleted {
        outcome: Outcome::Ok,
        output: StepOutput::Model(response),
        duration_ms: u64::try_from(ms).unwrap_or(0),
        verified: false,
    };
    NewEvent::new(EventKind::StepCompleted(done)).step(StepLink::Of(Seq(step)))
}

/// The inbox sources of another agent's log: nine families, `webhook` the
/// ninth, which folds into `other` with the smallest.
const SOURCES: [&str; 9] = [
    "cli",
    "timer",
    "slack:C0123456/1742.10",
    "system",
    "tool",
    "dashboard",
    "subsession:1001",
    "subagent:reviewer",
    "webhook:github/daffy/push",
];

/// The log of `code-<k>` (or of [`LONG`]): agentd down for `k` hours on
/// day `k`, model steps on it, and an inbox item of each of the nine
/// source families on days 1 to 9, all delivered (only pm's wait, so the
/// fleet's Inbox page lists what it listed before the charts).
pub(super) fn agent_events(now: i64, k: usize) -> Vec<(Timestamp, NewEvent)> {
    let d = i64::try_from(k % 38 + 1).unwrap_or(1);
    let hours = i64::try_from(k).unwrap_or(1);
    let started = AgentdStarted {
        binary: "agentd 0.4.0 (1a2b3c4d)".into(),
        definition: "v1".into(),
        down_ms: u64::try_from(hours * 3_600_000).unwrap_or(0),
        in_flight: 0,
        poisoned: 0,
    };
    let mut items = vec![(
        Timestamp(now - d * DAY_MS + DAY_MS / 2),
        Item::Event(Box::new(NewEvent::new(EventKind::AgentdStarted(started)))),
    )];
    for j in 0..3_u64 {
        let t = now - d * DAY_MS + DAY_MS / 2 + i64::try_from(j + 1).unwrap_or(1) * 3_600_000;
        items
            .push((Timestamp(t), Item::Model(ModelStep { bytes: 30_000 + 9_000 * j, ms: 50_000 })));
    }
    for (j, day) in (1..=9_i64).enumerate() {
        let source = Source::new(SOURCES[(j + k) % SOURCES.len()]);
        let item = InboxItem {
            source: source.clone(),
            sender: None,
            sent_at: Timestamp(at(now, day, k, 1)),
            dedupe_key: format!("{k}-{day}"),
            body: format!("item of day {day}"),
            meta: json!({}),
            ambient: false,
        };
        let e = NewEvent::new(EventKind::InboxReceived(item.clone())).source(source);
        items.push((item.sent_at, Item::Event(Box::new(e))));
    }
    let mut out = timeline(1, items);
    let received: Vec<Seq> = (1..)
        .zip(&out)
        .filter_map(|(seq, (_, e))| {
            matches!(e.kind, EventKind::InboxReceived(_)).then_some(Seq(seq))
        })
        .collect();
    let last = out.last().map_or(Timestamp(now), |(t, _)| *t);
    let delivered = InboxDelivered { items: received, now: last, more: 0, text: String::new() };
    out.push((last, NewEvent::new(EventKind::InboxDelivered(delivered))));
    out
}

/// The model calls of the chart range in `fleet.db`: pm two steps a day
/// and 200 on day [`BURST`], a failure every 9th call and a refusal every
/// 37th; `code-k` (k to [`BUSY`]) `k` calls on every third day; [`LONG`]
/// 30 calls on days 2 to 5. The other agents have none. pm calls one model,
/// `code-1` three; pm has one more request refused whose body named no
/// model (`model` empty), which is no model's step.
pub(super) fn model_calls(fleet: &Fleet, now: i64) {
    let mut calls: Vec<(String, i64)> = Vec::new();
    for (d, k) in per_day(2, 200, 0) {
        calls.extend((0..k).map(|j| ("pm".to_owned(), at(now, d, j, k))));
    }
    for k in 1..=BUSY {
        let ki = i64::try_from(k).unwrap_or(0);
        for d in (1..=DAYS).filter(|d| (d + ki) % 3 == 0) {
            calls.extend((0..k).map(|j| (format!("code-{k}"), at(now, d, j, k))));
        }
    }
    for d in 2..=5 {
        calls.extend((0..30).map(|j| (LONG.to_owned(), at(now, d, j, 30))));
    }
    fleet
        .write(|db| {
            let mut stmt = db.db().prepare(
                "INSERT INTO model_calls (agent, step_id, started_at, duration_ms, model,
                 request_hash, bytes, status, refused, input_tokens, output_tokens, cache_read,
                 cache_write, cost_micros)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'h', ?6, ?7, ?8, 2311, ?9, 158904, 2000, ?10)",
            )?;
            db.db().execute(
                "INSERT INTO model_calls (agent, step_id, started_at, model, request_hash, bytes,
                 refused) VALUES ('pm', 9999, ?1, '', 'h', 0, 'budget')",
                [now - 2 * DAY_MS],
            )?;
            let code1 = ["anthropic/claude-sonnet-4.5", "openai/gpt-5.1-codex-max", MODEL];
            for (n, (agent, t)) in calls.iter().enumerate() {
                let model = if agent == "code-1" { code1[n % 3] } else { MODEL };
                let n = i64::try_from(n).unwrap_or(0);
                let out = 200 + n * 131 % 4000;
                let refused = (n % 37 == 36).then_some("budget");
                let status = if refused.is_some() {
                    None
                } else if n % 9 == 8 {
                    Some(529)
                } else {
                    Some(200)
                };
                stmt.execute(rusqlite::params![
                    agent,
                    10_000 + n,
                    t,
                    800 + out * 12 + n % 5 * 700,
                    model,
                    60_000 + n * 7919 % 300_000,
                    status,
                    refused,
                    out,
                    20_000 + n * 977 % 900_000,
                ])?;
            }
            Ok(())
        })
        .unwrap();
}

/// Alert codes: 14, more than the 12 rows of ranked bars, one of 40
/// characters.
const CODES: [&str; 14] = [
    "upstream_failed",
    "agent_down",
    "budget_exceeded",
    "replication_lag",
    "disk_low",
    "poisoned",
    "channel_down",
    "hook_failed",
    "notify_failed",
    "definition_rejected",
    "gateway_backend_down",
    "timer_overdue",
    "clock_skew",
    "replication_diverged_from_the_fleet_copy",
];

/// The time from an alert to its ack: seconds to days.
const ACK_MS: [i64; 6] = [30_000, 300_000, 2_700_000, 10_800_000, 72_000_000, 259_200_000];

/// `fleet_events` over the range: the first event on day [`FIRST`]; pm's
/// definition versions one a day, 100 on day [`BURST`] and 28 more
/// yesterday, by four actor families; 40 alerts of [`CODES`], all but the
/// last 6 acknowledged.
pub(super) fn fleet_history(fleet: &Fleet, now: i64) {
    fleet
        .write(|db| {
            db.db().execute(
                "UPDATE fleet_events SET ts = ?1 WHERE seq =
                   (SELECT MIN(seq) FROM fleet_events WHERE kind <> 'definition_saved')",
                [now - FIRST * DAY_MS],
            )?;
            let seqs: Vec<i64> = db
                .db()
                .prepare(
                    "SELECT seq FROM fleet_events WHERE kind = 'definition_saved' AND agent = 'pm'
                     ORDER BY seq",
                )?
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            let times: Vec<i64> = per_day(1, 100, 28)
                .into_iter()
                .flat_map(|(d, k)| (0..k).map(move |j| at(now, d, j, k)))
                .collect();
            let actors = ["operator", "dashboard:op@example.com", "agent:pm", "fleetd"];
            for (v, (seq, t)) in seqs.iter().zip(&times).enumerate() {
                db.db().execute(
                    "UPDATE fleet_events SET ts = ?2, actor = ?3 WHERE seq = ?1",
                    rusqlite::params![seq, t, actors[v % 7 % actors.len()]],
                )?;
                db.db().execute(
                    "UPDATE definition_versions SET saved_at = ?2 WHERE agent = 'pm' AND version = ?1",
                    rusqlite::params![i64::try_from(v + 1).unwrap_or(0), t],
                )?;
            }
            Ok(())
        })
        .unwrap();
    let agents = [Some("pm"), Some("code-1"), Some(LONG), None];
    for i in 0..40_usize {
        let code = CODES[i * 5 % CODES.len()];
        let text = format!(
            "{code}: {}",
            "the gate stops the push and the agent files a seed. ".repeat(1 + i % 4)
        );
        let seq =
            fleet.write(|db| alerts::raise(db, agents[i % agents.len()], code, &text)).unwrap();
        let d = DAYS - i64::try_from(i).unwrap_or(0) * DAYS / 40;
        let t = at(now, d, i, 1);
        fleet
            .write(|db| {
                let seq = i64::try_from(seq.get()).unwrap_or(0);
                db.db().execute(
                    "UPDATE fleet_events SET ts = ?2 WHERE seq = ?1",
                    rusqlite::params![seq, t],
                )?;
                if i < 34 {
                    db.db().execute(
                        "INSERT INTO alert_acks (alert_seq, at, by) VALUES (?1, ?2, 'operator')",
                        rusqlite::params![seq, t + ACK_MS[i % ACK_MS.len()]],
                    )?;
                }
                Ok(())
            })
            .unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The count of each day with any, and their median.
    fn days(times: &[i64]) -> (usize, usize) {
        let mut per: std::collections::BTreeMap<i64, usize> = std::collections::BTreeMap::new();
        for t in times {
            *per.entry(t.div_euclid(DAY_MS)).or_default() += 1;
        }
        let mut counts: Vec<usize> = per.into_values().collect();
        counts.sort_unstable();
        (counts[counts.len() - 1], counts[counts.len() / 2])
    }

    const NOW: i64 = 1_767_225_600_000;

    /// The core chart reads of the stress fleet see the extremes: what a
    /// chart page draws from them is that extreme.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_chart_reads_of_the_stress_fleet_are_extreme() {
        use daffy_core::Clock as _;
        use daffy_core::fleet::dashboard::charts::{self as c, Range};
        let work = tempfile::Builder::new().prefix("daffy-").tempdir_in("/tmp").unwrap();
        let w = super::super::dash_stress::fixture(&work.path().canonicalize().unwrap()).await;
        let (fleet, now) = (w.fleetd.fleet(), w.clock.now());
        let db = fleet.reader().unwrap();
        let db = db.db();
        let all = Range::All.window(now, c::first_event(db).unwrap());
        assert_eq!(all.len(), usize::try_from(FIRST + 1).unwrap(), "{all:?}");
        let mut steps: Vec<u64> = c::model_days(db, Some("pm"), all)
            .unwrap()
            .iter()
            .map(|d| d.steps)
            .filter(|s| *s > 0)
            .collect();
        steps.sort_unstable();
        assert_eq!((steps[steps.len() - 1], steps[steps.len() / 2]), (200, 2), "{steps:?}");
        let inbox = c::fleet_inbox_days(db, fleet.data(), all).unwrap();
        // The nine families of the agents' logs and pm's procedure notice.
        assert_eq!(inbox.series.len(), 10, "{inbox:?}");
        assert_eq!(c::alerts_by_kind(db, all).unwrap().len(), CODES.len());
        assert!(c::ack_times(db, all).unwrap().iter().filter(|b| b.count > 0).count() >= 5);
        assert_eq!(c::steps_by_model(db, "code-1", all).unwrap().len(), 3);
        assert_eq!(c::steps_by_model(db, "pm", all).unwrap().len(), 1);
        let timeline = c::fleet_timeline(db, fleet.data(), all, now).unwrap();
        assert_eq!(timeline.agents.len(), 30);
        assert!(timeline.agents.iter().all(|(_, l)| !l.working.is_empty()));
        assert_eq!(
            c::model_days(db, Some("code-20"), all).unwrap().iter().map(|d| d.steps).sum::<u64>(),
            0
        );
        let pm = rusqlite::Connection::open(daffy_core::replica::file(fleet.data(), "pm")).unwrap();
        assert!(c::request_bytes(&pm, all).unwrap().steps.len() > 20);
        // The Overview's Context and Harness minis: steps, working, paused
        // and alert marks in the default range too.
        let days14 = Range::default().window(now, None);
        let bytes = c::request_bytes(&pm, days14).unwrap();
        assert!(bytes.steps.len() > 20);
        // The Context line's compaction rules, each among the steps.
        let last = bytes.steps.last().unwrap().seq;
        assert_eq!(bytes.compactions.len(), 2, "{:?}", bytes.compactions);
        assert!(bytes.compactions.iter().all(|(s, _)| *s > bytes.steps[0].seq && *s < last));
        assert_eq!(c::request_bytes(&pm, all).unwrap().compactions.len(), 5);
        let lanes = c::lanes(&pm, days14, now).unwrap();
        assert!(!lanes.working.is_empty() && !lanes.paused.is_empty());
        assert!(lanes.marks.iter().any(|m| m.kind == "alert_raised"));
        w.fleetd.stop().await;
    }

    #[test]
    fn the_range_is_39_days_with_one_day_100_times_the_median() {
        let inbox: Vec<i64> = inbox_times(NOW).iter().map(|t| t.as_millis()).collect();
        assert_eq!(inbox.len(), 300);
        assert!(inbox.windows(2).all(|w| w[0] <= w[1]));
        assert_eq!((inbox[0] - NOW).div_euclid(DAY_MS), -DAYS);
        assert!(*inbox.last().unwrap() < NOW);
        assert_eq!(days(&inbox), (200, 2));
        let versions: Vec<i64> = per_day(1, 100, 28)
            .into_iter()
            .flat_map(|(d, k)| (0..k).map(move |j| at(NOW, d, j, k)))
            .collect();
        assert_eq!(versions.len(), 166);
        assert_eq!(days(&versions), (100, 1));
    }

    #[test]
    fn another_agents_log_is_ordered_with_nine_source_families() {
        let events = agent_events(NOW, 9);
        assert!(events.windows(2).all(|w| w[0].0.as_millis() <= w[1].0.as_millis()));
        let families: std::collections::BTreeSet<&str> =
            SOURCES.iter().map(|s| s.split(':').next().unwrap()).collect();
        assert_eq!(families.len(), 9);
        assert_eq!(LONG.len(), 44);
        assert_eq!(CODES.iter().map(|c| c.len()).max(), Some(40));
    }
}

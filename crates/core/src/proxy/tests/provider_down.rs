//! `provider_down` (daffy-9df7da): one outage per upstream whose calls
//! fail in the upstream-down class, one fleet alert per outage, and the
//! recovery that clears both (`fleetd/model-proxy.md`, "Provider down").

use std::time::Duration;

use super::*;
use crate::fleet::Alert;
use crate::fleet::Schema;
use crate::fleet::supervision::acks::AlertAcked;
use crate::proxy::provider_down::{self, PROVIDER_DOWN};

/// `supervision.provider_down_after`, the test's value.
const AFTER: Duration = Duration::from_mins(2);

/// A call of `path` pinned to `pinned`, at `step`, now.
fn call_on(fx: &Fx, path: &str, step: u64, pinned: &str) -> Call {
    Call {
        path: path.into(),
        step_id: step,
        started_at: fx.clock.now(),
        model: "m4".into(),
        pinned: Some(pinned.into()),
        request_hash: Hash::of(path.as_bytes()),
        bytes: 1,
        run: None,
    }
}

/// Starts a call of `path` pinned to `pinned` and ends it with `status`;
/// `error` is a stream `error` event's type. Returns the row's id.
fn ended(
    fx: &mut Fx,
    path: &str,
    step: u64,
    pinned: &str,
    status: Option<u16>,
    error: Option<&str>,
) -> i64 {
    let call = call_on(fx, path, step, pinned);
    let id = calls::start(&mut fx.fleet, &call).unwrap();
    let mut meter = Meter::default();
    if let Some(error) = error {
        let event = format!("data: {{\"type\":\"error\",\"error\":{{\"type\":\"{error}\"}}}}\n\n");
        meter.push(event.as_bytes());
    }
    calls::finish(&mut fx.fleet, id, &End { duration_ms: 1, status, meter }).unwrap();
    id
}

/// As [`ended`], for a call the upstream `served` answered: another
/// upstream than the pin is the upstream-fails class, not a wait.
fn ended_on(fx: &mut Fx, path: &str, step: u64, pinned: &str, served: &str, status: u16) -> i64 {
    let call = call_on(fx, path, step, pinned);
    let id = calls::start(&mut fx.fleet, &call).unwrap();
    let mut meter = Meter::default();
    let msg = format!(r#"{{"type":"message_start","message":{{"provider":"{served}"}}}}"#);
    meter.push(format!("data: {msg}\n\n").as_bytes());
    calls::finish(&mut fx.fleet, id, &End { duration_ms: 1, status: Some(status), meter }).unwrap();
    id
}

/// The `provider_down` alerts, as `(agent, text)`.
fn alerts(fx: &Fx) -> Vec<(Option<String>, String)> {
    fx.fleet
        .events(Seq(0), 1000)
        .unwrap()
        .into_iter()
        .filter_map(|e| {
            let alert = e.payload::<Alert>().unwrap()?;
            (alert.code == PROVIDER_DOWN).then_some((e.agent.clone(), alert.text))
        })
        .collect()
}

/// One look of the outage task.
fn sweep(fx: &mut Fx) -> Vec<Seq> {
    provider_down::sweep(&mut fx.fleet, fx.clock.now(), AFTER).unwrap()
}

#[test]
fn a_failed_call_opens_the_outage_and_one_alert_after_the_wait() {
    let mut fx = fx();
    ended(&mut fx, "pm", 1, "anthropic", Some(529), None);
    assert!(provider_down::is_down(fx.fleet.db(), "anthropic").unwrap());
    assert_eq!(sweep(&mut fx), vec![], "younger than provider_down_after");
    fx.clock.advance(AFTER);
    assert_eq!(sweep(&mut fx).len(), 1);
    let raised = alerts(&fx);
    assert_eq!(raised.len(), 1);
    let (agent, text) = &raised[0];
    assert_eq!(agent, &None, "the fleet's alert, not the agent's");
    assert!(text.contains("upstream anthropic has failed since 2026-01-01T00:00:00Z"), "{text}");
    assert!(text.contains("for 1 agents (pm)"), "{text}");
    assert!(text.contains("Last error: 529"), "{text}");
    assert!(text.contains("The agents wait and go on by themselves."), "{text}");
    // The state holds the alert, so a second look raises nothing again.
    assert_eq!(sweep(&mut fx), vec![]);
    assert_eq!(alerts(&fx).len(), 1);
}

#[test]
fn two_agents_of_one_upstream_raise_one_alert() {
    let mut fx = fx();
    ended(&mut fx, "pm", 1, "anthropic", Some(529), None);
    fx.clock.advance(Duration::from_secs(1));
    ended(&mut fx, "qa", 2, "anthropic", Some(503), None);
    fx.clock.advance(AFTER);
    assert_eq!(sweep(&mut fx).len(), 1);
    let alerts = alerts(&fx);
    assert_eq!(alerts.len(), 1, "one push for one outage, not one per agent");
    let text = &alerts[0].1;
    assert!(text.contains("for 2 agents (pm, qa)"), "{text}");
    assert!(text.contains("Last error: 503"), "{text}");
    let open = provider_down::outages(fx.fleet.db()).unwrap();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].upstream, "anthropic");
    assert_eq!(open[0].agents, ["pm", "qa"]);
    assert_eq!(open[0].alert, Some(Seq(1)), "the provider_down row is the first alert");
    assert_eq!(sweep(&mut fx), vec![]);
}

#[test]
fn a_second_upstream_has_its_own_outage_and_alert() {
    let mut fx = fx();
    ended(&mut fx, "pm", 1, "anthropic", Some(529), None);
    ended(&mut fx, "qa", 2, "google", Some(500), None);
    fx.clock.advance(AFTER);
    assert_eq!(sweep(&mut fx).len(), 2);
    let texts: Vec<String> = alerts(&fx).into_iter().map(|(_, text)| text).collect();
    assert_eq!(texts.len(), 2);
    assert!(texts.iter().any(|t| t.contains("upstream anthropic")), "{texts:?}");
    assert!(texts.iter().any(|t| t.contains("upstream google")), "{texts:?}");
    assert_eq!(provider_down::outages(fx.fleet.db()).unwrap().len(), 2);
}

#[test]
fn an_answer_ends_the_outage_and_acks_it_then_a_later_one_raises_again() {
    let mut fx = fx();
    ended(&mut fx, "pm", 1, "anthropic", Some(529), None);
    fx.clock.advance(AFTER);
    let raised = sweep(&mut fx);
    assert_eq!(raised.len(), 1);
    // A call that answers ends the outage and acks the alert.
    ended(&mut fx, "pm", 2, "anthropic", Some(200), None);
    assert!(!provider_down::is_down(fx.fleet.db(), "anthropic").unwrap());
    let acked: Vec<AlertAcked> = fx
        .fleet
        .events(Seq(0), 1000)
        .unwrap()
        .into_iter()
        .filter_map(|e| e.payload::<AlertAcked>().unwrap())
        .collect();
    assert_eq!(acked.len(), 1);
    assert_eq!(acked[0].alert_seq, raised[0]);
    assert!(acked[0].note.starts_with("answered again at 2026-01-01T00:02:00Z"), "{acked:?}");
    assert!(acked[0].note.contains("after 2m"), "{acked:?}");
    // A later failure is a new outage: a fresh alert, not the old one.
    fx.clock.advance(Duration::from_mins(1));
    ended(&mut fx, "pm", 3, "anthropic", Some(529), None);
    fx.clock.advance(AFTER);
    assert_eq!(sweep(&mut fx).len(), 1);
    assert_eq!(alerts(&fx).len(), 2);
}

#[test]
fn a_broken_stream_changes_nothing_and_a_stream_error_opens_the_outage() {
    let mut fx = fx();
    // No status and no error event: the stream broke, which says nothing
    // about the upstream.
    ended(&mut fx, "pm", 1, "anthropic", None, None);
    assert!(!provider_down::is_down(fx.fleet.db(), "anthropic").unwrap());
    // A 200 whose stream carries an `error` event is upstream down (O26).
    ended(&mut fx, "pm", 2, "anthropic", Some(200), Some("overloaded_error"));
    assert!(provider_down::is_down(fx.fleet.db(), "anthropic").unwrap());
    fx.clock.advance(AFTER);
    assert_eq!(sweep(&mut fx).len(), 1);
    let alerts = alerts(&fx);
    let text = &alerts[0].1;
    assert!(text.contains("Last error: 200 overloaded_error"), "{text}");
    // An answer that waiting does not fix (400) still says the upstream is up.
    ended(&mut fx, "pm", 3, "anthropic", Some(400), None);
    assert!(!provider_down::is_down(fx.fleet.db(), "anthropic").unwrap());
}

#[test]
fn a_call_with_no_pin_tracks_no_outage() {
    let mut fx = fx();
    let call = Call {
        path: "pm".into(),
        step_id: 1,
        started_at: fx.clock.now(),
        model: "m4".into(),
        pinned: None,
        request_hash: Hash::of(b"x"),
        bytes: 1,
        run: None,
    };
    let id = calls::start(&mut fx.fleet, &call).unwrap();
    calls::finish(
        &mut fx.fleet,
        id,
        &End { duration_ms: 1, status: Some(529), meter: Meter::default() },
    )
    .unwrap();
    assert_eq!(provider_down::outages(fx.fleet.db()).unwrap(), vec![]);
}

#[test]
fn an_existing_db_gains_the_column_and_the_outage_table() {
    let dir = tempfile::tempdir().unwrap();
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
    let mut fleet = FleetDb::open(&dir.path().join("fleet.db"), clock).unwrap();
    // The proxy's schema as fleetd shipped it before this migration.
    let before = Schema { feature: SCHEMA.feature, migrations: &SCHEMA.migrations[..3] };
    fleet.migrate(&[BASE, before]).unwrap();
    fleet
        .db()
        .execute(
            "INSERT INTO model_calls (agent, step_id, started_at, model, request_hash, bytes)
             VALUES ('pm', 1, 1, 'm4', 'h', 1)",
            [],
        )
        .unwrap();
    // A newer fleetd applies migration 4 to the same file.
    fleet.migrate(&[BASE, SCHEMA]).unwrap();
    let applied: i64 = fleet
        .db()
        .query_row("SELECT applied FROM fleet_schema WHERE feature = 'proxy'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(applied, 4);
    let pinned: Option<String> = fleet
        .db()
        .query_row("SELECT pinned FROM model_calls WHERE id = 1", [], |r| r.get(0))
        .unwrap();
    assert_eq!(pinned, None, "the old row has no pin");
    fleet
        .db()
        .execute(
            "INSERT INTO provider_down (upstream, since, alert_seq) VALUES ('anthropic', 1, NULL)",
            [],
        )
        .unwrap();
}

#[test]
fn the_wait_names_the_pinned_upstream_and_its_tries_until_a_call_answers() {
    let mut fx = fx();
    assert_eq!(provider_down::waiting(fx.fleet.db(), "pm").unwrap(), None, "no calls yet");
    let first = fx.clock.now();
    ended(&mut fx, "pm", 1, "anthropic", Some(529), None);
    let w = provider_down::waiting(fx.fleet.db(), "pm").unwrap().unwrap();
    assert_eq!((w.upstream.as_str(), w.since, w.tries), ("anthropic", first, 1));
    fx.clock.advance(Duration::from_secs(30));
    ended(&mut fx, "pm", 1, "anthropic", Some(503), None);
    let w = provider_down::waiting(fx.fleet.db(), "pm").unwrap().unwrap();
    assert_eq!((w.since, w.tries), (first, 2), "the outage's start, and both tries");
    // Another upstream than the pin, or a stream that broke: not a wait.
    ended_on(&mut fx, "pm", 1, "anthropic", "openrouter", 529);
    assert_eq!(provider_down::waiting(fx.fleet.db(), "pm").unwrap(), None);
    ended(&mut fx, "pm", 1, "anthropic", None, None);
    assert_eq!(provider_down::waiting(fx.fleet.db(), "pm").unwrap(), None);
    // An answer ends the outage, and the wait with it.
    ended(&mut fx, "pm", 1, "anthropic", Some(200), None);
    assert_eq!(provider_down::waiting(fx.fleet.db(), "pm").unwrap(), None);
    assert!(!provider_down::is_down(fx.fleet.db(), "anthropic").unwrap());
}

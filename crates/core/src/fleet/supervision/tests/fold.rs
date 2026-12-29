//! One fleet alert for an integration outage (daffy-3666cd): while
//! `exe_api_down` or `fleet_silent` is open, an agent's `agent_down`,
//! `replication_lag` and `channel_down` are recorded but not pushed, and
//! every other alert still is. Once the fleet alert is acked they push
//! again.

use std::time::Duration;

use super::{Fx, fx};
use crate::Clock;
use crate::Seq;
use crate::fleet::Actor;
use crate::fleet::supervision::acks;
use crate::fleet::supervision::alerts::{self, Batch, State};
use crate::fleet::supervision::status;

/// `supervision.alert_quiet`'s default.
const QUIET: Duration = Duration::from_mins(10);

fn batch(f: &Fx) -> Option<Batch> {
    alerts::batch(f.db.db(), QUIET, f.clock.now()).unwrap()
}

/// Raises `code` about `agent` alone and handles it: the title of the push
/// it went out in, if any.
fn push_one(f: &mut Fx, agent: Option<&str>, code: &str) -> Option<String> {
    alerts::raise(&mut f.db, agent, code, "text").unwrap();
    let b = batch(f)?;
    let title = b.push.as_ref().map(alerts::Due::title);
    alerts::done_batch(&mut f.db, &b).unwrap();
    title
}

/// The audit's group A: one `exe_api_down`, and an `agent_down`, a
/// `replication_lag` and a `channel_down` per agent, raised in one window.
#[test]
fn one_outage_is_one_push() {
    let mut f = fx(&["pm", "ci"]);
    let fleet = alerts::raise(&mut f.db, None, "exe_api_down", "outage").unwrap();
    let rows = [
        (Some("pm"), "agent_down"),
        (Some("ci"), "agent_down"),
        (Some("pm"), "replication_lag"),
        (Some("ci"), "channel_down"),
    ];
    for (agent, code) in rows {
        alerts::raise(&mut f.db, agent, code, "t").unwrap();
    }
    let b = batch(&f).unwrap();
    assert!(!b.summary, "one live push, not a backlog summary");
    assert_eq!(b.push.as_ref().map(|d| d.seq), Some(fleet));
    alerts::done_batch(&mut f.db, &b).unwrap();
    let sent = alerts::deliveries(f.db.db(), Seq(0)).unwrap();
    assert_eq!(sent[&fleet].state, State::Pushed);
    assert_eq!(sent.values().filter(|d| d.state == State::Quiet).count(), 4);
}

#[test]
fn an_open_exe_api_down_folds_its_agents_own_but_no_other_alert() {
    let mut f = fx(&["pm", "ci"]);
    let fleet = push_one(&mut f, None, "exe_api_down");
    assert_eq!(fleet.as_deref(), Some("daffy fleet: exe_api_down"));
    let down = alerts::raise(&mut f.db, Some("pm"), "agent_down", "down").unwrap();
    let lag = alerts::raise(&mut f.db, Some("pm"), "replication_lag", "lag").unwrap();
    let channel = alerts::raise(&mut f.db, Some("ci"), "channel_down", "down").unwrap();
    let budget = alerts::raise(&mut f.db, Some("ci"), "budget", "over").unwrap();
    let b = batch(&f).unwrap();
    assert!(!b.summary, "one live row");
    assert_eq!(b.push.as_ref().map(|d| d.seq), Some(budget), "the budget still pushes");
    assert_eq!(b.rows.len(), 4);
    alerts::done_batch(&mut f.db, &b).unwrap();
    let sent = alerts::deliveries(f.db.db(), Seq(0)).unwrap();
    for seq in [down, lag, channel] {
        assert_eq!(sent[&seq].state, State::Quiet, "{seq:?}");
    }
    assert_eq!(sent[&budget].state, State::Pushed);
    // The folded rows stay open: `daffy fleet alerts --open` and the
    // dashboard show them under the fleet alert.
    let open: Vec<String> =
        acks::open(f.db.db(), None).unwrap().into_iter().map(|o| o.alert.code).collect();
    for code in ["exe_api_down", "agent_down", "replication_lag", "channel_down", "budget"] {
        assert!(open.iter().any(|c| c == code), "{code}: {open:?}");
    }
}

#[test]
fn an_open_fleet_silent_alert_folds_them_too() {
    let mut f = fx(&["pm", "ci"]);
    let title = push_one(&mut f, None, "fleet_silent");
    assert_eq!(title.as_deref(), Some("daffy fleet: fleet_silent"));
    let down = alerts::raise(&mut f.db, Some("pm"), "agent_down", "down").unwrap();
    let b = batch(&f).unwrap();
    assert!(b.push.is_none(), "folded under the fleet alert");
    alerts::done_batch(&mut f.db, &b).unwrap();
    assert_eq!(alerts::deliveries(f.db.db(), Seq(0)).unwrap()[&down].state, State::Quiet);
}

#[test]
fn after_the_fleet_alert_is_acked_the_agents_own_push_again() {
    let mut f = fx(&["pm"]);
    let fleet = alerts::raise(&mut f.db, None, "exe_api_down", "outage").unwrap();
    let b = batch(&f).unwrap();
    alerts::done_batch(&mut f.db, &b).unwrap();
    let folded = alerts::raise(&mut f.db, Some("pm"), "agent_down", "down").unwrap();
    let b = batch(&f).unwrap();
    assert!(b.push.is_none(), "folded while the fleet alert is open");
    alerts::done_batch(&mut f.db, &b).unwrap();
    acks::ack(&mut f.db, &[fleet], &Actor::Operator, "handled").unwrap();
    for code in ["agent_down", "replication_lag", "channel_down"] {
        let seq = alerts::raise(&mut f.db, Some("pm"), code, "again").unwrap();
        let b = batch(&f).unwrap();
        let push = b.push.as_ref().unwrap();
        assert_eq!((push.seq, push.title()), (seq, format!("daffy pm: {code}")));
        assert!(!b.summary);
        alerts::done_batch(&mut f.db, &b).unwrap();
    }
    let sent = alerts::deliveries(f.db.db(), Seq(0)).unwrap();
    assert_eq!(sent[&folded].state, State::Quiet, "the row of the outage stays folded");
}

#[test]
fn one_agents_agent_down_with_no_fleet_alert_pushes_as_usual() {
    let mut f = fx(&["pm"]);
    let seq = alerts::raise(&mut f.db, Some("pm"), "agent_down", "agent pm is down").unwrap();
    let b = batch(&f).unwrap();
    assert!(!b.summary);
    let push = b.push.as_ref().unwrap();
    assert_eq!((push.seq, push.title()), (seq, "daffy pm: agent_down".to_owned()));
}

#[test]
fn the_fleet_silent_text_names_every_agent_and_the_integration() {
    let text = status::fleet_silent(&["a", "b"]);
    assert!(text.contains("(a, b)"), "{text}");
    assert!(text.contains("exe.dev integrations"), "{text}");
    assert!(text.contains("agentd may be fine"), "{text}");
}

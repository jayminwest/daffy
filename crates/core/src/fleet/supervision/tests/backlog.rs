//! The pusher's rows (`fleetd/supervision.md`, "Alerts to the operator";
//! daffy-fd3dbb, daffy-21a89e): an acked row is never pushed, a stale row
//! and a backlog go out as one summary push, and the cursor's lag counts the
//! rows past it.

use std::time::Duration;

use super::{Fx, fx};
use crate::Clock;
use crate::Seq;
use crate::fleet::Actor;
use crate::fleet::supervision::acks;
use crate::fleet::supervision::alerts::{self, Batch, State};

/// `supervision.alert_quiet`'s default.
const QUIET: Duration = Duration::from_mins(10);

fn batch(f: &Fx) -> Option<Batch> {
    alerts::batch(f.db.db(), QUIET, f.clock.now()).unwrap()
}

#[test]
fn an_acked_alert_is_not_pushed_and_the_cursor_moves_past_it() {
    let mut f = fx(&["pm"]);
    let acked = alerts::raise(&mut f.db, Some("pm"), "budget", "first").unwrap();
    let live = alerts::raise(&mut f.db, Some("pm"), "disk_low", "second").unwrap();
    assert_eq!(acks::ack(&mut f.db, &[acked], &Actor::Operator, "handled").unwrap(), [acked]);
    let b = batch(&f).unwrap();
    assert!(!b.summary, "one live row is not a summary");
    assert_eq!(b.push.as_ref().map(|d| d.seq), Some(live));
    assert_eq!(b.rows.iter().map(|d| d.seq).collect::<Vec<_>>(), [acked, live]);
    assert!(b.rows[0].acked && !b.rows[0].push);
    assert!(!b.rows[1].acked && b.rows[1].push);
    alerts::done_batch(&mut f.db, &b).unwrap();
    let sent = alerts::deliveries(f.db.db(), Seq(0)).unwrap();
    assert_eq!(sent[&acked].state, State::Acked);
    assert_eq!(sent[&live].state, State::Pushed);
    assert_eq!(alerts::cursor(f.db.db()).unwrap().lag, 0);
    assert!(batch(&f).is_none(), "the cursor is past both rows");
}

#[test]
fn a_backlog_of_acked_rows_moves_the_cursor_without_a_push() {
    let mut f = fx(&["pm"]);
    let seqs: Vec<Seq> = ["a", "b", "c"]
        .iter()
        .map(|code| alerts::raise(&mut f.db, Some("pm"), code, "t").unwrap())
        .collect();
    acks::ack(&mut f.db, &seqs, &Actor::Operator, "").unwrap();
    let b = batch(&f).unwrap();
    assert!(b.push.is_none(), "nothing to push");
    assert_eq!(b.rows.len(), 3);
    alerts::done_batch(&mut f.db, &b).unwrap();
    let sent = alerts::deliveries(f.db.db(), Seq(0)).unwrap();
    assert!(seqs.iter().all(|seq| sent[seq].state == State::Acked));
    let cursor = alerts::cursor(f.db.db()).unwrap();
    assert_eq!((cursor.seq, cursor.lag), (*seqs.last().unwrap(), 0));
    assert!(batch(&f).is_none());
}

#[test]
fn a_stale_row_is_late_and_goes_out_as_one_summary() {
    let mut f = fx(&["pm"]);
    let one = alerts::raise(&mut f.db, Some("pm"), "agent_down", "down").unwrap();
    f.clock.advance(alerts::STALE + Duration::from_secs(60));
    let b = batch(&f).unwrap();
    assert!(b.summary);
    let push = b.push.as_ref().unwrap();
    assert_eq!(push.title(), "daffy fleet: backlog");
    let body = push.body();
    assert!(body.starts_with("1 alert while fleetd was not pushing"), "{body}");
    assert!(body.contains("pm agent_down"), "{body}");
    assert!(body.contains("(oldest 16m ago)"), "{body}");
    assert!(body.contains("Read it with daffy fleet alerts"), "{body}");
    assert!(b.rows[0].late && !b.rows[0].acked);
    alerts::done_batch(&mut f.db, &b).unwrap();
    let sent = alerts::deliveries(f.db.db(), Seq(0)).unwrap();
    assert_eq!((sent[&one].state, sent[&one].tries), (State::Late, 1));
    assert_eq!(alerts::cursor(f.db.db()).unwrap().lag, 0);
}

#[test]
fn a_backlog_is_one_summary_push_and_every_row_is_late() {
    let mut f = fx(&["pm"]);
    // Codes a fleet outage alert would not fold under itself (daffy-3666cd).
    let one = alerts::raise(&mut f.db, Some("pm"), "budget", "1").unwrap();
    let two = alerts::raise(&mut f.db, Some("pm"), "budget", "2").unwrap();
    let three = alerts::raise(&mut f.db, None, "disk_low", "3").unwrap();
    let b = batch(&f).unwrap();
    assert!(b.summary, "two rows or more are a summary, stale or not");
    let body = b.push.as_ref().unwrap().body();
    assert!(body.starts_with("3 alerts while fleetd was not pushing"), "{body}");
    assert!(body.contains("pm budget x2"), "{body}");
    assert!(body.contains("fleet disk_low"), "{body}");
    assert!(body.contains("Read them with daffy fleet alerts"), "{body}");
    alerts::done_batch(&mut f.db, &b).unwrap();
    let sent = alerts::deliveries(f.db.db(), Seq(0)).unwrap();
    for seq in [one, two, three] {
        assert_eq!((sent[&seq].state, sent[&seq].tries), (State::Late, 1), "{seq:?}");
    }
    assert!(batch(&f).is_none(), "the cursor is past the whole backlog");
}

#[test]
fn a_summary_drains_at_most_summary_max_rows() {
    let mut f = fx(&["pm"]);
    for i in 0..alerts::SUMMARY_MAX + 2 {
        alerts::raise(&mut f.db, Some("pm"), &format!("code_{i}"), "t").unwrap();
    }
    let b = batch(&f).unwrap();
    assert_eq!(b.rows.len(), alerts::SUMMARY_MAX, "one summary drains this many rows");
    assert!(b.summary);
    let body = b.push.as_ref().unwrap().body();
    let lead = format!("{} alerts while fleetd was not pushing", alerts::SUMMARY_MAX);
    assert!(body.starts_with(&lead), "{body}");
    assert!(body.contains("and 188 more"), "{body}");
    alerts::done_batch(&mut f.db, &b).unwrap();
    assert_eq!(alerts::cursor(f.db.db()).unwrap().lag, 2, "the rest wait for the next summary");
    let b = batch(&f).unwrap();
    assert_eq!(b.rows.len(), 2);
    assert!(b.summary);
    alerts::done_batch(&mut f.db, &b).unwrap();
    assert_eq!(alerts::cursor(f.db.db()).unwrap().lag, 0);
    assert!(batch(&f).is_none());
}

#[test]
fn a_row_after_a_summary_within_alert_quiet_is_quiet() {
    let mut f = fx(&["pm"]);
    let one = alerts::raise(&mut f.db, Some("pm"), "budget", "a").unwrap();
    let two = alerts::raise(&mut f.db, Some("pm"), "disk_low", "b").unwrap();
    let b = batch(&f).unwrap();
    assert!(b.summary);
    alerts::done_batch(&mut f.db, &b).unwrap();
    let again = alerts::raise(&mut f.db, Some("pm"), "budget", "c").unwrap();
    let b = batch(&f).unwrap();
    assert!(b.push.is_none(), "the summary armed alert_quiet for its codes");
    assert!(!b.summary);
    assert_eq!(b.rows.iter().map(|d| d.seq).collect::<Vec<_>>(), [again]);
    alerts::done_batch(&mut f.db, &b).unwrap();
    let sent = alerts::deliveries(f.db.db(), Seq(0)).unwrap();
    assert_eq!((sent[&one].state, sent[&two].state), (State::Late, State::Late));
    assert_eq!(sent[&again].state, State::Quiet);
}

#[test]
fn one_fresh_row_is_pushed_as_it_is() {
    let mut f = fx(&["pm"]);
    let one = alerts::raise(&mut f.db, Some("pm"), "budget", "b").unwrap();
    let b = batch(&f).unwrap();
    assert!(!b.summary);
    let push = b.push.as_ref().unwrap();
    assert_eq!(push.seq, one);
    assert_eq!(push.title(), "daffy pm: budget");
    assert_eq!(push.body(), "b");
    assert!(!push.late && !push.acked);
    assert_eq!(b.rows.len(), 1);
}

#[test]
fn a_quiet_row_is_handled_without_a_push_or_a_summary() {
    let mut f = fx(&["pm"]);
    let first = alerts::raise(&mut f.db, Some("pm"), "budget", "a").unwrap();
    let b = batch(&f).unwrap();
    alerts::done_batch(&mut f.db, &b).unwrap();
    let quiet = alerts::raise(&mut f.db, Some("pm"), "budget", "b").unwrap();
    let b = batch(&f).unwrap();
    assert!(b.push.is_none(), "the same code within alert_quiet is not pushed");
    assert!(!b.summary);
    assert_eq!(b.rows[0].seq, quiet);
    alerts::done_batch(&mut f.db, &b).unwrap();
    let sent = alerts::deliveries(f.db.db(), Seq(0)).unwrap();
    assert_eq!((sent[&first].state, sent[&quiet].state), (State::Pushed, State::Quiet));
}

#[test]
fn a_refused_summary_is_rejected_row_by_row_and_the_cursor_moves_on() {
    let mut f = fx(&["pm"]);
    let one = alerts::raise(&mut f.db, Some("pm"), "budget", "a").unwrap();
    let two = alerts::raise(&mut f.db, Some("pm"), "disk_low", "b").unwrap();
    let b = batch(&f).unwrap();
    assert!(b.summary);
    alerts::rejected_batch(&mut f.db, &b, "notify answered 400: no").unwrap();
    let sent = alerts::deliveries(f.db.db(), Seq(0)).unwrap();
    for seq in [one, two] {
        assert_eq!(sent[&seq].state, State::Rejected, "{seq:?}");
    }
    assert_eq!(alerts::cursor(f.db.db()).unwrap(), alerts::Cursor { seq: two, lag: 0 });
}

#[test]
fn a_refused_push_keeps_an_acked_row_acked() {
    let mut f = fx(&["pm"]);
    let acked = alerts::raise(&mut f.db, Some("pm"), "budget", "a").unwrap();
    let live = alerts::raise(&mut f.db, Some("pm"), "disk_low", "b").unwrap();
    acks::ack(&mut f.db, &[acked], &Actor::Operator, "").unwrap();
    let b = batch(&f).unwrap();
    assert!(!b.summary, "one live row is not a summary");
    assert_eq!(b.push.as_ref().map(|d| d.seq), Some(live));
    alerts::rejected_batch(&mut f.db, &b, "notify answered 400: no").unwrap();
    let sent = alerts::deliveries(f.db.db(), Seq(0)).unwrap();
    assert_eq!((sent[&acked].state, sent[&acked].tries), (State::Acked, 0));
    assert_eq!((sent[&live].state, sent[&live].tries), (State::Rejected, 1));
    assert_eq!(alerts::cursor(f.db.db()).unwrap(), alerts::Cursor { seq: live, lag: 0 });
}

#[test]
fn a_summary_body_stays_within_the_push_limit() {
    let mut f = fx(&["pm"]);
    for i in 0..30 {
        alerts::raise(&mut f.db, Some("pm"), &format!("code_{i}"), "t").unwrap();
    }
    let b = batch(&f).unwrap();
    let body = b.push.as_ref().unwrap().body();
    assert!(body.len() <= alerts::BODY_MAX, "{}", body.len());
    assert!(body.contains("and 18 more"), "{body}");
}

#[test]
fn the_cursor_lag_counts_the_rows_past_it() {
    let mut f = fx(&["pm"]);
    assert_eq!(alerts::cursor(f.db.db()).unwrap(), alerts::Cursor { seq: Seq(0), lag: 0 });
    alerts::raise(&mut f.db, Some("pm"), "budget", "a").unwrap();
    let two = alerts::raise(&mut f.db, None, "disk_low", "b").unwrap();
    assert_eq!(alerts::cursor(f.db.db()).unwrap(), alerts::Cursor { seq: Seq(0), lag: 2 });
    let b = batch(&f).unwrap();
    alerts::done_batch(&mut f.db, &b).unwrap();
    assert_eq!(alerts::cursor(f.db.db()).unwrap(), alerts::Cursor { seq: two, lag: 0 });
}

//! The pusher's backlog (`fleetd/supervision.md`, "Alerts to the
//! operator"; daffy-fd3dbb, daffy-21a89e): an acked row is never pushed, a
//! stale row and a backlog go out as one summary push, the cursor's lag is
//! in `fleet_status`, and a read or a record that keeps failing says so
//! instead of stalling silently.

use std::sync::Arc;
use std::time::Duration;

use daffy_core::Clock;
use daffy_core::fleet::FleetDb;
use daffy_core::fleet::supervision::alerts;
use serde_json::{Value, json};

use super::{World, until};

/// Raises each `(agent, code)` in `fleet.db` with fleetd stopped, then moves
/// the clock `age` forward and starts fleetd again: the pusher finds them
/// `age` old.
async fn backlog(w: &mut World, age: Duration, rows: &[(Option<&str>, &str)]) {
    w.fleetd.take().unwrap().stop().await;
    let clock: Arc<dyn Clock> = w.clock.clone();
    let mut db = FleetDb::open(&w.dir.path().join(daffy_core::fleet::DB), clock).unwrap();
    for &(agent, code) in rows {
        alerts::raise(&mut db, agent, code, &format!("{code} text")).unwrap();
    }
    drop(db);
    w.clock.advance(age);
    w.start().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_acked_alert_is_not_pushed_and_the_cursor_moves_past_it() {
    let w = World::new().await;
    w.def("pm").await;
    *w.notify.down.lock().unwrap() = true;
    let fleet = w.fleetd().fleet().clone();
    let seq = fleet.write(|db| alerts::raise(db, Some("pm"), "budget", "over")).unwrap().get();
    let state = async || w.alerts().await[0]["delivery"]["state"].clone();
    until("the failed push", async || state().await == json!("failed")).await;
    let acked = w.op(json!({"op": "fleet_ack", "seqs": [seq]})).await;
    assert_eq!(acked["changed"], true, "{acked}");
    *w.notify.down.lock().unwrap() = false;
    until("the ack recorded", async || state().await == json!("acked")).await;
    assert_eq!(w.pushes(), Vec::<String>::new(), "an acked alert is never pushed");
    assert_eq!(w.op(json!({"op": "fleet_status"})).await["alert_cursor"]["lag"], 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stale_alert_goes_out_in_one_summary_not_as_a_live_push() {
    let mut w = World::new().await;
    w.def("pm").await;
    backlog(&mut w, Duration::from_mins(16), &[(Some("pm"), "agent_down")]).await;
    until("one push", async || w.pushes().len() == 1).await;
    let push = &w.pushes()[0];
    assert!(push.starts_with("daffy fleet: backlog\n"), "{push}");
    assert!(push.contains("1 alert while fleetd was not pushing"), "{push}");
    assert!(push.contains("pm agent_down"), "{push}");
    assert!(push.contains("(oldest 16m ago)"), "{push}");
    // The fake notify answers after its lag: the delivery is recorded after
    // that answer, not when the push arrives.
    until("its late delivery", async || {
        w.alerts().await.iter().all(|a| a["delivery"]["state"] == "late")
    })
    .await;
    assert_eq!(w.op(json!({"op": "fleet_status"})).await["alert_cursor"]["lag"], 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_backlog_drains_as_one_summary_push() {
    let mut w = World::new().await;
    w.def("pm").await;
    // Codes a fleet outage alert would not fold under itself (daffy-3666cd).
    let rows = [(Some("pm"), "budget"), (Some("pm"), "budget"), (None, "disk_low")];
    backlog(&mut w, Duration::from_mins(20), &rows).await;
    until("one push", async || w.pushes().len() == 1).await;
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(w.pushes().len(), 1, "{:?}", w.pushes());
    let push = &w.pushes()[0];
    assert!(push.starts_with("daffy fleet: backlog\n"), "{push}");
    assert!(push.contains("3 alerts while fleetd was not pushing"), "{push}");
    assert!(push.contains("pm budget x2"), "{push}");
    assert!(push.contains("fleet disk_low"), "{push}");
    let states: Vec<Value> =
        w.alerts().await.iter().map(|a| a["delivery"]["state"].clone()).collect();
    assert_eq!(states, [json!("late"), json!("late"), json!("late")]);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_alert_cursor_lag_shows_in_fleet_status() {
    let w = World::new().await;
    w.def("pm").await;
    *w.notify.down.lock().unwrap() = true;
    let fleet = w.fleetd().fleet().clone();
    for code in ["budget", "disk_low", "paused"] {
        fleet.write(|db| alerts::raise(db, Some("pm"), code, "t")).unwrap();
    }
    let lag = async || w.op(json!({"op": "fleet_status"})).await["alert_cursor"]["lag"].clone();
    until("a failed delivery", async || {
        w.alerts().await.iter().any(|a| a["delivery"]["state"] == "failed")
    })
    .await;
    assert_eq!(lag().await, json!(3), "the three rows are past the cursor");
    *w.notify.down.lock().unwrap() = false;
    until("drained", async || lag().await == json!(0)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pusher_that_cannot_read_raises_one_alert_and_keeps_trying() {
    let w = World::new().await;
    w.def("pm").await;
    let fleet = w.fleetd().fleet().clone();
    fleet.write(|db| Ok(db.db().execute_batch("DROP TABLE alert_cursor")?)).unwrap();
    until("the stall alert", async || {
        w.alerts().await.iter().any(|a| a["code"] == "alert_push_stalled")
    })
    .await;
    let stall = w.alerts().await.into_iter().find(|a| a["code"] == "alert_push_stalled").unwrap();
    assert!(stall["text"].as_str().unwrap().contains("cannot read the alert rows"), "{stall}");
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let rows = w.alerts().await.iter().filter(|a| a["code"] == "alert_push_stalled").count();
    assert_eq!(rows, 1, "one row per alert_quiet, not one per tick");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_record_that_keeps_failing_is_alerted_and_tried_again() {
    let w = World::new().await;
    w.def("pm").await;
    let fleet = w.fleetd().fleet().clone();
    let sql = |q: &'static str| {
        fleet.write(|db| Ok(db.db().execute_batch(q)?)).unwrap();
    };
    sql("CREATE TRIGGER refuse BEFORE UPDATE ON alert_cursor
         BEGIN SELECT RAISE(ABORT, 'refused'); END");
    fleet.write(|db| alerts::raise(db, Some("pm"), "budget", "t")).unwrap();
    until("the push", async || w.pushes().len() == 1).await;
    until("the stall alert", async || {
        w.alerts().await.iter().any(|a| a["code"] == "alert_push_stalled")
    })
    .await;
    let stall = w.alerts().await.into_iter().find(|a| a["code"] == "alert_push_stalled").unwrap();
    assert!(stall["text"].as_str().unwrap().contains("cannot record a delivery"), "{stall}");
    assert_eq!(w.pushes().len(), 1, "the record is retried, not the push");
    sql("DROP TRIGGER refuse");
    until("the record", async || {
        w.alerts().await.iter().any(|a| a["code"] == "budget" && a["delivery"]["state"] == "pushed")
    })
    .await;
    let pushed = w.pushes().iter().filter(|p| p.starts_with("daffy pm: budget\n")).count();
    assert_eq!(pushed, 1, "{:?}", w.pushes());
}

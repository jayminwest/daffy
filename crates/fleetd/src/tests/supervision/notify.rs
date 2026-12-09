//! The pusher against notify's refusals (`fleetd/supervision.md`,
//! "Failures"): a long body is cut, and a row notify refuses for good does
//! not hold up the rows after it.

use daffy_core::fleet::supervision::alerts;
use serde_json::{Value, json};

use super::{NOTIFY_MAX, World, until};

#[tokio::test(flavor = "multi_thread")]
async fn a_long_alert_is_pushed_cut_and_a_refused_one_does_not_block_the_next() {
    let w = World::new().await;
    w.def("pm").await;
    *w.notify.refuse.lock().unwrap() = Some("refuse me".into());
    let fleet = w.fleetd().fleet().clone();
    let long = format!("model request rejected: {}", "x".repeat(4300));
    for (code, text) in [("paused", long.as_str()), ("budget", "refuse me"), ("disk_low", "after")]
    {
        fleet.write(|db| alerts::raise(db, Some("pm"), code, text)).unwrap();
    }
    let states = async || -> Vec<Value> {
        w.alerts().await.iter().map(|a| a["delivery"]["state"].clone()).collect()
    };
    until("three rows handled", async || {
        let s = states().await;
        s.len() == 3 && !s.iter().any(|d| d == "pending" || d == "failed")
    })
    .await;
    assert_eq!(states().await, [json!("pushed"), json!("rejected"), json!("pushed")]);
    let pushes = w.pushes();
    assert_eq!(pushes.len(), 2, "{pushes:?}");
    let body = pushes[0].strip_prefix("daffy pm: paused\n").unwrap();
    assert!(body.len() <= NOTIFY_MAX && body.ends_with("(cut: daffy fleet alerts)"), "{body}");
    assert_eq!(pushes[1], "daffy pm: disk_low\nafter");
    let alerts = w.alerts().await;
    assert_eq!(alerts[0]["text"].as_str().map(str::len), Some(long.len()), "the row keeps it all");
    let d = &alerts[1]["delivery"];
    assert_eq!(
        (&d["tries"], d["error"].as_str().map(|e| e.starts_with("notify answered 400"))),
        (&json!(1), Some(true))
    );
}

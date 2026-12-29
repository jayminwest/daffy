//! The pusher against notify's refusals (`fleetd/supervision.md`,
//! "Failures"): a long body is cut, and a row notify refuses for good does
//! not hold up the rows after it. The rows go in one at a time: two at once
//! are one summary push (`backlog`).

use daffy_core::fleet::supervision::alerts;
use serde_json::{Value, json};

use super::{NOTIFY_MAX, World, until};

/// Raises one alert of `pm` in `w`'s fleet DB.
fn raise(w: &World, code: &str, text: &str) {
    let fleet = w.fleetd().fleet().clone();
    fleet.write(|db| alerts::raise(db, Some("pm"), code, text)).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_long_alert_is_pushed_cut_and_a_refused_one_does_not_block_the_next() {
    let w = World::new().await;
    w.def("pm").await;
    *w.notify.refuse.lock().unwrap() = Some("refuse me".into());
    let states = async || -> Vec<Value> {
        w.alerts().await.iter().map(|a| a["delivery"]["state"].clone()).collect()
    };
    let long = format!("model request rejected: {}", "x".repeat(4300));
    raise(&w, "paused", &long);
    until("the cut push", async || w.pushes().len() == 1).await;
    until("its delivery", async || states().await == [json!("pushed")]).await;
    raise(&w, "budget", "refuse me");
    until("the refusal", async || states().await == [json!("pushed"), json!("rejected")]).await;
    raise(&w, "disk_low", "after");
    until("the next push", async || w.pushes().len() == 2).await;
    let pushes = w.pushes();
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

//! The pusher against notify's refusals (`fleetd/supervision.md`,
//! "Failures"): a long body is cut at a char boundary and names its row, a
//! transient answer (429, 5xx) is retried with the row kept, and a row
//! notify refuses for good (another 4xx) does not hold up the rows after it
//! (daffy-b1f115). The rows go in one at a time: two at once are one
//! summary push (`backlog`).

use daffy_core::Seq;
use daffy_core::fleet::supervision::alerts;
use serde_json::{Value, json};

use super::{NOTIFY_MAX, World, until};

/// Raises one alert of `pm` in `w`'s fleet DB.
fn raise(w: &World, code: &str, text: &str) -> Seq {
    let fleet = w.fleetd().fleet().clone();
    fleet.write(|db| alerts::raise(db, Some("pm"), code, text)).unwrap()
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
    assert!(body.len() <= NOTIFY_MAX && body.ends_with("cut: daffy fleet alerts)"), "{body}");
    assert_eq!(pushes[1], "daffy pm: disk_low\nafter");
    let alerts = w.alerts().await;
    assert_eq!(alerts[0]["text"].as_str().map(str::len), Some(long.len()), "the row keeps it all");
    let d = &alerts[1]["delivery"];
    assert_eq!(
        (&d["tries"], d["error"].as_str().map(|e| e.starts_with("notify answered 400"))),
        (&json!(1), Some(true))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_oversized_alert_is_cut_at_a_char_boundary_and_delivered() {
    let w = World::new().await;
    w.def("pm").await;
    let text = format!("model request rejected: {}", "é".repeat(2200));
    let seq = raise(&w, "paused", &text);
    until("the push", async || w.pushes().len() == 1).await;
    let state = async || w.alerts().await[0]["delivery"]["state"].clone();
    until("its delivery", async || state().await == json!("pushed")).await;
    let pushes = w.pushes();
    let body = pushes[0].strip_prefix("daffy pm: paused\n").expect("the title names the row");
    assert!(body.len() <= NOTIFY_MAX, "the body is cut: {}", body.len());
    assert!(body.ends_with("cut: daffy fleet alerts)"), "{body}");
    assert!(body.contains(&format!("(alert {seq} pm paused ")), "{body}");
    let head = &body[..body.find("\n… (alert ").expect("the cut names the row")];
    assert!(text.starts_with(head), "the cut is a prefix of the text, at a char boundary");
    assert!(head.len() > text.len() / 4, "the text keeps most of the body: {}", head.len());
    let alerts = w.alerts().await;
    assert_eq!(alerts[0]["text"].as_str().map(str::len), Some(text.len()), "the row keeps it all");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_429_is_retried_and_the_alert_is_not_lost() {
    let w = World::new().await;
    w.def("pm").await;
    *w.notify.answer.lock().unwrap() = Some(429);
    raise(&w, "budget", "over");
    let state = async || w.alerts().await[0]["delivery"]["state"].clone();
    until("the failed try", async || state().await == json!("failed")).await;
    let d = w.alerts().await[0]["delivery"].clone();
    assert!(
        d["error"].as_str().is_some_and(|e| e.starts_with("notify answered 429")),
        "a 429 is transient: {d}"
    );
    assert_eq!(d["tries"], 1, "{d}");
    assert_eq!(w.pushes(), Vec::<String>::new(), "a 429 is not a push");
    *w.notify.answer.lock().unwrap() = None;
    until("the retry", async || state().await == json!("pushed")).await;
    assert_eq!(w.pushes(), ["daffy pm: budget\nover"], "the retry pushed the row once");
    let d = w.alerts().await[0]["delivery"].clone();
    assert_eq!(d["tries"], 2, "the failed try counts, and the row was not lost: {d}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_permanent_refusal_on_one_alert_does_not_block_the_next() {
    let w = World::new().await;
    w.def("pm").await;
    *w.notify.answer.lock().unwrap() = Some(403);
    let states = async || -> Vec<Value> {
        w.alerts().await.iter().map(|a| a["delivery"]["state"].clone()).collect()
    };
    raise(&w, "paused", "refused");
    until("the refusal", async || states().await == [json!("rejected")]).await;
    *w.notify.answer.lock().unwrap() = None;
    raise(&w, "disk_low", "after");
    until("the next push", async || states().await == [json!("rejected"), json!("pushed")]).await;
    let alerts = w.alerts().await;
    assert_eq!(alerts[0]["delivery"]["tries"], 1, "a 4xx is not retried: {alerts:?}");
    assert_eq!(w.pushes(), ["daffy pm: disk_low\nafter"]);
    assert_eq!(w.op(json!({"op": "fleet_status"})).await["alert_cursor"]["lag"], 0);
}

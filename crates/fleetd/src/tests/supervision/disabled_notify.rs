//! `notify` disabled with an empty URL: no push is made, no
//! `alert_push_stalled` is raised, and the alert cursor still advances so
//! alerts stay visible in the dashboard and web chat.

use daffy_core::fleet::supervision::alerts;
use serde_json::json;

use super::{World, until};

#[tokio::test(flavor = "multi_thread")]
async fn an_empty_notify_url_handles_alerts_with_no_push_and_no_stall() {
    let mut w = World::new().await;
    w.notify_url.clear();
    w.restart().await;
    w.def("pm").await;
    let fleet = w.fleetd().fleet().clone();
    fleet.write(|db| alerts::raise(db, Some("pm"), "budget", "over the cap")).unwrap();
    until("the alert row is handled", async || {
        let alerts = w.alerts().await;
        alerts.iter().any(|a| a["code"] == "budget" && a["delivery"]["state"] == json!("pushed"))
    })
    .await;
    assert!(w.pushes().is_empty(), "no request reached notify");
    let status = w.op(json!({"op": "fleet_status"})).await;
    assert_eq!(status["alert_cursor"]["lag"], 0, "{status}");
    let rows = w.alerts().await;
    assert!(rows.iter().all(|a| a["code"] != "alert_push_stalled"), "{rows:?}");
}

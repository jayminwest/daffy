//! `provider_down` through fleetd's port (daffy-9df7da): one outage per
//! upstream, one fleet alert per outage however many agents wait on it,
//! and the recovery that clears and acks it (`fleetd/model-proxy.md`,
//! "Provider down").

use std::time::Duration;

use daffy_core::fleet::supervision::acks::AlertAcked;

use super::fake::{http, sse};
use super::{World, body, body_on, world, world_at, world_defs};
use crate::tests::unused_port;

const WAIT: Duration = Duration::from_millis(300);
/// `supervision.provider_down_after` where a test wants a short outage.
const AFTER: Duration = Duration::from_millis(50);

/// A 529 answer, the upstream-down class's most common status (O26).
fn overloaded() -> Vec<u8> {
    http("529 Overloaded", "content-type: application/json\r\n", "{\"type\":\"error\"}")
}

/// The `alert_acked` events of the fleet's log.
fn acks(w: &World) -> Vec<AlertAcked> {
    let db = w.fleetd.fleet().reader().unwrap();
    db.events(daffy_core::Seq(0), 1000)
        .unwrap()
        .into_iter()
        .filter_map(|e| e.payload::<AlertAcked>().unwrap())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_call_opens_the_outage_and_raises_one_fleet_alert() {
    let mut w = world(WAIT, &[("pm", "")]).await;
    w.up.respond(overloaded());
    assert_eq!(w.logged_call("pm", &body("m4", 1)).await.0, 529);
    w.settled().await;
    assert_eq!(w.outages().len(), 1, "the failed call opened the outage");
    assert_eq!(w.outages()[0].upstream, "anthropic");
    assert_eq!(w.down_alerts(), vec![], "younger than provider_down_after");
    w.clock.advance(Duration::from_mins(2));
    w.wait_for("the provider_down alert", || !w.down_alerts().is_empty()).await;
    let alerts = w.down_alerts();
    assert_eq!(alerts.len(), 1);
    assert_eq!(alerts[0].0, None, "the fleet's alert, not the agent's");
    let text = &alerts[0].1;
    assert!(text.contains("upstream anthropic has failed since"), "{text}");
    assert!(text.contains("for 1 agents (pm)"), "{text}");
    assert!(text.contains("Last error: 529"), "{text}");
    // Another look raises nothing again: the state holds the alert.
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert_eq!(w.down_alerts().len(), 1);
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn two_agents_of_one_upstream_get_one_alert_not_one_each() {
    let mut w = world(WAIT, &[("pm", ""), ("qa", "")]).await;
    w.up.respond(overloaded());
    assert_eq!(w.logged_call("pm", &body("m4", 1)).await.0, 529);
    w.clock.advance(Duration::from_secs(1));
    w.up.respond(http("503 Service Unavailable", "content-type: application/json\r\n", "{}"));
    assert_eq!(w.logged_call("qa", &body("m4", 2)).await.0, 503);
    w.settled().await;
    w.clock.advance(Duration::from_mins(2));
    w.wait_for("the provider_down alert", || !w.down_alerts().is_empty()).await;
    tokio::time::sleep(Duration::from_millis(700)).await;
    let alerts = w.down_alerts();
    assert_eq!(alerts.len(), 1, "one push for one outage, not one per agent");
    assert!(alerts[0].1.contains("for 2 agents (pm, qa)"), "{}", alerts[0].1);
    let open = w.outages();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].agents, ["pm", "qa"]);
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_upstream_has_its_own_outage_and_alert() {
    let defs = [("pm", "anthropic", ""), ("qa", "google", "")];
    let mut w = world_defs(WAIT, &defs, None, AFTER, None).await;
    w.up.respond(overloaded());
    assert_eq!(w.logged_call("pm", &body_on("m4", 1, "anthropic")).await.0, 529);
    w.up.respond(http("500 Internal Server Error", "content-type: application/json\r\n", "{}"));
    assert_eq!(w.logged_call("qa", &body_on("m4", 2, "google")).await.0, 500);
    w.settled().await;
    w.clock.advance(AFTER);
    w.wait_for("both provider_down alerts", || w.down_alerts().len() == 2).await;
    let texts: Vec<String> = w.down_alerts().into_iter().map(|(_, text)| text).collect();
    assert!(texts.iter().any(|t| t.contains("upstream anthropic")), "{texts:?}");
    assert!(texts.iter().any(|t| t.contains("upstream google")), "{texts:?}");
    assert_eq!(w.outages().len(), 2);
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_answer_clears_the_outage_and_acks_it_then_a_later_one_alerts_again() {
    let mut w = world_defs(WAIT, &[("pm", "anthropic", "")], None, AFTER, None).await;
    w.up.respond(overloaded());
    assert_eq!(w.logged_call("pm", &body("m4", 1)).await.0, 529);
    w.settled().await;
    w.clock.advance(AFTER);
    w.wait_for("the provider_down alert", || !w.down_alerts().is_empty()).await;
    // A call that answers ends the outage and acks the alert.
    w.up.respond(sse(0.0));
    assert_eq!(w.logged_call("pm", &body("m4", 2)).await.0, 200);
    w.settled().await;
    assert_eq!(w.outages(), vec![], "the answering call cleared the outage");
    let acked = acks(&w);
    assert_eq!(acked.len(), 1);
    assert!(acked[0].note.starts_with("answered again at "), "{acked:?}");
    assert!(acked[0].note.contains(" after "), "{acked:?}");
    // A later failure is a new outage: a fresh alert, not the old one.
    w.clock.advance(Duration::from_mins(1));
    w.up.respond(overloaded());
    assert_eq!(w.logged_call("pm", &body("m4", 3)).await.0, 529);
    w.settled().await;
    w.clock.advance(AFTER);
    w.wait_for("a second provider_down alert", || w.down_alerts().len() == 2).await;
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_upstream_that_fleetd_cannot_reach_opens_an_outage_too() {
    let url = format!("http://127.0.0.1:{}/v1/messages", unused_port());
    let mut w = world_at(WAIT, &[("pm", "")], Some(url)).await;
    assert_eq!(w.logged_call("pm", &body("m4", 1)).await.0, 502);
    w.settled().await;
    w.clock.advance(Duration::from_mins(2));
    w.wait_for("the provider_down alert", || !w.down_alerts().is_empty()).await;
    assert!(w.down_alerts()[0].1.contains("Last error: 502"), "{:?}", w.down_alerts());
    w.fleetd.stop().await;
}

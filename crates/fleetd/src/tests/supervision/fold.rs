//! One fleet alert for an integration outage, through the real pusher and
//! watch (`fleetd/supervision.md`, "Alerts to the operator"; daffy-3666cd):
//! while a fleet outage alert is open, the agents' own `agent_down`,
//! `replication_lag` and `channel_down` are recorded but not pushed, and
//! every other alert still is.

use std::time::Duration;

use daffy_core::fleet::supervision::alerts;
use serde_json::{Value, json};

use super::{World, until};

/// Raises `code` about `agent` in `w`'s `fleet.db`.
fn raise(w: &World, agent: Option<&str>, code: &str, text: &str) {
    let fleet = w.fleetd().fleet().clone();
    fleet.write(|db| alerts::raise(db, agent, code, text)).unwrap();
}

/// The code of each alert row, oldest first.
async fn codes(w: &World) -> Vec<String> {
    w.alerts().await.iter().map(|a| a["code"].as_str().unwrap().to_owned()).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn an_open_exe_api_down_is_one_push_and_the_agents_own_are_quiet() {
    let w = World::new().await;
    w.def("pm").await;
    w.def("ci").await;
    raise(&w, None, "exe_api_down", "fleetd cannot reach daffy-exe-api");
    until("the fleet alert's push", async || w.pushes().len() == 1).await;
    for (agent, code) in [
        (Some("pm"), "agent_down"),
        (Some("pm"), "replication_lag"),
        (Some("ci"), "channel_down"),
        (Some("pm"), "budget"),
    ] {
        raise(&w, agent, code, "text");
    }
    until("the budget's push", async || w.pushes().len() == 2).await;
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let pushes = w.pushes();
    assert_eq!(pushes.len(), 2, "{pushes:?}");
    assert_eq!(pushes[0], "daffy fleet: exe_api_down\nfleetd cannot reach daffy-exe-api");
    assert_eq!(pushes[1], "daffy pm: budget\ntext");
    let rows: Vec<(String, Value)> = w
        .alerts()
        .await
        .iter()
        .map(|a| (a["code"].as_str().unwrap().to_owned(), a["delivery"]["state"].clone()))
        .collect();
    for code in ["agent_down", "replication_lag", "channel_down"] {
        assert!(rows.iter().any(|(c, st)| c == code && *st == json!("quiet")), "{code}: {rows:?}");
    }
}

/// Two agents that stop reaching fleetd in one tick are one `fleet_silent`,
/// not one `agent_down` each; their own alerts surface once the operator
/// acks it (daffy-3666cd).
#[tokio::test(flavor = "multi_thread")]
async fn every_agent_silent_at_once_is_one_fleet_alert() {
    let w = World::new().await;
    for agent in ["a", "b"] {
        w.def(agent).await;
        w.control(agent).await;
        let probe = format!("ssh {agent} /run/current-system/sw/bin/systemctl show agentd");
        w.exe.answers.lock().unwrap().push((probe, "ActiveState=inactive\nNRestarts=0\n".into()));
    }
    w.clock.advance(Duration::from_secs(91));
    until("the fleet alert", async || codes(&w).await.iter().any(|c| c == "fleet_silent")).await;
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert!(!codes(&w).await.iter().any(|c| c == "agent_down"), "{:?}", codes(&w).await);
    let push = &w.pushes()[0];
    assert!(push.starts_with("daffy fleet: fleet_silent\n"), "{push}");
    assert!(push.contains("(a, b)"), "{push}");
    // The operator acks the outage: each agent still down raises its own.
    let alert = w.alerts().await.into_iter().find(|a| a["code"] == "fleet_silent").unwrap();
    let seq = alert["seq"].as_u64().unwrap();
    let acked = w.op(json!({"op": "fleet_ack", "seqs": [seq]})).await;
    assert_eq!(acked["changed"], true, "{acked}");
    until("the agents' alerts", async || {
        codes(&w).await.iter().filter(|c| *c == "agent_down").count() == 2
    })
    .await;
}

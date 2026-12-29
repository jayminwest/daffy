//! Kill and start one agent, and alert acks, through the socket with a
//! fake `daffy-exe-api` (`fleetd/dashboard.md`, "Kill and start" and
//! "Alerts").

use std::time::Duration;

use daffy_core::fleet::supervision::alerts;
use serde_json::{Value, json};

use super::{World, ops};
use crate::exe_api::{SUDO, SW};

/// The `systemctl` command on `pm` for `verb` (`stop agentd …`), from the
/// one `sudo` and `SW` the features share (`exe_api`).
fn systemctl(verb: &str) -> String {
    format!("ssh pm {SUDO} -n {SW}/systemctl {verb}")
}

impl World {
    /// `daffy-exe-api` answers `systemctl stop|start agentd` on `pm`.
    pub(super) fn systemctl_ok(&self) {
        self.exe.answers.lock().unwrap().push((systemctl(""), String::new()));
    }

    pub(super) fn systemctls(&self) -> Vec<String> {
        let prefix = systemctl("");
        let seen = self.exe.seen.lock().unwrap();
        seen.iter().filter(|c| c.starts_with(&prefix)).cloned().collect()
    }

    async fn status(&self, agent: &str) -> Value {
        self.op(json!({"op": "fleet_status", "agent": agent})).await
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_killed_agent_is_stopped_held_and_raises_no_agent_down_until_started() {
    let w = World::new().await;
    w.def("pm").await;
    w.control("pm").await;
    w.systemctl_ok();
    let v = w.op(json!({"op": "fleet_stop", "agent": "pm"})).await;
    assert_eq!(v["code"], "invalid", "a kill needs a reason: {v}");
    let v = w.op(json!({"op": "fleet_stop", "agent": "pm", "reason": "wedged"})).await;
    assert_eq!((v["stopped"].as_bool(), v["changed"].as_bool()), (Some(true), Some(true)), "{v}");
    assert_eq!(w.systemctls(), [systemctl("stop agentd 'daffy-child@*' 'daffy-sub-*'")]);
    let one = w.status("pm").await;
    assert_eq!(
        (one["status"].as_str(), one["stopped"].as_str()),
        (Some("stopped"), Some("wedged"))
    );
    assert_eq!(one["held"], "wedged");
    assert_eq!(w.call("pm").await, (403, Some("agent_stopped".into())));
    assert_eq!(ops(&w.control("pm").await), ["pause"]);
    // agentd is gone: no contact, and still no agent_down.
    w.clock.advance(Duration::from_secs(91));
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(w.status("pm").await["status"], "stopped");
    assert!(w.alerts().await.iter().all(|a| a["code"] != "agent_down"));

    let v = w.op(json!({"op": "fleet_start", "agent": "pm"})).await;
    assert_eq!((v["stopped"].as_bool(), v["changed"].as_bool()), (Some(false), Some(true)), "{v}");
    assert_eq!(w.systemctls().last().unwrap(), &systemctl("start agentd"));
    let one = w.status("pm").await;
    assert!(one["stopped"].is_null() && one["held"].is_null(), "{one}");
    assert_eq!(ops(&w.control("pm").await), ["pause", "resume"]);
    let v = w.op(json!({"op": "fleet_start", "agent": "pm"})).await;
    assert_eq!(v["changed"], false, "not stopped: {v}");
    assert_eq!(w.systemctls().len(), 2, "nothing runs");
    let log = w.op(json!({"op": "fleet_log", "agent": "pm"})).await;
    let kinds: Vec<&str> =
        log["events"].as_array().unwrap().iter().map(|e| e["kind"].as_str().unwrap()).collect();
    for k in ["agent_held", "agent_stopped", "agent_started", "agent_released"] {
        assert!(kinds.contains(&k), "{k}: {kinds:?}");
    }
    let none = w.op(json!({"op": "fleet_start", "agent": "zz"})).await;
    assert_eq!(none["code"], "not_found");
}

#[tokio::test(flavor = "multi_thread")]
async fn with_exe_api_down_a_kill_still_holds_and_a_start_keeps_it_stopped() {
    let w = World::new().await;
    w.def("pm").await;
    // No answer for systemctl: the fake refuses it as exe.dev would a token.
    let v = w.op(json!({"op": "fleet_stop", "agent": "pm", "reason": "wedged"})).await;
    assert_eq!(v["code"], "exe_api_down", "{v}");
    assert!(
        v["error"].as_str().unwrap().starts_with("pm is held, but fleetd cannot stop its agentd"),
        "{v}"
    );
    assert_eq!(w.status("pm").await["status"], "stopped");
    assert_eq!(w.call("pm").await, (403, Some("agent_stopped".into())));
    let v = w.op(json!({"op": "fleet_start", "agent": "pm"})).await;
    assert_eq!(v["code"], "exe_api_down", "{v}");
    assert_eq!(w.status("pm").await["status"], "stopped", "it stays stopped");
    // A second kill stops agentd again once exe-api answers.
    w.systemctl_ok();
    let v = w.op(json!({"op": "fleet_stop", "agent": "pm", "reason": "again"})).await;
    assert_eq!((v["changed"].as_bool(), v["error"].as_str()), (Some(false), None), "{v}");
    assert_eq!(w.systemctls().len(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_acked_alert_is_no_longer_open() {
    let w = World::new().await;
    w.def("pm").await;
    let fleet = w.fleetd().fleet().clone();
    let first = fleet.write(|db| alerts::raise(db, Some("pm"), "budget", "over")).unwrap();
    fleet.write(|db| alerts::raise(db, None, "disk_low", "full")).unwrap();
    let open = async || {
        let v = w.op(json!({"op": "fleet_alerts", "open": true})).await;
        v["alerts"].as_array().unwrap().iter().map(|a| a["code"].clone()).collect::<Vec<_>>()
    };
    assert_eq!(open().await, [json!("budget"), json!("disk_low")]);
    assert_eq!(w.status("pm").await["alerts"], json!(["budget"]));
    let v = w.op(json!({"op": "fleet_ack", "seqs": [first.get()], "note": "known"})).await;
    assert_eq!((v["changed"].as_bool(), &v["acked"]), (Some(true), &json!([first.get()])), "{v}");
    let again = w.op(json!({"op": "fleet_ack", "seqs": [first.get()]})).await;
    assert_eq!(again["changed"], false);
    assert_eq!(open().await, [json!("disk_low")]);
    assert_eq!(w.status("pm").await["alerts"], json!([]));
    let all = w.alerts().await;
    assert_eq!(all[0]["acked"]["note"], "known");
    assert_eq!(
        (all[0]["acked"]["by"].as_str(), &all[1]["acked"]),
        (Some("operator"), &Value::Null)
    );
    let v = w.op(json!({"op": "fleet_ack", "seqs": [1]})).await;
    assert_eq!(v["code"], "not_found", "seq 1 is no alert: {v}");
    let v = w.op(json!({"op": "fleet_ack", "seqs": []})).await;
    assert_eq!(v["code"], "invalid", "{v}");
}

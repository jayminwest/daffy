//! `x-daffy-agent` through fleetd's port (M7 done-when 6 and 7): a path
//! outside the VM's agent is `wrong_agent` with no row, a child's call is
//! recorded under its path and refused by a hold of an ancestor, and a
//! child's spend counts under its parent's budget.

use std::time::Duration;

use daffy_core::fleet::SOURCE_VM;
use daffy_core::proxy::{AGENT, STEP};
use daffy_core::{Clock, Seq};
use serde_json::Value;

use super::fake::sse;
use super::{World, body, code, world};

const WAIT: Duration = Duration::from_millis(300);

impl World {
    /// A call from VM `pm` that names `path` in `x-daffy-agent`.
    async fn call_as(&self, path: &str, step: Seq, bytes: &[u8]) -> (u16, Value, bool) {
        let res = reqwest::Client::new()
            .post(format!("http://{}/v1/messages", self.fleetd.agent_addr()))
            .header("content-type", "application/json")
            .header(SOURCE_VM, "pm")
            .header(AGENT, path)
            .header(STEP, step.get())
            .body(bytes.to_vec())
            .send()
            .await
            .unwrap();
        let (status, refused) =
            (res.status().as_u16(), res.headers().contains_key("x-daffy-refused"));
        let v = serde_json::from_slice(&res.bytes().await.unwrap()).unwrap_or(Value::Null);
        (status, v, refused)
    }
}

fn message(v: &Value) -> &str {
    v["error"]["message"].as_str().unwrap_or_default()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_path_outside_the_vms_agent_is_wrong_agent_and_reaches_nothing() {
    let mut w = world(WAIT, &[("pm", ""), ("qa", "")]).await;
    let bytes = body("m4", 1);
    let step = w.step("pm", &bytes);
    w.push("pm").await;
    for path in ["qa", "qa/sub-12", "pm/a/b", "PM"] {
        let (status, v, refused) = w.call_as(path, step, &bytes).await;
        assert_eq!(
            (status, v["error"]["code"].as_str(), refused),
            (403, Some("wrong_agent"), true)
        );
        assert!(message(&v).contains("Report this as a bug"), "{v}");
    }
    let (_, v, _) = w.call_as("qa/sub-12", step, &bytes).await;
    assert_eq!(
        message(&v),
        "wrong_agent: x-daffy-agent is qa/sub-12, but this VM's agent is pm. A child's path starts with its VM's agent. Report this as a bug."
    );
    assert!(w.up.quiet());
    assert!(w.rows().is_empty(), "check 1 writes no row");
    // Its own name passes as no header does.
    w.up.respond(sse(0.0));
    assert_eq!(w.call_as("pm", step, &bytes).await.0, 200);
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hold_of_the_parent_refuses_its_childrens_calls_under_their_paths() {
    let mut w = world(WAIT, &[("pm", "")]).await;
    w.sql("INSERT INTO holds VALUES ('pm', 1, 'r')");
    let bytes = body("m4", 1);
    for path in ["pm/sub-12", "pm/lead", "pm/lead/sub-3"] {
        let (status, v, _) = w.call_as(path, Seq(9), &bytes).await;
        assert_eq!((status, v["error"]["code"].as_str()), (403, Some("agent_stopped")), "{v}");
        assert!(message(&v).contains(&format!("agent pm, an ancestor of {path}")), "{v}");
    }
    let agents: Vec<_> = w.rows().into_iter().map(|r| (r.0, r.2)).collect();
    let r = |p: &str| (p.to_owned(), Some("agent_stopped".to_owned()));
    assert_eq!(agents, [r("pm/sub-12"), r("pm/lead"), r("pm/lead/sub-3")]);
    assert!(w.up.quiet());
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_childs_spend_counts_under_its_parents_budget() {
    let mut w = world(WAIT, &[("pm", "daily_cost = \"1\"\n")]).await;
    let now = w.clock.now().as_millis();
    let insert = "INSERT INTO model_calls
          (agent, step_id, started_at, model, request_hash, bytes, duration_ms, status, cost_micros)
        VALUES ('pm/sub-12', 3, ?1, 'm4', 'h', 1, 5, 200, 1250000)";
    w.fleetd.fleet().write(|db| Ok(db.db().execute(insert, [now])?)).unwrap();
    let (status, _, got) = w.logged_call("pm", &body("m4", 1)).await;
    assert_eq!((status, code(&got).as_str()), (403, "budget"));
    let v: Value = serde_json::from_slice(&got).unwrap();
    assert!(message(&v).contains("agent pm spent $1.25"), "{v}");
    w.fleetd.stop().await;
}

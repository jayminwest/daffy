//! A procedure run's agent calls through the model proxy
//! (`fleetd/procedures.md`, "Model proxy and gateway"): the path
//! `run-<id>/c<n>-<k>` of a started call, its replica pushed from the
//! run's VM, its row.

use daffy_core::procedure::journal::{Call, CallKind};

use super::*;
use crate::tests::run_fixture::{self, VM, from_run};

const PATH: &str = "run-1/c1-1";

/// A world with run 1, its agent call 1 started, and that call's replica
/// with `bytes`' model step. The step's id.
async fn world_with_call(bytes: &[u8]) -> (World, Seq) {
    world_with(bytes, "").await
}

/// As [`world_with_call`], with `extra` in the procedure's meta.
async fn world_with(bytes: &[u8], extra: &str) -> (World, Seq) {
    let mut w = world(WAIT, &[]).await;
    let fleet = w.fleetd.fleet().clone();
    run_fixture::run_with(&fleet, extra);
    let prompt = json!({"definition": "pm", "prompt": "p"});
    run_fixture::report(&fleet, &Call::new(1, CallKind::Agent, "review", prompt));
    let file = w.dir.path().join("c1.agent.db");
    let store = Store::create_child(&file, PATH, "run-1", w.clock.clone()).unwrap();
    w.logs.insert(PATH.into(), (store, After::start()));
    w.load(PATH, &def(PATH, ""));
    let step = w.step(PATH, bytes);
    // Its replica arrives as agentd sends it: from the run's VM, under its path.
    w.push(PATH).await;
    (w, step)
}

async fn send(w: &World, vm: &str, path: &str, step: Seq, bytes: &[u8]) -> (u16, Vec<u8>) {
    let req = reqwest::Client::new()
        .post(format!("http://{}/v1/messages", w.fleetd.agent_addr()))
        .header("content-type", "application/json")
        .header("x-daffy-step", step.get())
        .body(bytes.to_vec());
    let res = from_run(req, vm, path).send().await.unwrap();
    (res.status().as_u16(), res.bytes().await.unwrap().to_vec())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_started_agent_call_goes_upstream_under_its_path() {
    let bytes = body("m4", 1);
    let (mut w, step) = world_with_call(&bytes).await;
    w.up.respond(sse(0.5));
    let (status, got) = send(&w, VM, PATH, step, &bytes).await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&got));
    assert_eq!(w.up.seen.recv().await.unwrap().body, bytes);
    w.settled().await;
    assert_eq!(w.rows(), [(PATH.to_owned(), Some(200), None, Some(500_000), Some(40))]);
}

#[tokio::test(flavor = "multi_thread")]
async fn another_path_an_old_pass_and_an_ended_run_are_refused() {
    let bytes = body("m4", 1);
    let (w, step) = world_with_call(&bytes).await;
    for path in ["run-1", "run-1/c1-2", "run-2/c1-1", "pm"] {
        let (status, got) = send(&w, VM, path, step, &bytes).await;
        assert_eq!((status, code(&got).as_str()), (403, "wrong_agent"), "{path}");
    }
    let (status, got) = send(&w, "f-r1-pass2", PATH, step, &bytes).await;
    let v: Value = serde_json::from_slice(&got).unwrap();
    assert_eq!((status, v["code"].as_str()), (409, Some("stale_pass")), "{v}");
    run_fixture::status(w.fleetd.fleet(), "cancelled");
    let (status, got) = send(&w, VM, PATH, step, &bytes).await;
    assert_eq!((status, code(&got).as_str()), (403, "run_ended"));
    // Check 1 refusals write no row; the run's VM reaches no other path.
    assert_eq!(w.rows(), []);
    let res = from_run(
        reqwest::Client::new().get(format!("http://{}/v1/definition", w.fleetd.agent_addr())),
        VM,
        PATH,
    )
    .send()
    .await
    .unwrap();
    let v: Value = serde_json::from_slice(&res.bytes().await.unwrap()).unwrap();
    assert_eq!(v["code"], "run_not_allowed");
}

/// `fleetd/procedures.md`, "Budgets" (K11, invariant 7): once a run's
/// spend reaches its `limits.cost`, its next model call is refused
/// `run_budget` and the run fails `budget`; its cost rolls up into
/// `runs.cost_micros`.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_at_its_limits_cost_is_refused_and_fails_budget() {
    let bytes = body("m4", 1);
    let (mut w, step) = world_with(&bytes, "limits: { cost: 0.5 }").await;
    w.up.respond(sse(0.5));
    let (status, _) = send(&w, VM, PATH, step, &bytes).await;
    assert_eq!(status, 200);
    w.settled().await;
    let fleet = w.fleetd.fleet().clone();
    let run = || daffy_core::fleet::procedures::run(fleet.reader().unwrap().db(), 1).unwrap();
    assert_eq!(run().cost_micros, 500_000);
    let (status, got) = send(&w, VM, PATH, step, &bytes).await;
    assert_eq!((status, code(&got).as_str()), (403, "run_budget"));
    let r = run();
    assert_eq!((r.status.as_str(), r.error_code.as_deref()), ("failed", Some("budget")));
    assert!(r.error.unwrap().starts_with("run_budget: run 1 of nightly spent $0.50."));
    // The ended run's next call gets `run_ended`; nothing more went upstream.
    let (status, got) = send(&w, VM, PATH, step, &bytes).await;
    assert_eq!((status, code(&got).as_str()), (403, "run_ended"));
    assert!(w.up.seen.try_recv().is_ok() && w.up.seen.try_recv().is_err());
}

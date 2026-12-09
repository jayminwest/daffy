//! A procedure run's script through the gateway (`fleetd/procedures.md`,
//! "Model proxy and gateway"): `execute` as `run-<id>`, logged in the
//! run's journal, granted by `proc:<name>` rows only.

use daffy_core::procedure::journal::{Call, CallKind};

use super::*;
use crate::tests::run_fixture::{self, FLEET_VM, VM, from_run};

/// The world of [`world`] with run 1 of `nightly`, `proc:nightly`
/// granted `github.create_issue`.
async fn run_world() -> World {
    let w = world(|s| s.proc.fleet_vm = FLEET_VM.into()).await;
    run_fixture::run(w.fleetd.fleet());
    let p = Pattern::parse("github.create_issue").unwrap();
    w.fleetd
        .fleet()
        .write(|db| db.transaction(|tx| grants::grant(tx, "proc:nightly", &p, &Actor::Operator)))
        .unwrap();
    w
}

/// The script's `execute` of call `n`: step 0, no attempt.
async fn execute(w: &World, n: u32, tool: &str, args: &Value) -> Got {
    let req = reqwest::Client::new()
        .post(format!("{}/v1/tools/call", w.addr()))
        .header("x-daffy-step", 0)
        .header("x-daffy-call", n)
        .header("content-type", "application/json")
        .body(json!({"tool": tool, "args": args}).to_string());
    let res = from_run(req, VM, "run-1").send().await.unwrap();
    let status = res.status().as_u16();
    (status, serde_json::from_slice(&res.bytes().await.unwrap()).unwrap())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_logged_execute_runs_under_the_procedures_grants_and_key() {
    let w = run_world().await;
    let args = json!({"owner": "o"});
    let tool = "github.create_issue";
    // Not in the journal yet: not_logged, no backend call.
    assert_eq!(refused(&execute(&w, 1, tool, &args).await), "not_logged");
    run_fixture::report(w.fleetd.fleet(), &Call::new(1, CallKind::Execute, tool, args.clone()));
    let got = answer(&execute(&w, 1, tool, &args).await);
    assert_eq!(got.outcome.as_str(), "ok");
    assert_eq!(w.fake.calls().len(), 1);
    let db = w.fleetd.fleet().reader().unwrap();
    let (key, agent): (String, String) = db
        .db()
        .query_row("SELECT key, agent FROM gateway_calls", [], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap();
    assert_eq!((key.as_str(), agent.as_str()), ("run-1/1/0/1", "run-1"));
    drop(db);
    // pm's grant is not the run's; the procedure's is not pm's.
    w.grant("github.get_me");
    let me = Call::new(2, CallKind::Execute, "github.get_me", json!({}));
    run_fixture::report(w.fleetd.fleet(), &me);
    let no = answer(&execute(&w, 2, "github.get_me", &json!({})).await);
    assert_eq!(no.outcome.as_str(), "not_granted");
    assert_eq!(w.fake.calls().len(), 1);
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_searches_its_procedures_grants() {
    let w = run_world().await;
    w.grant("github.get_me");
    let res = from_run(
        reqwest::Client::new().get(format!("{}/v1/tools/search?q=github", w.addr())),
        VM,
        "run-1",
    )
    .send()
    .await
    .unwrap();
    assert_eq!(res.status(), 200);
    let text = serde_json::from_slice::<Found>(&res.bytes().await.unwrap()).unwrap().text;
    assert!(text.contains("github.create_issue: granted"), "{text}");
    assert!(!text.contains("github.get_me: granted"), "{text}");
    w.fleetd.stop().await;
}

//! A run through fleetd's runner API, dispatch and watch
//! (`fleetd/procedures.md`, "Runner API", "Run lifecycle", "Lost
//! passes"), with a fake exe.dev `/exec`; the requests are the runner's,
//! by hand. The real runner is the e2e test in the daffy crate.

use std::sync::Arc;
use std::time::{Duration, Instant};

use daffy_core::FakeClock;
use daffy_core::fleet::Actor;
use daffy_core::fleet::supervision as sup;
use daffy_core::log::payloads::{AgentResumed, PauseBy};
use daffy_core::log::{EventKind, NewEvent, Store};
use daffy_core::procedure::journal::{CallKind, call_hash};
use daffy_core::replica::{After, batch};
use serde_json::{Value, json};

use super::options;
use super::procedure_vms::{FakeExe, serve};
use super::socket::ask;
use crate::features::procedures::{FEATURE as PROCEDURES, RUNS};
use crate::{Feature, Fleetd, features};

const FEATURES: &[Feature] = &[
    features::base::FEATURE,
    features::definitions::FEATURE,
    PROCEDURES,
    RUNS,
    features::proc_caps::FEATURE,
    features::procedure_vms::FEATURE,
    features::proc_runner::FEATURE,
    features::proc_runner::LOGS,
    features::replication::FEATURE,
];

const NIGHTLY: &str = "export const meta = { name: \"nightly\" };\n\
                       export default async function (input) { return 1; }\n";

struct World {
    fleetd: Fleetd,
    exe: FakeExe,
    /// One client for the runner's requests: its connections are reused,
    /// so a loaded machine runs out of no local ports.
    http: reqwest::Client,
    _dir: tempfile::TempDir,
}

impl World {
    async fn new(enable: bool) -> Self {
        let exe = FakeExe::default();
        let dir = tempfile::tempdir().unwrap();
        let mut o = options(&dir.path().join("data"), &Arc::new(FakeClock::default()), FEATURES);
        std::fs::create_dir(&o.data).unwrap();
        let p = &mut o.settings.proc;
        (p.enable, p.exe_proc_url, p.fleet_vm) = (enable, serve(&exe).await, "f".into());
        (p.image, p.build, p.sweep_every) = ("img".into(), "b".into(), Duration::from_hours(1));
        let fleetd = crate::start(o).await.unwrap();
        let w = Self { fleetd, exe, http: reqwest::Client::new(), _dir: dir };
        w.op(json!({ "op": "proc_add", "name": "nightly", "text": NIGHTLY })).await;
        w
    }

    async fn op(&self, request: Value) -> Value {
        ask(self.fleetd.socket(), &[&request.to_string()]).await.remove(0)
    }

    async fn status(&self, run: u64) -> String {
        let v = self.op(json!({ "op": "proc_status", "run": run })).await;
        v["run"]["status"].as_str().unwrap().to_owned()
    }

    /// Waits until `ok` holds of the fake's VMs.
    async fn until(&self, ok: impl Fn(&[String]) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ok(&self.exe.names()) {
            assert!(Instant::now() < deadline, "{:?}", self.exe.seen());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Waits until run `run` is `want`: dispatch creates the VM, then
    /// writes the status, so a VM the fake lists can still be `queued`.
    async fn until_status(&self, run: u64, want: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let status = self.status(run).await;
            if status == want {
                return;
            }
            assert!(Instant::now() < deadline, "run {run} is {status}, not {want}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// A request of the runner on VM `vm`: its status and body.
    async fn send(&self, vm: &str, path: &str, body: Option<Value>) -> (u16, Value) {
        let url = format!("http://{}/v1{path}", self.fleetd.agent_addr());
        let c = &self.http;
        let req = match body {
            Some(b) => c.post(url).header("content-type", "application/json").body(b.to_string()),
            None => c.get(url),
        };
        let res = req.header("x-exedev-source-vm", vm).send().await.unwrap();
        let status = res.status().as_u16();
        (status, serde_json::from_str(&res.text().await.unwrap()).unwrap_or(Value::Null))
    }
}

fn step(name: &str) -> Value {
    let args = json!(null);
    json!({ "kind": "step", "name": name, "args": args, "args_hash": call_hash(CallKind::Step, name, &args) })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_gets_a_vm_its_runner_ends_it_and_the_vm_goes() {
    let w = World::new(true).await;
    let queued = w.op(json!({ "op": "proc_run", "name": "nightly", "args": { "a": 1 } })).await;
    assert_eq!(queued["run"], 1, "{queued}");
    w.until(|vms| vms == ["f-r1-pass1"]).await;
    w.until_status(1, "starting").await;
    let (code, info) = w.send("f-r1-pass1", "/proc/run", None).await;
    assert_eq!((code, info["pass"].as_u64(), info["epoch"].as_u64()), (200, Some(1), Some(1)));
    assert_eq!(info["input"]["args"], json!({ "a": 1 }));
    assert_eq!(info["input"]["trigger"]["kind"], "manual");
    assert_eq!(w.status(1).await, "running");
    let (code, stale) = w.send("f-r1-pass2", "/proc/run", None).await;
    assert_eq!((code, stale["code"].as_str()), (409, Some("stale_pass")));
    let (code, refused) = w.send("f-r1-pass1", "/definition", None).await;
    assert_eq!((code, refused["code"].as_str()), (403, Some("run_not_allowed")));
    let (_, d) = w.send("f-r1-pass1", "/proc/calls/1", Some(step("a"))).await;
    assert_eq!(d["decision"], "run");
    let (code, _) = w
        .send("f-r1-pass1", "/proc/calls/1/done", Some(json!({ "outcome": "ok", "result": 2 })))
        .await;
    assert_eq!(code, 200);
    let (code, _) = w.send("f-r1-pass1", "/proc/heartbeat", Some(json!({ "runtime": "rt" }))).await;
    assert_eq!(code, 200);
    let line = json!({ "pass": 1, "after": 1, "stream": "out", "line": "hi" });
    let (code, _) = w.send("f-r1-pass1", "/proc/logs", Some(json!({ "lines": [line] }))).await;
    assert_eq!(code, 200);
    let (code, _) = w.send("f-r1-pass2", "/proc/logs", Some(json!({ "lines": [line] }))).await;
    assert_eq!(code, 409);
    let logs = w.op(json!({ "op": "proc_logs", "run": 1 })).await;
    assert_eq!((logs["lines"][0]["line"].as_str(), logs["next"].as_u64()), (Some("hi"), Some(1)));
    assert_eq!(
        (logs["ended"].as_bool(), logs["lines"].as_array().map(Vec::len)),
        (Some(false), Some(1))
    );
    let (code, _) =
        w.send("f-r1-pass1", "/proc/end", Some(json!({ "ok": true, "result": 3 }))).await;
    assert_eq!(code, 200);
    w.until(<[String]>::is_empty).await;
    let v = w.op(json!({ "op": "proc_status", "run": 1 })).await;
    assert_eq!((v["run"]["status"].as_str(), &v["run"]["result"]), (Some("succeeded"), &json!(3)));
    assert_eq!(
        (v["passes"][0]["runtime"].as_str(), v["passes"][0]["end"].as_str()),
        (Some("rt"), Some("done"))
    );
    let logs = w.op(json!({ "op": "proc_logs", "run": 1, "after": 1 })).await;
    assert_eq!(
        (logs["ended"].as_bool(), logs["lines"].as_array().map(Vec::len)),
        (Some(true), Some(0))
    );
    let (code, ended) = w.send("f-r1-pass1", "/proc/run", None).await;
    assert_eq!((code, ended["code"].as_str()), (409, Some("run_ended")));
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_kill_switch_cancels_every_live_run_and_removes_its_vm() {
    let w = World::new(true).await;
    w.op(json!({ "op": "proc_run", "name": "nightly" })).await;
    w.until(|vms| vms == ["f-r1-pass1"]).await;
    w.send("f-r1-pass1", "/proc/run", None).await;
    let fleet = w.fleetd.fleet();
    fleet.write(|db| sup::kill(db, &Actor::Operator, "stop")).unwrap();
    w.until(<[String]>::is_empty).await;
    let v = w.op(json!({ "op": "proc_status", "run": 1 })).await;
    assert_eq!(
        (v["run"]["status"].as_str(), v["run"]["error_code"].as_str()),
        (Some("cancelled"), Some("kill_switch"))
    );
    assert_eq!(v["passes"][0]["end"], "cancelled");
    let refused = w.op(json!({ "op": "proc_run", "name": "nightly" })).await;
    assert_eq!(refused["code"], "kill_switch", "{refused}");
    let (code, ended) =
        w.send("f-r1-pass1", "/proc/heartbeat", Some(json!({ "runtime": "" }))).await;
    assert_eq!((code, ended["code"].as_str()), (409, Some("run_ended")));
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pass_whose_vm_is_gone_is_lost_and_the_next_pass_replays() {
    let w = World::new(true).await;
    w.op(json!({ "op": "proc_run", "name": "nightly" })).await;
    w.until(|vms| vms == ["f-r1-pass1"]).await;
    w.send("f-r1-pass1", "/proc/run", None).await;
    w.send("f-r1-pass1", "/proc/calls/1", Some(step("a"))).await;
    w.send("f-r1-pass1", "/proc/calls/1/done", Some(json!({ "outcome": "ok", "result": 2 }))).await;
    w.exe.vms.lock().unwrap().clear();
    crate::features::procedure_vms::ProcVms::new(w.fleetd.fleet()).sweep().await.unwrap();
    w.until(|vms| vms == ["f-r1-pass2"]).await;
    let (_, info) = w.send("f-r1-pass2", "/proc/run", None).await;
    assert_eq!((info["pass"].as_u64(), info["epoch"].as_u64()), (Some(2), Some(1)));
    let (_, d) = w.send("f-r1-pass2", "/proc/calls/1", Some(step("a"))).await;
    assert_eq!((d["decision"].as_str(), &d["done"]["result"]), (Some("answer"), &json!(2)));
    let (code, _) = w.send("f-r1-pass1", "/proc/calls/2", Some(step("b"))).await;
    assert_eq!(code, 409);
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pass_lost_mid_execute_resends_it_on_the_next_pass_and_resume_replays_too() {
    let w = World::new(true).await;
    w.op(json!({ "op": "proc_run", "name": "nightly" })).await;
    w.until(|vms| vms == ["f-r1-pass1"]).await;
    w.send("f-r1-pass1", "/proc/run", None).await;
    w.send("f-r1-pass1", "/proc/calls/1", Some(step("a"))).await;
    w.send("f-r1-pass1", "/proc/calls/1/done", Some(json!({ "outcome": "ok", "result": 2 }))).await;
    let args = json!({ "x": 1 });
    let hash = call_hash(CallKind::Execute, "gh.close", &args);
    let exec = json!({ "kind": "execute", "name": "gh.close", "args": args, "args_hash": hash });
    let (_, d) = w.send("f-r1-pass1", "/proc/calls/2", Some(exec.clone())).await;
    assert_eq!(d["decision"], "run");
    // The runner's child crashed: the pass is lost, on_lost resume.
    let (code, _) = w.send("f-r1-pass1", "/proc/end", Some(json!({ "lost": "crash" }))).await;
    assert_eq!(code, 200);
    w.until(|vms| vms == ["f-r1-pass2"]).await;
    w.send("f-r1-pass2", "/proc/run", None).await;
    let (_, d) = w.send("f-r1-pass2", "/proc/calls/1", Some(step("a"))).await;
    assert_eq!(d["decision"], "answer");
    let (_, d) = w.send("f-r1-pass2", "/proc/calls/2", Some(exec.clone())).await;
    assert_eq!(d["decision"], "resend");
    // Cancelled, then resumed: pass 3 replays the same journal.
    w.op(json!({ "op": "proc_cancel", "run": 1 })).await;
    w.until(<[String]>::is_empty).await;
    assert_eq!(w.op(json!({ "op": "proc_resume", "run": 1 })).await, json!({ "run": 1 }));
    w.until(|vms| vms == ["f-r1-pass3"]).await;
    let (_, info) = w.send("f-r1-pass3", "/proc/run", None).await;
    assert_eq!((info["pass"].as_u64(), info["epoch"].as_u64()), (Some(3), Some(1)));
    let (_, d) = w.send("f-r1-pass3", "/proc/calls/2", Some(exec)).await;
    assert_eq!(d["decision"], "resend");
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_ends_a_run_once_and_a_fleet_without_procedures_runs_none() {
    let w = World::new(true).await;
    w.op(json!({ "op": "proc_run", "name": "nightly" })).await;
    w.until(|vms| vms == ["f-r1-pass1"]).await;
    let c = w.op(json!({ "op": "proc_cancel", "run": 1, "reason": "enough" })).await;
    assert_eq!(c, json!({ "run": 1, "changed": true }));
    w.until(<[String]>::is_empty).await;
    assert_eq!(w.status(1).await, "cancelled");
    let again = w.op(json!({ "op": "proc_cancel", "run": 1 })).await;
    assert_eq!(again["code"], "conflict");
    let missing = w.op(json!({ "op": "proc_run", "name": "weekly" })).await;
    assert_eq!(missing["code"], "not_found");
    w.fleetd.stop().await;
    let off = World::new(false).await;
    let refused = off.op(json!({ "op": "proc_run", "name": "nightly" })).await;
    assert_eq!(refused["code"], "disabled");
    // A run VM's name is an agent's while procedures are off.
    let (code, _) = off.send("f-r1-pass1", "/proc/run", None).await;
    assert_ne!(code, 200);
    off.fleetd.stop().await;
}

/// An agent call of run 1, reported as `/proc/calls/1`.
fn agent_call() -> Value {
    let args = json!({ "prompt": "review", "definition": "pm" });
    let hash = call_hash(CallKind::Agent, "agent", &args);
    json!({ "kind": "agent", "name": "agent", "args": args, "args_hash": hash })
}

/// After a real `on_lost = restart`, epoch 2's agent call 1 pushes its log
/// as `run-1/e2-c1-1`, beside epoch 1's `run-1/c1-1`; the new pass may no
/// longer push epoch 1's path, nor the old pass epoch 2's
/// (`core/procedure.md`, "Call path"; `fleetd/procedures.md`, "Data").
#[tokio::test(flavor = "multi_thread")]
async fn after_a_restart_an_agent_call_pushes_its_replica_under_the_new_epochs_path() {
    let w = World::new(true).await;
    let text = NIGHTLY.replace("name: \"nightly\"", "name: \"again\", on_lost: \"restart\"");
    let pm = "name = \"pm\"\nidentity = \"x\"\nmodel = \"m\"\nprovider.upstream = \"x\"\n";
    let def = w.op(json!({ "op": "def_add", "agent": "pm", "text": pm })).await;
    assert!(def.get("code").is_none(), "{def}");
    let added = w.op(json!({ "op": "proc_add", "name": "again", "text": text })).await;
    assert!(added.get("code").is_none(), "{added}");
    w.op(json!({ "op": "proc_run", "name": "again" })).await;
    w.until(|vms| vms == ["f-r1-pass1"]).await;
    w.send("f-r1-pass1", "/proc/run", None).await;
    let (_, d) = w.send("f-r1-pass1", "/proc/calls/1", Some(agent_call())).await;
    assert_eq!((d["decision"].as_str(), d["tries"].as_u64()), (Some("run"), Some(1)), "{d}");
    let dir = tempfile::tempdir().unwrap();
    let old = Log::new(dir.path(), "run-1/c1-1");
    assert_eq!(w.push("f-r1-pass1", &old).await, (200, None));
    let (code, _) = w.send("f-r1-pass1", "/proc/end", Some(json!({ "lost": "crash" }))).await;
    assert_eq!(code, 200);
    w.until(|vms| vms == ["f-r1-pass2"]).await;
    let (_, info) = w.send("f-r1-pass2", "/proc/run", None).await;
    assert_eq!((info["pass"].as_u64(), info["epoch"].as_u64()), (Some(2), Some(2)), "{info}");
    let (_, d) = w.send("f-r1-pass2", "/proc/calls/1", Some(agent_call())).await;
    assert_eq!((d["decision"].as_str(), d["tries"].as_u64()), (Some("run"), Some(1)), "{d}");
    assert!(d["definition"].as_str().unwrap().contains("\"run-1/e2-c1-1\""), "{d}");
    let new = Log::new(dir.path(), "run-1/e2-c1-1");
    assert_eq!(w.push("f-r1-pass2", &old).await, (409, Some("wrong_agent".into())));
    assert_eq!(w.push("f-r1-pass1", &new).await, (409, Some("stale_pass".into())));
    assert_eq!(w.push("f-r1-pass2", &new).await, (200, None));
    let replicas = w.fleetd.fleet().data().join("replicas/run-1");
    assert!(replicas.join("c1-1.db").exists() && replicas.join("e2-c1-1.db").exists());
    w.fleetd.stop().await;
}

/// An agent call's log (`run-1/...`, a child of `run-1`) with one event.
struct Log {
    path: &'static str,
    store: Store,
}

impl Log {
    fn new(dir: &std::path::Path, path: &'static str) -> Self {
        let file = dir.join(format!("{}.agent.db", path.replace('/', "-")));
        let clock = Arc::new(FakeClock::default());
        let mut store = Store::create_child(&file, path, "run-1", clock).unwrap();
        let e = EventKind::AgentResumed(AgentResumed { by: PauseBy::Operator });
        store.append(NewEvent::new(e)).unwrap();
        Self { path, store }
    }
}

impl World {
    /// `log` pushed from VM `vm`: the status and the refusal's code.
    async fn push(&self, vm: &str, log: &Log) -> (u16, Option<String>) {
        let push = batch(&log.store, &After::start(), 1 << 20).unwrap();
        let res = reqwest::Client::new()
            .post(format!("http://{}/v1/replica", self.fleetd.agent_addr()))
            .header("content-type", "application/json")
            .header("x-exedev-source-vm", vm)
            .header("x-daffy-agent", log.path)
            .body(serde_json::to_vec(&push).unwrap())
            .send()
            .await
            .unwrap();
        let status = res.status().as_u16();
        let body: Value = serde_json::from_slice(&res.bytes().await.unwrap()).unwrap();
        let code = body["code"].as_str().or_else(|| body["error"].as_str()).map(str::to_owned);
        (status, if status == 200 { None } else { code })
    }
}

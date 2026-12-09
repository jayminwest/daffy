//! The schedule and manual triggers through fleetd (`fleetd/procedures.md`,
//! "Triggers"): a look of the schedule queues a run with trigger
//! `schedule`, and the dashboard's Run queues a manual one by the
//! operator's actor. The clock moves by hand; the dispatch makes VMs on a
//! fake exe.dev.

use std::sync::Arc;
use std::time::Duration;

use daffy_core::FakeClock;
use daffy_core::fleet::procedures::{self as procs, RunFilter, RunRow};
use serde_json::{Value, json};

use super::procedure_vms::{FakeExe, serve};
use super::socket::ask;
use super::{OPERATOR, options};
use crate::features::proc_runner::schedule;
use crate::features::procedures::{FEATURE as PROCEDURES, RUNS};
use crate::{Feature, Fleetd, features};

const FEATURES: &[Feature] = &[
    features::base::FEATURE,
    features::definitions::FEATURE,
    PROCEDURES,
    RUNS,
    features::procedure_vms::FEATURE,
    features::proc_runner::FEATURE,
    schedule::FEATURE,
];

const ORIGIN: &str = "https://fleet.exe.xyz:8000";

fn text(cron: &str) -> String {
    format!(
        "export const meta = {{ name: \"nightly\", trigger: {{ schedule: [{{ cron: \"{cron}\" }}] }} }};\n\
         export default async function (input) {{ return 1; }}\n"
    )
}

struct World {
    fleetd: Fleetd,
    clock: Arc<FakeClock>,
    _exe: FakeExe,
    _dir: tempfile::TempDir,
}

impl World {
    async fn new() -> Self {
        let exe = FakeExe::default();
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(FakeClock::default());
        let mut o = options(&dir.path().join("data"), &clock, FEATURES);
        std::fs::create_dir(&o.data).unwrap();
        o.settings.operators = daffy_core::fleet::auth::Operators::full([OPERATOR]);
        let p = &mut o.settings.proc;
        (p.enable, p.exe_proc_url, p.fleet_vm) = (true, serve(&exe).await, "f".into());
        (p.image, p.build, p.sweep_every) = ("img".into(), "b".into(), Duration::from_hours(1));
        let fleetd = crate::start(o).await.unwrap();
        let w = Self { fleetd, clock, _exe: exe, _dir: dir };
        let added =
            w.op(json!({ "op": "proc_add", "name": "nightly", "text": text("*/5 * * * *") })).await;
        assert_eq!(added["version"], 1, "{added}");
        w
    }

    async fn op(&self, request: Value) -> Value {
        ask(self.fleetd.socket(), &[&request.to_string()]).await.remove(0)
    }

    fn runs(&self) -> Vec<RunRow> {
        let db = self.fleetd.fleet().reader().unwrap();
        let all = RunFilter { procedure: None, status: None, limit: 100 };
        procs::runs(db.db(), &all).unwrap()
    }

    async fn post(&self, path: &str, form: &[(&str, &str)]) -> (u16, String, String) {
        let client =
            reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
        let res = client
            .post(format!("http://{}{path}", self.fleetd.agent_addr()))
            .header("X-Exedev-Userid", OPERATOR)
            .header("X-Exedev-Email", "op@x.y")
            .header("Origin", ORIGIN)
            .form(form)
            .send()
            .await
            .unwrap();
        let status = res.status().as_u16();
        let location = res.headers().get("location").map_or("", |v| v.to_str().unwrap()).to_owned();
        (status, location, res.text().await.unwrap())
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_due_schedule_entry_queues_one_run_whose_input_names_the_fire() {
    let w = World::new().await;
    schedule::tick(w.fleetd.fleet()).await;
    assert_eq!(w.runs(), []);
    w.clock.advance(Duration::from_secs(5 * 60 + 10));
    schedule::tick(w.fleetd.fleet()).await;
    schedule::tick(w.fleetd.fleet()).await;
    let runs = w.runs();
    assert_eq!(runs.len(), 1, "{runs:?}");
    let r = &runs[0];
    assert_eq!((r.trigger.as_str(), r.actor.as_str()), ("schedule", "fleetd"));
    assert_eq!(
        r.input,
        json!({ "trigger": { "kind": "schedule", "cron": "*/5 * * * *", "at": "2026-01-01T00:05:00Z" } })
    );
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_dashboards_run_queues_a_manual_run_by_the_operator_or_says_why_not() {
    let w = World::new().await;
    let (status, location, body) =
        w.post("/procedures/nightly/run", &[("args", "{\"day\": 1}")]).await;
    assert_eq!((status, location.as_str()), (303, "/runs/1"), "{body}");
    let r = &w.runs()[0];
    assert_eq!((r.trigger.as_str(), r.actor.as_str()), ("manual", "dashboard:op@x.y"));
    assert_eq!(r.input["args"], json!({ "day": 1 }));
    assert_eq!(r.input["trigger"]["by"], "dashboard:op@x.y");

    let (status, _, body) = w.post("/procedures/nightly/run", &[("args", "{nope")]).await;
    assert_eq!(status, 409);
    assert!(body.contains("args is not JSON"), "{body}");
    w.op(json!({ "op": "proc_disable", "name": "nightly" })).await;
    let (status, _, body) = w.post("/procedures/nightly/run", &[]).await;
    assert_eq!(status, 409);
    assert!(body.contains("disabled"), "{body}");
    let (status, _, _) = w.post("/procedures/weekly/run", &[]).await;
    assert_eq!(status, 404);
    assert_eq!(w.runs().len(), 1);
    w.fleetd.stop().await;
}

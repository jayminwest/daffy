//! A procedure run end to end (`fleetd/procedures.md`, "Tests"): `daffy
//! proc run --wait` against a real fleetd with procedures on; its dispatch
//! makes the run's VM through a fake exe.dev `/exec`, whose `new` starts
//! the real `agentd proc` runner on a thread. The runner reaches fleetd's
//! runner API through a proxy that adds the VM's `X-Exedev-Source-Vm`, as
//! exe.dev does; its agent call runs in this process with a scripted model.
//! No network, no model.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agentd::agent::Model;
use agentd::codemode::Launch;
use agentd::machine_auth::cli::MachineArgs;
use agentd::proc::call::{create, push_log, read_result};
use agentd::proc::{AgentCall, Calls, Fleet as RunnerFleet, Http, Passed, pass};
use agentd::startup::{Options, start};
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use base64::Engine as _;
use daffy_core::children::Outcome as ChildOutcome;
use daffy_core::fleet::definitions::PROXY_URL;
use daffy_core::provider::{Faux, Provider};
use daffy_core::step::FakeSleep;
use daffy_core::{Clock, FakeClock};
use serde_json::{Value, json};
use tokio::runtime::Handle;

use super::super::def::{Fleet, PM};
use super::super::{json as doc, path};
use super::{done, env};
use crate::output::exit;

const NIGHTLY: &str = r#"export const meta = { name: "nightly" };
export default async function (input) {
  console.log("night " + input.args.x);
  const r = await agent({ prompt: "review", definition: "pm" });
  const n = await step("double", () => input.args.x * 2);
  return { text: r.text, n };
}
"#;

/// exe.dev for fleetd: the VMs `new` made and not `rm`ed; with `runners`,
/// each `new` starts a pass's runner. With `models`, each agent call's
/// model requests and replica go to fleetd through that base URL, as from
/// the VM of the moment; else a scripted model answers in this process.
#[derive(Clone)]
pub(super) struct Exe {
    vms: Arc<Mutex<Vec<String>>>,
    pub(super) seen: Arc<Mutex<Vec<String>>>,
    passed: Arc<Mutex<Vec<(String, Passed)>>>,
    /// fleetd's port 8000, and the root of the calls' data.
    fleetd: std::net::SocketAddr,
    pub(super) root: PathBuf,
    runners: bool,
    models: Option<String>,
}

impl Exe {
    pub(super) fn names(&self) -> Vec<String> {
        self.vms.lock().unwrap().clone()
    }

    fn answer(&self, cmd: &str) -> String {
        self.seen.lock().unwrap().push(cmd.to_owned());
        let words: Vec<&str> = cmd.split(' ').collect();
        match words[..] {
            ["ls", "--json"] => {
                let vms = self.names();
                let list: Vec<_> =
                    vms.iter().map(|n| json!({"vm_name": n, "tags": ["daffy-proc"]})).collect();
                json!({ "vms": list }).to_string()
            }
            // exe.dev's `new` has these flags and no other (no `--size`).
            ["new", "--name", name, ..]
                if words.len() % 2 == 1
                    && words[1..].chunks(2).all(|p| {
                        let flags = ["--name", "--image", "--registry-auth", "--tag", "--cpu"];
                        flags.contains(&p[0]) || ["--memory", "--disk"].contains(&p[0])
                    }) =>
            {
                self.vms.lock().unwrap().push(name.to_owned());
                if self.runners {
                    self.runner(name.to_owned());
                }
                String::new()
            }
            ["rm", name] => {
                self.vms.lock().unwrap().retain(|v| v != name);
                String::new()
            }
            _ => panic!("exe.dev was asked {cmd}"),
        }
    }

    /// The pass on VM `vm`: a proxy that names the VM, and the runner.
    fn runner(&self, vm: String) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let proxy = Router::new().fallback(forward).with_state((self.fleetd, vm.clone()));
        tokio::spawn(async move {
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            axum::serve(listener, proxy).await.unwrap();
        });
        let (passed, root, fleetd) = (self.passed.clone(), self.root.clone(), self.models.clone());
        std::thread::spawn(move || {
            let fleet: Arc<dyn RunnerFleet> = Arc::new(Http::new(&base).unwrap());
            let calls: Arc<dyn Calls> =
                Arc::new(InProcess { root, base: base.clone(), stopped: false.into(), fleetd });
            let out = pass(&fleet, &calls, &Launch::Thread).unwrap();
            passed.lock().unwrap().push((vm, out));
        });
    }
}

async fn exec(State(exe): State<Exe>, body: String) -> Response {
    let out = exe.answer(&body);
    let b64 = base64::engine::general_purpose::STANDARD.encode(out);
    let text = format!("{}\n{}\n", json!({"stdout": b64}), json!({"exit_code": 0}));
    (StatusCode::OK, [("content-type", "application/x-ndjson")], text).into_response()
}

/// The request to fleetd's port 8000 as from VM `vm`.
async fn forward(
    State((fleetd, vm)): State<(std::net::SocketAddr, String)>,
    req: Request,
) -> Response {
    relay(fleetd, vm, req).await
}

/// The request to fleetd's port 8000 as from the VM `new` made last.
async fn forward_latest(
    State((fleetd, vms)): State<(std::net::SocketAddr, Arc<Mutex<Vec<String>>>)>,
    req: Request,
) -> Response {
    let vm = vms.lock().unwrap().last().cloned().unwrap_or_default();
    relay(fleetd, vm, req).await
}

/// `req` to fleetd with its headers and `X-Exedev-Source-Vm: vm`, and
/// fleetd's answer with its headers.
async fn relay(fleetd: std::net::SocketAddr, vm: String, req: Request) -> Response {
    const HOP: [&str; 4] = ["host", "content-length", "transfer-encoding", "connection"];
    let (parts, body) = req.into_parts();
    let body: Bytes = axum::body::to_bytes(body, 64 << 20).await.unwrap();
    let url = format!("http://{fleetd}{}", parts.uri);
    let method = reqwest::Method::from_bytes(parts.method.as_str().as_bytes()).unwrap();
    let mut out = reqwest::Client::new().request(method, url);
    for (name, value) in &parts.headers {
        if !HOP.contains(&name.as_str()) {
            out = out.header(name.as_str(), value.as_bytes());
        }
    }
    if !parts.headers.contains_key("content-type") {
        out = out.header("content-type", "application/json");
    }
    let res = out.header("x-exedev-source-vm", vm).body(body.to_vec()).send().await.unwrap();
    let status = StatusCode::from_u16(res.status().as_u16()).unwrap();
    let mut answer = Response::builder().status(status);
    for (name, value) in res.headers() {
        if !HOP.contains(&name.as_str()) {
            answer = answer.header(name.as_str(), value.as_bytes());
        }
    }
    answer.body(axum::body::Body::from(res.bytes().await.unwrap())).unwrap()
}

/// Each agent call as `agentd proc-call` runs it: its own data directory
/// and log, here in this process; with `fleetd` its model is fleetd's
/// proxy and its log replicates there, else a model that ends the turn.
struct InProcess {
    root: PathBuf,
    /// The pass's way to fleetd, for the push of the call's log at its end.
    base: String,
    stopped: std::sync::atomic::AtomicBool,
    fleetd: Option<String>,
}

impl Calls for InProcess {
    fn run(&self, call: &AgentCall) -> Result<ChildOutcome, String> {
        let dir = call.dir(&self.root);
        // On a VM, fleetd's integration host is fleetd; here it is `fleetd`.
        let call = match &self.fleetd {
            Some(base) => AgentCall {
                definition: call.definition.replace(PROXY_URL, &format!("{base}/v1")),
                ..call.clone()
            },
            None => call.clone(),
        };
        call.write(&dir).map_err(|e| e.to_string())?;
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let clock = Arc::new(FakeClock::default());
            let dyn_clock: Arc<dyn Clock> = clock.clone();
            let env = env(&self.root, None);
            let prepared = create(&dir, None, &dyn_clock, &env).unwrap_or_else(|e| panic!("{e:?}"));
            let model = match &self.fleetd {
                Some(_) => Model::OpenRouter(None),
                None => Model::Fixed(Arc::new(Faux::new(vec![done()])) as Arc<dyn Provider>),
            };
            let options = Options {
                data: dir.clone(),
                binary: "agentd proc-call".into(),
                operator_uid: nix::unistd::getuid().as_raw(),
                clock: dyn_clock,
                model,
                sleep: Arc::new(FakeSleep::new(clock)),
                stderr: Arc::new(|_: &str| {}),
                env,
                fleetd: self.fleetd.clone(),
                exit: Box::new(|| panic!("the stop grace ended the process")),
                disk: |_| Ok(daffy_core::log::DiskSpace { free: 1 << 40, total: 1 << 41 }),
                subsession: Some(prepared),
                watch_every: Some(agentd::agent::POLL),
                machine: MachineArgs::default(),
                signer: None,
            };
            let mut agent = start(options, &Handle::current()).unwrap_or_else(|e| panic!("{e:?}"));
            agent.run().await.unwrap();
        });
        push_log(&self.base, &call, &dir, None)?;
        read_result(&dir)
    }

    fn stop(&self) {
        self.stopped.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    fn stopped(&self) -> bool {
        self.stopped.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// How [`World::build`] sets a world up.
pub(super) struct Setup<'a> {
    /// Each `new` starts the pass's runner.
    pub(super) runners: bool,
    /// The text of `nightly`.
    pub(super) script: &'a str,
    /// fleetd's model upstream: the agent calls' model requests go from
    /// the VM through fleetd's proxy to it. `None`: a scripted model in
    /// this process.
    pub(super) upstream: Option<String>,
}

/// A fleetd with procedures on, its exe.dev, and `nightly` saved.
pub(super) struct World {
    pub(super) fleet: Fleet,
    pub(super) exe: Exe,
    _rt: tokio::runtime::Runtime,
    _calls: tempfile::TempDir,
}

impl World {
    pub(super) fn new(runners: bool) -> Self {
        Self::build(&Setup { runners, script: NIGHTLY, upstream: None })
    }

    pub(super) fn build(setup: &Setup<'_>) -> Self {
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        let listener = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let fleet = Fleet::configured(
            |me| me,
            |s| {
                let p = &mut s.proc;
                (p.enable, p.exe_proc_url, p.fleet_vm) = (true, url, "f".into());
                (p.image, p.build, p.sweep_every) =
                    ("img".into(), "b".into(), Duration::from_hours(1));
                if let Some(upstream) = &setup.upstream {
                    s.upstream.clone_from(upstream);
                }
            },
        );
        let calls = tempfile::tempdir().unwrap();
        let root = calls.path().canonicalize().unwrap();
        std::fs::create_dir(root.join("home")).unwrap();
        let vms: Arc<Mutex<Vec<String>>> = Arc::default();
        let models = setup.upstream.as_ref().map(|_| {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let app = Router::new()
                .fallback(forward_latest)
                .with_state((fleet.agent_addr(), vms.clone()));
            rt.spawn(async move {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                axum::serve(listener, app).await.unwrap();
            });
            base
        });
        let exe = Exe {
            vms,
            seen: Arc::default(),
            passed: Arc::default(),
            fleetd: fleet.agent_addr(),
            root,
            runners: setup.runners,
            models: models.clone(),
        };
        let app = Router::new().route("/exec", post(exec)).with_state(exe.clone());
        rt.spawn(async move { axum::serve(listener, app).await.unwrap() });
        // The calls reach fleetd's proxy as `provider.base_url` of their base.
        let proxied = models.map(|_| format!("provider.base_url = \"{PROXY_URL}\"\n"));
        let pm = fleet.file("pm.toml", &format!("{PM}{}", proxied.unwrap_or_default()));
        let r = fleet.daffy(&["def", "add", "pm", path(&pm)]);
        assert_eq!(r.code, exit::OK, "{}", r.err);
        let file = fleet.file("nightly.js", setup.script);
        let r = fleet.daffy(&["proc", "add", "nightly", path(&file)]);
        assert_eq!(r.code, exit::OK, "{}", r.err);
        Self { fleet, exe, _rt: rt, _calls: calls }
    }

    pub(super) fn until(&self, what: &str, ok: impl Fn(&Exe) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !ok(&self.exe) {
            assert!(Instant::now() < deadline, "{what}: {:?}", self.exe.seen.lock().unwrap());
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn fleet_events(f: &Fleet) -> Vec<String> {
    let db = f.fleet().reader().unwrap();
    let rows = db.events(daffy_core::Seq(0), 1000).unwrap();
    rows.into_iter().map(|e| e.kind).filter(|k| k.starts_with("run")).collect()
}

/// Run 1's one pass in `status`, and its console line through `daffy proc logs`.
fn passes_and_logs(f: &Fleet, status: &Value) {
    let pass = &status["passes"][0];
    assert_eq!((pass["vm"].as_str(), pass["end"].as_str()), (Some("f-r1-pass1"), Some("done")));
    let logs = f.daffy(&["proc", "logs", "1"]);
    assert_eq!(logs.code, exit::OK, "{}", logs.err);
    assert!(logs.out.ends_with("  p1  night 21\n"), "{}", logs.out);
    let followed = doc(&f.daffy(&["--json", "proc", "logs", "1", "--follow"]));
    assert_eq!((followed["seq"].as_u64(), followed["line"].as_str()), (Some(1), Some("night 21")));
}

#[test]
fn proc_run_wait_runs_the_script_on_its_own_vm_and_prints_the_result() {
    let w = World::new(true);
    let r = w.fleet.daffy(&["proc", "run", "nightly", "--args", r#"{"x": 21}"#, "--wait"]);
    assert_eq!(r.code, exit::OK, "{}", r.err);
    let result: Value = serde_json::from_str(&r.out).unwrap();
    assert_eq!(result, json!({ "text": "done", "n": 42 }));
    w.until("the VM goes", |e| e.names().is_empty());
    let seen = w.exe.seen.lock().unwrap().clone();
    assert!(seen.iter().any(|c| c.starts_with("new --name f-r1-pass1 --image img:b")), "{seen:?}");
    assert!(seen.contains(&"rm f-r1-pass1".to_owned()), "{seen:?}");
    w.until("the runner ends", |e| !e.passed.lock().unwrap().is_empty());
    let passed = w.exe.passed.lock().unwrap().clone();
    assert!(matches!(&passed[..], [(vm, Passed::Ended(_))] if vm == "f-r1-pass1"), "{passed:?}");
    let status = doc(&w.fleet.daffy(&["--json", "proc", "status", "1"]));
    assert_eq!(status["run"]["status"], "succeeded");
    let calls: Vec<_> =
        status["journal"].as_array().unwrap().iter().map(|c| c["name"].clone()).collect();
    assert_eq!(calls, [json!("agent"), json!("double")]);
    passes_and_logs(&w.fleet, &status);
    assert_eq!(
        fleet_events(&w.fleet),
        ["run_queued", "run_pass_started", "run_pass_ended", "run_ended"],
    );
    // The agent call's log is the call's own, and fleetd has all of it.
    let call = AgentCall {
        run: 1,
        epoch: 1,
        n: 1,
        tries: 1,
        definition: String::new(),
        prompt: String::new(),
    };
    let last = |db: &std::path::Path| {
        let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
        daffy_core::log::Store::open(db, clock).unwrap().last_seq().unwrap()
    };
    let replica = w.fleet.fleet().data().join(format!("replicas/{}.db", call.path()));
    assert_eq!(last(&call.dir(&w.exe.root).join(agentd::startup::DB)), last(&replica));
}

#[test]
fn proc_cancel_ends_a_run_and_its_vm_and_wait_says_so() {
    let w = World::new(false);
    let (started, json) = std::thread::scope(|s| {
        let waiting = s.spawn(|| w.fleet.daffy(&["proc", "run", "nightly", "--wait"]));
        w.until("the VM", |e| e.names() == ["f-r1-pass1"]);
        let json = s.spawn(|| w.fleet.daffy(&["--json", "proc", "run", "nightly", "--wait"]));
        w.until("run 2", |_| w.fleet.daffy(&["proc", "status", "2"]).code == exit::OK);
        // Run 2 is queued behind run 1: cancelled first, it never gets a VM.
        for run in ["2", "1"] {
            let r = w.fleet.daffy(&["proc", "cancel", run, "--reason", "enough"]);
            assert_eq!((r.code, r.out.as_str()), (exit::OK, ""), "{}", r.err);
        }
        (waiting.join().unwrap(), json.join().unwrap())
    });
    assert_eq!(started.code, exit::ERROR);
    assert!(started.err.contains("run 1 cancelled: operator: enough"), "{}", started.err);
    assert_eq!(json.code, exit::ERROR);
    let failed = doc(&json);
    let fields = ["success", "code", "run", "status", "result", "error_code", "error"];
    assert_eq!(
        fields.map(|k| failed[k].clone()),
        [
            json!(false),
            json!("run_cancelled"),
            json!(2),
            json!("cancelled"),
            json!(null),
            json!("operator"),
            json!("enough")
        ],
        "{failed}"
    );
    w.until("the VM goes", |e| e.names().is_empty());
    let again = doc(&w.fleet.daffy(&["--json", "proc", "cancel", "1"]));
    assert_eq!(again["code"], "conflict");
    assert_eq!(w.fleet.daffy(&["proc", "cancel", "1"]).code, exit::CONFLICT);
    let r = w.fleet.daffy(&["proc", "run", "nightly"]);
    assert_eq!((r.code, r.out.as_str()), (exit::OK, "3\n"));
    let r = w.fleet.daffy(&["proc", "run", "nightly", "--args", "{x"]);
    assert_eq!(r.code, exit::INVALID, "{}", r.err);
    assert_eq!(w.fleet.daffy(&["proc", "run", "weekly"]).code, exit::NOT_FOUND);
}

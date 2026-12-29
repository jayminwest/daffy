//! The `procedure_vms` feature through the real start, with a fake
//! `daffy-exe-proc` (`fleetd/procedures.md`, "Run VMs", "Tests"): create,
//! finish, the cap, the sweep and an outage. Nothing reaches a network.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use base64::Engine as _;
use clap::Parser as _;
use daffy_core::FakeClock;
use daffy_core::fleet::Actor;
use daffy_core::fleet::procedures::{self as procs, Rules};
use daffy_core::procedure::journal::RunId;
use daffy_core::procedure::passes::End;
use daffy_core::procedure::runs::{self, NewRun};
use daffy_core::procedure::vms::VmSize;
use serde_json::json;

use super::options;
use crate::features::procedure_vms::{self, ProcVms, Swept};
use crate::features::procedures::{FEATURE as PROCEDURES, RUNS};
use crate::{Feature, Fleetd, features};

const FEATURES: &[Feature] = &[
    features::base::FEATURE,
    features::supervision::FEATURE,
    PROCEDURES,
    RUNS,
    procedure_vms::FEATURE,
];

/// The procedure every run of these tests is of.
const NIGHTLY: &str = "export const meta = { name: \"nightly\" };\n\
                       export default async function (input) { return 1; }\n";

/// exe.dev's `/exec` as `daffy-exe-proc` reaches it: `ls --json`, `new`
/// (tags the VM; exits 1 for image `missing` and, as exe.dev does, for a
/// flag `new` does not have) and `rm` (exits 1 for a VM
/// it does not have, or one in `stuck`). 502 while `down`, and for the
/// first `fail_next` requests.
/// A VM: its name and tags.
type Vm = (String, Vec<String>);

#[derive(Clone, Default)]
pub(super) struct FakeExe {
    pub(super) vms: Arc<Mutex<Vec<Vm>>>,
    seen: Arc<Mutex<Vec<String>>>,
    stuck: Arc<Mutex<Vec<String>>>,
    pub(super) down: Arc<Mutex<bool>>,
    /// The requests that answer 502, while it is over 0.
    pub(super) fail_next: Arc<Mutex<u32>>,
    /// Set: the next `new` answers once it fires.
    hold_new: Arc<Mutex<Option<tokio::sync::oneshot::Receiver<()>>>>,
}

impl FakeExe {
    fn add(&self, name: &str, tag: &str) {
        self.vms.lock().unwrap().push((name.into(), vec![tag.into()]));
    }

    /// Whether this request answers 502: while `down`, or for the first
    /// `fail_next` requests.
    fn fails(&self) -> bool {
        if *self.down.lock().unwrap() {
            return true;
        }
        let mut left = self.fail_next.lock().unwrap();
        if *left == 0 {
            return false;
        }
        *left -= 1;
        true
    }

    pub(super) fn names(&self) -> Vec<String> {
        self.vms.lock().unwrap().iter().map(|v| v.0.clone()).collect()
    }

    pub(super) fn seen(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }

    fn answer(&self, cmd: &str) -> (String, i64) {
        let words: Vec<&str> = cmd.split(' ').collect();
        let mut vms = self.vms.lock().unwrap();
        match words[..] {
            ["ls", "--json"] => {
                let list: Vec<_> =
                    vms.iter().map(|(n, t)| json!({"vm_name": n, "tags": t})).collect();
                (json!({ "vms": list }).to_string(), 0)
            }
            ["new", "--name", name, "--image", image, ..]
                if !image.starts_with("missing") && new_flags_known(&words) =>
            {
                let tag = words.windows(2).find(|w| w[0] == "--tag").map(|w| w[1].to_owned());
                vms.push((name.into(), tag.into_iter().collect()));
                (String::new(), 0)
            }
            ["rm", name] if !self.stuck.lock().unwrap().iter().any(|s| s == name) => {
                let before = vms.len();
                vms.retain(|v| v.0 != name);
                (String::new(), i64::from(vms.len() == before))
            }
            _ => (String::new(), 1),
        }
    }
}

/// Whether each flag of a `new` line is one exe.dev's `new` has
/// (`ssh exe.dev help new`), with a value: no `--size`.
pub(super) fn new_flags_known(words: &[&str]) -> bool {
    const FLAGS: [&str; 7] =
        ["--name", "--image", "--registry-auth", "--tag", "--cpu", "--memory", "--disk"];
    let pairs = words[1..].chunks(2);
    words.len() % 2 == 1 && pairs.into_iter().all(|p| p.len() == 2 && FLAGS.contains(&p[0]))
}

/// Serves `exe` as exe.dev's `/exec`; its base URL.
pub(super) async fn serve(exe: &FakeExe) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new().route("/exec", post(exec)).with_state(exe.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

async fn exec(State(f): State<FakeExe>, body: String) -> Response {
    if f.fails() {
        return (StatusCode::BAD_GATEWAY, "bad gateway").into_response();
    }
    f.seen.lock().unwrap().push(body.clone());
    let held = if body.starts_with("new ") { f.hold_new.lock().unwrap().take() } else { None };
    if let Some(held) = held {
        let _ = held.await;
    }
    let (out, code) = f.answer(&body);
    let b64 = base64::engine::general_purpose::STANDARD.encode(out);
    let text = format!("{}\n{}\n", json!({"stdout": b64}), json!({"exit_code": code}));
    (StatusCode::OK, [("content-type", "application/x-ndjson")], text).into_response()
}

pub(super) struct World {
    pub(super) fleetd: Fleetd,
    pub(super) exe: FakeExe,
    pub(super) clock: Arc<FakeClock>,
    _dir: tempfile::TempDir,
}

impl World {
    pub(super) async fn new(set: impl FnOnce(&mut crate::Settings)) -> Self {
        let exe = FakeExe::default();
        let url = serve(&exe).await;
        let dir = tempfile::tempdir().unwrap();
        let auth = dir.path().join("registry-auth");
        std::fs::write(&auth, "u:tok\n").unwrap();
        let clock = Arc::new(FakeClock::default());
        let mut o = options(&dir.path().join("data"), &clock, FEATURES);
        std::fs::create_dir(&o.data).unwrap();
        let p = &mut o.settings.proc;
        p.enable = true;
        p.exe_proc_url = url;
        p.fleet_vm = "f".into();
        p.image = "img".into();
        p.build = "b".into();
        p.registry_auth = Some(auth);
        p.sweep_every = Duration::from_hours(1);
        set(&mut o.settings);
        let enabled = o.settings.proc.enable;
        let fleetd = crate::start(o).await.unwrap();
        fleetd
            .fleet()
            .write(|db| {
                Ok(procs::add(db, "nightly", NIGHTLY, &Actor::Operator, "", &Rules::default())
                    .unwrap())
            })
            .unwrap();
        let w = Self { fleetd, exe, clock, _dir: dir };
        if enabled {
            // The sweep at start, before a test makes VMs it could race with.
            w.wait_for("ls --json").await;
        }
        w
    }

    async fn wait_for(&self, cmd: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !self.exe.seen().iter().any(|c| c == cmd) && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    pub(super) fn vms(&self) -> ProcVms {
        ProcVms::new(self.fleetd.fleet())
    }

    pub(super) fn run(&self) -> RunId {
        let new = NewRun {
            procedure: "nightly".into(),
            version: 1,
            trigger: "manual".into(),
            actor: "operator".into(),
            input: json!({}),
            seed: [0; 32],
            depth: 0,
            fork_of: None,
        };
        self.fleetd
            .fleet()
            .write(|db| db.transaction(|tx| Ok(runs::insert(tx, &new).unwrap())))
            .unwrap()
    }

    fn kinds(&self) -> Vec<String> {
        let db = self.fleetd.fleet().reader().unwrap();
        let rows = db.events(daffy_core::Seq(0), 1000).unwrap();
        let setup = ["fleetd_started", "procedure_saved"];
        rows.into_iter().map(|e| e.kind).filter(|k| !setup.contains(&k.as_str())).collect()
    }

    fn alerts(&self) -> Vec<String> {
        let db = self.fleetd.fleet().reader().unwrap();
        let rows = db.events(daffy_core::Seq(0), 1000).unwrap();
        rows.iter()
            .filter_map(|e| e.payload::<daffy_core::fleet::Alert>().unwrap())
            .map(|a| a.code)
            .collect()
    }

    fn removed_at(&self, run: i64) -> Option<i64> {
        let db = self.fleetd.fleet().reader().unwrap();
        db.db()
            .query_row("SELECT vm_removed FROM run_passes WHERE run = ?1", [run], |r| r.get(0))
            .unwrap()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pass_gets_one_tagged_vm_of_fleetds_build_and_loses_it_at_its_end() {
    let w = World::new(|_| {}).await;
    let run = w.run();
    let pass = w.vms().create(run, 1).await.unwrap();
    assert_eq!((pass.vm.as_str(), pass.pass, pass.epoch), ("f-r1-pass1", 1, 1));
    assert!(w.exe.seen().contains(
        &"new --name f-r1-pass1 --image img:b --registry-auth u:tok --tag daffy-proc".to_owned()
    ));
    assert_eq!(
        *w.exe.vms.lock().unwrap(),
        [("f-r1-pass1".to_owned(), vec!["daffy-proc".to_owned()])]
    );
    assert!(w.vms().finish(run, 1, End::Done).await.unwrap());
    assert_eq!(w.exe.names(), Vec::<String>::new());
    assert!(w.removed_at(1).is_some());
    // Ended once: a second finish does nothing.
    assert!(!w.vms().finish(run, 1, End::Done).await.unwrap());
    assert_eq!(w.kinds(), ["run_pass_started", "run_pass_ended", "proc_vm_removed"]);
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_procedures_vm_size_reaches_new_as_exe_devs_flags() {
    let large = VmSize::parse("large:cpu=4:memory=8GB:disk=40GB").unwrap();
    let w = World::new(|s| s.proc.sizes = vec![VmSize::default_size(), large]).await;
    let big = "export const meta = { name: \"big\", vm: { size: \"large\" } };\n\
               export default async function (input) { return 1; }\n";
    let rules = Rules { sizes: vec!["default".into(), "large".into()], ..Rules::default() };
    let fleet = w.fleetd.fleet();
    fleet
        .write(|db| Ok(procs::add(db, "big", big, &Actor::Operator, "", &rules).unwrap()))
        .unwrap();
    let new = NewRun {
        procedure: "big".into(),
        version: 1,
        trigger: "manual".into(),
        actor: "operator".into(),
        input: json!({}),
        seed: [0; 32],
        depth: 0,
        fork_of: None,
    };
    let run = fleet.write(|db| db.transaction(|tx| Ok(runs::insert(tx, &new).unwrap()))).unwrap();
    w.vms().create(run, 1).await.unwrap();
    let seen = w.exe.seen();
    let want = "new --name f-r1-pass1 --image img:b --cpu 4 --memory 8GB --disk 40GB --registry-auth u:tok --tag daffy-proc";
    assert!(seen.iter().any(|c| c == want), "{seen:?}");
    assert_eq!(w.exe.names(), ["f-r1-pass1"]);
    // A size the fleet dropped since the save fails as a failed `new`.
    w.fleetd.stop().await;
    let w = World::new(|_| {}).await;
    let fleet = w.fleetd.fleet();
    fleet
        .write(|db| Ok(procs::add(db, "big", big, &Actor::Operator, "", &rules).unwrap()))
        .unwrap();
    let run = fleet.write(|db| db.transaction(|tx| Ok(runs::insert(tx, &new).unwrap()))).unwrap();
    let e = w.vms().create(run, 1).await.unwrap_err();
    assert!(e.code == "vm_failed" && e.error.contains("daffy.fleet.proc.sizes"), "{e:?}");
    w.fleetd.stop().await;
}

#[test]
fn the_fake_exe_refuses_a_flag_new_does_not_have() {
    let ok = "new --name a --image i:b --cpu 2 --memory 4GB --disk 20GB --tag daffy-proc";
    assert!(new_flags_known(&ok.split(' ').collect::<Vec<_>>()));
    for bad in ["new --name a --image i:b --size large", "new --name a --image i:b --tag"] {
        assert!(!new_flags_known(&bad.split(' ').collect::<Vec<_>>()), "{bad}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_cancelled_while_new_runs_loses_its_vm_when_new_returns() {
    let w = World::new(|_| {}).await;
    let (go, held) = tokio::sync::oneshot::channel();
    *w.exe.hold_new.lock().unwrap() = Some(held);
    let run = w.run();
    let vms = w.vms();
    let create = tokio::spawn(async move { vms.create(run, 1).await });
    let deadline = Instant::now() + Duration::from_secs(10);
    while !w.exe.seen().iter().any(|c| c.starts_with("new ")) && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // The cancel ends the pass; its `rm` finds no VM yet.
    assert!(!w.vms().finish(run, 1, End::Cancelled).await.unwrap());
    go.send(()).unwrap();
    create.await.unwrap().unwrap();
    assert_eq!(w.exe.names(), Vec::<String>::new());
    assert!(w.removed_at(1).is_some());
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn at_max_vms_a_second_run_gets_no_vm_until_the_first_ends() {
    let w = World::new(|s| s.proc.max_vms = 1).await;
    let (a, b) = (w.run(), w.run());
    w.vms().create(a, 1).await.unwrap();
    assert_eq!(w.vms().free().await.unwrap(), 0);
    let e = w.vms().create(b, 1).await.unwrap_err();
    assert_eq!(e.code, "no_slot", "{e:?}");
    assert_eq!(w.exe.names(), ["f-r1-pass1"]);
    w.vms().finish(a, 1, End::Done).await.unwrap();
    assert_eq!(w.vms().free().await.unwrap(), 1);
    assert_eq!(w.vms().create(b, 1).await.unwrap().vm, "f-r2-pass1");
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_missing_image_fails_the_pass_and_names_the_image() {
    let w = World::new(|s| s.proc.image = "missing/proc".into()).await;
    let run = w.run();
    let e = w.vms().create(run, 1).await.unwrap_err();
    assert_eq!(e.code, "vm_failed");
    assert!(e.error.contains("missing/proc:b") && !e.error.contains("tok"), "{}", e.error);
    let db = w.fleetd.fleet().reader().unwrap();
    let end: String =
        db.db().query_row("SELECT end FROM run_passes WHERE run = 1", [], |r| r.get(0)).unwrap();
    assert_eq!(end, "vm_failed");
    assert_eq!(w.vms().free().await.unwrap(), 3);
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_sweep_removes_only_its_own_vms_with_no_live_pass() {
    let w = World::new(|_| {}).await;
    let (a, b, c) = (w.run(), w.run(), w.run());
    w.vms().create(a, 1).await.unwrap();
    // b's rm fails at its end: the sweep retries it.
    w.vms().create(b, 1).await.unwrap();
    w.exe.stuck.lock().unwrap().push("f-r2-pass1".into());
    assert!(!w.vms().finish(b, 1, End::Done).await.unwrap());
    w.exe.stuck.lock().unwrap().clear();
    // c's runner has asked, then its VM went away.
    w.vms().create(c, 1).await.unwrap();
    assert!(w.vms().seen(c, 1, "rt".into()).await.unwrap());
    w.exe.vms.lock().unwrap().retain(|v| v.0 != "f-r3-pass1");
    for (name, tag) in [
        ("f-r7-pass1", "daffy-proc"),
        ("f-r8-pass1", "daffy-agent"),
        ("pm", "daffy-proc"),
        ("g-r1-pass1", "daffy-proc"),
        ("f-r07-pass1", "daffy-proc"),
    ] {
        w.exe.add(name, tag);
    }
    let swept = w.vms().sweep().await.unwrap();
    let removed = vec!["f-r2-pass1".to_owned(), "f-r7-pass1".to_owned()];
    assert_eq!(swept, Swept { removed, unlisted: vec![(c, 1)] });
    assert_eq!(w.exe.names(), ["f-r1-pass1", "f-r8-pass1", "pm", "g-r1-pass1", "f-r07-pass1"]);
    assert!(w.removed_at(2).is_some());
    assert_eq!(w.alerts(), ["proc_vm_orphan"]);
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_outage_of_daffy_exe_proc_raises_one_alert_and_fails_each_new() {
    let w = World::new(|_| {}).await;
    *w.exe.down.lock().unwrap() = true;
    let (a, b) = (w.run(), w.run());
    assert_eq!(w.vms().create(a, 1).await.unwrap_err().code, "vm_failed");
    assert_eq!(w.vms().create(b, 1).await.unwrap_err().code, "vm_failed");
    assert_eq!(w.vms().sweep().await.unwrap_err().code, "exe_proc_down");
    assert_eq!(w.alerts(), ["exe_proc_down"]);
    *w.exe.down.lock().unwrap() = false;
    assert_eq!(w.vms().sweep().await.unwrap(), Swept::default());
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pass_whose_runner_never_asks_is_overdue_at_boot_timeout() {
    let w = World::new(|s| s.proc.boot_timeout = Duration::from_mins(5)).await;
    let (a, b) = (w.run(), w.run());
    w.vms().create(a, 1).await.unwrap();
    w.vms().create(b, 1).await.unwrap();
    w.vms().seen(b, 1, "rt".into()).await.unwrap();
    w.clock.advance(Duration::from_mins(5));
    let late: Vec<_> = w.vms().overdue().await.unwrap().into_iter().map(|p| p.run).collect();
    assert_eq!(late, [a]);
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_sweep_runs_at_start_only_when_procedures_are_on() {
    let on = World::new(|_| {}).await;
    assert_eq!(on.exe.seen(), ["ls --json"]);
    on.fleetd.stop().await;
    let off = World::new(|s| s.proc.enable = false).await;
    let e = off.vms().create(off.run(), 1).await.unwrap_err();
    assert_eq!(e.code, "disabled");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(off.exe.seen(), Vec::<String>::new());
    off.fleetd.stop().await;
}

#[test]
fn the_flags_set_the_proc_settings() {
    let creds = std::path::Path::new("/run/credentials/fleetd.service");
    let s = proc_args(&["fleetd"]).settings(Some(creds), || panic!("not asked")).unwrap();
    assert!(!s.enable);
    assert_eq!(s.exe_proc_url, "https://daffy-exe-proc.int.exe.xyz");
    assert_eq!(s.registry_auth, Some(creds.join("registry-auth")));
    assert_eq!((s.max_vms, s.sizes.as_slice()), (3, [VmSize::default_size()].as_slice()));
    assert_eq!((s.boot_timeout, s.sweep_every), (Duration::from_mins(5), Duration::from_mins(5)));
    let on = ["fleetd", "--proc-enable", "--proc-image", "ghcr.io/o/daffy-proc"];
    let s = proc_args(&on).settings(None, || Ok("daffy-fleet".into())).unwrap();
    assert_eq!((s.enable, s.fleet_vm.as_str(), s.registry_auth), (true, "daffy-fleet", None));
    let e = proc_args(&["fleetd", "--proc-enable"]).settings(None, || Ok("h".into())).unwrap_err();
    assert!(e.contains("--proc-image"), "{e}");
    let args = [
        "fleetd",
        "--proc-exe-url",
        "http://x/",
        "--fleet-vm",
        "fv",
        "--proc-max-vms",
        "1",
        "--proc-boot-timeout",
        "90s",
        "--proc-sweep-every",
        "1m",
        "--proc-registry-auth",
        "/a",
    ];
    let s = proc_args(&args).settings(None, || panic!("not asked")).unwrap();
    assert_eq!((s.exe_proc_url.as_str(), s.fleet_vm.as_str(), s.max_vms), ("http://x", "fv", 1));
    assert_eq!((s.boot_timeout, s.sweep_every), (Duration::from_secs(90), Duration::from_mins(1)));
    assert_eq!(s.registry_auth.as_deref(), Some(std::path::Path::new("/a")));
    let sized = ["fleetd", "--proc-sizes", "default,large:cpu=4:memory=8GB"];
    let s = proc_args(&sized).settings(None, || panic!("not asked")).unwrap();
    assert_eq!(s.sizes[1], VmSize::parse("large:memory=8GB:cpu=4").unwrap());
    assert_eq!(s.rules().sizes, ["default", "large"]);
    let only = ["fleetd", "--proc-sizes", "large:cpu=4"];
    let s = proc_args(&only).settings(None, || panic!("not asked")).unwrap();
    assert_eq!(s.rules().sizes, ["large", "default"]);
    let twice = ["fleetd", "--proc-sizes", "large:cpu=2,large:cpu=4"];
    let e = proc_args(&twice).settings(None, || panic!("not asked")).unwrap_err();
    assert!(e.contains("large twice") && e.contains("hint:"), "{e}");
}

fn proc_args(args: &[&str]) -> procedure_vms::ProcArgs {
    crate::Cli::try_parse_from(args).unwrap().proc
}

#[test]
fn the_limit_flags_default_to_the_spec_and_set_the_save_rules() {
    let s = proc_args(&["fleetd"]).settings(None, || panic!("not asked")).unwrap();
    assert_eq!((s.heartbeat, s.lost_after), (Duration::from_secs(10), Duration::from_mins(1)));
    assert_eq!((s.max_file, s.max_body, s.max_result), (256 * 1024, 256 * 1024, 64 * 1024));
    assert_eq!((s.max_tokens, s.url_rate, s.max_depth), (5, 60, 3));
    assert_eq!(s.rules(), Rules::default());
    let args = [
        "fleetd",
        "--proc-heartbeat",
        "5s",
        "--proc-lost-after",
        "20s",
        "--proc-max-timeout",
        "1h",
        "--proc-max-file",
        "1KB",
        "--proc-max-body",
        "2KB",
        "--proc-max-result",
        "3KB",
        "--proc-max-tokens",
        "2",
        "--proc-url-rate",
        "10",
        "--proc-max-depth",
        "1",
    ];
    let s = proc_args(&args).settings(None, || panic!("not asked")).unwrap();
    assert_eq!((s.heartbeat, s.lost_after), (Duration::from_secs(5), Duration::from_secs(20)));
    assert_eq!((s.max_body, s.max_result), (2048, 3072));
    assert_eq!((s.max_tokens, s.url_rate, s.max_depth), (2, 10, 1));
    let rules = Rules { max_timeout: Duration::from_hours(1), max_file: 1024, ..Rules::default() };
    assert_eq!(s.rules(), rules);
}

#[test]
fn bad_proc_flags_are_refused() {
    let slow = ["fleetd", "--proc-heartbeat", "1m", "--proc-lost-after", "1m"];
    let e = proc_args(&slow).settings(None, || panic!("not asked")).unwrap_err();
    assert!(e.contains("--proc-lost-after") && e.contains("hint:"), "{e}");
    for bad in [
        ["--proc-sizes", "big:size=2"],
        ["--proc-sizes", "big:cpu=0"],
        ["--proc-max-vms", "0"],
        ["--proc-sweep-every", "0s"],
        ["--proc-max-file", "0KB"],
        ["--proc-max-result", "64"],
        ["--proc-max-tokens", "0"],
        ["--proc-url-rate", "0"],
        ["--proc-max-depth", "0"],
        ["--proc-heartbeat", "0s"],
    ] {
        assert!(crate::Cli::try_parse_from(["fleetd", bad[0], bad[1]]).is_err(), "{bad:?}");
    }
}

//! `daffy def` against a real fleetd (`fleetd/definitions.md`, "Commands"
//! and "Tests"), started in-process on a temp data directory.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use daffy_core::FakeClock;
use daffy_core::testing::unused_port;
use tempfile::TempDir;

use super::{Run, daffy, json, path};
use crate::output::exit;

pub(super) const PM: &str =
    "name = \"pm\"\nidentity = \"you plan\"\nmodel = \"m\"\nprovider.upstream = \"x\"\n";

/// fleetd's settings with Slack, exe.dev, notify and the model upstream on a
/// closed local port that no other test gets: no test reaches a network.
fn offline() -> fleetd::Settings {
    let closed = format!("http://127.0.0.1:{}", unused_port());
    let mut s = fleetd::Settings::new("https://fleet.example.exe.xyz");
    s.slack_url.clone_from(&closed);
    s.exe_api_url.clone_from(&closed);
    s.notify_url = format!("{closed}/");
    s.upstream = format!("{closed}/v1/messages");
    s
}

/// A running fleetd and a directory for definition files.
pub(super) struct Fleet {
    pub dir: TempDir,
    fleetd: Option<fleetd::Fleetd>,
    runtime: tokio::runtime::Runtime,
}

impl Fleet {
    pub fn start() -> Self {
        Self::start_with(|me| me)
    }

    /// A fleetd whose operator is `operator(<this user's uid>)`.
    pub fn start_with(operator: fn(u32) -> u32) -> Self {
        Self::configured(operator, |_| {})
    }

    /// As [`Fleet::start_with`], with `set` applied to the offline settings.
    pub fn configured(operator: fn(u32) -> u32, set: impl FnOnce(&mut fleetd::Settings)) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("fleet")).unwrap();
        let options = fleetd::Options {
            data: dir.path().join("fleet"),
            listen: "127.0.0.1:0".parse().unwrap(),
            public_listen: "127.0.0.1:0".parse().unwrap(),
            operator_uid: operator(std::fs::metadata(dir.path()).unwrap().uid()),
            clock: Arc::new(FakeClock::default()),
            features: fleetd::features::FEATURES,
            settings: offline(),
        };
        let mut options = options;
        set(&mut options.settings);
        let fleetd = runtime.block_on(fleetd::start(options)).unwrap();
        Self { dir, fleetd: Some(fleetd), runtime }
    }

    pub fn data(&self) -> &Path {
        self.fleet().data()
    }

    pub fn fleet(&self) -> &fleetd::Fleet {
        self.fleetd.as_ref().unwrap().fleet()
    }

    /// fleetd's port 8000.
    pub fn agent_addr(&self) -> std::net::SocketAddr {
        self.fleetd.as_ref().unwrap().agent_addr()
    }

    /// Writes `text` to a file and returns its path.
    pub fn file(&self, name: &str, text: &str) -> PathBuf {
        let p = self.dir.path().join(name);
        std::fs::write(&p, text).unwrap();
        p
    }

    /// `daffy <args> --fleet <dir>`.
    pub fn daffy(&self, args: &[&str]) -> Run {
        let mut all = args.to_vec();
        all.extend(["--fleet", path(self.data())]);
        daffy(&all)
    }
}

impl Drop for Fleet {
    fn drop(&mut self) {
        if let Some(f) = self.fleetd.take() {
            self.runtime.block_on(f.stop());
        }
    }
}

fn label(r: &Run) -> &str {
    r.out.trim_end()
}

/// A fleet with agent `pm` at version 2 (`role = "r"`, comment `a role`).
fn two_versions() -> Fleet {
    let f = Fleet::start();
    let pm = f.file("pm.toml", PM);
    let r = f.daffy(&["def", "add", "pm", path(&pm)]);
    assert_eq!(r.code, exit::OK, "{}", r.err);
    assert!(label(&r).starts_with("v1 (sha256:") && label(&r).len() == 24, "{}", r.out);
    let r = f.daffy(&["def", "push", "pm", path(&pm)]);
    assert_eq!((r.code, label(&r).starts_with("v1 ")), (exit::OK, true), "{}", r.out);
    assert!(r.err.starts_with("no change: the text equals v1"), "{}", r.err);
    let next = f.file("next.toml", &format!("{PM}version = 99\nrole = \"r\"\n"));
    let r = f.daffy(&["def", "push", "pm", path(&next), "-m", "a role"]);
    assert!(label(&r).starts_with("v2 (sha256:"), "{}{}", r.out, r.err);
    assert_eq!(r.err, "");
    f
}

#[test]
fn add_and_push_print_each_version() {
    two_versions();
}

#[test]
fn show_log_diff_and_revert() {
    let f = two_versions();
    let r = f.daffy(&["def", "show", "pm"]);
    assert_eq!(
        r.out,
        "name = \"pm\"\nidentity = \"you plan\"\nmodel = \"m\"\nprovider.upstream = \"x\"\nversion = 2\nrole = \"r\"\n"
    );
    let r = f.daffy(&["def", "show", "pm", "--version", "1"]);
    assert!(r.out.starts_with("name = \"pm\"\nversion = 1\n"), "{}", r.out);
    let r = f.daffy(&["def", "log", "pm"]);
    assert_eq!(
        r.out,
        "v1  2026-01-01 00:00 +00:00  operator\nv2  2026-01-01 00:00 +00:00  operator  a role\n"
    );
    let r = f.daffy(&["def", "diff", "pm", "1", "2"]);
    assert!(r.out.starts_with("fields: role\n"), "{}", r.out);
    assert!(
        r.out.contains("\n- version = 1\n") && r.out.contains("\n+ version = 2\n"),
        "{}",
        r.out
    );
    let r = f.daffy(&["def", "revert", "pm", "1", "-m", "undo"]);
    assert!(label(&r).starts_with("v3 (sha256:"), "{}", r.out);
    let r = f.daffy(&["def", "diff", "pm", "1", "3"]);
    assert!(r.out.starts_with("fields: none\n"), "{}", r.out);

    let doc = json(&f.daffy(&["--json", "def", "log", "pm"]));
    assert_eq!((doc["success"].as_bool(), doc["command"].as_str()), (Some(true), Some("def log")));
    assert_eq!(doc["versions"][2]["saved_by"], "revert");
    assert_eq!(doc["latest"], 3);
}

#[test]
fn a_push_that_fails_a_check_exits_5_names_the_field_and_adds_no_version() {
    let f = Fleet::start();
    f.daffy(&["def", "add", "pm", path(&f.file("pm.toml", PM))]);
    let typo = f.file("typo.toml", &format!("{PM}[tools]\nenabeld = [\"read\"]\n"));
    let r = f.daffy(&["def", "push", "pm", path(&typo)]);
    assert_eq!((r.code, r.out.as_str()), (exit::INVALID, ""));
    assert!(r.err.starts_with("✗ the definition is not valid:\ntools.enabeld"), "{}", r.err);
    assert!(r.err.contains("tools.enabled"), "{}", r.err);
    let hook = format!("{PM}[[hooks.pre_step]]\nname = \"h\"\ncmd = [\"/opt/hooks/h\"]\n");
    let r = f.daffy(&["def", "push", "pm", path(&f.file("hook.toml", &hook))]);
    assert_eq!(r.code, exit::INVALID);
    assert!(r.err.contains("\"/opt/hooks/h\": is not a path in /nix/store"), "{}", r.err);
    let doc = json(&f.daffy(&["--json", "def", "push", "pm", path(&typo)]));
    assert_eq!((doc["success"].as_bool(), doc["code"].as_str()), (Some(false), Some("invalid")));
    assert_eq!(f.daffy(&["def", "log", "pm"]).out.lines().count(), 1);
}

#[test]
fn missing_agents_versions_and_files_exit_3_and_a_second_add_4() {
    let f = Fleet::start();
    let pm = f.file("pm.toml", PM);
    let r = f.daffy(&["def", "push", "pm", path(&pm)]);
    assert_eq!(r.code, exit::NOT_FOUND);
    assert!(r.err.contains("daffy def add pm"), "{}", r.err);
    assert_eq!(f.daffy(&["def", "add", "pm", path(&pm)]).code, exit::OK);
    assert_eq!(f.daffy(&["def", "add", "pm", path(&pm)]).code, exit::CONFLICT);
    assert_eq!(f.daffy(&["def", "show", "pm", "--version", "4"]).code, exit::NOT_FOUND);
    let r = f.daffy(&["def", "add", "ops", "/no/such/file.toml"]);
    assert_eq!(r.code, exit::NOT_FOUND);
    assert!(r.err.starts_with("✗ file /no/such/file.toml not found"), "{}", r.err);
    let r = f.daffy(&["def", "show", "Not-An-Agent"]);
    assert_eq!(r.code, exit::INVALID, "{}", r.err);
}

#[test]
fn with_fleetd_down_def_exits_9_and_names_the_socket() {
    let dir = tempfile::tempdir().unwrap();
    let r = daffy(&["def", "log", "pm", "--fleet", path(dir.path())]);
    assert_eq!(r.code, exit::FLEETD_DOWN);
    assert!(r.err.starts_with("✗ fleetd is not running: there is no socket\n"), "{}", r.err);
    assert!(r.err.contains(&format!("{}/fleetd.sock", dir.path().display())), "{}", r.err);
    let doc = json(&daffy(&["--json", "def", "log", "pm", "--fleet", path(dir.path())]));
    assert_eq!(doc["code"], "fleetd_down");
}

#[test]
fn a_user_that_is_not_the_operator_gets_not_operator_and_exit_1() {
    let f = Fleet::start_with(|me| me.wrapping_add(1));
    let r = f.daffy(&["def", "log", "pm"]);
    assert_eq!(r.code, exit::ERROR, "{}", r.err);
    assert!(r.err.starts_with("✗ uid "), "{}", r.err);
    assert!(r.err.contains(" is not the operator; fleetd answers only "), "{}", r.err);
    assert!(r.err.trim_end().ends_with(", without sudo"), "{}", r.err);
    assert_eq!(json(&f.daffy(&["--json", "fleet", "status"]))["code"], "not_operator");
}

#[test]
fn a_socket_this_user_may_not_open_is_not_operator() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("fleetd.sock");
    let _listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::os::unix::net::UnixStream::connect(&sock).is_ok() {
        return; // root: the mode does not keep it out
    }
    let r = daffy(&["def", "log", "pm", "--fleet", path(dir.path())]);
    assert_eq!(r.code, exit::ERROR, "{}", r.err);
    assert!(r.err.starts_with("✗ this user may not use fleetd's socket "), "{}", r.err);
    assert!(r.err.contains("run daffy as the operator (exedev), without sudo"), "{}", r.err);
}

#[test]
fn slack_commands_ask_fleetd_and_name_each_fix() {
    let f = Fleet::start();
    let r = f.daffy(&["slack", "status"]);
    assert_eq!(
        (r.code, r.out.trim_end()),
        (exit::OK, "no Slack apps. Add one with daffy slack add <agent>.")
    );
    let doc = json(&f.daffy(&["--json", "slack", "status"]));
    assert_eq!(doc["apps"], serde_json::json!([]));
    let r = f.daffy(&["slack", "add", "pm"]);
    assert_eq!(r.code, exit::NOT_FOUND, "{}", r.err);
    f.daffy(&["def", "add", "pm", path(&f.file("pm.toml", PM))]);
    let r = f.daffy(&["slack", "add", "pm"]);
    assert!(r.err.starts_with("✗ fleetd has no Slack configuration token"), "{}", r.err);
    let r = f.daffy(&["slack", "config-token"]);
    assert_eq!(r.code, exit::INVALID, "{}", r.err);
    let mut all = vec!["slack", "config-token", "--fleet", path(f.data())];
    let r = super::daffy_with(&all, "fake-refresh\n", super::opts());
    assert!(r.err.contains("cannot reach Slack"), "{}", r.err);
    all.insert(0, "--json");
    let doc = json(&super::daffy_with(&all, "fake-refresh\n", super::opts()));
    assert_eq!(doc["code"], "unavailable");
}

/// A replica of `pm` whose last `agentd_started` names `binary`.
fn started(f: &Fleet, binary: &str) {
    use daffy_core::log::payloads::AgentdStarted;
    use daffy_core::log::{EventKind, NewEvent, Store};
    let file = daffy_core::replica::file(f.data(), "pm");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let mut store = match Store::open(&file, Arc::new(FakeClock::default())) {
        Ok(s) => s,
        Err(_) => Store::create(&file, "pm", Arc::new(FakeClock::default())).unwrap(),
    };
    let e = AgentdStarted {
        binary: binary.into(),
        definition: "v1".into(),
        down_ms: 0,
        in_flight: 0,
        poisoned: 0,
    };
    store.append(NewEvent::new(EventKind::AgentdStarted(e))).unwrap();
}

#[test]
fn push_warns_when_the_agent_runs_an_older_binary_than_fleetd() {
    let f = Fleet::start();
    assert_eq!(f.daffy(&["def", "add", "pm", path(&f.file("a.toml", PM))]).code, exit::OK);
    let mut n = 0;
    let mut push = |json: bool| {
        n += 1;
        let file = f.file("b.toml", &format!("{PM}role = \"r{n}\"\n"));
        let mut args = vec!["def", "push", "pm", path(&file)];
        if json {
            args.push("--json");
        }
        f.daffy(&args)
    };
    // No replica yet: nothing to compare.
    let r = push(false);
    assert_eq!((r.code, r.err.as_str()), (exit::OK, ""));
    assert_eq!(json(&push(true))["warning"], serde_json::Value::Null);

    started(&f, "agentd 0.0.0-old (a1b2c3d4e5f6)");
    let r = push(false);
    assert_eq!((r.code, label(&r).get(..2)), (exit::OK, Some("v4")));
    let want = "! pm runs agentd 0.0.0-old (a1b2c3d4e5f6), older than fleetd ";
    assert!(r.err.starts_with(want), "{}", r.err);
    let r = push(true);
    assert_eq!(r.err, "", "--json puts the warning in the envelope");
    let doc = json(&r);
    assert_eq!(doc["success"], true);
    assert!(doc["warning"].as_str().unwrap().contains("daffy-deploy"), "{doc}");

    started(&f, fleetd::BINARY);
    let r = push(false);
    assert_eq!((r.code, r.err.as_str()), (exit::OK, ""));
}

#[test]
fn revert_warns_like_push_when_the_agent_runs_an_older_binary() {
    let f = two_versions();
    let r = f.daffy(&["def", "revert", "pm", "1"]);
    assert_eq!((r.code, r.err.as_str()), (exit::OK, ""), "no replica: nothing to compare");
    started(&f, "agentd 0.0.0-old (a1b2c3d4e5f6)");
    let r = f.daffy(&["def", "revert", "pm", "2"]);
    assert_eq!((r.code, label(&r).get(..2)), (exit::OK, Some("v4")));
    assert!(r.err.starts_with("! pm runs agentd 0.0.0-old (a1b2c3d4e5f6), older than fleetd "));
    let doc = json(&f.daffy(&["--json", "def", "revert", "pm", "1"]));
    assert!(doc["warning"].as_str().unwrap().contains("daffy-deploy"), "{doc}");
    started(&f, fleetd::BINARY);
    let r = f.daffy(&["def", "revert", "pm", "2"]);
    assert_eq!((r.code, r.err.as_str()), (exit::OK, ""));
}

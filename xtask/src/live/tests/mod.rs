//! Offline tests: the parsers, the report, and each check's logic against
//! a scripted [`Shell`].

use std::cell::RefCell;
use std::time::{Duration, Instant};

use serde_json::json;

use super::parse::{self, Send};
use super::remote::{Output, Shell, Target};
use super::*;

mod children;
mod dashboard;
mod direct;
mod edge;
mod gateway;
mod git;
mod integrations;
mod peer;
mod pm;
mod primitives;
mod procs;
mod quiz;
mod shell;
mod slack;
mod token;
mod tool_exec;

/// Answers by the first rule whose host and script needle match; a rule
/// with several outputs gives them in order, then repeats the last.
#[derive(Default)]
struct Fake {
    rules: RefCell<Vec<(String, String, Vec<Output>)>>,
    calls: RefCell<Vec<(String, String)>>,
}

impl Fake {
    fn on(self, host: &str, needle: &str, outs: &[Output]) -> Self {
        self.rules.borrow_mut().push((host.into(), needle.into(), outs.to_vec()));
        self
    }

    fn ran(&self, needle: &str) -> usize {
        self.calls.borrow().iter().filter(|(_, s)| s.contains(needle)).count()
    }
}

impl Shell for Fake {
    fn run(&self, target: &Target, script: &str) -> Result<Output, String> {
        let label = target.label();
        self.calls.borrow_mut().push((label.clone(), script.into()));
        let mut rules = self.rules.borrow_mut();
        let rule = rules
            .iter_mut()
            .find(|(h, n, _)| label.starts_with(h.as_str()) && script.contains(n.as_str()));
        Ok(match rule {
            Some((_, _, outs)) if outs.len() > 1 => outs.remove(0),
            Some((_, _, outs)) => outs[0].clone(),
            None => Output {
                code: Some(127),
                stdout: String::new(),
                stderr: format!("no fake for {label}: {script}"),
            },
        })
    }
}

fn ok(stdout: &str) -> Output {
    Output { code: Some(0), stdout: stdout.into(), stderr: String::new() }
}

fn env(v: serde_json::Value) -> Output {
    let mut v = v;
    v["success"] = true.into();
    ok(&v.to_string())
}

fn opts() -> Options {
    Options {
        fleet: "fleet".into(),
        agent1: "agent-1".into(),
        agent2: "agent-2".into(),
        pm: "pm".into(),
        wait: Duration::from_secs(9),
        ..Options::default()
    }
}

fn nop(_: Duration) {}
fn quiet(_: &str) {}

fn ctx<'a>(shell: &'a Fake, opts: &'a Options) -> Ctx<'a> {
    Ctx { shell, opts, nonce: "N1".into(), pause: &nop, say: &quiet }
}

fn args(s: &str) -> Vec<String> {
    s.split_whitespace().map(str::to_owned).collect()
}

#[test]
fn options_take_flags_over_env_and_check_names() {
    let env = |k: &str| (k == "DAFFY_LIVE_FLEET").then(|| "f-env".to_owned());
    let o =
        options(&args("--agent-2 b --only peer-header,notify --write --wait 30"), &env).unwrap();
    assert_eq!(
        (o.fleet.as_str(), o.agent1.as_str(), o.agent2.as_str()),
        ("f-env", "daffy-agent-1", "b")
    );
    assert_eq!(o.only, ["peer-header", "notify"]);
    assert!(o.write && !o.destructive);
    assert_eq!(o.wait, Duration::from_secs(30));
    let none = |_: &str| None;
    let d = options(&args(""), &none).unwrap();
    assert_eq!(
        (d.fleet.as_str(), d.agent1.as_str(), d.agent2.as_str(), d.pm.as_str()),
        ("daffy-fleet", "daffy-agent-1", "daffy-agent-2", "daffy-pm")
    );
    assert_eq!(options(&args("--pm pm-2"), &none).unwrap().pm, "pm-2");
    let blank = |k: &str| (k == "DAFFY_LIVE_PM").then(String::new);
    assert_eq!(options(&args(""), &blank).unwrap_err(), "--pm needs a VM name");
    let blank = |k: &str| (k == "DAFFY_LIVE_AGENT_2").then(String::new);
    assert_eq!(options(&args(""), &blank).unwrap_err(), "--agent-2 needs a VM name");
    assert!(
        options(&args("--fleet f --only nope"), &none)
            .unwrap_err()
            .contains("unknown live test 'nope'")
    );
    assert!(options(&args("--fleet f --bogus"), &none).unwrap_err().contains("--bogus"));
    assert!(options(&args("--fleet f --deploy xyz"), &none).unwrap_err().contains("not a commit"));
    let o = options(&args("--fleet f --deploy 0123456789ABCDEF"), &none).unwrap();
    assert_eq!(o.deploy.as_deref(), Some("0123456789ab"));
    assert!(options(&args("--list"), &none).unwrap().list);
}

#[test]
fn test_names_are_unique_and_kebab_case() {
    let mut names: Vec<&str> = TESTS.iter().map(|t| t.name).collect();
    assert!(
        names
            .iter()
            .all(|n| n.bytes().all(|b| b.is_ascii_lowercase() || b == b'-' || b.is_ascii_digit()))
    );
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), TESTS.len());
}

#[test]
fn the_destructive_tests_need_the_flag() {
    let destructive: Vec<&str> =
        TESTS.iter().filter(|t| t.tier == Tier::Destructive).map(|t| t.name).collect();
    assert_eq!(
        destructive,
        ["kill-switch", "child-cascade", "proc-resume", "dashboard-stop", "restore", "deploy"]
    );
    let mut o = opts();
    let kill = TESTS.iter().find(|t| t.name == "kill-switch").unwrap();
    assert_eq!(missing_flag(kill, &o), Some("--destructive"));
    o.write = true;
    assert_eq!(missing_flag(kill, &o), Some("--destructive"));
    o.destructive = true;
    assert_eq!(missing_flag(kill, &o), None);
}

#[test]
fn a_run_without_flags_touches_only_read_tests() {
    let fake = Fake::default();
    let mut o = opts();
    o.only = vec!["notify".into(), "kill-switch".into(), "deploy".into()];
    let c = ctx(&fake, &o);
    let tests = selected(&o);
    preflight(&c, &tests).unwrap();
    let out = run(&c, &tests, &Instant::now);
    assert!(out.iter().all(|o| o.status == Status::Skip), "{out:?}");
    assert_eq!(out[1].detail, "needs --destructive");
    assert!(fake.calls.borrow().is_empty(), "{:?}", fake.calls.borrow());
}

#[test]
fn preflight_names_each_unreachable_vm_with_a_hint() {
    let down = Output {
        code: Some(255),
        stdout: String::new(),
        stderr: "ssh: connect: timed out\n".into(),
    };
    let fake = Fake::default().on("fleet", "true", &[ok("")]).on("agent-", "true", &[down]);
    let o = opts();
    let c = ctx(&fake, &o);
    let errs = preflight(&c, &selected(&o)).unwrap_err();
    assert_eq!(errs.len(), 2);
    assert_eq!(errs[0].detail, "cannot reach agent-1.exe.xyz over ssh: ssh: connect: timed out");
    assert!(errs[0].hint.as_deref().unwrap().contains("DAFFY_LIVE_"));
}

fn outcome(name: &'static str, status: Status, detail: &str, hint: Option<&str>) -> Outcome {
    Outcome {
        name,
        tier: Tier::Read,
        status,
        detail: detail.into(),
        hint: hint.map(Into::into),
        secs: 1.25,
    }
}

#[test]
fn reports_mark_each_test_and_tally() {
    let o = [
        outcome("fleet-up", Status::Pass, "fleetd active", None),
        outcome("no-secrets", Status::Fail, "agent-1: 1 place(s)", Some("rotate it")),
        outcome("deploy", Status::Skip, "needs --destructive", None),
    ];
    let t = text(&o);
    assert!(t.contains("✓ fleet-up   (1.2s)  fleetd active\n"), "{t}");
    assert!(t.contains("✗ no-secrets (1.2s)  agent-1: 1 place(s)\n    hint: rotate it\n"), "{t}");
    assert!(t.contains("- deploy     (1.2s)  skipped: needs --destructive\n"), "{t}");
    assert!(t.ends_with("vm-live: 1 passed, 1 failed, 1 skipped\n"), "{t}");
    let j = json(&o);
    assert_eq!(j["success"], false);
    assert_eq!(
        (j["passed"].as_u64(), j["failed"].as_u64(), j["skipped"].as_u64()),
        (Some(1), Some(1), Some(1))
    );
    assert_eq!(
        j["tests"][1],
        json!({"name": "no-secrets", "tier": "read", "status": "fail", "detail": "agent-1: 1 place(s)", "hint": "rotate it", "secs": 1.3})
    );
    assert_eq!(json(&o[..1])["success"], true);
}

#[test]
fn list_names_every_test() {
    let l = list();
    assert_eq!(l.lines().count(), TESTS.len());
    assert!(l.lines().any(|x| x.starts_with("deploy") && x.contains("destructive")));
}

fn log_data() -> serde_json::Value {
    json!({"events": [
        {"seq": 10, "kind": "inbox_received", "payload": {"source": "slack:C1/100.1", "sender": "U9 (operator)", "body": "hi N1"}},
        {"seq": 11, "kind": "step_started", "step_id": 11, "payload": {"kind": {"type": "model"}, "input": {}}},
        {"seq": 12, "kind": "step_completed", "step_id": 11, "payload": {"outcome": "ok", "output": {"type": "model", "usage": {"cache_read_tokens": 0}}}},
        {"seq": 13, "kind": "step_started", "step_id": 13, "payload": {"kind": {"type": "tool", "name": "send"}, "input": {"to": "slack:C1/100.1", "text": "N1"}}},
        {"seq": 14, "kind": "step_completed", "step_id": 13, "payload": {"outcome": "ok", "output": {"type": "tool"}}},
        {"seq": 15, "kind": "step_completed", "step_id": 11, "payload": {"outcome": "ok", "output": {"type": "model", "usage": {"cache_read_tokens": 700}}}}
    ]})
}

#[test]
fn log_readers_match_items_sends_and_cache() {
    let ev = parse::events(&log_data());
    assert_eq!(ev.len(), 6);
    let items = parse::items_with(&ev, "N1");
    assert_eq!(items.len(), 1);
    assert_eq!(parse::item_source(items[0]), ("slack:C1/100.1", "U9 (operator)"));
    assert_eq!(parse::send_to(&ev, "slack:C1/100.1"), Send::Done("ok".into()));
    assert_eq!(parse::send_to(&ev[..4], "slack:C1/100.1"), Send::Running);
    assert_eq!(parse::send_to(&ev, "operator"), Send::None);
    assert_eq!(parse::model_cache(&ev), (2, 700));
}

#[test]
fn llm_direct_passes_only_when_the_call_fails() {
    let refused =
        Output { code: Some(7), stdout: "000".into(), stderr: "curl: (7) refused".into() };
    assert_eq!(read::refused(&refused).unwrap(), "refused (curl 7)");
    assert_eq!(read::refused(&ok("403")).unwrap(), "HTTP 403");
    assert!(read::refused(&ok("200")).unwrap_err().contains("HTTP 200"));
    let sudo = Output {
        code: Some(1),
        stdout: String::new(),
        stderr: "sudo: a password is required".into(),
    };
    assert!(read::refused(&sudo).unwrap_err().contains("sudo did not run curl"));
}

#[test]
fn the_secret_pattern_does_not_match_its_own_text() {
    for literal in ["xoxb-", "xoxe-", "xapp-", "sk-or-v1-", "github_pat_"] {
        assert!(!read::SECRET.contains(literal), "{literal}");
    }
}

#[test]
fn no_secrets_fails_on_a_hit_and_prints_only_paths() {
    let fake = Fake::default().on("agent-1", "sudo -n sh -c", &[ok("")]).on(
        "agent-2",
        "sudo -n sh -c",
        &[ok("/var/lib/x.env\nenv /proc/12/environ\n")],
    );
    let o = opts();
    let f = read::no_secrets(&ctx(&fake, &o)).unwrap_err();
    assert_eq!(
        f.detail,
        "agent-2: 2 place(s) hold a credential: /var/lib/x.env, env /proc/12/environ"
    );
}

fn fleet_status(kill: bool) -> Output {
    env(json!({"kill_switch": kill, "agents": [
        {"agent": "agent-1", "status": "idle", "vm": "running"},
        {"agent": "agent-2", "status": "idle", "vm": null}]}))
}

#[test]
fn fleet_up_reports_the_agents() {
    let fake = Fake::default().on("fleet", "is-active", &[ok("active\n")]).on(
        "fleet",
        "fleet status",
        &[fleet_status(false)],
    );
    let o = opts();
    assert_eq!(
        read::fleet_up(&ctx(&fake, &o)).unwrap(),
        "fleetd active; kill switch off; agent-1 idle, agent-2 idle"
    );
}

#[test]
fn agent_boot_wants_the_named_commit() {
    let fake = Fake::default().on("agent-", "is-active", &[ok("active\n")]).on(
        "agent-",
        "agentd --version",
        &[ok("agentd 0.1.0 (aaaaaaaaaaaa)\n")],
    );
    let mut o = opts();
    o.commit = Some("bbbbbbbbbbbb".into());
    let f = read::agent_boot(&ctx(&fake, &o)).unwrap_err();
    assert_eq!(f.detail, "agent-1 runs aaaaaaaaaaaa, not bbbbbbbbbbbb");
}

fn defs(fake: Fake) -> Fake {
    fake.on("fleet", "def show agent-1", &[env(json!({"sha256": "sha256:aaa"}))]).on(
        "fleet",
        "def show agent-2",
        &[env(json!({"sha256": "bbb"}))],
    )
}

#[test]
fn peer_header_passes_when_each_vm_gets_its_own_definition() {
    let fake = defs(Fake::default())
        .on("agent-1", "Source-Vm: agent-2", &[ok("{\"sha256\":\"aaa\",\"version\":3}\n200")])
        .on("agent-2", "Source-Vm: agent-1", &[ok("{\"sha256\":\"bbb\",\"version\":1}\n200")]);
    let o = opts();
    let got = read::peer_header(&ctx(&fake, &o)).unwrap();
    assert_eq!(
        got,
        "agent-1 claimed agent-2, got its own v3; agent-2 claimed agent-1, got its own v1"
    );
}

#[test]
fn peer_header_fails_when_the_forged_header_wins() {
    let fake = defs(Fake::default()).on("agent-1", "Source-Vm", &[ok("{\"sha256\":\"bbb\"}\n200")]);
    let o = opts();
    let f = read::peer_header(&ctx(&fake, &o)).unwrap_err();
    assert!(f.detail.contains("forged X-Exedev-Source-Vm"), "{f:?}");
}

#[test]
fn public_port_wants_404_on_v1_and_fleetd_behind_it() {
    let o = opts();
    let pass = Fake::default().on("local", "/v1/definition", &[ok("\n404")]).on(
        "local",
        "/slack/oauth",
        &[ok("\n400")],
    );
    assert!(read::public_port(&ctx(&pass, &o)).unwrap().contains("/slack/oauth 400"));
    let open = Fake::default().on("local", "/v1/definition", &[ok("{}\n401")]);
    assert!(
        read::public_port(&ctx(&open, &o)).unwrap_err().detail.contains("answered 401, not 404")
    );
    let edge = Fake::default().on("local", "", &[ok("\n404")]);
    assert!(read::public_port(&ctx(&edge, &o)).unwrap_err().detail.contains("proves nothing"));
}

#[test]
fn web_proxy_header_tells_fleetd_from_the_login_wall() {
    let o = opts();
    let fleetd = Fake::default().on(
        "local",
        ":8000",
        &[ok("{\"error\":\"no caller\",\"code\":\"unauthorized\"}\n401")],
    );
    assert!(read::web_proxy_header(&ctx(&fleetd, &o)).is_ok());
    let wall = Fake::default().on("local", ":8000", &[ok("<html>login</html>\n302")]);
    assert!(read::web_proxy_header(&ctx(&wall, &o)).unwrap_err().skip);
    let leak = Fake::default().on("local", ":8000", &[ok("{\"sha256\":\"x\"}\n200")]);
    assert!(!read::web_proxy_header(&ctx(&leak, &o)).unwrap_err().skip);
}

#[test]
fn exe_api_ls_wants_fleetd_to_read_the_shape() {
    let ls = ok(
        "{\"vms\":[{\"name\":\"fleet\",\"status\":\"running\"},{\"name\":\"agent-1\",\"status\":\"running\"},{\"name\":\"agent-2\",\"status\":\"running\"}]}\n200",
    );
    let fake = Fake::default().on("fleet", "daffy-exe-api", &[ls]).on(
        "fleet",
        "fleet status",
        &[fleet_status(false)],
    );
    let o = opts();
    let f = read::exe_api_ls(&ctx(&fake, &o)).unwrap_err();
    assert_eq!(f.detail, "fleetd has no VM state for agent-2 (ls --json lists it)");
    assert_eq!(fake.ran("--data-binary 'ls --json'"), 1);
}

fn status(last: u64, paused: Option<&str>) -> Output {
    let paused = paused.map(|by| json!({"by": by, "reason": "x", "since": "now"}));
    env(
        json!({"agent": "a", "last": last, "activity": "idle", "pending_items": 0, "paused": paused}),
    )
}

#[test]
fn kill_switch_turns_the_switch_off_even_when_a_pause_never_comes() {
    let fake = Fake::default()
        .on("fleet", "fleet status", &[fleet_status(false)])
        .on("fleet", "fleet kill", &[env(json!({"kill_switch": true, "changed": true}))])
        .on("fleet", "fleet unkill", &[env(json!({"kill_switch": false, "changed": true}))])
        .on("agent-", "daffy --json status", &[status(5, None)]);
    let mut o = opts();
    o.destructive = true;
    let f = destructive::kill_switch(&ctx(&fake, &o)).unwrap_err();
    assert_eq!(f.detail, "agent-1 is not paused by fleetd within 9s");
    assert_eq!(fake.ran("fleet unkill"), 1);
}

#[test]
fn kill_switch_passes_on_pause_then_resume() {
    let fake = Fake::default()
        .on("fleet", "fleet status", &[fleet_status(false)])
        .on("fleet", "fleet kill", &[env(json!({}))])
        .on("fleet", "fleet unkill", &[env(json!({}))])
        .on("agent-1", "status", &[status(5, None), status(6, Some("fleetd")), status(7, None)])
        .on("agent-2", "status", &[status(5, None), status(6, Some("fleetd")), status(7, None)]);
    let o = opts();
    assert!(destructive::kill_switch(&ctx(&fake, &o)).is_ok());
}

#[test]
fn kill_switch_leaves_an_existing_switch_alone() {
    let fake = Fake::default().on("fleet", "fleet status", &[fleet_status(true)]);
    let o = opts();
    assert!(destructive::kill_switch(&ctx(&fake, &o)).unwrap_err().skip);
    assert_eq!(fake.ran("fleet kill"), 0);
}

#[test]
fn deploy_needs_a_build() {
    let fake = Fake::default();
    let o = opts();
    assert!(destructive::deploy(&ctx(&fake, &o)).unwrap_err().skip);
    assert!(fake.calls.borrow().is_empty());
}

#[test]
fn slack_tests_skip_without_a_conversation() {
    let fake = Fake::default();
    let o = opts();
    assert!(write::slack_mention(&ctx(&fake, &o)).unwrap_err().skip);
    assert!(write::slack_agents(&ctx(&fake, &o)).unwrap_err().skip);
}

#[test]
fn llm_cache_wants_two_model_steps_and_a_cache_read() {
    let usage = |calls: u64, read: u64| env(json!({"usage": {"calls": calls, "cache_read": read}}));
    let fake = Fake::default()
        .on("fleet", "fleet status agent-1", &[usage(4, 100), usage(6, 800)])
        .on(
            "agent-1",
            "daffy --json status",
            &[status(9, None), status(20, None), status(30, None)],
        )
        .on("agent-1", "daffy send", &[ok("")])
        .on("agent-1", "log --since", &[env(log_data())]);
    let mut o = opts();
    o.write = true;
    let got = write::llm_cache(&ctx(&fake, &o)).unwrap();
    assert_eq!(
        got,
        "2 model steps; cache_read 700 tokens in the log, 700 in model_calls (2 calls)"
    );
    assert_eq!(fake.ran("daffy send"), 2);
}

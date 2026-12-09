//! The gateway's live tests: the GitHub backend's refresh and grant, the
//! http-proxy's idle limit, and agent-1's codemode calls.

use std::time::Duration;

use serde_json::{Value, json};

use super::super::{gateway, parse};
use super::{Fake, ctx, env, ok, opts};

#[test]
fn durations_and_the_call_timeout_from_fleetds_argv() {
    let secs = |s: &str| gateway::duration(s).map(|d| d.as_millis());
    assert_eq!(secs("90s"), Some(90_000));
    assert_eq!(secs("1h30m"), Some(5_400_000));
    assert_eq!(secs("250ms"), Some(250));
    assert_eq!(secs("2d"), Some(172_800_000));
    for bad in ["", "90", "s", "1x", "1h30"] {
        assert_eq!(secs(bad), None, "{bad}");
    }
    let argv = "/nix/store/x/bin/fleetd\n--data\n/var/lib/fleetd\n";
    assert_eq!(gateway::call_timeout(argv), Ok(Duration::from_secs(120)));
    let set = format!("{argv}--gateway-call-timeout\n3m\n--gateway-max-result\n256KB\n");
    assert_eq!(gateway::call_timeout(&set), Ok(Duration::from_secs(180)));
    assert_eq!(gateway::call_timeout("--gateway-call-timeout=45s"), Ok(Duration::from_secs(45)));
    assert!(gateway::call_timeout("--gateway-call-timeout\nsoon").unwrap_err().contains("soon"));
}

#[test]
fn the_idle_gap_and_curls_timing() {
    // Just under the timeout, and never 60 s or less.
    assert_eq!(gateway::idle_gap(Duration::from_secs(120)), Duration::from_secs(110));
    assert_eq!(gateway::idle_gap(Duration::from_secs(30)), Duration::from_secs(61));
    assert_eq!(gateway::timed("200 95.250"), (200, 95.25));
    assert_eq!(gateway::timed("000 61.0"), (0, 61.0));
    assert_eq!(gateway::timed(""), (0, 0.0));
    assert_eq!(gateway::timed("200 nan"), (200, 0.0));
}

fn catalog(status: &str) -> super::Output {
    env(json!({"tools": [
        {"tool": "github.create_issue", "status": "granted"},
        {"tool": "github.get_me", "status": status},
    ]}))
}

fn refreshed() -> super::Output {
    env(
        json!({"backends": [{"name": "github", "tools": 46, "added": 0, "gone": 1, "error": null}]}),
    )
}

#[test]
fn refresh_lists_the_github_tools_and_wants_get_me_granted() {
    let o = opts();
    let fake = Fake::default().on("fleet", "tools refresh github", &[refreshed()]).on(
        "fleet",
        "tools list --agent agent-1",
        &[catalog("granted")],
    );
    assert_eq!(
        gateway::refresh(&ctx(&fake, &o)).unwrap(),
        "github: 46 tools (0 new, 1 gone); github.get_me granted to agent-1"
    );
    let fake = Fake::default().on("fleet", "tools refresh github", &[refreshed()]).on(
        "fleet",
        "tools list --agent agent-1",
        &[catalog("not granted. Ask the operator…")],
    );
    let f = gateway::refresh(&ctx(&fake, &o)).unwrap_err();
    assert_eq!(f.detail, "github.get_me for agent-1: not granted. Ask the operator…");
    assert_eq!(f.hint.as_deref(), Some("on the fleet VM: daffy tools grant agent-1 github.get_me"));
    let down = json!({"success": false, "error": "backend github: HTTP 401", "code": "backend"});
    let fake = Fake::default().on("fleet", "tools refresh github", &[ok(&down.to_string())]);
    let f = gateway::refresh(&ctx(&fake, &o)).unwrap_err();
    assert!(f.detail.ends_with("backend github: HTTP 401 (backend)"), "{}", f.detail);
    assert!(f.hint.unwrap().contains("github-mcp integration"));
    let missing = json!({"success": false, "error": "no tool backend github", "code": "not_found"});
    let fake = Fake::default().on("fleet", "tools refresh github", &[ok(&missing.to_string())]);
    let f = gateway::refresh(&ctx(&fake, &o)).unwrap_err();
    assert!(f.hint.unwrap().contains("daffy tools backend add github"), "{}", f.detail);
}

const ARGV: &str = "fleetd\n--gateway-call-timeout\n90s\n";

#[test]
fn the_idle_test_holds_a_request_just_under_the_call_timeout() {
    let mut o = opts();
    let none = Fake::default();
    let f = gateway::idle(&ctx(&none, &o)).unwrap_err();
    assert!(f.skip && f.hint.unwrap().contains("--slow-url"));
    assert!(none.calls.borrow().is_empty());
    o.slow_url = Some("https://slow.int.exe.xyz/delay/{secs}".into());
    let run = |curl: &str| {
        let fake = Fake::default().on("fleet", "/cmdline", &[ok(ARGV)]).on(
            "fleet",
            "slow.int.exe.xyz/delay/80",
            &[ok(curl)],
        );
        let got = gateway::idle(&ctx(&fake, &o));
        assert_eq!(fake.ran("--max-time 140"), 1);
        got
    };
    assert_eq!(
        run("200 80.3").unwrap(),
        "an idle request of 80s through the http-proxy got 200 after 80.3s; gateway.call_timeout is 90s"
    );
    let cut = run("000 62.1").unwrap_err();
    assert!(cut.detail.contains("answered 0 after 62.1s, not after 80s"), "{}", cut.detail);
    assert!(cut.hint.unwrap().contains("gatewayCallTimeout under 62s"));
    let fast = run("200 0.4").unwrap_err();
    assert!(fast.detail.ends_with("the upstream did not hold it 80s"), "{}", fast.detail);
}

fn event(seq: u64, kind: &str, step: u64, payload: &Value) -> Value {
    json!({"seq": seq, "kind": kind, "step_id": step, "payload": payload})
}

/// agent-1's log after the operator's message: a `search_tools` step,
/// then a codemode step with one call to `tool`.
fn log(tool: &str, args: &Value, outcome: &str, result: &Value) -> super::Output {
    env(json!({"events": [
        event(11, "step_started", 11, &json!({"kind": {"type": "tool", "name": "search_tools"}, "input": {}})),
        event(12, "step_completed", 11, &json!({"outcome": "ok"})),
        event(13, "step_started", 13, &json!({"kind": {"type": "tool", "name": "codemode"}, "input": {}})),
        event(14, "gateway_call_started", 13, &json!({"step_id": 13, "n": 1, "tool": tool, "args": args})),
        event(15, "gateway_call_completed", 13, &json!({"step_id": 13, "n": 1, "outcome": outcome, "result": result})),
        event(16, "step_completed", 13, &json!({"outcome": "ok"})),
    ]}))
}

fn record(tool: &str, outcome: &str) -> super::Output {
    env(json!({"agent": "agent-1", "calls": [
        {"key": "agent-1/1/9/1", "step_id": 9, "n": 1, "tool": "github.get_me", "state": "done", "outcome": "ok"},
        {"key": "agent-1/1/13/1", "step_id": 13, "n": 1, "tool": tool, "state": "done", "outcome": outcome},
    ]}))
}

/// agent-1's head 3, set by a `compaction_completed` whose prefix has
/// `tools`.
fn prefix(tools: &[&str]) -> super::Output {
    let array: Vec<Value> = tools.iter().map(|t| json!({"name": t, "input_schema": {}})).collect();
    let set = |head: u64| {
        json!({"seq": 5 + head, "ts": 1, "kind": "compaction_completed", "source": "agentd",
               "payload": {"new_head": head, "prefix": {"tools": Value::from(array.clone()).to_string()}}})
    };
    env(json!({"events": [set(2), set(3)]}))
}

#[test]
fn get_me_wants_codemode_in_the_prefix_before_it_asks_the_model() {
    let o = opts();
    let fake = Fake::default()
        .on("fleet", "tools list --agent agent-1", &[catalog("granted")])
        .on("agent-1", "--json status", &[env(json!({"last": 10, "head": 3}))])
        .on("agent-1", "log --since 3 --kinds compaction_completed", &[prefix(&["bash", "read"])]);
    let f = gateway::get_me(&ctx(&fake, &o)).unwrap_err();
    assert_eq!(
        f.detail,
        "agent-1's prefix (head 3) has no search_tools, codemode: a new tool reaches an agent only at its next compaction"
    );
    assert!(f.hint.as_deref().unwrap().starts_with("ssh agent-1.exe.xyz daffy compact"), "{f:?}");
    assert_eq!(fake.ran("daffy send"), 0, "no model call");
    let events = |v: Value| parse::events(&v);
    let none = events(json!({"events": []}));
    assert_eq!(gateway::prefix_tools(&none, 3), None);
}

#[test]
fn get_me_runs_search_then_one_ok_call_that_fleetd_recorded() {
    let o = opts();
    let fake = Fake::default()
        .on("fleet", "tools list --agent agent-1", &[catalog("granted")])
        .on("fleet", "tools calls agent-1", &[record("github.get_me", "ok")])
        .on("agent-1", "--json status", &[env(json!({"last": 10, "head": 3}))])
        .on("agent-1", "kinds compaction_completed", &[prefix(&["codemode", "search_tools"])])
        .on("agent-1", "daffy send", &[ok("")])
        .on(
            "agent-1",
            "log --since 10",
            &[
                env(json!({"events": []})),
                log("github.get_me", &json!({}), "ok", &json!({"login": "operator"})),
            ],
        );
    let got = gateway::get_me(&ctx(&fake, &o)).unwrap();
    assert_eq!(
        got,
        r#"agent-1: search_tools ok; codemode call 13/1 github.get_me ok ({"login":"operator"}); fleetd's record is done"#
    );
    assert_eq!(fake.ran(gateway::GET_ME_SCRIPT), 1, "the message carries the script as is");
    assert_eq!(fake.ran("N1: a test of your tools"), 1);
    // The call, but fleetd kept another outcome for its key.
    let fake = Fake::default()
        .on("fleet", "tools list --agent agent-1", &[catalog("granted")])
        .on("fleet", "tools calls agent-1", &[record("github.get_me", "unknown")])
        .on("agent-1", "--json status", &[env(json!({"last": 10, "head": 3}))])
        .on("agent-1", "kinds compaction_completed", &[prefix(&["codemode", "search_tools"])])
        .on("agent-1", "daffy send", &[ok("")])
        .on(
            "agent-1",
            "log --since 10",
            &[log("github.get_me", &json!({}), "ok", &json!("login"))],
        );
    let f = gateway::get_me(&ctx(&fake, &o)).unwrap_err();
    assert!(f.detail.starts_with("fleetd's record of 13/1 is {"), "{}", f.detail);
}

#[test]
fn calls_pair_each_start_with_its_completion() {
    let Some(data) = serde_json::from_str::<Value>(
        &log("github.create_issue", &json!({"title": "N1"}), "tool_error", &json!("no access"))
            .stdout,
    )
    .ok() else {
        panic!("log is JSON")
    };
    let ev = parse::events(&data);
    let all = gateway::calls(&ev, |_| true);
    assert_eq!(
        all,
        [gateway::Call {
            step_id: 13,
            n: 1,
            tool: "github.create_issue".into(),
            outcome: "tool_error".into(),
            result: "no access".into(),
        }]
    );
    assert!(gateway::calls(&ev[..4], |_| true).is_empty(), "no completion yet");
    assert_eq!(gateway::tool_step(&ev, "search_tools").as_deref(), Some("ok"));
    assert_eq!(gateway::tool_step(&ev[..3], "codemode"), None);
}

fn write_fake(outcome: &str) -> Fake {
    let args = json!({"owner": "o", "repo": "r", "title": "N1"});
    Fake::default()
        .on("fleet", "tools calls agent-1", &[record("github.create_issue", outcome)])
        .on("agent-1", "--json status", &[env(json!({"last": 10}))])
        .on("agent-1", "daffy send", &[ok("")])
        .on(
            "agent-1",
            "log --since 10",
            &[log("github.create_issue", &args, outcome, &json!({"number": 7}))],
        )
        .on(
            "local",
            "gh api",
            &[
                // GitHub lists the new issue a moment after the call answers.
                ok("[]"),
                ok(r#"[{"number": 8, "title": "N1", "pull_request": {}},
                       {"number": 7, "title": "N1"}, {"number": 3, "title": "N1 old"}]"#),
            ],
        )
        .on("local", "gh issue close 7", &[ok("")])
}

#[test]
fn the_write_test_opens_one_issue_once_and_closes_it() {
    let mut o = opts();
    let none = Fake::default();
    assert!(gateway::write_call(&ctx(&none, &o)).unwrap_err().skip);
    o.github_repo = Some("o/r".into());
    let fake = write_fake("ok");
    assert_eq!(
        gateway::write_call(&ctx(&fake, &o)).unwrap(),
        "agent-1: github.create_issue 13/1 ok, once; issue #7 in o/r; closed"
    );
    assert_eq!(fake.ran("gh api 'repos/o/r/issues?state=all&sort=created&direction=desc"), 2);
    assert_eq!(fake.ran("--search"), 0, "the search index lags a new issue");
    assert_eq!(fake.ran("gh issue close 7 --repo o/r"), 1);
    let fake = write_fake("not_granted");
    let f = gateway::write_call(&ctx(&fake, &o)).unwrap_err();
    assert_eq!(
        f.hint.as_deref(),
        Some("on the fleet VM: daffy tools grant agent-1 github.create_issue")
    );
    assert_eq!(fake.ran("gh issue"), 0);
}

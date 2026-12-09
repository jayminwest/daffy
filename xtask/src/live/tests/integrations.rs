//! The exe.dev integrations fleetd uses: `notify` and `daffy-exe-api`,
//! with the shapes the first live run saw.

use serde_json::json;

use super::super::{parse, read, write};
use super::{Fake, ctx, env, ok, opts};

/// `ls --json` as `daffy-exe-api` answered it live, cut to a few fields
/// (each entry has some 35, lists among them).
const LS: &str = r#"{"vms":[
 {"vm_name":"fleet","status":"running","tags":["daffy-fleet"],"domains":[],"share_links":[],"access":{},"allocated_cpus":2,"https_url":"https://fleet.exe.xyz/"},
 {"vm_name":"agent-1","status":"running","tags":["daffy-agent"],"domains":[],"share_links":[],"access":{},"allocated_cpus":2,"https_url":"https://agent-1.exe.xyz/"},
 {"vm_name":"agent-2","status":"stopped","tags":["daffy-agent"],"domains":[],"share_links":[],"access":{},"allocated_cpus":2,"https_url":"https://agent-2.exe.xyz/"}]}"#;

#[test]
fn the_live_ls_shape_parses() {
    let s = parse::ls_shape(LS).unwrap();
    assert_eq!(
        (s.key.as_deref(), s.name_field.as_str(), s.status_field.as_str()),
        (Some("vms"), "vm_name", "status")
    );
    assert_eq!(s.vms["agent-2"], "stopped");
    let fake = Fake::default().on("fleet", "daffy-exe-api", &[ok(&format!("{LS}\n200"))]).on(
        "fleet",
        "fleet status",
        &[env(json!({"agents": [
            {"agent": "agent-1", "vm": "running"}, {"agent": "agent-2", "vm": "stopped"}]}))],
    );
    let o = opts();
    assert_eq!(
        read::exe_api_ls(&ctx(&fake, &o)).unwrap(),
        "list under vms, fields vm_name/status; fleet running, agent-1 running, agent-2 stopped; fleetd reads both agents' state"
    );
}

fn alerts(rows: &[serde_json::Value]) -> super::Output {
    env(json!({ "alerts": rows }))
}

fn notify_ok(fake: Fake) -> Fake {
    fake.on("fleet", "notify.int.exe.xyz", &[ok("{}\n200")])
}

#[test]
fn notify_posts_json_and_a_fleetd_alert_follows() {
    let old = json!({"seq": 4, "agent": "agent-2", "code": "slack_bad_signature"});
    let new = |state: &str, tries: u64| {
        json!({"seq": 7, "agent": "agent-1", "code": "slack_bad_signature",
               "delivery": {"state": state, "tries": tries, "error": null}})
    };
    let fake = notify_ok(Fake::default())
        .on(
            "fleet",
            "fleet alerts --since 15m",
            &[
                alerts(std::slice::from_ref(&old)),
                alerts(&[old.clone(), new("pending", 0)]),
                alerts(&[old.clone(), new("failed", 1)]),
                alerts(&[old, new("pushed", 2)]),
            ],
        )
        .on(
            "fleet",
            "slack status",
            &[env(json!({"apps": [{"agent": "agent-1", "bad_signatures": 3}]}))],
        )
        .on("local", "/slack/events/agent-1", &[ok(&"\n401\n".repeat(7))]);
    let mut o = opts();
    o.write = true;
    let got = write::notify(&ctx(&fake, &o)).unwrap();
    assert!(
        got.starts_with(
            "notify took JSON {title, body}: HTTP 200; fleetd raised slack_bad_signature (seq 7) and notify took its push (try 2)"
        ),
        "{got}"
    );
    assert!(got.ends_with("check your devices for 'daffy vm-live N1'"), "{got}");
    assert_eq!(fake.ran("content-type: application/json"), 1);
    assert_eq!(fake.ran(r#"{"body":"vm-live posts this as fleetd posts an alert: JSON {title, body}.","title":"daffy vm-live N1"}"#), 1);
    assert_eq!(fake.ran("for i in $(seq 7); do curl"), 1);
    assert_eq!(fake.ran("https://fleet.exe.xyz/slack/events/agent-1"), 1);
}

#[test]
fn notify_fails_on_a_refused_body_and_skips_a_held_alert() {
    let o = opts();
    let refused = Fake::default().on("fleet", "notify.int.exe.xyz", &[ok("bad body\n400")]);
    assert_eq!(
        write::notify(&ctx(&refused, &o)).unwrap_err().detail,
        "notify answered 400: bad body"
    );
    let recent = json!({"seq": 9, "agent": "agent-1", "code": "slack_bad_signature"});
    let quiet = notify_ok(Fake::default()).on("fleet", "fleet alerts", &[alerts(&[recent])]);
    assert!(write::notify(&ctx(&quiet, &o)).unwrap().contains("alert_quiet holds the next push"));
    assert_eq!(quiet.ran("/slack/events"), 0);
    let full = notify_ok(Fake::default()).on("fleet", "fleet alerts", &[alerts(&[])]).on(
        "fleet",
        "slack status",
        &[env(json!({"apps": [{"agent": "agent-1", "bad_signatures": 10}]}))],
    );
    assert!(
        write::notify(&ctx(&full, &o)).unwrap().contains("10 bad signatures in 10 min already")
    );
    let none = notify_ok(Fake::default()).on("fleet", "fleet alerts", &[alerts(&[])]).on(
        "fleet",
        "slack status",
        &[env(json!({"apps": []}))],
    );
    assert!(write::notify(&ctx(&none, &o)).unwrap().contains("agent-1 has no Slack app"));
}

#[test]
fn a_fleetd_alert_that_never_comes_fails() {
    let o = opts();
    let fake = notify_ok(Fake::default())
        .on("fleet", "fleet alerts", &[alerts(&[])])
        .on(
            "fleet",
            "slack status",
            &[env(json!({"apps": [{"agent": "agent-1", "bad_signatures": 0}]}))],
        )
        .on("local", "/slack/events", &[ok(&"\n401\n".repeat(10))]);
    let f = write::notify(&ctx(&fake, &o)).unwrap_err();
    assert_eq!(f.detail, "fleetd raised no slack_bad_signature for agent-1 within 9s");
    let lost = notify_ok(Fake::default())
        .on("fleet", "fleet alerts", &[alerts(&[])])
        .on(
            "fleet",
            "slack status",
            &[env(json!({"apps": [{"agent": "agent-1", "bad_signatures": 0}]}))],
        )
        .on("local", "/slack/events", &[ok("\n404\n")]);
    let f = write::notify(&ctx(&lost, &o)).unwrap_err();
    assert_eq!(
        f.detail,
        "https://fleet.exe.xyz/slack/events/agent-1 answered 404, not 401 each time"
    );
}

/// daffy-0291: fleetd's push of the alert it raised must arrive, as its
/// delivery in `daffy fleet alerts` says; a failed one is retried, so only
/// the last state fails the test.
#[test]
fn a_fleetd_alert_whose_push_keeps_failing_fails_with_the_error() {
    let o = opts();
    let row = json!({"seq": 3, "agent": "agent-1", "code": "slack_bad_signature",
        "delivery": {"state": "failed", "tries": 4, "error": "notify answered 400: invalid JSON"}});
    let fake = notify_ok(Fake::default())
        .on("fleet", "fleet alerts", &[alerts(&[]), alerts(&[row])])
        .on(
            "fleet",
            "slack status",
            &[env(json!({"apps": [{"agent": "agent-1", "bad_signatures": 0}]}))],
        )
        .on("local", "/slack/events", &[ok(&"\n401\n".repeat(10))]);
    let f = write::notify(&ctx(&fake, &o)).unwrap_err();
    assert_eq!(
        f.detail,
        "fleetd raised slack_bad_signature (seq 3) but notify did not take it within 9s; its push failed 4 times: notify answered 400: invalid JSON"
    );
}

fn ndjson(stdout: &str, code: i64) -> super::Output {
    use base64::Engine as _;
    let b = base64::engine::general_purpose::STANDARD.encode(stdout);
    ok(&format!("{{\"stdout\":\"{b}\"}}\n{{\"exit_code\":{code}}}\n200"))
}

#[test]
fn exe_api_probe_reads_each_agent_unit_state_and_journal() {
    let fake = Fake::default()
        .on(
            "fleet",
            "ssh agent-1 /run/current-system/sw/bin/systemctl",
            &[ndjson("ActiveState=active\nNRestarts=0\n", 0)],
        )
        .on(
            "fleet",
            "ssh agent-2 /run/current-system/sw/bin/systemctl",
            &[ndjson("ActiveState=failed\n", 0)],
        )
        .on("fleet", "journalctl", &[ndjson("agentd: started\n", 0)]);
    let o = opts();
    assert_eq!(
        read::exe_api_probe(&ctx(&fake, &o)).unwrap(),
        "systemctl show and journalctl exit 0 through daffy-exe-api; agent-1 active, agent-2 failed"
    );
}

#[test]
fn exe_api_probe_fails_on_exit_127_with_the_path_hint() {
    let fake = Fake::default().on("fleet", "daffy-exe-api", &[ndjson("", 127)]);
    let o = opts();
    let f = read::exe_api_probe(&ctx(&fake, &o)).unwrap_err();
    assert!(f.detail.contains("exited 127"), "{}", f.detail);
    assert!(f.hint.as_deref().is_some_and(|h| h.contains("absolute path")));
}

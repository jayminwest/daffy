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

#[test]
fn notify_posts_json() {
    let fake = Fake::default().on("fleet", "notify.int.exe.xyz", &[ok("{}\n200")]);
    let mut o = opts();
    o.write = true;
    let got = write::notify(&ctx(&fake, &o)).unwrap();
    assert_eq!(
        got,
        "notify took JSON {title, body}: HTTP 200; check your devices for 'daffy vm-live N1'"
    );
    assert_eq!(fake.ran("content-type: application/json"), 1);
    assert_eq!(fake.ran(r#"{"body":"vm-live posts this as fleetd posts an alert: JSON {title, body}.","title":"daffy vm-live N1"}"#), 1);
}

#[test]
fn notify_fails_on_a_refused_body() {
    let o = opts();
    let refused = Fake::default().on("fleet", "notify.int.exe.xyz", &[ok("bad body\n400")]);
    assert_eq!(
        write::notify(&ctx(&refused, &o)).unwrap_err().detail,
        "notify answered 400: bad body"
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

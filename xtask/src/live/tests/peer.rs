//! The edge-header checks: each call runs as agentd's user over https.

use super::super::read;
use super::{Fake, Output, ctx, defs, ok, opts};

#[test]
fn the_peer_calls_run_as_agentd_over_https() {
    let script = read::as_agentd("-H x", "/inbound?wait=0");
    assert!(script.starts_with("sudo -n -u daffy curl "), "{script}");
    assert!(script.ends_with(" -H x 'https://fleetd.int.exe.xyz/v1/inbound?wait=0'"), "{script}");
    let fake = defs(Fake::default())
        .on("agent-1", "Source-Vm: agent-2", &[ok("{\"sha256\":\"aaa\",\"version\":3}\n200")])
        .on("agent-2", "Source-Vm: agent-1", &[ok("{\"sha256\":\"bbb\",\"version\":1}\n200")]);
    let o = opts();
    read::peer_header(&ctx(&fake, &o)).unwrap();
    assert_eq!(fake.ran("sudo -n -u daffy curl"), 2);
    assert_eq!(fake.ran("https://fleetd.int.exe.xyz/v1/definition?after=0&wait=0"), 2);
}

#[test]
fn a_peer_call_that_sudo_or_the_edge_stops_names_why() {
    let sudo = Output {
        code: Some(1),
        stdout: String::new(),
        stderr: "sudo: a password is required\n".into(),
    };
    let fake = defs(Fake::default()).on("agent-1", "Source-Vm", &[sudo]);
    let o = opts();
    let f = read::peer_header(&ctx(&fake, &o)).unwrap_err();
    assert_eq!(f.detail, "agent-1: sudo did not run curl: sudo: a password is required");
    let refused = Output {
        code: Some(7),
        stdout: "\n000".into(),
        stderr: "curl: (7) Failed to connect\n".into(),
    };
    let fake = Fake::default().on("agent-2", "/inbound", &[refused]);
    let f = read::inbound_peer_header(&ctx(&fake, &o)).unwrap_err();
    assert_eq!(f.detail, "agent-2: GET /v1/inbound: no answer: curl: (7) Failed to connect");
}

#[test]
fn a_forged_inbound_poll_wants_204() {
    let o = opts();
    let empty = Fake::default().on("agent-2", "Source-Vm: agent-1", &[ok("\n204")]);
    assert_eq!(
        read::inbound_peer_header(&ctx(&empty, &o)).unwrap(),
        "agent-2 claimed agent-1: 204, an empty queue"
    );
    let rows = Fake::default().on("agent-2", "/inbound", &[ok("{\"items\":[{\"id\":1}]}\n200")]);
    let f = read::inbound_peer_header(&ctx(&rows, &o)).unwrap_err();
    assert_eq!(f.detail, "agent-2 claimed agent-1 and got 200 with 1 item(s), not 204");
    assert!(f.hint.unwrap().contains("daffy slack status"));
}

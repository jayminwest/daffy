//! `edge-secret`: the edge's bearer from the agent VMs, and a forged
//! request on the fleet VM's loopback.

use super::super::edge;
use super::{Fake, Output, ctx, ok, opts};

const ARGV: &str = "fleetd\n--data\n/var/lib/fleetd\n--edge-secret-enforce\n";
const REFUSED: &str = "{\"error\":\"edge secret missing or wrong\",\"code\":\"edge_secret\"}\n401";

fn world(argv: &str) -> Fake {
    Fake::default()
        .on("fleet", "cmdline", &[ok(argv)])
        .on("fleet", "127.0.0.1:8000", &[ok(REFUSED)])
        .on("agent-", "fleetd.int.exe.xyz", &[ok("{\"version\":1}\n200")])
}

#[test]
fn the_flag_is_one_argument_of_the_argv() {
    assert!(edge::enforced(ARGV), "enforced");
    assert!(!edge::enforced("fleetd\n--edge-secret\n/x\n"), "a file is no enforce");
}

#[test]
fn without_enforce_the_test_is_a_skip_with_the_reason() {
    let fake = world("fleetd\n--data\n/var/lib/fleetd\n");
    let o = opts();
    let f = edge::edge_secret(&ctx(&fake, &o)).unwrap_err();
    assert!(f.skip, "a skip");
    assert!(f.detail.contains("edgeSecret.enforce = false"), "{}", f.detail);
    assert_eq!(fake.ran("curl"), 0);
}

#[test]
fn under_enforce_it_passes_on_2xx_from_the_agents_and_401_on_the_loopback() {
    let fake = world(ARGV);
    let o = opts();
    let got = edge::edge_secret(&ctx(&fake, &o)).unwrap();
    assert_eq!(
        got,
        "agent-1: 2xx, also with its own bearer; agent-2: 2xx, also with its own bearer; fleet \
         loopback, forged agent-1: 401 without and with a guessed bearer"
    );
    assert_eq!(fake.ran("sudo -n -u daffy curl"), 4);
    assert_eq!(fake.ran("Authorization: Bearer daffy-live-guess-N1"), 3);
    assert_eq!(fake.ran("'X-Exedev-Source-Vm: agent-1' "), 2);
}

#[test]
fn an_appended_bearer_or_an_open_loopback_fails() {
    let o = opts();
    let fake = Fake::default()
        .on("fleet", "cmdline", &[ok(ARGV)])
        .on("agent-1", "daffy-live-guess", &[ok(REFUSED)])
        .on("agent-", "fleetd.int.exe.xyz", &[ok("{}\n200")]);
    let f = edge::edge_secret(&ctx(&fake, &o)).unwrap_err();
    assert!(!f.skip);
    assert!(f.detail.starts_with("agent-1 with its own bearer: GET /v1/definition answered 401"));
    assert!(f.hint.unwrap().contains("If the edge appends"));
    let open = Fake::default()
        .on("fleet", "cmdline", &[ok(ARGV)])
        .on("fleet", "127.0.0.1:8000", &[ok("{\"version\":1}\n200")])
        .on("agent-", "fleetd.int.exe.xyz", &[ok("{}\n200")]);
    let f = edge::edge_secret(&ctx(&open, &o)).unwrap_err();
    assert!(f.detail.contains("no bearer answered 200, not 401 edge_secret"), "{}", f.detail);
    let none = Output { code: Some(1), stdout: String::new(), stderr: "no such pid\n".into() };
    let fake = Fake::default().on("fleet", "cmdline", &[none]);
    assert!(!edge::edge_secret(&ctx(&fake, &o)).unwrap_err().skip, "no argv is a failure");
}

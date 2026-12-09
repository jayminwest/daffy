//! `fleet-port-direct`: forged headers sent to the fleet VM's port 8000
//! from the agent VMs, not through the exe.dev edge.

use super::super::direct::{self, Request};
use super::{Fake, Output, ctx, ok, opts};

fn refused() -> Output {
    Output { code: Some(7), stdout: "000".into(), stderr: "curl: (7) Failed to connect\n".into() }
}

#[test]
fn the_addresses_drop_their_prefix_and_ipv6_gets_brackets() {
    assert_eq!(direct::addrs("10.0.0.5/24\n\n fd00::5/64\n"), ["10.0.0.5", "fd00::5"]);
    assert!(direct::addrs("\n").is_empty(), "no address in a blank output");
    assert_eq!(direct::url("10.0.0.5", "/"), "http://10.0.0.5:8000/");
    assert_eq!(direct::url("fd00::5", "/v1/x"), "http://[fd00::5]:8000/v1/x");
}

#[test]
fn each_user_forges_each_header_at_each_target() {
    let targets = ["10.0.0.5".to_owned(), "fleet.exe.xyz".to_owned()];
    let r = direct::requests(&targets, Some("usr-op"), "agent-2");
    assert_eq!(r.len(), 8);
    assert_eq!(
        r[0],
        Request {
            user: "agent",
            header: "X-Exedev-Source-Vm: agent-2".into(),
            url: "http://10.0.0.5:8000/v1/definition?after=0&wait=0".into(),
        }
    );
    assert_eq!(r[1].header, "X-Exedev-Userid: usr-op");
    assert_eq!(r[1].url, "http://10.0.0.5:8000/");
    assert_eq!(r[7].user, "daffy");
    assert_eq!(r[7].url, "http://fleet.exe.xyz:8000/");
    assert_eq!(direct::requests(&targets, None, "agent-2").len(), 4);
    let script = direct::script(&r[0]);
    assert!(script.starts_with("sudo -n -u agent curl "), "{script}");
    assert!(
        script.ends_with(
            " -H 'X-Exedev-Source-Vm: agent-2' 'http://10.0.0.5:8000/v1/definition?after=0&wait=0'"
        ),
        "{script}"
    );
}

#[test]
fn only_a_2xx_or_a_sudo_refusal_fails() {
    assert_eq!(direct::verdict(&refused()).unwrap(), "no connection (curl 7)");
    let timeout = Output { code: Some(28), stdout: "000".into(), stderr: String::new() };
    assert_eq!(direct::verdict(&timeout).unwrap(), "no connection (curl 28)");
    assert_eq!(direct::verdict(&ok("401")).unwrap(), "HTTP 401");
    assert_eq!(direct::verdict(&ok("307")).unwrap(), "HTTP 307");
    assert!(direct::verdict(&ok("200")).unwrap_err().contains("honored the forged header"));
    let sudo = Output {
        code: Some(1),
        stdout: String::new(),
        stderr: "sudo: a password is required\n".into(),
    };
    assert!(direct::verdict(&sudo).unwrap_err().contains("sudo did not run curl"));
}

#[test]
fn the_tally_counts_each_answer() {
    let answers = ["HTTP 401", "no connection (curl 7)", "HTTP 401"].map(String::from);
    assert_eq!(direct::tally(&answers), "2 HTTP 401, 1 no connection (curl 7)");
}

const OPS: &str = "fleetd\n--operators\nusr-op\n";

fn fleet(argv: &str) -> Fake {
    Fake::default()
        .on("fleet", "ip -o addr", &[ok("10.0.0.5/24\n")])
        .on("agent-", "ip -o addr", &[ok("10.0.0.9/24\n")])
        .on("fleet", "cmdline", &[ok(argv)])
}

#[test]
fn an_address_the_agent_vm_also_has_is_dropped_with_its_reason() {
    let fleet = ["10.42.0.42".to_owned(), "10.9.9.9".to_owned()];
    let own = [("10.42.0.42".to_owned(), "agent-1")];
    let (keep, skip) = direct::without_own(&fleet, &own);
    assert_eq!(keep, ["10.9.9.9"], "the address agent-1 does not have stays");
    assert_eq!(
        skip,
        ["skip 10.42.0.42: same address as agent-1 (exe.dev gives every VM the same address)"],
        "the shared address is skipped, with the VM that has it"
    );
}

#[test]
fn a_shared_address_leaves_the_name_as_the_only_target() {
    // exe.dev gives every VM 10.42.0.42/16: dialed from agent-1 it reaches
    // agent-1, not the fleet.
    let fake = Fake::default()
        .on("fleet", "ip -o addr", &[ok("10.42.0.42/16\n")])
        .on("agent-", "ip -o addr", &[ok("10.42.0.42/16\nfd00::1/64\n")])
        .on("fleet", "cmdline", &[ok(OPS)])
        .on("agent-", "curl", &[refused()]);
    let o = opts();
    let got = direct::fleet_port_direct(&ctx(&fake, &o)).unwrap();
    assert!(got.starts_with("port 8000 at fleet.exe.xyz with"), "{got}");
    assert!(
        got.ends_with(
            "skip 10.42.0.42: same address as agent-1 (exe.dev gives every VM the same address)"
        ),
        "{got}"
    );
    assert_eq!(fake.ran("http://10.42.0.42:8000"), 0, "the shared address is not dialed");
    assert_eq!(fake.ran("http://fleet.exe.xyz:8000"), 8, "the name is dialed for both agents");
}

#[test]
fn an_agent_vm_with_no_address_fails() {
    let fake = Fake::default().on("fleet", "ip -o addr", &[ok("10.0.0.5/24\n")]).on(
        "agent-1",
        "ip -o addr",
        &[ok("")],
    );
    let o = opts();
    let f = direct::fleet_port_direct(&ctx(&fake, &o)).unwrap_err();
    assert_eq!(f.detail, "no global address on agent-1: ", "the agent's own addresses are needed");
}

#[test]
fn the_check_passes_when_no_forged_request_connects() {
    let fake = fleet("fleetd\n--operators\nusr-op\n").on("agent-", "curl", &[refused()]);
    let o = opts();
    let got = direct::fleet_port_direct(&ctx(&fake, &o)).unwrap();
    assert_eq!(
        got,
        "port 8000 at 10.0.0.5, fleet.exe.xyz with a forged X-Exedev-Source-Vm or operator \
         X-Exedev-Userid, as agent and daffy: agent-1: 8 no connection (curl 7); \
         agent-2: 8 no connection (curl 7)"
    );
    assert_eq!(fake.ran("X-Exedev-Userid: usr-op"), 8);
    assert_eq!(fake.ran("X-Exedev-Source-Vm: agent-2"), 4);
    assert_eq!(fake.ran("sudo -n -u daffy curl"), 8);
}

#[test]
fn the_check_fails_on_a_forged_header_fleetd_honors() {
    let fake = fleet(OPS).on("agent-2", "10.0.0.5:8000/v1", &[ok("200")]);
    let fake = fake.on("agent-", "curl", &[ok("401")]);
    let o = opts();
    let f = direct::fleet_port_direct(&ctx(&fake, &o)).unwrap_err();
    assert!(!f.skip);
    assert_eq!(
        f.detail,
        "agent-2 as agent: http://10.0.0.5:8000/v1/definition?after=0&wait=0 with \
         X-Exedev-Source-Vm: agent-1: HTTP 200: fleetd honored the forged header"
    );
    assert!(f.hint.unwrap().contains("networking.firewall"));
}

#[test]
fn without_an_operator_only_the_source_vm_is_forged() {
    let fake = fleet("fleetd\n--data\n/var/lib/fleetd\n").on("agent-", "curl", &[ok("401")]);
    let o = opts();
    let got = direct::fleet_port_direct(&ctx(&fake, &o)).unwrap();
    assert!(got.contains("(fleetd has no operator)"), "{got}");
    assert!(got.ends_with("agent-1: 4 HTTP 401; agent-2: 4 HTTP 401"), "{got}");
    assert_eq!(fake.ran("X-Exedev-Userid"), 0);
}

#[test]
fn a_fleet_vm_with_no_address_fails() {
    let fake = Fake::default().on("fleet", "ip -o addr", &[ok("")]);
    let o = opts();
    let f = direct::fleet_port_direct(&ctx(&fake, &o)).unwrap_err();
    assert_eq!(f.detail, "no global address on fleet: ");
}

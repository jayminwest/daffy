//! A procedure run's calls (`fleetd/procedures.md`, "Model proxy and
//! gateway"): `proc:<name>`'s grants alone, no hold, reads only on an agent
//! call's path.

use super::*;

const PROC: &str = "proc:nightly";

impl Fx {
    fn grant_to(&mut self, who: &str, pattern: &str) {
        let p = Pattern::parse(pattern).unwrap();
        self.fleet.transaction(|tx| grants::grant(tx, who, &p, &Actor::Operator)).unwrap();
    }

    /// Claims call `n` of `path`, a run of `nightly`'s.
    fn claim_run(&mut self, path: &str, n: u32, c: &Call) -> Claimed {
        let key = format!("{path}/1/0/{n}");
        let run = RunClaim { procedure: "nightly" };
        let one = Claim { key: &key, agent: path, step_id: Seq(0), n, call: c, run: Some(run) };
        self.fleet.transaction(|tx| claim(tx, &one)).unwrap()
    }
}

fn outcome(c: &Claimed) -> String {
    match c {
        Claimed::Answered(a) => a.outcome.as_str().into(),
        Claimed::Send(_) => "send".into(),
        other => format!("{other:?}"),
    }
}

#[test]
fn a_run_has_its_procedures_grants_and_no_agents() {
    let mut fx = fx();
    fx.grant("github.*");
    let issue = call("github.create_issue", json!({"title": "t"}));
    assert_eq!(outcome(&fx.claim_run("run-1", 1, &issue)), "not_granted");
    fx.grant_to(PROC, "github.create_issue");
    assert_eq!(outcome(&fx.claim_run("run-1", 2, &issue)), "send");
    let me = call("github.get_me", json!({}));
    assert_eq!(outcome(&fx.claim_run("run-1", 3, &me)), "not_granted");
    let search = |q: &str| {
        let s = Search { q: q.into(), limit: None };
        catalog::search(fx.fleet.db(), "run-1", Some("nightly"), &s).unwrap().text
    };
    assert!(search("issue").contains("github.create_issue: granted"));
    let me = search("authenticated");
    assert!(me.contains("github.get_me") && !me.contains("get_me: granted"), "{me}");
}

#[test]
fn an_agent_calls_path_reads_only_and_the_script_writes() {
    let mut fx = fx();
    fx.grant_to(PROC, "github.*");
    let issue = call("github.create_issue", json!({"title": "t"}));
    let me = call("github.get_me", json!({}));
    assert_eq!(outcome(&fx.claim_run("run-1/c1-1", 1, &issue)), "writes");
    assert_eq!(outcome(&fx.claim_run("run-1/c1-1", 2, &me)), "send");
    assert_eq!(outcome(&fx.claim_run("run-1", 1, &issue)), "send");
    // The refusal is stored: a resend gets it again.
    assert_eq!(outcome(&fx.claim_run("run-1/c1-1", 1, &issue)), "writes");
    let search = |path: &str| {
        let s = Search { q: "issue".into(), limit: None };
        catalog::search(fx.fleet.db(), path, Some("nightly"), &s).unwrap().text
    };
    assert!(search("run-1/c1-1").starts_with("github.create_issue: writes: "));
    assert!(search("run-1").starts_with("github.create_issue: granted\n"));
}

#[test]
fn a_hold_does_not_stop_a_run_and_the_kill_switch_does() {
    let mut fx = fx();
    fx.grant_to(PROC, "github.*");
    fx.sql("INSERT INTO holds VALUES ('run-1', 1, 'held')");
    let me = call("github.get_me", json!({}));
    assert_eq!(outcome(&fx.claim_run("run-1", 1, &me)), "send");
    fx.sql("UPDATE fleet_state SET kill_switch = 1");
    let Claimed::Refused(r) = fx.claim_run("run-1", 2, &me) else { panic!("not refused") };
    assert_eq!(r.code, Code::KillSwitch);
}

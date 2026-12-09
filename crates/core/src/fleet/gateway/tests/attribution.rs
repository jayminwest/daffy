//! A child's calls (M7, A9, A10): the record holds the caller's path, a
//! child inherits its root's grants less its lineage's revokes, and a hold
//! of an ancestor refuses it.

use super::*;
use crate::codemode::grants::Pattern;

fn grant_to(fx: &mut Fx, agent: &str, pattern: &str) {
    let p = Pattern::parse(pattern).unwrap();
    fx.fleet.transaction(|tx| grants::grant(tx, agent, &p, &Actor::Operator)).unwrap();
}

fn revoke_of(fx: &mut Fx, agent: &str, pattern: &str) -> bool {
    let p = Pattern::parse(pattern).unwrap();
    fx.fleet.transaction(|tx| grants::revoke(tx, agent, &p, &Actor::Operator, "narrow")).unwrap()
}

fn claim_as(fx: &mut Fx, path: &str, n: u32, c: &Call) -> Claimed {
    let key = format!("{path}/3/5/{n}");
    let one = Claim { key: &key, agent: path, step_id: Seq(5), n, call: c, run: None };
    fx.fleet.transaction(|tx| claim(tx, &one)).unwrap()
}

fn search_as(fx: &Fx, path: &str) -> String {
    let s = Search { q: "authenticated".into(), limit: None };
    catalog::search(fx.fleet.db(), path, None, &s).unwrap().text
}

#[test]
fn a_child_inherits_its_roots_grants_and_its_own_grant_gives_nothing_more() {
    let mut fx = fx();
    let get_me = call("github.get_me", json!({}));
    // A subagent's own grant is not enough: its root lacks it.
    grant_to(&mut fx, "pm/lead", "github.get_me");
    let not = answered(claim_as(&mut fx, "pm/lead", 1, &get_me));
    assert_eq!(not.outcome, CallOutcome::NotGranted);
    assert!(not.value.as_str().unwrap().ends_with("daffy tools grant pm github.get_me"), "{not:?}");
    assert!(search_as(&fx, "pm/lead/sub-8").contains("daffy tools grant pm github.get_me"));
    fx.grant("github.get_me");
    assert!(matches!(claim_as(&mut fx, "pm/lead", 2, &get_me), Claimed::Send(_)));
    assert!(matches!(claim_as(&mut fx, "pm/sub-7", 3, &get_me), Claimed::Send(_)));
    assert!(matches!(claim_as(&mut fx, "pm/lead/sub-8", 4, &get_me), Claimed::Send(_)));
    assert!(!search_as(&fx, "pm/lead/sub-8").contains("not granted"));
    let agent: String = fx
        .fleet
        .db()
        .query_row("SELECT agent FROM gateway_calls WHERE key = 'pm/sub-7/3/5/3'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(agent, "pm/sub-7");
}

#[test]
fn a_revoke_of_a_child_narrows_it_and_its_descendants_only() {
    let mut fx = fx();
    let get_me = call("github.get_me", json!({}));
    fx.grant("github.get_me");
    // daffy-26a4fc: a subagent with no row of its own, a new name.
    assert!(matches!(claim_as(&mut fx, "pm/qa", 5, &get_me), Claimed::Send(_)));
    // A revoke of a child holds for it and its descendants only.
    assert!(revoke_of(&mut fx, "pm/qa", "github.get_me"));
    assert!(!revoke_of(&mut fx, "pm/qa", "github.get_me"), "revoked already");
    let qa = answered(claim_as(&mut fx, "pm/qa", 6, &get_me));
    assert_eq!(qa.outcome, CallOutcome::Revoked);
    assert_eq!(
        answered(claim_as(&mut fx, "pm/qa/sub-9", 7, &get_me)).outcome,
        CallOutcome::Revoked
    );
    assert!(matches!(claim_as(&mut fx, "pm/lead", 8, &get_me), Claimed::Send(_)));
    // A grant to the child lifts its revoke; a revoke of the root holds for all.
    grant_to(&mut fx, "pm/qa", "github.get_me");
    assert!(matches!(claim_as(&mut fx, "pm/qa", 9, &get_me), Claimed::Send(_)));
    assert!(revoke_of(&mut fx, "pm", "github.get_me"));
    assert_eq!(answered(claim_as(&mut fx, "pm/qa", 10, &get_me)).outcome, CallOutcome::Revoked);
    // A child cannot revoke what its root does not grant.
    assert!(!revoke_of(&mut fx, "pm/lead", "github.*"));
}

#[test]
fn a_hold_of_an_ancestor_refuses_its_descendants_only() {
    let mut fx = fx();
    fx.grant("github.*");
    let get_me = call("github.get_me", json!({}));
    fx.sql("INSERT INTO holds VALUES ('pm/lead', 0, 'look')");
    assert_eq!(refused(claim_as(&mut fx, "pm/lead/sub-2", 1, &get_me)), Code::AgentStopped);
    assert_eq!(gate(fx.fleet.db(), "pm/sub-1"), Ok(()));
    assert_eq!(gate(fx.fleet.db(), "pm/leader"), Ok(()));
    fx.sql("INSERT INTO holds VALUES ('pm', 0, 'stop')");
    let Err(Stop::Refused(r)) = gate(fx.fleet.db(), "pm/sub-1") else { panic!() };
    assert_eq!(r.code, Code::AgentStopped);
    assert!(r.message.contains("holds agent pm, an ancestor of pm/sub-1 (stop)"), "{r:?}");
}

#[test]
fn a_subsession_has_gateway_reads_only_and_a_subagent_keeps_its_writes() {
    let mut fx = fx();
    fx.grant("github.*");
    let issue = call("github.create_issue", json!({"title": "t"}));
    let get_me = call("github.get_me", json!({}));
    for (n, path) in [(1, "pm/sub-7"), (2, "pm/lead/sub-8")] {
        let no = answered(claim_as(&mut fx, path, n, &issue));
        assert_eq!(no.outcome, CallOutcome::Writes, "{path}");
        let text = crate::children::gateway_write("github.create_issue");
        assert_eq!(no.value, Value::String(text), "{path}");
        // Check 8's answer is stored: a replay of the key gets it again.
        assert_eq!(answered(claim_as(&mut fx, path, n, &issue)).outcome, CallOutcome::Writes);
    }
    assert!(matches!(claim_as(&mut fx, "pm/sub-7", 3, &get_me), Claimed::Send(_)));
    assert!(matches!(claim_as(&mut fx, "pm/lead", 4, &issue), Claimed::Send(_)));
    assert!(matches!(fx.claim(5, &issue), Claimed::Send(_)));
    let search = |path: &str| {
        let s = Search { q: "issue".into(), limit: None };
        catalog::search(fx.fleet.db(), path, None, &s).unwrap().text
    };
    let sub = search("pm/lead/sub-8");
    assert!(
        sub.starts_with("github.create_issue: writes: granted, but you have gateway reads only\n"),
        "{sub}"
    );
    assert!(search("pm/lead").starts_with("github.create_issue: granted\n"));
}

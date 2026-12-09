//! The procedure tests (`procs.rs`, `procs_resume.rs`) against a scripted fleet.

use super::*;
use crate::live::procs::{self, BUDGET, FORK, RESUME, RUN, SPIN, URL};
use crate::live::procs_resume;

fn ls(vms: &[&str]) -> Output {
    let list: Vec<_> = vms.iter().map(|v| json!({"vm_name": v, "status": "running"})).collect();
    ok(&format!("{}\n200", json!({"vms": list})))
}

fn ended(run: u64, status: &str, extra: &serde_json::Value) -> serde_json::Value {
    let mut r = json!({"run": run, "status": status});
    for (k, v) in extra.as_object().into_iter().flatten() {
        r[k] = v.clone();
    }
    r
}

/// A fleet that saves, lists no live run and deletes.
fn fleet() -> Fake {
    Fake::default()
        .on("fleet", "proc add", &[env(json!({"version": 1}))])
        .on("fleet", "proc push", &[env(json!({"version": 2}))])
        .on("fleet", "proc runs", &[env(json!({"runs": [{"run": 7, "status": "succeeded"}]}))])
        .on("fleet", "proc rm", &[env(json!({}))])
}

#[test]
fn a_fixture_is_saved_with_the_tests_name_agent_and_word() {
    let (shell, o) = (Fake::default(), opts());
    let c = ctx(&shell, &o);
    for fixture in [RUN, URL, FORK, RESUME, BUDGET] {
        let t = procs::text(&c, fixture, "n1-run");
        assert!(t.contains("name: \"n1-run\""), "{t}");
        for slot in ["\"vmlive-test\"", "\"daffy-agent-1\"", "vmlive-word"] {
            assert!(!t.contains(slot), "{slot} left in {t}");
        }
    }
    assert!(procs::text(&c, RUN, "x").contains("definition: \"agent-1\""));
    assert!(RESUME.contains(&format!("const SPIN = {SPIN};")), "procs.rs SPIN is resume.js's");
}

#[test]
fn run_vms_are_the_fleets_r_p_names() {
    let vms: std::collections::BTreeMap<String, String> =
        ["fleet-r12-pass2", "fleet", "agent-1", "fleet-rx-pass1", "other-r1-pass1"]
            .iter()
            .map(|v| ((*v).to_owned(), "running".to_owned()))
            .collect();
    assert_eq!(procs::run_vms("fleet", &vms), [("fleet-r12-pass2".to_owned(), 12, 2)]);
}

#[test]
fn the_sweep_fails_on_a_run_vm_whose_pass_ended() {
    let live = json!({"run": {"run": 3, "status": "running"}, "passes": [{"vm": "fleet-r3-pass1", "ended_at": null}]});
    let gone = json!({"run": {"run": 4, "status": "succeeded"}, "passes": [{"vm": "fleet-r4-pass1", "ended_at": 5}]});
    let shell = Fake::default()
        .on("fleet", "ls --json", &[ls(&["fleet", "fleet-r3-pass1", "fleet-r4-pass1"])])
        .on("fleet", "proc status 3", &[env(live)])
        .on("fleet", "proc status 4", &[env(gone)]);
    let o = opts();
    let f = procs::sweep(&ctx(&shell, &o)).unwrap_err();
    assert_eq!(f.detail, "run VMs with no live pass: fleet-r4-pass1 (run 4 succeeded)");
    let shell = Fake::default().on("fleet", "ls --json", &[ls(&["fleet"])]);
    assert_eq!(
        procs::sweep(&ctx(&shell, &o)).unwrap(),
        "0 run VM(s) in ls, each the VM of a live pass"
    );
}

#[test]
fn proc_run_passes_on_a_run_that_answers_the_word_and_leaves_no_vm() {
    let done = json!([{"n": 1, "kind": "step", "name": "word", "state": "done", "outcome": "ok"},
                      {"n": 2, "kind": "agent", "name": "echo", "state": "done", "outcome": "ok"}]);
    let s = json!({"run": ended(7, "succeeded", &json!({"result": {"text": "n1"}})),
                   "passes": [{"vm": "fleet-r7-pass1", "ended_at": 9}], "journal": done});
    let shell = fleet()
        .on("fleet", "proc run ", &[env(json!({"run": 7}))])
        .on(
            "fleet",
            "proc status 7",
            &[env(json!({"run": {"run": 7, "status": "running"}})), env(s)],
        )
        .on("fleet", "ls --json", &[ls(&["fleet", "fleet-r7-pass1"]), ls(&["fleet"])]);
    let o = Options { wait: Duration::from_secs(60), ..opts() };
    let detail = procs::run(&ctx(&shell, &o)).unwrap();
    assert!(detail.starts_with("run 7 on fleet-r7-pass1: succeeded"), "{detail}");
    assert_eq!(shell.ran("proc add n1-run"), 1);
    assert_eq!(shell.ran("proc rm n1-run"), 1);
}

#[test]
fn a_failed_run_fails_the_test_and_still_deletes_the_procedure() {
    let s = json!({"run": ended(7, "failed", &json!({"error_code": "vm_failed", "error": "no image"}))});
    let shell = fleet().on("fleet", "proc run ", &[env(json!({"run": 7}))]).on(
        "fleet",
        "proc status 7",
        &[env(s)],
    );
    let o = opts();
    let f = procs::run(&ctx(&shell, &o)).unwrap_err();
    assert_eq!(f.detail, "run 7 ended failed: vm_failed: no image");
    assert_eq!(shell.ran("proc rm n1-run"), 1);
}

#[test]
fn proc_url_wants_401_for_a_bad_token_and_the_body_as_input() {
    let s = json!({"run": ended(9, "succeeded", &json!({"result": {"kind": "url", "body": "{\"word\":\"n1\"}"}}))});
    let shell = fleet()
        .on("fleet", "proc token add", &[env(json!({"token": "dfp_tok"}))])
        .on("local", "Bearer dfp_AAAA", &[ok("{\"error\":\"unauthorized\"}\n401")])
        .on("local", "Bearer dfp_tok", &[ok("{\"run\":9}\n202")])
        .on("fleet", "proc status 9", &[env(s)]);
    let o = opts();
    let detail = procs::url(&ctx(&shell, &o)).unwrap();
    assert!(detail.contains("https://fleet.exe.xyz:8001/proc/n1-url"), "{detail}");
    let open = fleet().on("fleet", "proc token add", &[env(json!({"token": "dfp_tok"}))]).on(
        "local",
        "Bearer",
        &[ok("{\"run\":9}\n202")],
    );
    let f = procs::url(&ctx(&open, &o)).unwrap_err();
    assert!(f.detail.starts_with("a bad token got 202, not 401"), "{}", f.detail);
}

#[test]
fn proc_fork_wants_call_1_copied_and_the_parents_result() {
    let result = json!({"a": "n1", "b": 5, "c": "n1-5"});
    let parent = json!({"run": ended(7, "succeeded", &json!({"result": result}))});
    let journal = |c1: serde_json::Value| json!([{"n": 1, "copied_from": c1}, {"n": 2, "copied_from": null}, {"n": 3, "copied_from": null}]);
    let child = |c1| json!({"run": ended(8, "succeeded", &json!({"result": result, "parent_run": 7, "fork_at": 2})), "journal": journal(c1)});
    let o = opts();
    for (c1, pass) in [(json!(7), true), (json!(null), false)] {
        let shell = fleet()
            .on("fleet", "proc run ", &[env(json!({"run": 7}))])
            .on("fleet", "proc status 7", &[env(parent.clone())])
            .on("fleet", "proc fork 7 --at 2", &[env(json!({"run": 8}))])
            .on("fleet", "proc status 8", &[env(child(c1))]);
        assert_eq!(procs::fork(&ctx(&shell, &o)).is_ok(), pass);
    }
}

#[test]
fn proc_resume_stops_the_runner_in_the_spin_step_and_wants_an_unkilled_result() {
    let spinning = json!({"run": {"run": 7, "status": "running"},
        "journal": [{"n": 1, "state": "done"}, {"n": 2, "state": "started"}],
        "passes": [{"vm": "fleet-r7-pass1", "ended_at": null}]});
    let done = json!({"run": ended(7, "succeeded", &json!({"result": {"first": "n1", "spun": SPIN, "last": "n1-done"}})),
        "journal": [{"n": 1, "pass": 1}, {"n": 2, "pass": 2}, {"n": 3, "pass": 2}],
        "passes": [{"vm": "fleet-r7-pass1", "end": "lost"}, {"vm": "fleet-r7-pass2", "end": "done"}]});
    let shell = fleet()
        .on("fleet-r7-pass1", "systemctl stop daffy-proc.service", &[ok("")])
        .on("fleet", "proc run ", &[env(json!({"run": 7}))])
        .on("fleet", "proc status 7", &[env(spinning), env(done)]);
    let o = opts();
    let detail = procs_resume::resume(&ctx(&shell, &o)).unwrap();
    assert!(detail.contains("passes [\"lost\", \"done\"]"), "{detail}");
    assert_eq!(shell.ran("systemctl stop daffy-proc.service"), 1);
}

#[test]
fn proc_budget_wants_a_budget_failure_then_a_resume_from_the_journal() {
    let failed =
        json!({"run": ended(7, "failed", &json!({"error_code": "budget", "cost_micros": 420}))});
    let done = json!({"run": ended(7, "succeeded", &json!({"result": {}})), "journal": [{"n": 1, "pass": 1}, {"n": 2, "pass": 2}]});
    let shell = fleet()
        .on("fleet", "proc run ", &[env(json!({"run": 7}))])
        .on("fleet", "proc resume 7", &[env(json!({"run": 7}))])
        .on("fleet", "proc status 7", &[env(failed), env(done)]);
    let o = opts();
    let detail = procs_resume::budget(&ctx(&shell, &o)).unwrap();
    assert!(detail.starts_with("run 7 failed budget at $0.0004"), "{detail}");
    assert_eq!(shell.ran("cost: 0.5"), 1, "the push raises limits.cost");
}

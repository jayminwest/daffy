//! `daffy proc fork` and `daffy proc resume` end to end
//! (`fleetd/procedures.md`, "Fork", "Run errors"), on `proc_run`'s world: a
//! real fleetd, a fake exe.dev whose `new` starts the real runner, and a
//! scripted model.

use std::time::{Duration, Instant};

use agentd::proc::AgentCall;
use serde_json::{Value, json};

use super::super::json as doc;
use super::proc_run::World;
use crate::output::exit;

fn status(w: &World, run: u64) -> Value {
    doc(&w.fleet.daffy(&["--json", "proc", "status", &run.to_string()]))
}

fn ended(w: &World, run: u64) -> Value {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let s = status(w, run);
        if ["succeeded", "failed", "cancelled"].contains(&s["run"]["status"].as_str().unwrap()) {
            return s;
        }
        assert!(Instant::now() < deadline, "run {run} ends: {s}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn call(run: u64, n: u32, tries: u32) -> AgentCall {
    AgentCall { run, epoch: 1, n, tries, definition: String::new(), prompt: String::new() }
}

#[test]
fn proc_fork_answers_the_calls_before_at_from_the_parent_and_runs_the_rest() {
    let w = World::new(true);
    let r = w.fleet.daffy(&["proc", "run", "nightly", "--args", r#"{"x": 21}"#, "--wait"]);
    assert_eq!(r.code, exit::OK, "{}", r.err);
    // Fork at 2: the agent call is copied, the step runs on run 2's VM.
    let r = w.fleet.daffy(&["proc", "fork", "1", "--at", "2"]);
    assert_eq!((r.code, r.out.as_str()), (exit::OK, "2\n"), "{}", r.err);
    let s = ended(&w, 2);
    assert_eq!(s["run"]["status"], "succeeded", "{s}");
    assert_eq!(s["run"]["result"], json!({ "text": "done", "n": 42 }));
    assert_eq!(
        (s["run"]["trigger"].clone(), s["run"]["parent_run"].clone()),
        (json!("fork"), json!(1))
    );
    let journal = s["journal"].as_array().unwrap();
    assert_eq!(
        (journal[0]["copied_from"].clone(), journal[0]["pass"].clone()),
        (json!(1), json!(0))
    );
    assert_eq!(journal[1]["pass"], 1);
    assert!(call(1, 1, 1).dir(&w.exe.root).join(agentd::startup::DB).exists());
    assert!(!call(2, 1, 1).dir(&w.exe.root).exists(), "the fork ran no agent call");
    let seen = w.exe.seen.lock().unwrap().clone();
    assert!(seen.iter().any(|c| c.starts_with("new --name f-r2-pass1 ")), "{seen:?}");
    // The parent never changes; a fork of a run not ended, or out of range, is refused.
    assert_eq!(status(&w, 1)["journal"].as_array().unwrap().len(), 2);
    assert_eq!(w.fleet.daffy(&["proc", "fork", "1", "--at", "4"]).code, exit::INVALID);
    assert_eq!(w.fleet.daffy(&["proc", "fork", "9", "--at", "1"]).code, exit::NOT_FOUND);
    let j = doc(&w.fleet.daffy(&["--json", "proc", "fork", "1", "--at", "3", "--version", "1"]));
    assert_eq!((j["parent_run"].clone(), j["fork_at"].clone()), (json!(1), json!(3)));
}

#[test]
fn proc_resume_queues_a_cancelled_run_on_a_new_pass_and_refuses_a_finished_one() {
    let w = World::new(false);
    assert_eq!(w.fleet.daffy(&["proc", "run", "nightly"]).code, exit::OK);
    w.until("the VM", |e| e.names() == ["f-r1-pass1"]);
    assert_eq!(w.fleet.daffy(&["proc", "cancel", "1"]).code, exit::OK);
    w.until("the VM goes", |e| e.names().is_empty());
    let r = w.fleet.daffy(&["proc", "resume", "1"]);
    assert_eq!((r.code, r.out.as_str()), (exit::OK, ""), "{}", r.err);
    w.until("pass 2's VM", |e| e.names() == ["f-r1-pass2"]);
    let s = status(&w, 1);
    assert!(["starting", "queued"].contains(&s["run"]["status"].as_str().unwrap()), "{s}");
    assert_eq!(s["run"]["error_code"], Value::Null);
    let again = doc(&w.fleet.daffy(&["--json", "proc", "resume", "1"]));
    assert_eq!(again["code"], "conflict", "a run not ended");
    assert!(again["hint"].as_str().unwrap().contains("daffy proc cancel 1"), "{again}");
    assert_eq!(w.fleet.daffy(&["proc", "fork", "1", "--at", "1"]).code, exit::CONFLICT);
    assert_eq!(w.fleet.daffy(&["proc", "resume", "7"]).code, exit::NOT_FOUND);
}

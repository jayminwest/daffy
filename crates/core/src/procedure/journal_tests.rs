use serde_json::json;

use super::*;

const MAX: u32 = 200;

fn at(ms: i64) -> Timestamp {
    Timestamp::from_millis(ms)
}

fn ok(value: Value, ms: i64) -> Done {
    Done { outcome: Outcome::Ok, result: Some(value), ended_at: at(ms) }
}

fn started(call: &Call) -> Entry {
    Entry::started(call, 1, at(10))
}

fn done(call: &Call, d: Done) -> Entry {
    Entry { done: Some(d), ..started(call) }
}

// Each row of "The replay decision".

#[test]
fn a_call_the_journal_lacks_runs_within_max_calls() {
    let call = Call::new(3, CallKind::Execute, "github.list", json!({"a": 1}));
    assert_eq!(decide(None, &call, 3), Decision::Run);
}

#[test]
fn a_call_past_max_calls_is_too_many() {
    let call = Call::new(4, CallKind::Step, "s", json!({}));
    let d = decide(None, &call, 3);
    assert_eq!(d, Decision::TooMany(TooMany { max: 3 }));
    let Decision::TooMany(t) = d else { unreachable!() };
    assert_eq!(
        t.to_string(),
        "the script made more than 3 calls. Raise limits.max_calls or split the work."
    );
}

#[test]
fn another_kind_or_name_diverges_and_names_both_and_the_fork() {
    let logged = Call::new(2, CallKind::Execute, "a", json!({}));
    let now = Call::new(2, CallKind::Execute, "b", json!({}));
    let Decision::Diverged(d) = decide(Some(&started(&logged)), &now, MAX) else {
        panic!("not diverged")
    };
    assert!(!d.other_args);
    assert_eq!(
        d.message(RunId(42)),
        "the script took another path on replay at call 2: logged execute a, now execute b. \
         To run the new path, fork the run at call 2: daffy proc fork 42 --at 2."
    );
    let step = Call::new(2, CallKind::Step, "a", json!({}));
    let Decision::Diverged(d) = decide(Some(&started(&logged)), &step, MAX) else { panic!() };
    assert_eq!(
        (d.logged.kind, d.now.kind, d.other_args),
        (CallKind::Execute, CallKind::Step, false)
    );
}

#[test]
fn other_args_alone_diverge_with_other_args() {
    let logged = Call::new(1, CallKind::Execute, "a", json!({"x": 1}));
    let now = Call::new(1, CallKind::Execute, "a", json!({"x": 2}));
    let Decision::Diverged(d) = decide(Some(&done(&logged, ok(json!(1), 20))), &now, MAX) else {
        panic!("not diverged")
    };
    assert!(d.other_args);
    assert!(d.message(RunId(7)).contains("now execute a with other args. To run"));
}

#[test]
fn a_done_call_is_answered_from_the_journal_whatever_its_kind() {
    for kind in CallKind::ALL {
        let call = Call::new(1, kind, "c", json!({"k": [1, 2]}));
        let failed = Done {
            outcome: Outcome::Error { code: "bad_args".into(), message: "m".into() },
            result: None,
            ended_at: at(30),
        };
        for d in [ok(json!({"text": "hi"}), 20), failed] {
            assert_eq!(decide(Some(&done(&call, d.clone())), &call, MAX), Decision::Answer(d));
        }
    }
}

#[test]
fn a_started_agent_call_runs_again_with_a_new_log() {
    let call = Call::new(1, CallKind::Agent, "review", json!({"prompt": "p"}));
    let entry = Entry { tries: 2, ..started(&call) };
    assert_eq!(decide(Some(&entry), &call, MAX), Decision::RunAgain { tries: 3 });
}

#[test]
fn a_started_execute_is_resent_and_a_started_step_runs_again() {
    let exec = Call::new(1, CallKind::Execute, "t", json!({}));
    assert_eq!(decide(Some(&started(&exec)), &exec, MAX), Decision::Resend);
    let step = Call::new(1, CallKind::Step, "merged", json!({}));
    assert_eq!(decide(Some(&started(&step)), &step, MAX), Decision::RunAgain { tries: 1 });
}

#[test]
fn a_logged_call_is_answered_even_past_max_calls() {
    let call = Call::new(9, CallKind::Step, "s", json!({}));
    let d = ok(json!(null), 1);
    assert_eq!(decide(Some(&done(&call, d.clone())), &call, 3), Decision::Answer(d));
}

#[test]
fn the_hash_covers_kind_name_and_canonical_args() {
    let a: Value = serde_json::from_str(r#"{"b": 1, "a": [true, null]}"#).unwrap();
    let b: Value = serde_json::from_str(r#"{"a":[true,null],"b":1}"#).unwrap();
    assert_eq!(call_hash(CallKind::Execute, "t", &a), call_hash(CallKind::Execute, "t", &b));
    assert_ne!(call_hash(CallKind::Execute, "t", &a), call_hash(CallKind::Step, "t", &a));
    assert_ne!(call_hash(CallKind::Execute, "t", &a), call_hash(CallKind::Execute, "u", &a));
    let canonical = r#"["execute","t",{"a":[true,null],"b":1}]"#;
    assert_eq!(call_hash(CallKind::Execute, "t", &a), Hash::of(canonical.as_bytes()));
}

#[test]
fn kinds_and_decisions_keep_their_words() {
    for kind in CallKind::ALL {
        assert_eq!(kind.as_str().parse::<CallKind>(), Ok(kind));
    }
    assert_eq!(
        "tool".parse::<CallKind>().unwrap_err().to_string(),
        "unknown call kind \"tool\": want agent, step or execute"
    );
    let words: Vec<_> = [
        Decision::Run,
        Decision::TooMany(TooMany { max: 1 }),
        Decision::Answer(ok(json!(1), 1)),
        Decision::RunAgain { tries: 1 },
        Decision::Resend,
    ]
    .iter()
    .map(Decision::code)
    .collect();
    assert_eq!(words, ["run", "too_many", "answer", "run_again", "resend"]);
    let call = Call::new(1, CallKind::Step, "s", json!({}));
    assert_eq!(started(&call).state(), "started");
    assert_eq!(done(&call, ok(json!(1), 1)).state(), "done");
}

// fork

fn finished(calls: &[Call]) -> Vec<Entry> {
    calls.iter().map(|c| done(c, ok(json!(c.n), i64::from(c.n)))).collect()
}

fn calls(n: u32) -> Vec<Call> {
    (1..=n).map(|i| Call::new(i, CallKind::Step, format!("s{i}"), json!({}))).collect()
}

#[test]
fn a_fork_copies_the_calls_before_its_point_as_done() {
    let journal = finished(&calls(5));
    let copy = fork(&journal, 3, RunId(9)).unwrap();
    assert_eq!(copy.iter().map(|e| e.n).collect::<Vec<_>>(), [1, 2]);
    for (c, e) in copy.iter().zip(&journal) {
        assert_eq!(c.copied_from, Some(RunId(9)));
        assert_eq!(c.pass, 0);
        assert_eq!((&c.done, &c.args_hash), (&e.done, &e.args_hash));
    }
    assert_eq!(fork(&journal, 1, RunId(9)).unwrap(), []);
    assert_eq!(fork(&journal, 6, RunId(9)).unwrap().len(), 5);
}

#[test]
fn a_fork_point_out_of_range_names_the_valid_ones() {
    let journal = finished(&calls(2));
    for bad in [0, 4] {
        let err = fork(&journal, bad, RunId(5)).unwrap_err();
        assert_eq!(err.code(), "invalid");
        assert_eq!(
            err.to_string(),
            format!("--at {bad} is out of range: run 5 has 2 calls; give 1 to 3")
        );
    }
}

#[test]
fn a_started_entry_before_the_point_refuses_the_fork() {
    let cs = calls(3);
    let mut journal = finished(&cs);
    journal[1] = started(&cs[1]);
    let err = fork(&journal, 3, RunId(1)).unwrap_err();
    assert_eq!((err.code(), err), ("conflict", ForkError::Unfinished { run: RunId(1), n: 2 }));
    assert_eq!(fork(&journal, 2, RunId(1)).unwrap().len(), 1);
}

#[test]
fn a_journal_with_a_gap_is_corrupt() {
    let cs = calls(3);
    let journal = vec![done(&cs[0], ok(json!(1), 1)), done(&cs[2], ok(json!(3), 3))];
    let err = fork(&journal, 2, RunId(1)).unwrap_err();
    assert_eq!((err.code(), err), ("corrupt", ForkError::Gap { run: RunId(1), n: 2 }));
}

#[path = "journal_props.rs"]
mod props;

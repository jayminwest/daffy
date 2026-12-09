//! `recover()`: each in-flight step by its stored policy, the poison limit,
//! verify, and the `Interrupted` text. A kill is a `step_completed` that
//! cannot commit (a trigger aborts it): the effect ran, the step stays in
//! flight, as after a crash between the effect and the commit.

use std::sync::atomic::Ordering;
use std::time::Duration;

use serde_json::json;

use super::*;
use crate::codemode::{CallError, CallOutcome, Journal, args_hash};
use crate::log::payloads::{
    AgentPaused, AlertCode, GatewayCallCompleted, GatewayCallStarted, Outcome, PauseBy, StepKind,
    StepStarted,
};
use crate::log::{NewEvent, StepLink};
use crate::step::{in_flight, text};

/// From now on, every `step_completed` but a `Poisoned` one fails to commit.
pub(super) fn kill_before_completed(fx: &Fixture) {
    fx.store()
        .db()
        .execute_batch(
            "CREATE TRIGGER kill BEFORE INSERT ON events
             WHEN NEW.kind = 'step_completed' AND NEW.payload NOT LIKE '%\"poisoned\"%'
             BEGIN SELECT RAISE(ABORT, 'killed'); END;",
        )
        .unwrap();
}

pub(super) fn restart(fx: &Fixture) {
    fx.store().db().execute_batch("DROP TRIGGER IF EXISTS kill").unwrap();
}

/// Appends a tool `step_started` for `c` with `policy` and `attempt`, as
/// a step that a kill left in flight. Returns its step id.
pub(super) fn in_flight_tool(
    fx: &Fixture,
    c: &ToolRequest,
    policy: EffectPolicy,
    attempt: u32,
) -> Seq {
    let started = StepStarted {
        kind: StepKind::Tool { name: c.name.clone(), call: c.call.clone() },
        input: c.input.clone(),
        policy,
        attempt,
    };
    fx.store().append(NewEvent::new(EventKind::StepStarted(started)).step(StepLink::This)).unwrap()
}

fn in_flight_model(fx: &Fixture, attempt: u32) -> Seq {
    let started = StepStarted {
        kind: StepKind::Model,
        input: json!({}),
        policy: EffectPolicy::Rerun,
        attempt,
    };
    fx.store().append(NewEvent::new(EventKind::StepStarted(started)).step(StepLink::This)).unwrap()
}

fn alerts(fx: &Fixture) -> Vec<AlertCode> {
    fx.events()
        .into_iter()
        .filter_map(|e| match e.kind {
            EventKind::AlertRaised(a) => Some(a.code),
            _ => None,
        })
        .collect()
}

fn pauses(fx: &Fixture) -> Vec<AgentPaused> {
    fx.events()
        .into_iter()
        .filter_map(|e| match e.kind {
            EventKind::AgentPaused(p) => Some(p),
            _ => None,
        })
        .collect()
}

fn edit(old: &str, new: &str) -> ToolRequest {
    call("edit", json!({"path": "f.txt", "old": old, "new": new}), "toolu_e")
}

#[test]
fn a_surface_step_killed_after_its_effect_ran_once_and_the_model_sees_interrupted() {
    let mut fx = Fixture::new();
    kill_before_completed(&fx);
    assert!(fx.try_tools(&[call("surface", json!({"text": "x"}), "toolu_s")]).is_err());
    restart(&fx);
    assert_eq!(fx.surface_runs.load(Ordering::SeqCst), 1);
    let id = in_flight(&fx.store()).unwrap()[0].step_id;
    fx.clock.advance(Duration::from_mins(5));
    fx.recover(Duration::from_mins(5), Vec::new());
    let ran = fx.completed(id);
    assert_eq!(ran.completed.outcome, Outcome::Interrupted);
    // The text the model sees: when it started, the down time, unknown.
    assert_eq!(
        shown(&ran),
        "interrupted: started 2026-01-01 00:00 +00:00, agentd was down 5m, outcome unknown"
    );
    assert_eq!(fx.surface_runs.load(Ordering::SeqCst), 1, "the effect ran once");
    assert_eq!(fx.attempts(id), [1]);
}

#[test]
fn a_rerun_step_killed_before_or_after_its_effect_completes_with_one_step_completed() {
    // Killed after step_started, before the effect.
    let mut fx = Fixture::new();
    let id = in_flight_tool(&fx, &echo("a"), EffectPolicy::Rerun, 1);
    assert_eq!(fx.recover(Duration::ZERO, Vec::new()).in_flight, 1);
    assert_eq!(fx.completed(id).completed.outcome, Outcome::Ok);
    assert_eq!((fx.attempts(id), fx.echo_runs.load(Ordering::SeqCst)), (vec![1, 2], 1));

    // Killed after the effect, before step_completed.
    let mut fx = Fixture::new();
    kill_before_completed(&fx);
    assert!(fx.try_tools(&[echo("b")]).is_err());
    restart(&fx);
    let id = in_flight(&fx.store()).unwrap()[0].step_id;
    fx.recover(Duration::ZERO, Vec::new());
    assert_eq!(shown(&fx.completed(id)), "b");
    assert_eq!(fx.echo_runs.load(Ordering::SeqCst), 2, "Rerun: the effect runs again");
    assert_eq!(in_flight(&fx.store()).unwrap(), Vec::new());
    assert!(fx.store().projections_match_rebuild().unwrap());
}

#[test]
fn a_verify_edit_killed_after_its_effect_is_ok_verified_and_does_not_run_again() {
    let mut fx = Fixture::new();
    std::fs::write(fx.dir.path().join("work/f.txt"), "alpha beta\n").unwrap();
    kill_before_completed(&fx);
    assert!(fx.try_tools(&[edit("beta", "gamma")]).is_err());
    restart(&fx);
    assert_eq!(fx.work("f.txt"), "alpha gamma\n");
    let id = in_flight(&fx.store()).unwrap()[0].step_id;
    fx.recover(Duration::ZERO, Vec::new());
    let ran = fx.completed(id);
    assert_eq!((ran.completed.outcome, ran.completed.verified), (Outcome::Ok, true));
    assert_eq!(fx.attempts(id), [1], "verify is not a new attempt");
    assert_eq!(fx.work("f.txt"), "alpha gamma\n", "the edit ran once");
}

#[test]
fn an_edit_step_with_the_new_text_present_and_the_old_absent_is_ok_verified() {
    let mut fx = Fixture::new();
    std::fs::write(fx.dir.path().join("work/f.txt"), "alpha gamma\n").unwrap();
    let id = in_flight_tool(&fx, &edit("beta", "gamma"), EffectPolicy::Verify, 1);
    fx.recover(Duration::ZERO, Vec::new());
    let ran = fx.completed(id);
    assert_eq!((ran.completed.outcome, ran.completed.verified), (Outcome::Ok, true));
    assert!(shown(&ran).starts_with("edited "), "{}", shown(&ran));
    assert_eq!(fx.work("f.txt"), "alpha gamma\n");
}

#[test]
fn an_edit_step_with_the_old_text_present_did_not_happen_and_reruns() {
    let mut fx = Fixture::new();
    std::fs::write(fx.dir.path().join("work/f.txt"), "alpha beta\n").unwrap();
    let id = in_flight_tool(&fx, &edit("beta", "gamma"), EffectPolicy::Verify, 1);
    fx.recover(Duration::ZERO, Vec::new());
    let ran = fx.completed(id);
    assert_eq!((ran.completed.outcome, ran.completed.verified), (Outcome::Ok, false));
    assert_eq!(fx.attempts(id), [1, 2]);
    assert_eq!(fx.work("f.txt"), "alpha gamma\n");
}

#[test]
fn an_edit_step_where_neither_text_is_present_is_interrupted() {
    let mut fx = Fixture::new();
    std::fs::write(fx.dir.path().join("work/f.txt"), "something else\n").unwrap();
    let id = in_flight_tool(&fx, &edit("beta", "gamma"), EffectPolicy::Verify, 1);
    fx.recover(Duration::ZERO, Vec::new());
    assert_eq!(fx.completed(id).completed.outcome, Outcome::Interrupted);
    assert_eq!(fx.work("f.txt"), "something else\n");
}

/// A step that crashes agentd at its first run and at each rerun, 3 times.
fn crash_three_times(fx: &mut Fixture) -> Seq {
    kill_before_completed(fx);
    assert!(fx.try_tools(&[echo("boom")]).is_err());
    // Two more crashes, each in the rerun of a recovery.
    for _ in 0..2 {
        assert!(fx.try_recover(Duration::ZERO, Vec::new()).is_err());
    }
    in_flight(&fx.store()).unwrap()[0].step_id
}

#[test]
fn a_step_that_crashes_agentd_every_time_runs_3_times_then_is_poisoned() {
    let mut fx = Fixture::new();
    let id = crash_three_times(&mut fx);
    assert_eq!((fx.attempts(id), fx.echo_runs.load(Ordering::SeqCst)), (vec![1, 2, 3], 3));
    let done = fx.recover(Duration::ZERO, Vec::new());
    assert_eq!((done.in_flight, done.poisoned), (1, 1));
    assert_eq!(fx.echo_runs.load(Ordering::SeqCst), 3, "a poisoned step does not run");
    let ran = fx.completed(id);
    assert_eq!(ran.completed.outcome, Outcome::Poisoned);
    assert_eq!(shown(&ran), text::poisoned(3));
    let kinds = fx.kinds();
    let at = kinds.iter().position(|k| *k == "step_poisoned").unwrap();
    assert_eq!(kinds[at + 1], "step_completed");
    assert_eq!(alerts(&fx), [AlertCode::Poisoned]);
    assert!(fx.lines().iter().any(|l| l.contains("poisoned")), "{:?}", fx.lines());
    assert_eq!(pauses(&fx), Vec::new(), "a poisoned tool step does not pause");
    // It never runs again.
    restart(&fx);
    assert_eq!(fx.recover(Duration::ZERO, Vec::new()).in_flight, 0);
    assert_eq!(fx.echo_runs.load(Ordering::SeqCst), 3);
    assert!(fx.store().projections_match_rebuild().unwrap());
}

#[test]
fn a_verify_step_at_the_poison_limit_whose_effect_happened_is_ok_verified_not_poisoned() {
    // Its third attempt edited the file, then agentd crashed before the commit.
    let mut fx = Fixture::new();
    std::fs::write(fx.dir.path().join("work/f.txt"), "alpha gamma\n").unwrap();
    let id = in_flight_tool(&fx, &edit("beta", "gamma"), EffectPolicy::Verify, 3);
    let done = fx.recover(Duration::ZERO, Vec::new());
    assert_eq!((done.in_flight, done.poisoned), (1, 0));
    let ran = fx.completed(id);
    assert_eq!((ran.completed.outcome, ran.completed.verified), (Outcome::Ok, true));
    assert_eq!(fx.attempts(id), [3], "it does not run again");
    assert_eq!(alerts(&fx), []);
    // The effect did not happen: it would run again, so it is poisoned.
    let mut fx = Fixture::new();
    std::fs::write(fx.dir.path().join("work/f.txt"), "alpha beta\n").unwrap();
    let id = in_flight_tool(&fx, &edit("beta", "gamma"), EffectPolicy::Verify, 3);
    assert_eq!(fx.recover(Duration::ZERO, Vec::new()).poisoned, 1);
    assert_eq!(fx.completed(id).completed.outcome, Outcome::Poisoned);
    assert_eq!(fx.work("f.txt"), "alpha beta\n");
}

#[test]
fn the_poison_limit_comes_from_the_definition() {
    let mut fx = Fixture::with("[limits]\npoison = 5\n");
    let id = in_flight_tool(&fx, &echo("x"), EffectPolicy::Rerun, 4);
    fx.recover(Duration::ZERO, Vec::new());
    assert_eq!(fx.completed(id).completed.outcome, Outcome::Ok);
    assert_eq!(fx.attempts(id), [4, 5]);
}

#[test]
fn a_poisoned_model_step_pauses_the_agent() {
    let mut fx = Fixture::new();
    let id = in_flight_model(&fx, 3);
    let done = fx.recover(Duration::ZERO, Vec::new());
    assert_eq!(done.poisoned, 1);
    let ran = fx.completed(id);
    assert_eq!(ran.completed.outcome, Outcome::Poisoned);
    assert_eq!(
        ran.completed.output,
        StepOutput::Failed { error: "not run: this call crashed agentd 3 times".into() }
    );
    let paused = pauses(&fx);
    assert_eq!(paused.len(), 1);
    assert_eq!(paused[0].by, PauseBy::Agentd);
    assert_eq!(alerts(&fx), [AlertCode::Poisoned, AlertCode::Paused]);
}

#[test]
fn a_poisoned_codemode_step_closes_its_open_gateway_calls_as_unknown_first() {
    let mut fx = Fixture::new();
    let script = call("codemode", json!({"script": "..."}), "toolu_c");
    let id = in_flight_tool(&fx, &script, EffectPolicy::Rerun, 3);
    let log = |kind| fx.store().append(NewEvent::new(kind).step(StepLink::Of(id))).unwrap();
    for n in 1..=3 {
        let args = json!({"n": n});
        log(EventKind::GatewayCallStarted(GatewayCallStarted {
            step_id: id,
            attempt: n,
            n,
            tool: "t.echo".into(),
            args_hash: args_hash(&args),
            args,
            runtime: "rt/1".into(),
        }));
    }
    let done = GatewayCallCompleted {
        step_id: id,
        n: 1,
        outcome: CallOutcome::Ok,
        result: json!(1),
        duration_ms: 5,
    };
    log(EventKind::GatewayCallCompleted(done));
    assert_eq!(fx.recover(Duration::ZERO, Vec::new()).poisoned, 1);
    assert_eq!(fx.completed(id).completed.outcome, Outcome::Poisoned);
    // Invariant 5 of `core/codemode.md`: calls 2 and 3 close before the step.
    let kinds = fx.kinds();
    let at = kinds.iter().position(|k| *k == "step_poisoned").unwrap();
    let want =
        ["gateway_call_completed", "gateway_call_completed", "step_poisoned", "step_completed"];
    assert_eq!(kinds[at - 2..=at + 1], want);
    let journal = Journal::read(fx.store().db(), id).unwrap();
    assert_eq!(journal.open().count(), 0);
    assert_eq!(journal.ran(), "1 t.echo ok, 2 t.echo unknown, 3 t.echo unknown");
    let text = journal.get(3).unwrap().completed.as_ref().unwrap().result.clone();
    assert_eq!(text, json!(CallError::Unknown { n: 3, tool: "t.echo".into() }.to_string()));
    assert!(fx.store().projections_match_rebuild().unwrap());
}

#[test]
fn a_codemode_step_that_completes_with_open_gateway_calls_closes_them_as_unknown_first() {
    // `codemode` is not enabled here: its rerun completes `Revoked`, an
    // outcome whose effect never ran to close its calls.
    let mut fx = Fixture::new();
    let script = call("codemode", json!({"script": "..."}), "toolu_c");
    let id = in_flight_tool(&fx, &script, EffectPolicy::Rerun, 1);
    let args = json!({});
    let started = GatewayCallStarted {
        step_id: id,
        attempt: 1,
        n: 1,
        tool: "t.echo".into(),
        args_hash: args_hash(&args),
        args,
        runtime: "rt/1".into(),
    };
    let event = NewEvent::new(EventKind::GatewayCallStarted(started)).step(StepLink::Of(id));
    fx.store().append(event).unwrap();
    fx.recover(Duration::ZERO, Vec::new());
    assert_eq!(fx.completed(id).completed.outcome, Outcome::Revoked);
    let kinds = fx.kinds();
    let at = kinds.iter().rposition(|k| *k == "step_completed").unwrap();
    assert_eq!(kinds[at - 1], "gateway_call_completed");
    let journal = Journal::read(fx.store().db(), id).unwrap();
    assert_eq!(journal.ran(), "1 t.echo unknown");
    assert!(fx.store().projections_match_rebuild().unwrap());
}

#[test]
fn an_in_flight_model_step_reruns_with_the_same_step_id_and_the_next_attempt() {
    let mut fx = Fixture::new();
    let id = in_flight_model(&fx, 1);
    fx.recover(Duration::ZERO, vec![Ok(response())]);
    let ran = fx.completed(id);
    assert_eq!(ran.completed.outcome, Outcome::Ok);
    assert!(matches!(ran.completed.output, StepOutput::Model(_)));
    assert_eq!(fx.attempts(id), [1, 2]);
    assert_eq!(pauses(&fx), Vec::new());
}

#[test]
fn a_stored_surface_policy_wins_over_the_binarys_rerun_and_the_text_has_the_down_time() {
    let mut fx = Fixture::new();
    // `echo` is Rerun in this binary; the step_started stored Surface.
    let id = in_flight_tool(&fx, &echo("x"), EffectPolicy::Surface, 1);
    fx.clock.advance(Duration::from_mins(130));
    fx.recover(Duration::from_mins(130), Vec::new());
    let ran = fx.completed(id);
    assert_eq!(ran.completed.outcome, Outcome::Interrupted);
    assert_eq!(
        shown(&ran),
        "interrupted: started 2026-01-01 00:00 +00:00, agentd was down 2h 10m, outcome unknown"
    );
    assert!(tool_output(&ran).is_error);
    assert_eq!(fx.echo_runs.load(Ordering::SeqCst), 0);
}

#[test]
fn three_parallel_calls_killed_after_one_completes_recover_by_their_own_policies() {
    let mut fx = Fixture::new();
    std::fs::write(fx.dir.path().join("work/f.txt"), "alpha beta\n").unwrap();
    let done = fx.tool(&call("echo", json!({"text": "a"}), "toolu_a"));
    let b = in_flight_tool(
        &fx,
        &call("surface", json!({"text": "b"}), "toolu_b"),
        EffectPolicy::Surface,
        1,
    );
    let c = in_flight_tool(&fx, &edit("beta", "gamma"), EffectPolicy::Verify, 1);
    let r = fx.recover(Duration::ZERO, Vec::new());
    assert_eq!((r.in_flight, r.poisoned), (2, 0));
    assert_eq!(fx.completed(done.step_id).completed.outcome, Outcome::Ok);
    assert_eq!(fx.completed(b).completed.outcome, Outcome::Interrupted);
    assert_eq!(fx.surface_runs.load(Ordering::SeqCst), 0);
    // The edit had not happened (old present): it reruns.
    assert_eq!((fx.completed(c).completed.outcome, fx.attempts(c)), (Outcome::Ok, vec![1, 2]));
    assert_eq!(in_flight(&fx.store()).unwrap(), Vec::new());
}

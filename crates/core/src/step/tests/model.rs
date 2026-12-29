//! Model steps: the call classes, retries, alerts and the pause.

use std::time::Duration;

use serde_json::json;

use super::tool::{hook, says};
use super::*;
use crate::log::NewEvent;
use crate::log::payloads::{
    AgentPaused, AlertCode, InboxDelivered, ModelInput, Outcome, PauseBy, StepKind, WakeVerdict,
};
use crate::provider::{ProviderError, TimeoutPhase};
use crate::step::ModelRequest;

fn down() -> Result<Response, ProviderError> {
    Err(ProviderError::Transport("connect refused".into()))
}

/// A call that runs past `provider.total_timeout` with its stream running.
fn timed_out() -> Result<Response, ProviderError> {
    Err(ProviderError::TotalTimeout {
        timeout: Duration::from_mins(15),
        phase: TimeoutPhase::Streaming,
    })
}

fn upstream(status: u16) -> Result<Response, ProviderError> {
    Err(ProviderError::from_status(status, None, "busy"))
}

/// A 200 stream that carries an `error` event: the upstream is overloaded,
/// whatever the status (O26).
fn overloaded() -> Result<Response, ProviderError> {
    let s = "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}\n\n";
    Err(crate::provider::sse::join(s.as_bytes()).expect_err("an error event"))
}

/// A response from an upstream other than the pin: class upstream fails (O23).
fn other_upstream() -> Result<Response, ProviderError> {
    Err(ProviderError::Upstream {
        status: 200,
        retry_after: None,
        body: "served by upstream \"Google\", but the request pins \"anthropic\"".into(),
    })
}

/// The waits of `fx`, each within a fifth below its base: the jitter of O26.
fn jittered(waits: &[Duration], base: &[u64]) {
    assert_eq!(waits.len(), base.len(), "{waits:?}");
    for (w, b) in waits.iter().zip(base) {
        let ms = u64::try_from(w.as_millis()).unwrap();
        assert!(ms <= b * 1000, "{ms} ms is more than {b} s");
        assert!(ms >= b * 800, "{ms} ms is cut past 20 % of {b} s");
    }
}

/// Runs one model step on `script`; gives the step and the stderr lines.
fn model(fx: &mut Fixture, script: Vec<Result<Response, ProviderError>>) -> Ran {
    model_with(fx, script, Vec::new())
}

fn model_with(
    fx: &mut Fixture,
    script: Vec<Result<Response, ProviderError>>,
    with: Vec<NewEvent>,
) -> Ran {
    try_model(fx, script, with).expect("a pause or a stop left the step in flight")
}

/// Runs one model step; `None` when a pause or a stop ended a retry wait.
fn try_model(
    fx: &mut Fixture,
    script: Vec<Result<Response, ProviderError>>,
    with: Vec<NewEvent>,
) -> Option<Ran> {
    let faux = Faux::new(script);
    let lines = fx.lines.clone();
    let sink = move |l: &str| lines.lock().unwrap().push(l.to_owned());
    let req = request();
    let call = ModelRequest { request: &req, tokens: 10, turn_steps: 1, with };
    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
    rt.block_on(fx.runner(&faux, &sink).run_model(call)).unwrap()
}

/// Every `agent_paused` in the log.
fn pauses(fx: &Fixture) -> Vec<AgentPaused> {
    fx.events()
        .into_iter()
        .filter_map(|e| match e.kind {
            EventKind::AgentPaused(p) => Some(p),
            _ => None,
        })
        .collect()
}

/// The codes of every `alert_raised` in the log.
fn alerts(fx: &Fixture) -> Vec<AlertCode> {
    fx.events()
        .into_iter()
        .filter_map(|e| match e.kind {
            EventKind::AlertRaised(a) => Some(a.code),
            _ => None,
        })
        .collect()
}

/// The verdict of every `wake_decided` in the log, in order.
fn verdicts(fx: &Fixture) -> Vec<WakeVerdict> {
    fx.events()
        .into_iter()
        .filter_map(|e| match e.kind {
            EventKind::WakeDecided(w) => Some(w.verdict),
            _ => None,
        })
        .collect()
}

#[test]
fn an_ok_model_step_stores_the_response_and_does_not_pause() {
    let mut fx = Fixture::new();
    let ran = model(&mut fx, vec![Ok(response())]);
    assert_eq!(ran.completed.outcome, Outcome::Ok);
    assert_eq!(ran.completed.output, StepOutput::Model(response()));
    assert_eq!(fx.kinds(), ["step_started", "step_completed"]);
    let EventKind::StepStarted(s) = fx.events()[0].kind.clone() else { panic!("step_started") };
    assert_eq!((s.kind, s.policy, s.attempt), (StepKind::Model, EffectPolicy::Rerun, 1));
    let input: ModelInput = serde_json::from_value(s.input).unwrap();
    let bytes = crate::provider::serialize(&request(), &fx.def.provider);
    assert_eq!(input.request_hash, crate::Hash::of(&bytes));
    assert_eq!(pauses(&fx), Vec::<AgentPaused>::new());
}

#[test]
fn events_given_with_the_call_commit_with_step_started_before_it() {
    let mut fx = Fixture::new();
    let delivered = NewEvent::new(EventKind::InboxDelivered(InboxDelivered {
        items: vec![Seq(1)],
        now: FakeClock::START,
        more: 0,
        text: "e".into(),
    }));
    model_with(&mut fx, vec![Ok(response())], vec![delivered]);
    assert_eq!(fx.kinds(), ["inbox_delivered", "step_started", "step_completed"]);
}

#[test]
fn fleetd_down_for_5_minutes_completes_the_step_after_it_returns_with_one_start_and_attempt_1() {
    let mut fx = Fixture::new();
    let mut script: Vec<_> = (0..10).map(|_| down()).collect();
    script.push(Ok(response()));
    let ran = model(&mut fx, script);
    assert_eq!(ran.completed.outcome, Outcome::Ok);
    let waited: Duration = fx.sleep.waits().iter().sum();
    // Each wait is cut by up to 20 % (O26), so about 5 minutes.
    assert!(waited >= Duration::from_mins(4) && waited < Duration::from_secs(400), "{waited:?}");
    jittered(&fx.sleep.waits(), &[1, 2, 4, 8, 16, 32, 60, 60, 60, 60]);
    assert_eq!(fx.kinds(), ["step_started", "step_completed"]);
    assert_eq!(alerts(&fx), Vec::<AlertCode>::new());
}

#[test]
fn fleetd_down_longer_than_fleetd_wait_raises_one_alert_for_the_outage() {
    let mut fx = Fixture::new();
    let mut script: Vec<_> = (0..30).map(|_| down()).collect();
    script.push(Ok(response()));
    let ran = model(&mut fx, script);
    assert_eq!(ran.completed.outcome, Outcome::Ok);
    assert_eq!(alerts(&fx), [AlertCode::FleetdUnreachable]);
    assert_eq!(
        fx.lines(),
        ["alert fleetd_unreachable: fleetd is unreachable since 2026-01-01T00:00:00Z. Steps wait."]
    );
    // The alert and its system item commit while the step is in flight,
    // before step_completed.
    assert_eq!(
        fx.kinds(),
        ["step_started", "alert_raised", "inbox_received", "wake_decided", "step_completed"]
    );
    assert_eq!(pauses(&fx), Vec::<AgentPaused>::new());
}

#[test]
fn the_fleet_kill_switch_blocks_the_model_step_with_no_retry_and_pauses_the_agent() {
    let mut fx = Fixture::new();
    let refused = Err(ProviderError::Refused { reason: "kill switch".into() });
    let ran = model(&mut fx, vec![refused]);
    assert_eq!(ran.completed.outcome, Outcome::Blocked);
    assert_eq!(
        ran.completed.output,
        StepOutput::Failed { error: "blocked by fleetd: kill switch".into() }
    );
    assert_eq!(fx.sleep.waits(), Vec::<Duration>::new());
    assert_eq!(pauses(&fx), [AgentPaused { by: PauseBy::Fleetd, reason: "kill switch".into() }]);
    assert_eq!(alerts(&fx), Vec::<AlertCode>::new());
}

#[test]
fn six_responses_from_another_upstream_end_the_step_as_error_and_pause_after_5_retries() {
    let mut fx = Fixture::new();
    let ran = model(&mut fx, (0..6).map(|_| other_upstream()).collect());
    assert_eq!(ran.completed.outcome, Outcome::Error);
    assert_eq!(fx.sleep.waits().len(), 5);
    let StepOutput::Failed { error } = &ran.completed.output else { panic!("no response") };
    assert!(error.contains("HTTP 200") && error.contains("5 retries"), "{error}");
    assert_eq!(pauses(&fx).len(), 1);
    assert_eq!(pauses(&fx)[0].by, PauseBy::Agentd);
    assert_eq!(alerts(&fx), [AlertCode::Paused]);
    assert_eq!(
        fx.kinds(),
        [
            "step_started",
            "step_completed",
            "agent_paused",
            "alert_raised",
            "inbox_received",
            "wake_decided"
        ]
    );
    assert_eq!(fx.lines().len(), 1);
    assert!(fx.lines()[0].starts_with("alert paused: agent paused by agentd: model step 1 failed"));
}

#[test]
fn a_call_that_always_runs_past_total_timeout_pauses_after_model_retries_and_names_it() {
    let mut fx = Fixture::new();
    // More calls than retries: a step that looped would run out of script.
    let ran = model(&mut fx, (0..20).map(|_| timed_out()).collect());
    assert_eq!(ran.completed.outcome, Outcome::Error);
    let retries = u32::try_from(fx.sleep.waits().len()).unwrap();
    assert_eq!(retries, fx.def.limits.model_retries, "a total timeout is bounded");
    let StepOutput::Failed { error } = &ran.completed.output else { panic!("no failure") };
    assert!(error.contains("provider.total_timeout"), "{error}");
    let gave_up = format!("(gave up after {} retries)", fx.def.limits.model_retries);
    assert!(error.contains(gave_up.as_str()), "{error}");
    assert_eq!(pauses(&fx).len(), 1);
    assert_eq!(pauses(&fx)[0].by, PauseBy::Agentd);
    assert!(pauses(&fx)[0].reason.contains("provider.total_timeout"), "{}", pauses(&fx)[0].reason);
    assert_eq!(alerts(&fx), [AlertCode::Paused]);
    assert!(fx.lines()[0].contains("provider.total_timeout"), "{}", fx.lines()[0]);
    assert_eq!(fx.attempts(Seq(1)), [1], "a retry is not a new attempt");
}

#[test]
fn thirty_minutes_of_upstream_down_retries_with_no_pause_and_raises_one_alert() {
    let mut fx = Fixture::new();
    // 503, 502, 529 and a 200 stream with an `error` event, over and over.
    let mut script: Vec<_> = (0..48)
        .map(|i| match i % 4 {
            0 => upstream(503),
            1 => upstream(502),
            2 => upstream(529),
            _ => overloaded(),
        })
        .collect();
    script.push(Ok(response()));
    let ran = model(&mut fx, script);
    assert_eq!(ran.completed.outcome, Outcome::Ok);
    let waited: Duration = fx.sleep.waits().iter().sum();
    assert!(waited >= Duration::from_mins(30), "{waited:?}");
    assert_eq!(fx.attempts(Seq(1)), [1], "a retry is not a new attempt");
    assert_eq!(fx.kinds().iter().filter(|k| **k == "step_started").count(), 1);
    assert_eq!(pauses(&fx), Vec::<AgentPaused>::new(), "upstream down never pauses");
    assert_eq!(alerts(&fx), [AlertCode::UpstreamDown]);
    assert_eq!(fx.lines().len(), 1);
    assert!(
        fx.lines()[0].starts_with(
            "alert upstream_down: upstream anthropic has failed since 2026-01-01T00:00:00Z: "
        ),
        "{}",
        fx.lines()[0]
    );
    assert!(fx.lines()[0].ends_with("Steps wait and go on when it answers; no action is needed."));
}

#[test]
fn an_upstream_down_that_recovers_within_upstream_wait_completes_ok_with_no_alert() {
    let mut fx = Fixture::new();
    let slow = Err(ProviderError::from_status(429, Some(Duration::from_secs(7)), "slow down"));
    let ran = model(&mut fx, vec![slow, upstream(529), overloaded(), Ok(response())]);
    assert_eq!(ran.completed.outcome, Outcome::Ok);
    jittered(&fx.sleep.waits(), &[7, 2, 4]);
    assert_eq!(pauses(&fx), Vec::<AgentPaused>::new());
    assert_eq!(alerts(&fx), Vec::<AlertCode>::new());
}

#[test]
fn an_outage_then_a_connect_failure_then_an_outage_raises_two_upstream_down_alerts() {
    let mut fx = Fixture::new();
    let mut script: Vec<_> = (0..16).map(|_| upstream(503)).collect();
    // A call of another class ends the outage of the first.
    script.push(down());
    script.extend((0..12).map(|_| upstream(503)));
    script.push(Ok(response()));
    let ran = model(&mut fx, script);
    assert_eq!(ran.completed.outcome, Outcome::Ok);
    assert_eq!(alerts(&fx), [AlertCode::UpstreamDown, AlertCode::UpstreamDown]);
    assert_eq!(fx.lines().len(), 2);
    assert_eq!(pauses(&fx), Vec::<AgentPaused>::new());
    assert_eq!(fx.attempts(Seq(1)), [1]);
}

#[test]
fn a_pause_in_a_retry_wait_leaves_the_step_in_flight_and_its_rerun_keeps_the_attempt() {
    let mut fx = Fixture::new();
    // The operator pauses the agent during the outage.
    fx.sleep.interrupt();
    // A second try would take the `Ok` and complete the step.
    let first = try_model(&mut fx, vec![upstream(503), Ok(response())], Vec::new());
    assert!(first.is_none(), "the step stays in flight");
    assert_eq!(fx.kinds(), ["step_started"], "no step_completed, and no second step");
    assert_eq!(fx.sleep.waits().len(), 1, "the wait ended on the pause");
    assert_eq!(fx.attempts(Seq(1)), [1]);
    assert_eq!(pauses(&fx), Vec::<AgentPaused>::new(), "the loop is paused, not this step");
    // The resume reruns the in-flight step: the same `step_id`, the same
    // attempt (a retry is not a new attempt), and one `step_completed`.
    fx.sleep.resume();
    let ran = model(&mut fx, vec![Ok(response())]);
    assert_eq!(ran.completed.outcome, Outcome::Ok);
    assert_eq!(ran.step_id, Seq(1));
    assert_eq!(fx.attempts(Seq(1)), [1, 1], "a retry is not a new attempt");
    assert_eq!(fx.kinds(), ["step_started", "step_started", "step_completed"]);
    assert_eq!(fx.completed(Seq(1)), ran);
}

#[test]
fn a_model_step_that_ends_with_error_pauses_the_agent_and_raises_paused() {
    let mut fx = Fixture::new();
    let rejected = Err(ProviderError::from_status(400, None, "bad request"));
    let ran = model(&mut fx, vec![rejected]);
    assert_eq!(ran.completed.outcome, Outcome::Error);
    assert!(fx.sleep.waits().is_empty(), "a rejected call is not retried");
    assert_eq!(pauses(&fx)[0].by, PauseBy::Agentd);
    assert_eq!(alerts(&fx), [AlertCode::Paused]);
}

#[test]
fn a_rejection_that_names_thinking_points_the_pause_at_the_definition_field() {
    let mut fx = Fixture::new();
    let body = "messages.0: thinking.type.enabled is not supported for this model";
    let rejected = Err(ProviderError::from_status(400, None, body));
    let ran = model(&mut fx, vec![rejected]);
    assert_eq!(ran.completed.outcome, Outcome::Error);
    let reason = pauses(&fx)[0].reason.clone();
    assert!(reason.contains("the definition's `thinking` field"), "{reason}");
    assert!(reason.contains("depends on the model"), "{reason}");
    // The step's own error stays the provider's words, with no hint.
    let StepOutput::Failed { error } = &ran.completed.output else { panic!("no failure") };
    assert!(error.starts_with("model request rejected (HTTP 400): "), "{error}");
    assert!(error.ends_with("then resume the agent"), "{error}");
    assert!(!error.contains("`thinking` field"), "{error}");
}

#[test]
fn a_pre_step_hook_that_blocks_a_model_step_calls_no_model_and_pauses() {
    let mut fx =
        Fixture::with(&hook("pre_step", "budget", &says("hook.ran", "block", "over budget")));
    // An empty script: a call would fail the test.
    let ran = model(&mut fx, Vec::new());
    assert_eq!(ran.completed.outcome, Outcome::Blocked);
    assert_eq!(
        ran.completed.output,
        StepOutput::Failed { error: "blocked by hook budget: over budget".into() }
    );
    assert_eq!(fx.work("hook.ran"), "ran\n");
    assert_eq!(
        fx.kinds(),
        [
            "step_started",
            "hook_verdict",
            "step_completed",
            "agent_paused",
            "alert_raised",
            "inbox_received",
            "wake_decided"
        ]
    );
}

#[test]
fn a_post_step_hook_runs_once_on_a_model_step_and_its_verdict_commits_with_it() {
    let mut fx = Fixture::with(&hook("post_step", "watch", &says("hook.ran", "allow", "ok")));
    model(&mut fx, vec![Ok(response())]);
    assert_eq!(fx.work("hook.ran"), "ran\n");
    assert_eq!(fx.kinds(), ["step_started", "hook_verdict", "step_completed"]);
}

#[test]
fn a_cut_at_max_tokens_with_no_tool_call_wakes_the_agent_in_its_commit() {
    let mut fx = Fixture::new();
    let cut = Response { stop_reason: StopReason::MaxTokens, ..response() };
    let ran = model(&mut fx, vec![Ok(cut)]);
    assert_eq!(ran.completed.outcome, Outcome::Ok);
    assert_eq!(fx.kinds(), ["step_started", "step_completed", "inbox_received", "wake_decided"]);
    let EventKind::InboxReceived(item) = &fx.events()[2].kind else { panic!("no item") };
    let n = fx.def.max_tokens;
    assert_eq!(item.body, format!("your last response stopped at max_tokens ({n})."));
    assert_eq!(verdicts(&fx), [WakeVerdict::Wake], "the model goes on at once");
    assert!(
        crate::inbox::should_wake(&fx.store(), None, crate::Timestamp(0)).unwrap(),
        "a cut with no tool call wakes the agent"
    );
    assert_eq!(alerts(&fx), Vec::<AlertCode>::new(), "one cut is under the cap");
}

#[test]
fn a_second_cut_in_a_row_defers_the_turn_and_raises_max_tokens_cuts() {
    let mut fx = Fixture::new();
    let cut = Response { stop_reason: StopReason::MaxTokens, ..response() };
    model(&mut fx, vec![Ok(cut.clone())]);
    let second = model(&mut fx, vec![Ok(cut)]);
    assert_eq!(
        verdicts(&fx),
        [WakeVerdict::Wake, WakeVerdict::Defer, WakeVerdict::Defer],
        "the cap stops the loop, and the alert's own item defers"
    );
    assert_eq!(alerts(&fx), [AlertCode::MaxTokensCuts]);
    let step = second.step_id;
    let n = fx.def.max_tokens;
    let line = format!(
        "alert max_tokens_cuts: step {step}: the last 2 model steps stopped at max_tokens ({n}) \
         with no tool call. The turn ended instead of looping. Raise max_tokens in the definition."
    );
    assert_eq!(fx.lines(), [line]);
}

#[test]
fn a_cut_with_a_tool_call_defers_and_the_next_cut_without_one_wakes() {
    let mut fx = Fixture::new();
    let tools = json!([{"type": "tool_use", "id": "toolu_1", "name": "echo", "input": {}}]);
    let with = Response { content: tools, stop_reason: StopReason::MaxTokens, ..response() };
    model(&mut fx, vec![Ok(with)]);
    assert_eq!(verdicts(&fx), [WakeVerdict::Defer], "the tool calls carry the turn");
    let cut = Response { stop_reason: StopReason::MaxTokens, ..response() };
    model(&mut fx, vec![Ok(cut)]);
    assert_eq!(
        verdicts(&fx),
        [WakeVerdict::Defer, WakeVerdict::Wake],
        "a cut with a tool call does not count toward the cap"
    );
    assert_eq!(alerts(&fx), Vec::<AlertCode>::new(), "no alert under the cap");
}

#[test]
fn a_response_that_stops_at_refusal_raises_model_refused_and_tells_the_model() {
    let mut fx = Fixture::new();
    let refused = Response {
        content: json!([]),
        stop_reason: StopReason::Refusal,
        upstream: Some("anthropic".into()),
        ..response()
    };
    let ran = model(&mut fx, vec![Ok(refused)]);
    assert_eq!(ran.completed.outcome, Outcome::Ok, "a refusal is not a failed call");
    assert_eq!(alerts(&fx), [AlertCode::ModelRefused]);
    let line = "alert model_refused: step 1: the model refused to answer (upstream anthropic). \
                Nothing was sent; the next turn tells the model.";
    assert_eq!(fx.lines(), [line]);
    // The model's own item commits with `step_completed`; the alert's text
    // is the second `system` item, as for every alert.
    assert_eq!(
        fx.kinds(),
        [
            "step_started",
            "step_completed",
            "inbox_received",
            "wake_decided",
            "alert_raised",
            "inbox_received",
            "wake_decided"
        ]
    );
    let EventKind::InboxReceived(item) = &fx.events()[2].kind else { panic!("no item") };
    assert_eq!(item.body, "your last response stopped at refusal, and nothing was sent.");
    assert!(
        !crate::inbox::should_wake(&fx.store(), None, crate::Timestamp(0)).unwrap(),
        "a system item defers"
    );
    assert_eq!(pauses(&fx), Vec::<AgentPaused>::new(), "a refusal is not a pause");
}

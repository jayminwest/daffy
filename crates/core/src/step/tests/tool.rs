//! Tool steps: `run_parallel`, hooks, permit, validate, outcome texts.

use std::sync::atomic::Ordering;
use std::time::Duration;

use serde_json::json;

use super::*;
use crate::log::payloads::{Outcome, PauseBy, StepKind, StepStarted, Verdict};
use crate::log::{NewEvent, StepLink};
use crate::step::in_flight;
use crate::step::text;
use crate::tools::{Enabled, Ended};

/// One hook at `point` that runs the shell `body`: no script file.
pub(super) fn hook(point: &str, name: &str, body: &str) -> String {
    format!("[[hooks.{point}]]\nname = \"{name}\"\ncmd = [\"/bin/sh\", \"-c\", '''{body}''']\n")
}

/// A hook body that marks `work/<marker>` and gives `verdict`.
pub(super) fn says(marker: &str, verdict: &str, reason: &str) -> String {
    format!(
        "echo ran >> {marker}; cat >/dev/null; echo '{{\"verdict\": \"{verdict}\", \"reason\": \"{reason}\"}}'"
    )
}

/// A fixture with one hook `guard` at `point` that gives `verdict`.
fn hooked(point: &str, verdict: &str) -> Fixture {
    Fixture::with(&hook(point, "guard", &says("hook.ran", verdict, "no rm")))
}

#[test]
fn a_tool_step_runs_its_effect_and_logs_started_then_completed() {
    let mut fx = Fixture::new();
    let ran = fx.tool(&echo("hello"));
    assert_eq!(ran.completed.outcome, Outcome::Ok);
    assert_eq!(shown(&ran), "hello");
    assert!(!tool_output(&ran).is_error);
    assert_eq!(fx.echo_runs.load(Ordering::SeqCst), 1);
    assert_eq!(fx.kinds(), ["step_started", "step_completed"]);
    let events = fx.events();
    assert!(events.iter().all(|e| e.step_id == Some(ran.step_id)));
    assert_eq!(events[0].seq, ran.step_id);
}

#[test]
fn a_tool_steps_step_started_has_the_tool_use_id_and_the_model_step_of_its_call() {
    let mut fx = Fixture::new();
    fx.tool(&call("echo", json!({"text": "x"}), "toolu_42"));
    let EventKind::StepStarted(StepStarted { kind, input, policy, attempt }) =
        fx.events()[0].kind.clone()
    else {
        panic!("step_started first")
    };
    let StepKind::Tool { name, call } = kind else { panic!("a tool step") };
    assert_eq!(
        (name.as_str(), call.tool_use_id.as_str(), call.model_step),
        ("echo", "toolu_42", Seq(1))
    );
    assert_eq!((input, policy, attempt), (json!({"text": "x"}), EffectPolicy::Rerun, 1));
}

#[test]
fn step_started_commits_before_the_effect_starts() {
    let mut fx = Fixture::new();
    let ran = fx.tool(&call("peek", json!({}), "toolu_1"));
    assert_eq!(shown(&ran), "committed=true");
}

#[test]
fn a_tool_error_completes_as_error_with_its_text() {
    let mut fx = Fixture::new();
    let ran = fx.tool(&call("echo", json!({"text": "boom", "fail": true}), "toolu_1"));
    assert_eq!(ran.completed.outcome, Outcome::Error);
    assert_eq!(shown(&ran), "failed: boom");
    assert!(tool_output(&ran).is_error);
}

#[test]
fn invalid_input_completes_as_error_and_runs_no_effect() {
    let mut fx = Fixture::new();
    let ran = fx.tool(&call("echo", json!({"text": 5}), "toolu_1"));
    assert_eq!(ran.completed.outcome, Outcome::Error);
    assert!(tool_output(&ran).is_error);
    assert!(shown(&ran).contains("text"), "{}", shown(&ran));
    assert_eq!(fx.echo_runs.load(Ordering::SeqCst), 0);
}

#[test]
fn a_tool_removed_from_tools_enabled_between_two_steps_is_revoked_with_the_time_of_the_change() {
    let mut fx = Fixture::new();
    assert_eq!(fx.tool(&echo("a")).completed.outcome, Outcome::Ok);
    let removed = crate::Timestamp(FakeClock::START.as_millis() + 90 * 60_000);
    fx.enabled =
        Enabled::from_history(&[(FakeClock::START, vec!["echo", "read"]), (removed, vec!["read"])]);
    fx.clock.advance(Duration::from_mins(120));
    let ran = fx.tool(&echo("b"));
    assert_eq!(ran.completed.outcome, Outcome::Revoked);
    assert!(tool_output(&ran).is_error);
    assert_eq!(
        shown(&ran),
        "tool echo was disabled at 2026-01-01 01:30 +00:00 (30m ago). Enabled: read."
    );
    assert_eq!(fx.echo_runs.load(Ordering::SeqCst), 1);
}

#[test]
fn an_unknown_tool_is_revoked_and_names_the_tools() {
    let mut fx = Fixture::new();
    let ran = fx.tool(&call("nope", json!({}), "toolu_1"));
    assert_eq!(ran.completed.outcome, Outcome::Revoked);
    assert!(shown(&ran).starts_with("tool nope does not exist. Tools: "), "{}", shown(&ran));
}

#[test]
fn a_pre_step_hook_that_blocks_stops_the_effect_and_logs_its_verdict_then_blocked() {
    let mut fx = hooked("pre_step", "block");
    let ran = fx.tool(&echo("rm -rf /"));
    assert_eq!(fx.echo_runs.load(Ordering::SeqCst), 0);
    assert_eq!(ran.completed.outcome, Outcome::Blocked);
    assert_eq!(shown(&ran), text::blocked_by_hook("guard", "no rm"));
    assert_eq!(shown(&ran), "blocked by hook guard: no rm");
    assert_eq!(tool_output(&ran).blocked_by.as_deref(), Some("guard"));
    assert!(tool_output(&ran).is_error);
    assert_eq!(fx.kinds(), ["step_started", "hook_verdict", "step_completed"]);
}

#[test]
fn a_pre_step_allow_verdict_commits_before_the_effect() {
    let mut fx = hooked("pre_step", "allow");
    let ran = fx.tool(&echo("ok"));
    assert_eq!(ran.completed.outcome, Outcome::Ok);
    assert_eq!(fx.kinds(), ["step_started", "hook_verdict", "step_completed"]);
    assert_eq!(fx.events()[1].step_id, Some(ran.step_id));
}

#[test]
fn a_rerun_step_with_a_logged_pre_step_verdict_is_rerun_by_recovery_without_calling_the_hook() {
    let mut fx = hooked("pre_step", "allow");
    let c = echo("x");
    // Attempt 1 crashed after its pre_step verdict committed: start the
    // step, log a block verdict for it, and leave it in flight.
    let started = StepStarted {
        kind: StepKind::Tool { name: "echo".into(), call: c.call.clone() },
        input: c.input.clone(),
        policy: EffectPolicy::Rerun,
        attempt: 1,
    };
    let step_id = fx
        .store()
        .append(NewEvent::new(EventKind::StepStarted(started)).step(StepLink::This))
        .unwrap();
    let verdict = crate::log::payloads::HookVerdict {
        point: crate::hooks::HookPoint::PreStep,
        hook: "guard".into(),
        verdict: Verdict::Block,
        reason: "logged".into(),
        error: None,
        duration_ms: 0,
        replaced_hash: None,
        js: None,
    };
    fx.store()
        .append(NewEvent::new(EventKind::HookVerdict(verdict)).step(StepLink::Of(step_id)))
        .unwrap();
    assert_eq!(in_flight(&fx.store()).unwrap().len(), 1);

    let done = fx.recover(Duration::ZERO, Vec::new());
    assert_eq!(done.in_flight, 1);
    assert_eq!(fx.work("hook.ran"), "", "the hook ran again");
    let ran = fx.completed(step_id);
    assert_eq!(ran.completed.outcome, Outcome::Blocked);
    assert_eq!(shown(&ran), "blocked by hook guard: logged");
    assert_eq!(fx.attempts(step_id), [1, 2]);
    assert_eq!(fx.echo_runs.load(Ordering::SeqCst), 0);
    assert_eq!(in_flight(&fx.store()).unwrap(), Vec::new());
}

#[test]
fn a_post_step_replace_stores_only_the_new_output() {
    let body = r#"cat >/dev/null; echo '{"verdict": "replace", "reason": "secret", "output": "[redacted]"}'"#;
    let mut fx = Fixture::with(&hook("post_step", "redact", body));
    let ran = fx.tool(&echo("sk-secret"));
    assert_eq!(ran.completed.outcome, Outcome::Ok);
    assert_eq!(shown(&ran), "[redacted]");
    assert_eq!(fx.kinds(), ["step_started", "hook_verdict", "step_completed"]);
    let raw: String = fx
        .store()
        .db()
        .query_row("SELECT payload FROM events WHERE kind = 'step_completed'", [], |r| r.get(0))
        .unwrap();
    assert!(!raw.contains("sk-secret"), "{raw}");
}

#[test]
fn three_parallel_calls_give_one_step_each_in_call_order() {
    let mut fx = Fixture::new();
    let calls = [
        call("echo", json!({"text": "a"}), "toolu_a"),
        call("nope", json!({}), "toolu_b"),
        call("surface", json!({"text": "c"}), "toolu_c"),
    ];
    let ran = fx.tools(&calls);
    let outcomes: Vec<_> = ran.iter().map(|r| r.completed.outcome).collect();
    assert_eq!(outcomes, [Outcome::Ok, Outcome::Revoked, Outcome::Ok]);
    assert_eq!((shown(&ran[0]), shown(&ran[2])), ("a", "c"));
    // Every step_started commits before any step completes.
    assert_eq!(
        fx.kinds(),
        [
            "step_started",
            "step_started",
            "step_started",
            "step_completed",
            "step_completed",
            "step_completed"
        ]
    );
    let ids: Vec<_> = ran.iter().map(|r| r.step_id).collect();
    assert!(ids.windows(2).all(|w| w[0] < w[1]));
    assert_eq!(fx.surface_runs.load(Ordering::SeqCst), 1);
}

#[test]
fn a_write_runs_alone_so_a_bash_of_its_turn_sees_the_old_file_or_the_new_never_the_temp() {
    // daffy-d85223: write's temp file sat in the tree while a bash of the
    // same turn listed it. A write waits for the calls before it and holds
    // the calls after it.
    let mut fx = Fixture::new();
    std::fs::write(fx.dir.path().join("work/a.txt"), "old").unwrap();
    let bash = |cmd: &str, id: &str| call("bash", json!({"command": cmd}), id);
    let write = call("write", json!({"path": "a.txt", "content": "new"}), "toolu_w");
    let ran = fx.tools(&[
        bash("sleep 0.3; cat a.txt", "toolu_before"),
        write,
        bash("ls -A; cat a.txt", "toolu_after"),
    ]);
    assert!(ran.iter().all(|r| r.completed.outcome == Outcome::Ok));
    assert!(shown(&ran[0]).contains("old"), "{}", shown(&ran[0]));
    let after = shown(&ran[2]);
    assert!(after.contains("new") && !after.contains(".tmp"), "{after}");
}

#[test]
fn steps_left_in_flight_keep_their_own_policies() {
    // A kill after one of three parallel steps completed: the other two
    // are in flight, each with the policy its step_started stored.
    let fx = Fixture::new();
    let start = |name: &str, policy| {
        let started = StepStarted {
            kind: StepKind::Tool { name: name.into(), call: echo("x").call },
            input: json!({"text": "x"}),
            policy,
            attempt: 1,
        };
        fx.store()
            .append(NewEvent::new(EventKind::StepStarted(started)).step(StepLink::This))
            .unwrap()
    };
    let a = start("echo", EffectPolicy::Rerun);
    let b = start("surface", EffectPolicy::Surface);
    let c = start("edit", EffectPolicy::Verify);
    let done = crate::log::payloads::StepCompleted {
        outcome: Outcome::Ok,
        output: StepOutput::Tool(ToolOutput {
            body: OutputBody::Text { text: "x".into() },
            is_error: false,
            view: None,
            blocked_by: None,
        }),
        duration_ms: 0,
        verified: false,
    };
    fx.store().append(NewEvent::new(EventKind::StepCompleted(done)).step(StepLink::Of(a))).unwrap();
    let open: Vec<_> = in_flight(&fx.store())
        .unwrap()
        .into_iter()
        .map(|s| (s.step_id, s.tool.unwrap(), s.policy, s.attempt))
        .collect();
    assert_eq!(
        open,
        [
            (b, "surface".into(), EffectPolicy::Surface, 1),
            (c, "edit".into(), EffectPolicy::Verify, 1)
        ]
    );
    assert!(fx.store().projections_match_rebuild().unwrap());
}

#[test]
fn a_long_output_is_capped_with_the_full_text_in_outputs() {
    let mut fx = Fixture::with("[limits]\ntool_output_lines = 3\n");
    let long = (1..=10).map(|n| format!("line {n}")).collect::<Vec<_>>().join("\n");
    let ran = fx.tool(&echo(&long));
    let text = shown(&ran);
    assert!(text.starts_with("line 1\n"), "{text}");
    assert!(!text.contains("line 10"), "{text}");
    let full = fx.outputs.step_path(ran.step_id);
    assert_eq!(std::fs::read_to_string(full).unwrap(), long);
}

#[test]
fn a_fork_step_may_call_only_the_fork_tools() {
    let mut fx = Fixture::new();
    let faux = Faux::new([]);
    let sink = |_: &str| {};
    let mut runner = fx.runner(&faux, &sink);
    runner.source = Source::new("compaction:9");
    let ran = runner.run_parallel(&[echo("x")]).unwrap().remove(0);
    assert_eq!(ran.completed.outcome, Outcome::Revoked);
    assert!(shown(&ran).contains("not available during compaction"), "{}", shown(&ran));
    assert!(fx.events().iter().all(|e| e.source.as_str() == "compaction:9"));
}

/// A tool whose effect ends as `input.how` says: `refused` or `interrupted`.
struct Ends;

impl Tool for Ends {
    fn def(&self) -> ToolDef {
        let input_schema = json!({"type": "object", "properties": {"how": {"type": "string"}}});
        let (name, description) = ("ends".into(), "ends".into());
        ToolDef { name, description, input_schema, policy: Policy::Rerun, background: false }
    }

    fn run(&self, _input: &Value, _ctx: &StepCtx<'_>) -> Result<Output, ToolError> {
        Err(ToolError("run is not called".into()))
    }

    fn effect(&self, input: &Value, _ctx: &StepCtx<'_>) -> Result<Output, Ended> {
        Err(match input["how"].as_str() {
            Some("refused") => Ended::Refused {
                text: "blocked by fleetd: kill_switch".into(),
                reason: "kill_switch".into(),
            },
            _ => Ended::Interrupted("the runtime changed".into()),
        })
    }
}

/// A fixture with [`Ends`] enabled.
fn ends() -> Fixture {
    let mut fx = Fixture::new();
    fx.registry.add(Box::new(Ends)).unwrap();
    fx.enabled = Enabled::new(["ends"]);
    fx
}

// core/step.md, "Calls to fleetd": a refused effect.
#[test]
fn an_effect_that_fleetd_refused_is_blocked_by_fleetd_and_pauses_the_agent() {
    let mut fx = ends();
    let ran = fx.tool(&call("ends", json!({"how": "refused"}), "toolu_1"));
    assert_eq!(ran.completed.outcome, Outcome::Blocked);
    assert_eq!(shown(&ran), "blocked by fleetd: kill_switch");
    assert_eq!(fx.kinds(), ["step_started", "step_completed", "agent_paused"]);
    let EventKind::AgentPaused(p) = fx.events()[2].kind.clone() else { panic!("agent_paused") };
    assert_eq!((p.by, p.reason.as_str()), (PauseBy::Fleetd, "kill_switch"));
}

#[test]
fn an_interrupted_effect_completes_interrupted_with_no_pause() {
    let mut fx = ends();
    let ran = fx.tool(&call("ends", json!({"how": "interrupted"}), "toolu_1"));
    assert_eq!(ran.completed.outcome, Outcome::Interrupted);
    assert_eq!(shown(&ran), "the runtime changed");
    assert_eq!(fx.kinds(), ["step_started", "step_completed"]);
}

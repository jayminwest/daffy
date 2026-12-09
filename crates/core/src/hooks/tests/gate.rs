//! Gate chains, verdicts in the log, replace, `on_idle` and match.

use serde_json::json;

use super::*;
use crate::Hash;
use crate::hooks::{Gate, HookPoint, Verdict, logged};
use crate::log::payloads::{
    EffectPolicy, Outcome, OutputBody, StepCompleted, StepKind, StepOutput, StepStarted, ToolCall,
    ToolOutput,
};
use crate::log::{EventKind, NewEvent, StepLink, Store};

fn started(attempt: u32) -> NewEvent {
    let call = ToolCall { model_step: Seq(1), tool_use_id: "t1".into() };
    NewEvent::new(EventKind::StepStarted(StepStarted {
        kind: StepKind::Tool { name: "bash".into(), call },
        input: json!({"command": "ls"}),
        policy: EffectPolicy::Surface,
        attempt,
    }))
}

fn completed(outcome: Outcome, text: &str) -> NewEvent {
    NewEvent::new(EventKind::StepCompleted(StepCompleted {
        outcome,
        output: StepOutput::Tool(ToolOutput {
            body: OutputBody::Text { text: text.into() },
            is_error: false,
            view: None,
            blocked_by: None,
        }),
        duration_ms: 0,
        verified: false,
    }))
}

fn store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store =
        Store::create(&dir.path().join("agent.db"), "pm", Arc::new(FakeClock::default())).unwrap();
    (dir, store)
}

#[test]
fn a_pre_step_hook_that_blocks_bash_logs_hook_verdict_then_step_completed_blocked() {
    let fx = Fixture::new();
    let cmd = fx.script("no-rm-rf", &says("block", "rm -rf is not allowed"));
    let hooks = fx.hooks(&sh_hook("pre_step", "no-rm-rf", &cmd, "match = { tools = [\"bash\"] }"));
    let gate = hooks.run_gate(HookPoint::PreStep, &bash_step());
    assert_eq!(gate.verdict, Verdict::Block);
    assert_eq!(gate.reason, "rm -rf is not allowed");
    assert_eq!(gate.hook.as_deref(), Some("no-rm-rf"));

    let (_dir, mut store) = store();
    let step = store.append(started(1).step(StepLink::This)).unwrap();
    store
        .transaction(|tx| {
            for e in gate.events(StepLink::Of(step)) {
                tx.append(e)?;
            }
            tx.append(completed(Outcome::Blocked, &gate.reason).step(StepLink::Of(step)))
        })
        .unwrap();
    let kinds: Vec<&str> = store.read(..).unwrap().iter().map(|e| e.kind.name()).collect();
    assert_eq!(kinds, ["step_started", "hook_verdict", "step_completed"]);
}

#[test]
fn a_logged_pre_step_verdict_is_found_so_a_rerun_does_not_call_the_hook() {
    let fx = Fixture::new();
    let cmd = fx.script("gate", &says_marked("allow", "ran"));
    let hooks = fx.hooks(&sh_hook("pre_step", "gate", &cmd, ""));
    let (_dir, mut store) = store();
    let step = store.append(started(1).step(StepLink::This)).unwrap();
    assert_eq!(logged(&store, step, 1, HookPoint::PreStep).unwrap(), None);
    let gate = hooks.run_gate(HookPoint::PreStep, &bash_step());
    store.append_all(gate.events(StepLink::Of(step))).unwrap();
    // Crash before the effect; recovery reruns the step as attempt 2.
    store.append(started(2).step(StepLink::Of(step))).unwrap();
    let found = logged(&store, step, 2, HookPoint::PreStep).unwrap().unwrap();
    assert_eq!(found, gate.verdicts);
    assert_eq!(Gate::from_logged(&found).verdict, Verdict::Allow);
    assert_eq!(fx.read("ran"), "ran\n", "the hook ran once");
}

#[test]
fn a_post_step_verdict_is_found_by_attempt() {
    let fx = Fixture::new();
    let cmd = fx.script("post", &says("allow", ""));
    let hooks = fx.hooks(&sh_hook("post_step", "post", &cmd, ""));
    let (_dir, mut store) = store();
    let step = store.append(started(1).step(StepLink::This)).unwrap();
    let gate = hooks.run_gate(HookPoint::PostStep, &tool_step("bash", json!({}), Some("out")));
    store.append_all(gate.events(StepLink::Of(step))).unwrap();
    store.append(started(2).step(StepLink::Of(step))).unwrap();
    assert!(logged(&store, step, 1, HookPoint::PostStep).unwrap().is_some());
    assert_eq!(logged(&store, step, 2, HookPoint::PostStep).unwrap(), None);
}

#[test]
fn a_post_step_replace_stores_only_the_new_output_and_the_hash_of_the_old() {
    let fx = Fixture::new();
    let body = "cat >/dev/null; echo '{\"verdict\": \"replace\", \"reason\": \"redact\", \"output\": \"key=[redacted]\"}'";
    let cmd = fx.script("redact", body);
    let hooks = fx.hooks(&sh_hook("post_step", "redact", &cmd, ""));
    let old = "key=sk-secret-123";
    let gate = hooks.run_gate(HookPoint::PostStep, &tool_step("bash", json!({}), Some(old)));
    assert_eq!(gate.output.as_deref(), Some("key=[redacted]"));
    assert_eq!(gate.verdicts[0].replaced_hash, Some(Hash::of(old.as_bytes())));

    let (_dir, mut store) = store();
    let step = store.append(started(1).step(StepLink::This)).unwrap();
    let mut events = gate.events(StepLink::Of(step));
    let text = gate.output.clone().unwrap();
    events.push(completed(Outcome::Ok, &text).step(StepLink::Of(step)));
    store.append_all(events).unwrap();
    let log: Vec<String> =
        store.read(..).unwrap().iter().map(|e| e.kind.to_payload().unwrap()).collect();
    assert!(!log.join("\n").contains("sk-secret"), "{log:?}");
    assert!(log.join("\n").contains("key=[redacted]"));
}

#[test]
fn a_replace_at_a_model_step_is_bad_json_and_gives_on_error() {
    let fx = Fixture::new();
    let body = "echo '{\"verdict\": \"replace\", \"output\": \"x\"}'";
    let cmd = fx.script("r", body);
    let hooks = fx.hooks(&sh_hook("post_step", "r", &cmd, ""));
    let gate = hooks.run_gate(HookPoint::PostStep, &model_step());
    assert_eq!(gate.output, None);
    let v = &gate.verdicts[0];
    assert_eq!(v.verdict, Verdict::Allow);
    assert!(v.error.as_deref().unwrap().contains("verdict replace is not allowed"), "{v:?}");
}

#[test]
fn two_pre_step_hooks_where_the_first_blocks_run_only_the_first() {
    let fx = Fixture::new();
    let first = fx.script("first", &says_marked("block", "first"));
    let second = fx.script("second", &says_marked("allow", "second"));
    let toml =
        sh_hook("pre_step", "first", &first, "") + &sh_hook("pre_step", "second", &second, "");
    let gate = fx.hooks(&toml).run_gate(HookPoint::PreStep, &bash_step());
    assert_eq!(gate.verdict, Verdict::Block);
    assert_eq!(gate.verdicts.len(), 1);
    assert_eq!(fx.read("first"), "ran\n");
    assert!(!exists(&fx.workdir().join("second")), "the second hook did not run");
}

#[test]
fn an_on_receive_drop_stops_the_chain_and_is_the_decision() {
    let fx = Fixture::new();
    let drop = fx.script("triage", &says("drop", "spam"));
    let after = fx.script("after", &says_marked("wake", "after"));
    let toml = sh_hook("on_receive", "triage", &drop, "match = { sources = [\"slack\"] }")
        + &sh_hook("on_receive", "after", &after, "");
    let gate = fx.hooks(&toml).run_gate(HookPoint::OnReceive, &item("buy now"));
    assert_eq!((gate.verdict, gate.reason.as_str()), (Verdict::Drop, "spam"));
    assert!(!exists(&fx.workdir().join("after")));
}

#[test]
fn an_on_receive_replace_gives_only_the_new_body_to_the_next_hook_and_the_caller() {
    let fx = Fixture::new();
    let redact = "cat >/dev/null; echo '{\"verdict\": \"replace\", \"output\": \"pw=[redacted]\"}'";
    let first = fx.script("redact", redact);
    let second = fx.script("seen", "cat > seen.json; echo '{\"verdict\": \"defer\"}'");
    let toml =
        sh_hook("on_receive", "redact", &first, "") + &sh_hook("on_receive", "seen", &second, "");
    let gate = fx.hooks(&toml).run_gate(HookPoint::OnReceive, &item("pw=hunter2"));
    assert_eq!(gate.output.as_deref(), Some("pw=[redacted]"));
    assert_eq!(gate.verdict, Verdict::Defer);
    assert_eq!(gate.verdicts[0].replaced_hash, Some(Hash::of(b"pw=hunter2")));
    let seen: Value = serde_json::from_str(&fx.read("seen.json")).unwrap();
    assert_eq!(seen["item"]["body"], "pw=[redacted]");
    assert_eq!(seen["item"]["sender"], "ada");
    let all = format!("{:?}", gate.verdicts);
    assert!(!all.contains("hunter2"), "{all}");
}

#[test]
fn a_hook_that_matches_tools_bash_does_not_run_for_read_or_a_model_step() {
    let fx = Fixture::new();
    let cmd = fx.script("only-bash", &says_marked("allow", "ran"));
    let hooks = fx.hooks(&sh_hook("pre_step", "only-bash", &cmd, "match = { tools = [\"bash\"] }"));
    let read = hooks.run_gate(HookPoint::PreStep, &tool_step("read", json!({"path": "a"}), None));
    let model = hooks.run_gate(HookPoint::PreStep, &model_step());
    assert!(read.verdicts.is_empty() && model.verdicts.is_empty());
    assert_eq!(fx.read("ran"), "");
    let _ = hooks.run_gate(HookPoint::PreStep, &bash_step());
    assert_eq!(fx.read("ran"), "ran\n");
}

#[test]
fn match_steps_and_sources_filter_by_step_kind_and_source_family() {
    let fx = Fixture::new();
    let cmd = fx.script("m", &says_marked("allow", "ran"));
    let toml = sh_hook("pre_step", "m", &cmd, "match = { steps = [\"model\"] }")
        + &sh_hook("on_receive", "m", &cmd, "match = { sources = [\"dashboard\"] }");
    let hooks = fx.hooks(&toml);
    assert_eq!(hooks.run_gate(HookPoint::PreStep, &bash_step()).verdicts, []);
    assert_eq!(hooks.run_gate(HookPoint::OnReceive, &item("x")).verdicts, []);
    assert_eq!(hooks.run_gate(HookPoint::PreStep, &model_step()).verdicts.len(), 1);
}

#[test]
fn an_on_idle_continue_with_reason_tests_fail_keeps_the_agent_awake() {
    let fx = Fixture::new();
    let cmd = fx.script("tests", &says("continue", "tests fail"));
    let hooks = fx.hooks(&sh_hook("on_idle", "tests", &cmd, ""));
    let gate = hooks.run_gate(HookPoint::OnIdle, &Subject::Idle { continues: 0 });
    assert_eq!((gate.verdict, gate.reason.as_str()), (Verdict::Continue, "tests fail"));
    assert_eq!(gate.hook.as_deref(), Some("tests"));
    assert_eq!(gate.alert, None);
}

#[test]
fn on_idle_hooks_that_always_continue_stop_at_idle_max_continues_with_an_alert() {
    let fx = Fixture::new();
    let a = fx.script("a", &says_marked("continue", "ran"));
    let b = fx.script("b", &says_marked("continue", "ran"));
    let toml = "[hooks]\nidle_max_continues = 3\n".to_owned()
        + &sh_hook("on_idle", "a", &a, "")
        + &sh_hook("on_idle", "b", &b, "");
    let hooks = fx.hooks(&toml);
    let mut continues = 0;
    let mut gates = 0;
    loop {
        let gate = hooks.run_gate(HookPoint::OnIdle, &Subject::Idle { continues });
        if gate.verdict != Verdict::Continue {
            assert!(gate.verdicts.is_empty(), "the hooks are skipped at the cap");
            let alert = gate.alert.unwrap();
            assert!(alert.text.contains("3 continues"), "{}", alert.text);
            break;
        }
        continues += u32::try_from(gate.verdicts.len()).unwrap();
        gates += 1;
        assert!(gates < 5, "the cap holds");
    }
    assert_eq!(continues, 3);
    assert_eq!(fx.read("ran").lines().count(), 3, "at most 3 continues in one turn");
}

#[test]
fn a_hook_added_to_the_definition_runs_only_in_hooks_built_from_the_new_version() {
    let fx = Fixture::new();
    let cmd = fx.script("new", &says("block", "new"));
    let before = fx.hooks("");
    let after = fx.hooks(&sh_hook("pre_step", "new", &cmd, ""));
    assert_eq!(before.run_gate(HookPoint::PreStep, &bash_step()).verdict, Verdict::Allow);
    assert_eq!(after.run_gate(HookPoint::PreStep, &bash_step()).verdict, Verdict::Block);
}

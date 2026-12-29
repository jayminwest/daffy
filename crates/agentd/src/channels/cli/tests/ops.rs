//! The request ops, the socket and its checks.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::UnixDatagram;

use daffy_core::channels::Channel;
use daffy_core::log::EventKind;
use daffy_core::log::payloads::{
    AgentPaused, CompactionReason, CompactionStarted, DefinitionLoaded, EffectPolicy, ModelId,
    PauseBy, StepKind, StepStarted,
};
use daffy_core::log::{NewEvent, StepLink};
use serde_json::json;

use super::Agent;

#[test]
fn the_same_id_twice_gives_one_inbox_received_and_the_first_seq() {
    let a = Agent::new();
    let first = a.request(&json!({"op": "send", "id": "u-1", "text": "hello"}));
    let again = a.request(&json!({"op": "send", "id": "u-1", "text": "hello"}));
    assert_eq!(first, again);
    assert!(first["seq"].is_u64(), "{first}");
    let items: Vec<_> =
        a.events().into_iter().filter(|e| matches!(e.kind, EventKind::InboxReceived(_))).collect();
    assert_eq!(items.len(), 1);
    let EventKind::InboxReceived(item) = &items[0].kind else { unreachable!() };
    assert_eq!(
        (item.source.as_str(), item.sender.as_deref(), item.meta.clone()),
        ("cli", Some("operator"), json!({}))
    );
}

#[test]
fn a_send_with_no_id_is_invalid() {
    let a = Agent::new();
    let e = a.request(&json!({"op": "send", "id": " ", "text": "x"}));
    assert_eq!(e["code"], "invalid");
    assert!(e["hint"].as_str().unwrap().contains("UUID"), "{e}");
}

#[test]
fn pause_logs_agent_paused_by_operator_and_status_shows_it() {
    let a = Agent::new();
    let r = a.request(&json!({"op": "pause", "reason": "testing"}));
    assert!(r["seq"].is_u64(), "{r}");
    let last = a.events().pop().unwrap();
    assert_eq!(
        last.kind,
        EventKind::AgentPaused(AgentPaused { by: PauseBy::Operator, reason: "testing".into() })
    );
    let s = a.request(&json!({"op": "status"}));
    assert_eq!(s["activity"], "paused");
    assert_eq!(s["paused"]["by"], "operator");
    assert_eq!(s["paused"]["reason"], "testing");
    assert!(s["paused"]["since"].as_str().unwrap().ends_with("(<1m ago)"), "{s}");
}

#[test]
fn pause_twice_and_resume_unpaused_are_conflicts() {
    let a = Agent::new();
    a.request(&json!({"op": "pause", "reason": "testing"}));
    let e = a.request(&json!({"op": "pause"}));
    assert_eq!(e["code"], "conflict");
    assert_eq!(e["error"], "already paused by operator since 13:46: testing");
    assert_eq!(e["hint"], "run 'daffy resume' first");
    assert!(a.request(&json!({"op": "resume"}))["seq"].is_u64());
    let e = a.request(&json!({"op": "resume"}));
    assert_eq!((e["code"].as_str(), e["error"].as_str()), (Some("conflict"), Some("not paused")));
    assert_eq!(a.kinds(), ["agent_paused", "agent_resumed"]);
}

#[test]
fn an_emergency_compaction_needs_a_pause_and_an_operator_one_is_asked_for() {
    let a = Agent::new();
    let e = a.request(&json!({"op": "compact", "emergency": true}));
    assert_eq!(e["code"], "conflict");
    assert_eq!(e["hint"], "run 'daffy pause' first");
    assert!(a.request(&json!({"op": "compact"}))["seq"].is_u64());
    assert!(a.kinds().is_empty(), "the loop starts it: {:?}", a.kinds());
    a.request(&json!({"op": "pause"}));
    // No definition in effect yet (this harness has no loop): agentd is starting.
    let e = a.request(&json!({"op": "compact", "emergency": true}));
    assert_eq!(
        (e["code"].as_str(), e["hint"].as_str()),
        (Some("unavailable"), Some("try again in a moment"))
    );
}

#[test]
fn status_of_an_idle_agent_and_of_a_step_in_flight() {
    let a = Agent::new();
    let s = a.request(&json!({"op": "status"}));
    assert_eq!(s["agent"], "pm");
    assert_eq!(s["activity"], "idle");
    assert_eq!((s["paused"].clone(), s["step"].clone()), (json!(null), json!(null)));
    assert_eq!((s["pending_items"].as_u64(), s["head"].as_u64()), (Some(0), Some(0)));
    assert_eq!((s["binary"].as_str(), s["timezone"].as_str()), (Some("0.0.0 (test)"), Some("UTC")));
    assert_eq!(s["definition"], json!(null));
    a.append(EventKind::DefinitionLoaded(DefinitionLoaded {
        version: "sha256:abc".into(),
        text: String::new(),
    }));
    a.request(&json!({"op": "send", "id": "u-1", "text": "hello"}));
    let started = StepStarted {
        kind: StepKind::Tool {
            name: "bash".into(),
            call: daffy_core::log::payloads::ToolCall {
                model_step: daffy_core::Seq(1),
                tool_use_id: "t".into(),
            },
        },
        input: json!({}),
        policy: EffectPolicy::Rerun,
        attempt: 1,
    };
    let step = a
        .store
        .lock()
        .unwrap()
        .append(NewEvent::new(EventKind::StepStarted(started)).step(StepLink::This))
        .unwrap();
    let s = a.request(&json!({"op": "status"}));
    assert_eq!(s["activity"], "step");
    assert_eq!(s["step"]["step_id"].as_u64(), Some(step.get()));
    assert_eq!(
        (s["step"]["kind"].as_str(), s["step"]["tool"].as_str()),
        (Some("tool"), Some("bash"))
    );
    assert_eq!(s["pending_items"], 1);
    assert_eq!(s["definition"], "sha256:abc");
    assert_eq!(s["last"].as_u64(), Some(step.get()));
    assert_eq!(s["context_tokens"], 0);
}

#[test]
fn a_bad_line_gets_an_invalid_answer_and_the_connection_stays() {
    let a = Agent::new();
    let mut s = a.connect();
    writeln!(s, "{{\"op\":\"purge\"}}\n{{\"op\":\"status\"}}").unwrap();
    let mut r = BufReader::new(s);
    let mut line = String::new();
    r.read_line(&mut line).unwrap();
    let e: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(e["code"], "invalid");
    assert!(e["hint"].as_str().unwrap().contains("purge"), "{e}");
    line.clear();
    r.read_line(&mut line).unwrap();
    assert!(line.contains("\"agent\":\"pm\""), "{line}");
}

#[test]
fn agentd_s_own_uid_gets_the_link_ops_only_and_the_log_does_not_change() {
    // The test runs as agentd's uid; the operator is another. A uid that is
    // neither is refused (`server::not_operator`); a test cannot connect as
    // one.
    let me = nix::unistd::getuid().as_raw();
    let a = Agent::with("", |c| c.operator_uid = me.wrapping_add(1));
    for op in [
        json!({"op": "send", "id": "u-1", "text": "hello"}),
        json!({"op": "pause", "reason": "x"}),
        json!({"op": "status"}),
    ] {
        let e = a.request(&op);
        assert_eq!(e["code"], "not_allowed", "{op}: {e}");
        assert!(e["error"].as_str().unwrap().contains("link ops only"), "{e}");
    }
    let found = a.request(&json!({"op": "link_verify", "from": "child", "key": "k-1"}));
    assert_eq!(found, json!({"seq": null}));
    assert_eq!(a.events(), []);
}

#[test]
fn the_socket_is_0660_for_the_operator_s_group() {
    let a = Agent::new();
    let meta = std::fs::metadata(a.socket()).unwrap();
    assert!(meta.file_type().is_socket());
    assert_eq!(meta.permissions().mode() & 0o777, 0o660);
}

#[test]
fn a_socket_file_from_a_crashed_agentd_is_replaced() {
    let mut a = Agent::new();
    a.channel.stop();
    // A socket file with no stream listener behind it. Not a dropped
    // `UnixListener`: a process that another test thread forks holds a copy
    // of that listener until it execs, and a connect to it would succeed.
    drop(UnixDatagram::bind(a.socket()).unwrap());
    assert!(a.socket().exists());
    a.restart();
    assert_eq!(a.request(&json!({"op": "status"}))["agent"], "pm");
}

#[test]
fn a_socket_that_another_agentd_listens_on_is_an_error() {
    let a = Agent::new();
    let other = super::Agent::channel(&a.rt, &a.channel.config, &a.store, &a.def, &a.clock);
    let e = other.start(a.handle()).unwrap_err();
    assert!(e.0.starts_with("another agentd listens on "), "{e}");
    drop(other);
    assert_eq!(a.request(&json!({"op": "status"}))["agent"], "pm");
}

#[test]
fn a_file_at_the_socket_path_is_an_error_and_stop_removes_the_socket() {
    let a = Agent::new();
    a.channel.stop();
    assert!(!a.socket().exists());
    std::fs::write(a.socket(), "x").unwrap();
    let e = a.channel.start(a.handle()).unwrap_err();
    assert!(e.0.ends_with("exists and is not a socket. Move it away and start again"), "{e}");
}

#[test]
fn a_paused_by_agentd_shows_in_status() {
    let a = Agent::new();
    a.append(EventKind::AgentPaused(AgentPaused {
        by: PauseBy::Agentd,
        reason: "model error".into(),
    }));
    let s = a.request(&json!({"op": "status"}));
    assert_eq!(s["paused"]["by"], "agentd");
    let e = a.request(&json!({"op": "pause"}));
    assert!(e["error"].as_str().unwrap().starts_with("already paused by agentd"), "{e}");
}

#[test]
fn a_paused_agent_with_an_open_compaction_shows_paused() {
    let a = Agent::new();
    assert_eq!(a.request(&json!({"op": "status"}))["compaction"], json!(null));
    let started = a.append(EventKind::CompactionStarted(CompactionStarted {
        reason: CompactionReason::Threshold,
        old_head: daffy_core::Seq(0),
        model: ModelId("m".into()),
    }));
    assert_eq!(a.request(&json!({"op": "status"}))["activity"], "compacting");
    a.append(EventKind::AgentPaused(AgentPaused {
        by: PauseBy::Agentd,
        reason: "compaction failed".into(),
    }));
    let s = a.request(&json!({"op": "status"}));
    assert_eq!(s["activity"], "paused");
    assert_eq!(s["compaction"].as_u64(), Some(started.get()));
}

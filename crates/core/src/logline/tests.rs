//! The columns, the detail of every kind, and the tones.

use serde_json::{Value, json};

use super::*;
use crate::Hash;
use crate::control::WireEvent;
use crate::fleet::FleetEvent;
use crate::log::{EventKind, Source};

/// 2026-01-01 14:02:07 UTC.
const TS: Timestamp = Timestamp(1_767_276_127_000);

fn wire(seq: u64, kind: &str, payload: Value) -> WireEvent {
    let v = EventKind::CURRENT.iter().find(|(k, _)| *k == kind).map_or(1, |(_, v)| *v);
    WireEvent {
        seq: Seq(seq),
        ts: TS,
        kind: kind.into(),
        v,
        source: Source::agentd(),
        step_id: None,
        payload,
    }
}

fn agent_line(kind: &str, payload: Value) -> LogLine {
    agent(&wire(48_211, kind, payload), &Zone::utc())
}

#[test]
fn columns_line_up_under_the_header_and_a_long_value_keeps_one_space() {
    let line = agent_line("agent_resumed", json!({"by": "operator"}));
    assert_eq!(line.text(), "14:02:07  48211  agent_resumed         by operator");
    assert_eq!(LogLine::header(false), "TIME      SEQ    KIND                  DETAIL");
    assert_eq!(
        LogLine::header(true),
        "TIME      SEQ    KIND                  BY                     DETAIL"
    );
    let header = LogLine::header(false);
    assert_eq!(line.text().find("by operator"), header.find("DETAIL"));
    // The dashboard links the seq: the line is time, seq, rest.
    assert_eq!(format!("{}{}{}", line.head(), line.seq, line.rest()), line.text());
    assert_eq!(line.head(), "14:02:07  ");

    let long = agent(
        &wire(123_456_789, "agent_resumed", json!({"by": "fleetd"})),
        &Zone::named("Asia/Tokyo").unwrap(),
    );
    assert_eq!(long.text(), "23:02:07  123456789 agent_resumed         by fleetd");
}

#[test]
fn a_detail_is_one_line_and_capped() {
    let line = agent_line("alert_raised", json!({"code": "paused", "text": "a\n\n  b\tc"}));
    assert_eq!(line.detail, "paused: a b c");
    let line = agent_line("alert_raised", json!({"code": "paused", "text": "x".repeat(500)}));
    assert_eq!(line.detail.chars().count(), DETAIL_MAX);
    assert!(line.detail.ends_with("x..."), "{}", line.detail);
    // Characters, not bytes.
    let line = agent_line("alert_raised", json!({"code": "paused", "text": "é".repeat(500)}));
    assert_eq!(line.detail.chars().count(), DETAIL_MAX);
}

/// `(kind, payload JSON, detail, tone)`: at least one per agent kind.
const AGENT_CASES: &[(&str, &str, &str, Tone)] = &[
    (
        "agentd_started",
        r#"{"binary": "0.4.2", "definition": "v14", "down_ms": 120000, "in_flight": 1, "poisoned": 1}"#,
        "0.4.2, definition v14, down 2m, 1 steps recovered, 1 poisoned",
        Tone::Plain,
    ),
    ("agentd_stopping", r#"{"reason": "update"}"#, "reason update", Tone::Plain),
    ("definition_loaded", r#"{"version": "v3", "text": "a\nb\n"}"#, "v3, 2 lines", Tone::Plain),
    ("agent_paused", r#"{"by": "operator", "reason": "lunch"}"#, "by operator: lunch", Tone::Plain),
    (
        "alert_raised",
        r#"{"code": "poisoned", "text": "step 9 crashed"}"#,
        "poisoned: step 9 crashed",
        Tone::Alarm,
    ),
    (
        "step_started",
        r#"{"kind": {"type": "tool", "name": "read", "call": {"model_step": 7, "tool_use_id": "t"}}, "input": {"path": "spec/a.md", "limit": 9}, "policy": "rerun", "attempt": 2}"#,
        "read spec/a.md, attempt 2",
        Tone::Plain,
    ),
    (
        "step_started",
        r#"{"kind": {"type": "tool", "name": "read", "call": {"model_step": 7, "tool_use_id": "t"}}, "input": {"x": [1]}, "policy": "rerun", "attempt": 1}"#,
        "read {\"x\":[1]}",
        Tone::Plain,
    ),
    (
        "step_started",
        r#"{"kind": {"type": "tool", "name": "read", "call": {"model_step": 7, "tool_use_id": "t"}}, "input": {}, "policy": "rerun", "attempt": 1}"#,
        "read",
        Tone::Plain,
    ),
    (
        "step_started",
        r#"{"kind": {"type": "tool", "name": "read", "call": {"model_step": 7, "tool_use_id": "t"}}, "input": "raw", "policy": "rerun", "attempt": 1}"#,
        "read \"raw\"",
        Tone::Plain,
    ),
    (
        "step_started",
        r#"{"kind": {"type": "model"}, "input": {"model": "m/x", "request_hash": "sha256:2d711642b726b04401627ca9fbac32f5c8530fb1903cc4db02258717921a4881", "bytes": 61200}, "policy": "rerun", "attempt": 1}"#,
        "model m/x, request 61200 bytes",
        Tone::Plain,
    ),
    (
        "step_started",
        r#"{"kind": {"type": "model"}, "input": null, "policy": "rerun", "attempt": 1}"#,
        "model",
        Tone::Plain,
    ),
    (
        "step_completed",
        r#"{"outcome": "ok", "output": {"type": "model", "id": "m1", "content": [], "stop_reason": "tool_use", "usage": {"input_tokens": 2311, "output_tokens": 1204, "cache_read_tokens": 58904, "cache_write_tokens": 0}}, "duration_ms": 4102, "verified": false}"#,
        "ok 4.1s: 2311 in, 1204 out, cache read 58904, stop tool_use",
        Tone::Plain,
    ),
    (
        "step_completed",
        r#"{"outcome": "ok", "output": {"type": "model", "id": "m1", "content": [], "stop_reason": "end_turn", "usage": {"input_tokens": 10, "output_tokens": 5, "cache_read_tokens": 0, "cache_write_tokens": 0}, "upstream": "Anthropic"}, "duration_ms": 900, "verified": false}"#,
        "ok 0.9s: 10 in, 5 out, cache read 0, stop end_turn, upstream Anthropic",
        Tone::Plain,
    ),
    (
        "step_completed",
        r#"{"outcome": "blocked", "output": {"type": "tool", "text": "no", "is_error": true, "blocked_by": "fleetd"}, "duration_ms": 5, "verified": true}"#,
        "blocked 0.0s (verified): blocked by fleetd: no",
        Tone::Warn,
    ),
    (
        "step_completed",
        r#"{"outcome": "ok", "output": {"type": "tool", "blob": "sha256:2d711642b726b04401627ca9fbac32f5c8530fb1903cc4db02258717921a4881", "size": 9000, "is_error": false}, "duration_ms": 61000, "verified": false}"#,
        "ok 61.0s: 9000 bytes in a blob",
        Tone::Plain,
    ),
    (
        "step_completed",
        r#"{"outcome": "poisoned", "output": {"type": "failed", "error": "crashed"}, "duration_ms": 0, "verified": false}"#,
        "poisoned 0.0s: crashed",
        Tone::Alarm,
    ),
    (
        "step_poisoned",
        r#"{"attempts": 3, "last_error": "signal 9"}"#,
        "attempts 3, last error: signal 9",
        Tone::Alarm,
    ),
    ("step_poisoned", r#"{"attempts": 3}"#, "attempts 3, last error: none recorded", Tone::Alarm),
    (
        "gateway_call_started",
        r#"{"step_id": 30, "attempt": 1, "n": 2, "tool": "github.get_file_contents", "args": {"owner": "acme", "path": "README.md"}, "args_hash": "sha256:2d711642b726b04401627ca9fbac32f5c8530fb1903cc4db02258717921a4881", "runtime": "quickjs-0.9.0/sandbox-1"}"#,
        "call 2 github.get_file_contents README.md",
        Tone::Plain,
    ),
    (
        "gateway_call_started",
        r#"{"step_id": 30, "attempt": 2, "n": 1, "tool": "github.get_me", "args": {}, "args_hash": "sha256:2d711642b726b04401627ca9fbac32f5c8530fb1903cc4db02258717921a4881", "runtime": "quickjs-0.9.0/sandbox-1"}"#,
        "call 1 github.get_me",
        Tone::Plain,
    ),
    (
        "gateway_call_completed",
        r#"{"step_id": 30, "n": 2, "outcome": "ok", "result": {"number": 7}, "duration_ms": 1420}"#,
        "call 2 ok 1.4s: {\"number\":7}",
        Tone::Plain,
    ),
    (
        "gateway_call_completed",
        r#"{"step_id": 30, "n": 3, "outcome": "unknown_tool", "result": "tool github.nope does not exist. Use search_tools.", "duration_ms": 3}"#,
        "call 3 unknown_tool 0.0s: tool github.nope does not exist. Use search_tools.",
        Tone::Warn,
    ),
    (
        "hook_verdict",
        r#"{"point": "pre_step", "hook": "guard", "verdict": "block", "reason": "no", "error": "exit 2", "duration_ms": 3}"#,
        "pre_step guard: block, no (on_error: exit 2)",
        Tone::Plain,
    ),
    (
        "inbox_received",
        r#"{"source": "dashboard", "sender": "op@x.y", "sent_at": 0, "dedupe_key": "k", "body": "hi\nthere", "meta": {}, "ambient": true}"#,
        "dashboard from op@x.y (ambient): hi there",
        Tone::Plain,
    ),
    (
        "wake_decided",
        r#"{"item": 9031, "verdict": "wake", "reason": "inbox not empty"}"#,
        "item 9031: wake, inbox not empty",
        Tone::Quiet,
    ),
    (
        "inbox_delivered",
        r#"{"items": [4, 5], "now": 0, "more": 0, "text": "<x>"}"#,
        "2 items (4 5), 0 more",
        Tone::Plain,
    ),
    (
        "timer_set",
        r#"{"fire_at": 0, "repeat": "1d", "reason": "standup"}"#,
        "1970-01-01 00:00 +00:00, every 1d: standup",
        Tone::Quiet,
    ),
    ("timer_cancelled", r#"{"timer": 12, "reason": "done"}"#, "timer 12: done", Tone::Quiet),
    (
        "compaction_started",
        r#"{"reason": "threshold", "old_head": 48138, "model": "m/x"}"#,
        "threshold: head 48138, model m/x",
        Tone::Plain,
    ),
    (
        "compaction_completed",
        r#"{"started": 1, "new_head": 2, "prefix": {"definition": "v1", "model": "m", "cache_ttl": "5m", "identity": "", "tools": "[]"}, "state_version": 3, "handoff": "abc", "fork_steps": 4}"#,
        "started 1: head 2, 4 fork steps, handoff 3 bytes",
        Tone::Plain,
    ),
    (
        "compaction_completed",
        r#"{"started": 1, "new_head": 2, "prefix": {"definition": "v1", "model": "m", "cache_ttl": "5m", "identity": "", "tools": "[]"}, "state_version": 3, "handoff": "abc", "fork_steps": 4, "tokens": {"before": 101400, "after": 18700}}"#,
        "started 1: head 2, 4 fork steps, handoff 3 bytes, tokens 101400 -> 18700",
        Tone::Plain,
    ),
    (
        "compaction_failed",
        r#"{"started": 1, "error": "timeout"}"#,
        "started 1: timeout",
        Tone::Warn,
    ),
    (
        "state_changed",
        r#"{"hash": "sha256:2d711642b726b04401627ca9fbac32f5c8530fb1903cc4db02258717921a4881", "text": "a\nb", "cause": "step"}"#,
        "2 lines, cause step",
        Tone::Plain,
    ),
    (
        "state_changed",
        r#"{"hash": "sha256:2d711642b726b04401627ca9fbac32f5c8530fb1903cc4db02258717921a4881", "cause": "external"}"#,
        "an earlier text again, cause external",
        Tone::Plain,
    ),
    (
        "archive_added",
        r#"{"text": "shipped", "from_version": 8}"#,
        "from state 8: shipped",
        Tone::Plain,
    ),
    (
        "file_changed",
        r#"{"path": "work/a", "new_hash": "sha256:2d711642b726b04401627ca9fbac32f5c8530fb1903cc4db02258717921a4881", "size": 3, "mtime": 1, "cause": "step"}"#,
        "work/a: new, 3 bytes, cause step",
        Tone::Plain,
    ),
    (
        "file_changed",
        r#"{"path": "work/a", "old_hash": "sha256:2d711642b726b04401627ca9fbac32f5c8530fb1903cc4db02258717921a4881", "new_hash": "sha256:2d711642b726b04401627ca9fbac32f5c8530fb1903cc4db02258717921a4881", "size": 4, "mtime": 1, "cause": "external"}"#,
        "work/a: 4 bytes, cause external",
        Tone::Plain,
    ),
    (
        "file_changed",
        r#"{"path": "work/a", "old_hash": "sha256:2d711642b726b04401627ca9fbac32f5c8530fb1903cc4db02258717921a4881", "cause": "external"}"#,
        "work/a: gone, cause external",
        Tone::Plain,
    ),
    ("events_purged", r#"{"seqs": [1, 2], "reason": "key"}"#, "2 events: key", Tone::Plain),
    (
        "subsession_started",
        r#"{"step_id": 31, "context": "fork", "model": "m/x", "tools": ["read"], "worktree": "/w/31", "unit": "daffy-sub-31"}"#,
        "fork 31, model m/x, unit daffy-sub-31, worktree /w/31",
        Tone::Plain,
    ),
    (
        "subsession_seeded",
        r#"{"parent": "pm", "step_id": 31, "task": "review", "prefix": "sha256:2d711642b726b04401627ca9fbac32f5c8530fb1903cc4db02258717921a4881"}"#,
        "31 of pm: review",
        Tone::Plain,
    ),
    (
        "subagent_started",
        r#"{"name": "lead", "definition": "v1 (sha256:0123456789ab)"}"#,
        "lead, definition v1 (sha256:0123456789ab)",
        Tone::Plain,
    ),
    ("subagent_ended", r#"{"name": "lead", "reason": "done"}"#, "lead: done", Tone::Plain),
    (
        "app_event",
        r#"{"app": "shop", "app_version": "1.4.0", "event_type": "release.verified", "thread": "t-42", "data": {"ok": true}}"#,
        "shop 1.4.0 release.verified, thread t-42",
        Tone::Plain,
    ),
    (
        "app_event",
        r#"{"app": "shop", "app_version": "1.4.0", "event_type": "digest", "data": {}}"#,
        "shop 1.4.0 digest",
        Tone::Plain,
    ),
];

#[test]
fn every_agent_kind_has_a_summary_and_a_tone() {
    assert_eq!(
        Hash::of(b"x").as_str(),
        "sha256:2d711642b726b04401627ca9fbac32f5c8530fb1903cc4db02258717921a4881"
    );
    for (kind, payload, detail, tone) in AGENT_CASES {
        let line = agent_line(kind, serde_json::from_str(payload).unwrap());
        assert_eq!((line.detail.as_str(), line.tone), (*detail, *tone), "{kind}");
    }
    // agent_resumed is in the columns test.
    for (kind, _) in EventKind::CURRENT {
        let found = AGENT_CASES.iter().any(|c| c.0 == *kind);
        assert!(*kind == "agent_resumed" || found, "no case for {kind}");
    }
    assert_eq!(
        [Tone::Plain, Tone::Quiet, Tone::Warn, Tone::Alarm].map(Tone::class),
        ["", "gray", "warn", "bad"]
    );
}

#[test]
fn an_event_this_binary_cannot_read_shows_its_payload() {
    let line = agent_line("from_the_future", json!({"a": 1}));
    assert_eq!((line.kind.as_str(), line.detail.as_str()), ("from_the_future", "{\"a\":1}"));
    let line = agent_line("agent_paused", json!({"by": 3}));
    assert_eq!(line.detail, "{\"by\":3}");
}

fn fleet_line(kind: &str, agent: Option<&str>, payload: &Value) -> LogLine {
    let e = FleetEvent {
        seq: Seq(8812),
        ts: TS,
        kind: kind.into(),
        v: 1,
        actor: "dashboard:op@x.y".into(),
        agent: agent.map(Into::into),
        payload: payload.to_string(),
    };
    fleet(&e, &Zone::utc())
}

#[test]
fn a_fleet_event_has_its_actor_and_leads_with_its_agent() {
    let line =
        fleet_line("alert", Some("code-4"), &json!({"code": "crash_loop", "text": "exit 70"}));
    assert_eq!(
        line.text(),
        "14:02:07  8812   alert                 dashboard:op@x.y       code-4 crash_loop: exit 70"
    );
    assert_eq!(line.tone, Tone::Alarm);

    let cases: Vec<(&str, Option<&str>, Value, &str)> = vec![
        ("fleetd_started", None, json!({"binary": "0.5.0", "down_ms": 0}), "0.5.0, down <1m"),
        (
            "command_queued",
            Some("pm"),
            json!({"id": 4, "op": "pause", "reason": "r"}),
            "pm pause #4: r",
        ),
        (
            "command_applied",
            Some("pm"),
            json!({"id": 4, "op": "pause", "seq": 70}),
            "pm pause #4 at seq 70",
        ),
        ("kill_switch_set", None, json!({"reason": "stop all"}), "stop all"),
        ("kill_switch_cleared", None, json!({"reason": ""}), ""),
        ("agent_held", Some("pm"), json!({"reason": "review"}), "pm review"),
        ("agent_released", Some("pm"), json!({"reason": ""}), "pm"),
        ("agent_stopped", Some("pm"), json!({"reason": "x"}), "pm x"),
        ("agent_started", Some("pm"), json!({"reason": "y"}), "pm y"),
        ("alert_acked", Some("pm"), json!({"alert_seq": 9, "note": "ok"}), "pm alert 9: ok"),
        ("definition_saved", Some("pm"), json!({"agent": "pm", "version": 5}), "pm v5"),
        ("definition_saved", None, json!({"agent": "pm", "version": 5}), "pm v5"),
        ("fleet_budget_set", None, json!({"old": null, "new": "12.50"}), "off -> $12.50"),
        (
            "login_refused",
            None,
            json!({"user": "", "code": "no_login", "path": "/"}),
            "no_login: no login /",
        ),
        (
            "login_refused",
            None,
            json!({"user": "usr-x", "code": "not_operator", "path": "/a"}),
            "not_operator: usr-x /a",
        ),
        (
            "restore_started",
            Some("pm"),
            json!({"epoch": 2, "replicated_seq": 40}),
            "pm epoch 2, replicated seq 40",
        ),
        (
            "replica_rebuilt",
            Some("pm"),
            json!({"epoch": 3, "replicated_seq": 0}),
            "pm epoch 3, replicated seq 0",
        ),
        // Unknown, or a payload that does not decode: the JSON.
        ("noted", None, json!({"a": 1}), "{\"a\":1}"),
        ("agent_held", Some("pm"), json!({"why": 1}), "pm {\"why\":1}"),
    ];
    for (kind, agent, payload, detail) in cases {
        let line = fleet_line(kind, agent, &payload);
        assert_eq!((line.detail.as_str(), line.tone), (detail, Tone::Plain), "{kind}");
        assert_eq!(line.by.as_deref(), Some("dashboard:op@x.y"));
    }
}

#[test]
fn a_date_line_goes_before_the_first_line_and_each_new_day_in_the_zone() {
    let mut days = Days::new(Zone::utc());
    let hour = 3_600_000;
    assert_eq!(days.before(TS).as_deref(), Some("-- 2026-01-01 Thu --"));
    assert_eq!(days.before(Timestamp(TS.0 + hour)), None);
    assert_eq!(days.before(Timestamp(TS.0 + 10 * hour)).as_deref(), Some("-- 2026-01-02 Fri --"));
    assert_eq!(days.before(Timestamp(TS.0 + 11 * hour)), None);
    // 14:02 UTC is 23:02 in Tokyo: an hour later is the next day there.
    let mut tokyo = Days::new(Zone::named("Asia/Tokyo").unwrap());
    assert_eq!(tokyo.before(TS).as_deref(), Some("-- 2026-01-01 Thu --"));
    assert_eq!(tokyo.before(Timestamp(TS.0 + hour)).as_deref(), Some("-- 2026-01-02 Fri --"));
}

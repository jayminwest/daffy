//! core/codemode.md and fleetd/gateway.md: the outcomes and their texts,
//! the args hash, the journal and the replay decision, grant status, and
//! the gateway's wire.

use std::sync::Arc;

use serde_json::{Value, json};

use super::gateway::{Answer, Call, Found, Hit, Search, render};
use super::grants::{GrantRow, Pattern, backend_of, status};
use super::*;
use crate::log::payloads::{
    EffectPolicy, GatewayCallCompleted, GatewayCallStarted, StepKind, StepStarted, ToolCall,
};
use crate::log::{EventKind, LogError, NewEvent, StepLink, Store};
use crate::{FakeClock, Seq, Timestamp};

/// 2026-11-02T14:00:00Z.
const AT: Timestamp = Timestamp(1_793_628_000_000);
const RUNTIME: &str = "quickjs-A";

fn started(n: u32, tool: &str, args: Value) -> GatewayCallStarted {
    GatewayCallStarted {
        step_id: Seq(5),
        attempt: 1,
        n,
        tool: tool.into(),
        args_hash: args_hash(&args),
        args,
        runtime: RUNTIME.into(),
    }
}

fn completed(n: u32, outcome: CallOutcome, result: Value) -> GatewayCallCompleted {
    GatewayCallCompleted { step_id: Seq(5), n, outcome, result, duration_ms: 10 }
}

fn revoke() -> Revoke {
    Revoke { at: AT, by: "dashboard:op@example.com".into(), reason: "too broad".into() }
}

/// Calls 1 (completed), 2 (completed, tool error) and 3 (in flight).
fn journal() -> Journal {
    let kinds = [
        EventKind::GatewayCallStarted(started(1, "github.get_me", json!({}))),
        EventKind::GatewayCallCompleted(completed(1, CallOutcome::Ok, json!({"login": "op"}))),
        EventKind::GatewayCallStarted(started(2, "github.get_issue", json!({"n": 1}))),
        EventKind::GatewayCallCompleted(completed(2, CallOutcome::ToolError, json!("404"))),
        EventKind::GatewayCallStarted(started(3, "github.create_issue", json!({"t": "x"}))),
    ];
    Journal::from_events(&kinds).unwrap()
}

#[test]
fn every_outcome_has_its_wire_name() {
    let names: Vec<String> =
        CallOutcome::ALL.iter().map(|o| serde_json::to_value(o).unwrap().to_string()).collect();
    let want = [
        "ok",
        "tool_error",
        "not_granted",
        "revoked",
        "gone",
        "unknown_tool",
        "backend_failed",
        "unknown",
        "writes",
    ];
    assert_eq!(names, want.map(|w| format!("\"{w}\"")));
    for o in CallOutcome::ALL {
        assert_eq!(o.to_string(), o.as_str());
        assert_eq!(serde_json::from_value::<CallOutcome>(json!(o.as_str())).unwrap(), o);
    }
}

#[test]
fn each_failure_has_the_spec_text_and_its_outcome() {
    let cases = [
        (CallError::ToolError { text: "rate limited".into() }, "rate limited"),
        (
            CallError::NotGranted { tool: "github.x".into(), agent: "pm".into() },
            "tool github.x is not granted to pm. Ask the operator: daffy tools grant pm github.x",
        ),
        (
            CallError::Revoked { tool: "github.x".into(), revoke: revoke() },
            "tool github.x was revoked at 2026-11-02T14:00:00Z by dashboard:op@example.com: too broad",
        ),
        (
            CallError::Gone { tool: "github.x".into(), backend: "github".into(), since: AT },
            "tool github.x is no longer offered by backend github (gone since 2026-11-02T14:00:00Z). Use search_tools.",
        ),
        (
            CallError::UnknownTool { tool: "github.x".into() },
            "tool github.x does not exist. Use search_tools.",
        ),
        (
            CallError::BackendFailed {
                backend: "github".into(),
                error: "connection refused".into(),
            },
            "backend github failed before the call was sent: connection refused. The call did not run.",
        ),
        (
            CallError::Unknown { n: 2, tool: "github.x".into() },
            "call 2 (github.x) was interrupted: outcome unknown. Check before you call it again.",
        ),
        (
            CallError::Writes { tool: "github.create_issue".into() },
            "tool github.create_issue writes. A subsession has gateway reads only: put the write \
             in your result, and your parent makes it.",
        ),
    ];
    let outcomes: Vec<CallOutcome> = cases.iter().map(|(e, _)| e.outcome()).collect();
    assert_eq!(outcomes, CallOutcome::ALL[1..]);
    for (error, text) in cases {
        assert_eq!(error.to_string(), text);
        let answer = Answer::failed(&error);
        assert_eq!((answer.outcome, answer.value), (error.outcome(), json!(text)));
    }
}

#[test]
fn args_hash_is_over_canonical_json() {
    let a = json!({"b": [1, {"y": null, "x": "é"}], "a": true});
    let b: Value =
        serde_json::from_str(r#"{ "a" : true, "b" : [1, {"x":"é","y":null}] }"#).unwrap();
    assert_eq!(args_hash(&a), args_hash(&b));
    assert_eq!(
        args_hash(&a),
        crate::Hash::of(r#"{"a":true,"b":[1,{"x":"é","y":null}]}"#.as_bytes())
    );
    assert_ne!(args_hash(&a), args_hash(&json!({"a": true})));
    let call = Call { tool: "github.x".into(), args: a.clone() };
    assert_eq!(call.args_hash(), args_hash(&a));
}

#[test]
fn replay_answers_logged_resends_started_and_sends_new() {
    let j = journal();
    let Replay::Logged(c) = j.decide(1, "github.get_me", &args_hash(&json!({}))) else {
        panic!("want logged")
    };
    assert_eq!(Answer::from(c), Answer::ok(json!({"login": "op"})));
    let Replay::Logged(c) = j.decide(2, "github.get_issue", &args_hash(&json!({"n": 1}))) else {
        panic!("want logged")
    };
    assert_eq!(Answer::from(c).outcome, CallOutcome::ToolError);
    let Replay::Resend(s) = j.decide(3, "github.create_issue", &args_hash(&json!({"t": "x"})))
    else {
        panic!("want resend")
    };
    assert_eq!(s.n, 3);
    assert_eq!(j.decide(4, "github.anything", &args_hash(&json!(1))), Replay::New);
    assert_eq!(Journal::default().decide(1, "github.get_me", &args_hash(&json!({}))), Replay::New);
}

#[test]
fn another_tool_or_args_at_call_n_diverges() {
    let j = journal();
    let Replay::Diverged(d) = j.decide(2, "github.delete_repo", &args_hash(&json!({"n": 1})))
    else {
        panic!("want diverged")
    };
    assert_eq!(
        d.to_string(),
        "the script took another path on replay at call 2: logged github.get_issue, now github.delete_repo."
    );
    // The same tool with other args diverges too: fleetd would refuse it.
    let Replay::Diverged(other) =
        j.decide(3, "github.create_issue", &args_hash(&json!({"t": "y"})))
    else {
        panic!("want diverged")
    };
    assert_eq!(
        other.to_string(),
        "the script took another path on replay at call 3: logged github.create_issue, now github.create_issue with other args."
    );
}

#[test]
fn another_runtime_does_not_replay_and_lists_the_calls() {
    let j = journal();
    assert_eq!(j.check_runtime(RUNTIME), Ok(()));
    assert_eq!(Journal::default().check_runtime("quickjs-B"), Ok(()));
    let err = j.check_runtime("quickjs-B").unwrap_err();
    assert_eq!(
        err.to_string(),
        "the script runtime changed from quickjs-A to quickjs-B since this step started. Calls that ran: 1 github.get_me ok, 2 github.get_issue tool_error, 3 github.create_issue unknown. Run the rest in a new script if needed."
    );
    assert_eq!(Journal::default().ran(), "none");
}

#[test]
fn the_journal_lists_open_calls_and_keeps_invariant_2() {
    let mut j = journal();
    let open: Vec<u32> = j.open().map(|s| s.n).collect();
    assert_eq!(open, [3]);
    assert_eq!(j.entries().count(), 3);
    assert!(!j.is_empty() && Journal::default().is_empty());
    assert_eq!(j.get(1).unwrap().completed.as_ref().unwrap().outcome, CallOutcome::Ok);
    assert!(j.get(9).is_none());

    let twice = EventKind::GatewayCallStarted(started(1, "github.get_me", json!({})));
    let orphan = EventKind::GatewayCallCompleted(completed(7, CallOutcome::Ok, json!(1)));
    let again = EventKind::GatewayCallCompleted(completed(1, CallOutcome::Ok, json!(1)));
    for bad in [twice, orphan, again] {
        let before = j.clone();
        let err = j.apply(&bad).unwrap_err();
        assert!(matches!(err, LogError::Corrupt { .. }), "{err}");
        assert!(err.to_string().contains("invariant 2"), "{err}");
        assert_eq!(j, before);
    }
    j.apply(&EventKind::GatewayCallCompleted(completed(3, CallOutcome::Unknown, json!("x"))))
        .unwrap();
    assert_eq!(j.open().count(), 0);
}

fn tool_step(store: &mut Store) -> Seq {
    let kind = EventKind::StepStarted(StepStarted {
        kind: StepKind::Tool {
            name: "codemode".into(),
            call: ToolCall { model_step: Seq(1), tool_use_id: "toolu_1".into() },
        },
        input: json!({"script": "return 1"}),
        policy: EffectPolicy::Rerun,
        attempt: 1,
    });
    store.append(NewEvent::new(kind).step(StepLink::This)).unwrap()
}

#[test]
fn the_journal_reads_one_steps_calls_from_the_log() {
    let dir = tempfile::tempdir().unwrap();
    let mut store =
        Store::create(&dir.path().join("agent.db"), "pm", Arc::new(FakeClock::default())).unwrap();
    let other = tool_step(&mut store);
    let step = tool_step(&mut store);
    let of = |s: Seq, k: EventKind| NewEvent::new(k).step(StepLink::Of(s));
    store
        .append_all(vec![
            of(other, EventKind::GatewayCallStarted(started(1, "github.other", json!({})))),
            of(step, EventKind::GatewayCallStarted(started(1, "github.get_me", json!({})))),
            of(step, EventKind::GatewayCallCompleted(completed(1, CallOutcome::Ok, json!(7)))),
            of(step, EventKind::GatewayCallStarted(started(2, "github.get_me", json!({})))),
        ])
        .unwrap();
    let j = Journal::read(store.db(), step).unwrap();
    assert_eq!(j.ran(), "1 github.get_me ok, 2 github.get_me unknown");
    assert_eq!(Journal::read(store.db(), other).unwrap().ran(), "1 github.other unknown");
    assert!(Journal::read(store.db(), Seq(999)).unwrap().is_empty());
}

#[test]
fn patterns_are_one_tool_or_a_whole_backend() {
    let one = Pattern::parse("github.create_issue").unwrap();
    assert_eq!((one.backend(), one.is_backend_wide()), ("github", false));
    let all = Pattern::parse("github.*").unwrap();
    assert_eq!((all.backend(), all.is_backend_wide()), ("github", true));
    assert_eq!(Pattern::all_of("github"), all);
    assert_eq!(Pattern::parse("my-mcp.ns.tool-1").unwrap().backend(), "my-mcp");
    for bad in ["", "github", "github.", ".x", "GitHub.x", "git hub.x", "github.a b", "github.*x"] {
        let err = Pattern::parse(bad).unwrap_err();
        assert!(err.to_string().contains("<backend>.<name>"), "{bad}: {err}");
    }
    assert!(Pattern::parse(&format!("github.{}", "a".repeat(129))).is_err());
    let json = serde_json::to_string(&one).unwrap();
    assert_eq!(json, "\"github.create_issue\"");
    assert_eq!(serde_json::from_str::<Pattern>(&json).unwrap(), one);
    assert!(serde_json::from_str::<Pattern>("\"nope\"").is_err());
    let err: crate::Error = Pattern::parse("nope").unwrap_err().into();
    assert_eq!(err.code(), "invalid");
    assert!(err.hint().unwrap().contains("github.*"));
    assert_eq!(backend_of("github.x.y"), "github");
    assert_eq!(backend_of("github"), "");
}

fn row(pattern: &str, revoked: Option<Revoke>) -> GrantRow {
    let granted = revoked.is_none().then(|| (AT, "operator".to_owned()));
    GrantRow { pattern: Pattern::parse(pattern).unwrap(), granted, revoked }
}

#[test]
fn the_most_specific_grant_row_wins() {
    // github.* granted, github.delete_repository revoked (gateway.md, Tests).
    let rows = [row("github.*", None), row("github.delete_repository", Some(revoke()))];
    assert_eq!(status(&rows, "github.create_issue"), GrantStatus::Granted);
    assert_eq!(status(&rows, "github.delete_repository"), GrantStatus::Revoked(revoke()));
    assert_eq!(status(&rows, "linear.create_issue"), GrantStatus::NotGranted);
    assert_eq!(status(&[], "github.create_issue"), GrantStatus::NotGranted);
    assert_eq!(status(&rows, "github"), GrantStatus::NotGranted);
    // A revoked backend-wide row with one tool granted again.
    let rows = [row("github.*", Some(revoke())), row("github.get_me", None)];
    assert_eq!(status(&rows, "github.get_me"), GrantStatus::Granted);
    assert_eq!(status(&rows, "github.create_issue"), GrantStatus::Revoked(revoke()));
    // Another backend's wide row does not cover it.
    assert_eq!(status(&[row("git.*", None)], "github.get_me"), GrantStatus::NotGranted);
}

#[test]
fn status_text_is_what_search_tools_shows() {
    let tool = "github.delete_repository";
    assert_eq!(GrantStatus::Granted.text("pm", tool), "granted");
    assert_eq!(
        GrantStatus::NotGranted.text("pm", tool),
        "not granted. Ask the operator to grant it: daffy tools grant pm github.delete_repository"
    );
    assert_eq!(
        GrantStatus::Revoked(revoke()).text("pm", tool),
        "revoked at 2026-11-02T14:00:00Z by dashboard:op@example.com: too broad"
    );
}

#[test]
fn search_output_lists_every_hit_with_its_status() {
    let hits = [
        Hit {
            tool: "github.create_issue".into(),
            description: "Create a new issue.\n\nIn a GitHub repository.".into(),
            input_schema: json!({"type": "object", "required": ["owner"]}),
            status: GrantStatus::Granted,
            writes: false,
        },
        Hit {
            tool: "github.delete_repository".into(),
            description: String::new(),
            input_schema: json!({}),
            status: GrantStatus::NotGranted,
            writes: false,
        },
    ];
    assert_eq!(
        render("pm", "issue", &hits, &[]),
        "github.create_issue: granted\n  Create a new issue.\n  In a GitHub repository.\n  input: {\"required\":[\"owner\"],\"type\":\"object\"}\ngithub.delete_repository: not granted. Ask the operator to grant it: daffy tools grant pm github.delete_repository\n  input: {}"
    );
    let backends = ["github".to_owned(), "linear".to_owned()];
    assert_eq!(
        render("pm", "jira", &[], &backends),
        "no tools match \"jira\". Backends: github, linear."
    );
    assert_eq!(render("pm", "jira", &[], &[]), "no tools match \"jira\". Backends: none.");
}

#[test]
fn search_limit_defaults_to_8_and_stops_at_50() {
    let s = |limit| Search { q: "issue".into(), limit };
    assert_eq!([s(None), s(Some(0)), s(Some(20)), s(Some(500))].map(|s| s.limit()), [8, 1, 20, 50]);
    let q: Search = serde_json::from_value(json!({"q": "issue"})).unwrap();
    assert_eq!(q, s(None));
    assert_eq!(serde_json::to_value(s(Some(3))).unwrap(), json!({"q": "issue", "limit": 3}));
    let found: Found = serde_json::from_value(json!({"text": "x"})).unwrap();
    assert_eq!(found.text, "x");
}

#[test]
fn an_answer_round_trips_and_logs_as_its_completed_event() {
    let answer = Answer::ok(json!({"number": 7}));
    let wire = serde_json::to_value(&answer).unwrap();
    assert_eq!(wire, json!({"outcome": "ok", "value": {"number": 7}}));
    assert_eq!(serde_json::from_value::<Answer>(wire).unwrap(), answer);
    let c = answer.clone().completed(Seq(5), 2, 30);
    assert_eq!(
        c,
        GatewayCallCompleted {
            step_id: Seq(5),
            n: 2,
            outcome: CallOutcome::Ok,
            result: json!({"number": 7}),
            duration_ms: 30
        }
    );
    assert_eq!(Answer::from(&c), answer);
    let call: Call = serde_json::from_value(json!({"tool": "github.x", "args": {"a": 1}})).unwrap();
    assert_eq!(call.tool, "github.x");
}

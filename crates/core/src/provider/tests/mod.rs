//! Provider tests. Each spec test from `spec/core/provider.md` that the
//! provider alone can show is here; no test reaches the network.

mod http;
mod join;

use serde_json::value::RawValue;
use serde_json::{Value as Json, json};

use super::*;
use crate::Seq;
use crate::definition::Reasoning;
use std::time::Duration;

pub(super) fn cfg() -> ProviderConfig {
    ProviderConfig {
        base_url: "https://openrouter.ai/api/v1".into(),
        upstream: "amazon-bedrock".into(),
        session_id: "daffy-pm".into(),
        connect_timeout: Duration::from_secs(10),
        idle_timeout: Duration::from_secs(120),
        total_timeout: Duration::from_mins(15),
        bytes_per_token: 3,
    }
}

pub(super) fn request(messages: Vec<Message>) -> Request {
    Request {
        model: "anthropic/claude-haiku-4.5".into(),
        upstream: None,
        max_tokens: 1024,
        thinking: json!({"type": "enabled", "budget_tokens": 512}),
        reasoning: None,
        system: System::new(
            "You are pm.".into(),
            "(state.md is empty)".into(),
            "(no handoff)".into(),
        ),
        tools: RawValue::from_string(
            r#"[{"name":"read","input_schema":{"type":"object"}}]"#.into(),
        )
        .unwrap(),
        messages,
        cache_ttl: CacheTtl::OneHour,
    }
}

pub(super) fn user(text: &str) -> Message {
    Message { role: Role::User, content: vec![json!({"type": "text", "text": text})] }
}

fn body(req: &Request) -> Json {
    serde_json::from_slice(&serialize(req, &cfg())).unwrap()
}

#[test]
fn serialize_gives_identical_bytes_in_two_runs() {
    let req = request(vec![user("hi"), user("again")]);
    assert_eq!(serialize(&req, &cfg()), serialize(&req.clone(), &cfg()));
}

#[test]
fn serialize_uses_the_fixed_key_order_and_no_whitespace() {
    let bytes = String::from_utf8(serialize(&request(vec![user("hi")]), &cfg())).unwrap();
    let keys = [
        "model",
        "max_tokens",
        "thinking",
        "system",
        "tools",
        "messages",
        "stream",
        "provider",
        "session_id",
    ];
    let at: Vec<usize> = keys.iter().map(|k| bytes.find(&format!("\"{k}\":")).unwrap()).collect();
    assert!(at.is_sorted(), "{bytes}");
    assert!(bytes.starts_with(r#"{"model":"anthropic/claude-haiku-4.5","max_tokens":1024,"#));
    assert!(bytes.ends_with(r#""stream":true,"provider":{"order":["amazon-bedrock"],"allow_fallbacks":false},"session_id":"daffy-pm"}"#));
    assert!(!bytes.contains('\n') && !bytes.contains("\": "), "{bytes}");
    for banned in ["temperature", "top_p", "top_k"] {
        assert!(!bytes.contains(banned));
    }
}

#[test]
fn cache_control_is_only_on_the_three_breakpoints() {
    let mut stale = user("old");
    stale.content[0]["cache_control"] = json!({"type": "ephemeral"});
    let mut req = request(vec![stale, user("mid"), user("last")]);
    req.cache_ttl = CacheTtl::FiveMinutes;
    let b = body(&req);
    let text = b.to_string();
    assert_eq!(text.matches("cache_control").count(), 3, "{text}");
    let want = json!({"type": "ephemeral", "ttl": "5m"});
    assert_eq!(b["system"][0]["cache_control"], want);
    assert_eq!(b["system"][1].get("cache_control"), None);
    assert_eq!(b["system"][2]["cache_control"], want);
    assert_eq!(b["messages"][2]["content"][0]["cache_control"], want);
    assert_eq!(b.get("cache_control"), None);
}

#[test]
fn a_reasoning_level_is_the_requests_effort_level() {
    let mut req = request(vec![user("hi")]);
    assert_eq!(body(&req).get("output_config"), None);
    req.reasoning = Some(Reasoning::High);
    let b = body(&req);
    assert_eq!(b["output_config"], json!({"effort": "high"}));
    // In wire order, after `thinking` and before `system`.
    let bytes = String::from_utf8(serialize(&req, &cfg())).unwrap();
    let at = |k: &str| bytes.find(&format!("\"{k}\":")).unwrap();
    assert!(at("thinking") < at("output_config") && at("output_config") < at("system"), "{bytes}");
    // Every level goes out as its own name.
    for level in Reasoning::LEVELS {
        req.reasoning = Some(level);
        assert_eq!(body(&req)["output_config"]["effort"], json!(level.as_str()));
    }
}

#[test]
fn no_reasoning_level_leaves_the_bytes_as_they_were() {
    let req = request(vec![user("hi")]);
    let bytes = String::from_utf8(serialize(&req, &cfg())).unwrap();
    assert!(!bytes.contains("output_config"), "{bytes}");
    let keys = [
        "model",
        "max_tokens",
        "thinking",
        "system",
        "tools",
        "messages",
        "stream",
        "provider",
        "session_id",
    ];
    let mut after = None;
    for key in keys {
        let at = bytes.find(&format!("\"{key}\":")).unwrap();
        assert!(after.is_none_or(|a| a < at), "{key}: {bytes}");
        after = Some(at);
    }
}

#[test]
fn null_thinking_and_no_messages_are_left_out() {
    let mut req = request(vec![]);
    req.thinking = Json::Null;
    let b = body(&req);
    assert_eq!(b.get("thinking"), None);
    assert_eq!(b["messages"], json!([]));
    assert_eq!(b.to_string().matches("cache_control").count(), 2);
}

#[test]
fn a_redacted_thinking_block_goes_back_byte_for_byte() {
    let block = json!({"type": "redacted_thinking", "data": "EmwKAhgBEgy3va3pzix/LafPsn4aDFIT"});
    let assistant = Message { role: Role::Assistant, content: vec![block.clone()] };
    let bytes =
        String::from_utf8(serialize(&request(vec![user("hi"), assistant, user("go on")]), &cfg()))
            .unwrap();
    assert!(bytes.contains(&block.to_string()), "{bytes}");
}

#[test]
fn estimate_rounds_up() {
    assert_eq!(estimate(0, &cfg()), 0);
    assert_eq!(estimate(7, &cfg()), 3);
    assert_eq!(estimate(9, &cfg()), 3);
}

#[test]
fn stop_reasons_round_trip_as_strings() {
    for s in ["end_turn", "tool_use", "max_tokens", "refusal", "pause_turn"] {
        let r: StopReason = serde_json::from_value(json!(s)).unwrap();
        assert_eq!(serde_json::to_value(&r).unwrap(), json!(s));
    }
    assert_eq!(StopReason::parse("pause_turn"), StopReason::Other("pause_turn".into()));
}

#[tokio::test]
async fn faux_returns_its_script_in_order() {
    let ok = Response {
        id: "m1".into(),
        content: json!([]),
        stop_reason: StopReason::EndTurn,
        usage: Usage::default(),
        upstream: None,
    };
    let faux = Faux::new([Err(ProviderError::Transport("down".into())), Ok(ok.clone())]);
    let req = request(vec![user("hi")]);
    assert_eq!(faux.call(&req, Seq(1), 1).await.unwrap_err().code(), "transport");
    assert_eq!(faux.call(&req, Seq(1), 1).await.unwrap(), ok);
}

#[tokio::test]
#[should_panic(expected = "no scripted response left for step 4")]
async fn faux_fails_the_test_when_the_script_runs_out() {
    let _ = Faux::new([]).call(&request(vec![]), Seq(4), 1).await;
}

fn said(text: &str) -> Response {
    Response {
        id: text.into(),
        content: json!([{"type": "text", "text": text}]),
        stop_reason: StopReason::EndTurn,
        usage: Usage::default(),
        upstream: None,
    }
}

fn script_text(r: &Result<Response, ProviderError>) -> String {
    r.as_ref().unwrap().content[0]["text"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn script_keeps_the_step_order_across_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("script.state");
    let script = || Script::new(vec![said("one"), said("two")], &state);
    let result = Message {
        role: Role::User,
        content: vec![json!({"type": "tool_result", "tool_use_id": "t1", "content": "ok"})],
    };
    let req = request(vec![user("hi"), result]);
    let first = script();
    assert_eq!(script_text(&first.call(&req, Seq(4), 1).await), "one");
    drop(first);
    // A new process: a rerun of step 4 gets its response again.
    let again = script();
    assert_eq!(script_text(&again.call(&req, Seq(4), 1).await), "one");
    assert_eq!(script_text(&again.call(&req, Seq(9), 1).await), "two");
    assert_eq!(script_text(&again.call(&req, Seq(12), 1).await), "done");
    let lines = std::fs::read_to_string(&state).unwrap();
    let first_line: Json = serde_json::from_str(lines.lines().next().unwrap()).unwrap();
    assert_eq!(first_line, json!({"step_id": 4, "index": 0, "tool_results": ["t1"]}));
    assert_eq!(lines.lines().count(), 4);
}

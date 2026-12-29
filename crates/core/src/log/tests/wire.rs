//! core/log.md: given every event kind, then its payload follows "Wire
//! encoding": no `null`, timestamps as integers, hashes with `sha256:`.

use serde_json::Value;

use super::{fixture, samples};
use crate::Hash;
use crate::definition::Reasoning;
use crate::log::payloads::{ModelInput, Prefix};
use crate::log::{EventKind, NewEvent};
use crate::wire::null_path;

fn strings(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::String(s) => out.push(s.clone()),
        Value::Array(a) => a.iter().for_each(|x| strings(x, out)),
        Value::Object(m) => m.values().for_each(|x| strings(x, out)),
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

#[test]
fn samples_cover_every_kind_in_order() {
    for set in [samples::full(), samples::minimal()] {
        let names: Vec<(&str, u32)> = set.iter().map(|k| (k.name(), k.version())).collect();
        assert_eq!(names, EventKind::CURRENT);
    }
}

#[test]
fn every_payload_follows_the_wire_rules() {
    for kind in samples::full().into_iter().chain(samples::minimal()) {
        let v: Value = serde_json::from_str(&kind.to_payload().unwrap()).unwrap();
        assert_eq!(null_path(&v), None, "{}: {v}", kind.name());
        assert!(kind.version() >= 1);
        let mut all = Vec::new();
        strings(&v, &mut all);
        for s in all.iter().filter(|s| s.starts_with("sha256:") && s.len() > 20) {
            assert!(s.parse::<crate::Hash>().is_ok(), "{}: {s}", kind.name());
        }
    }
    // Spot checks of the encodings named in the table.
    let full = samples::full();
    let get = |name: &str| -> Value {
        let k = full.iter().find(|k| k.name() == name).unwrap();
        serde_json::from_str(&k.to_payload().unwrap()).unwrap()
    };
    assert!(get("inbox_received")["sent_at"].is_i64());
    assert!(get("timer_set")["fire_at"].is_i64());
    assert!(get("step_completed")["duration_ms"].is_u64());
    assert_eq!(get("step_started")["kind"]["type"], "tool");
    assert_eq!(get("step_started")["policy"], "verify");
    assert_eq!(get("compaction_started")["reason"], "model_switch");
    assert!(get("state_changed")["hash"].as_str().unwrap().starts_with("sha256:"));
    assert!(get("file_changed")["mtime"].is_i64());
}

#[test]
fn a_prefix_and_a_model_input_from_before_reasoning_decode_with_no_level() {
    // A log from before `reasoning` was recorded: no key, and none written
    // back (`core/log.md`, "Versions").
    let prefix: Prefix = serde_json::from_value(serde_json::json!({
        "definition": "v1",
        "model": "m",
        "cache_ttl": "1h",
        "identity": "i",
        "tools": "[]",
    }))
    .unwrap();
    assert_eq!(prefix.reasoning, None);
    assert!(!serde_json::to_string(&prefix).unwrap().contains("reasoning"));
    let input: ModelInput = serde_json::from_value(serde_json::json!({
        "model": "m",
        "request_hash": Hash::of(b"x"),
        "bytes": 1,
    }))
    .unwrap();
    assert_eq!(input.reasoning, None);
    assert!(!serde_json::to_string(&input).unwrap().contains("reasoning"));
    // A level goes in and comes back.
    let level = ModelInput { reasoning: Some(Reasoning::Max), ..input };
    let text = serde_json::to_string(&level).unwrap();
    assert!(text.contains(r#""reasoning":"max""#), "{text}");
    assert_eq!(serde_json::from_str::<ModelInput>(&text).unwrap(), level);
}

#[test]
fn every_kind_round_trips_through_the_log() {
    let (_fx, mut store) = fixture();
    let all: Vec<EventKind> = samples::full().into_iter().chain(samples::minimal()).collect();
    store.append_all(all.iter().cloned().map(NewEvent::new).collect()).unwrap();
    let read: Vec<EventKind> = store.read(..).unwrap().into_iter().map(|e| e.kind).collect();
    assert_eq!(read, all);
    store.check_versions().unwrap();
}

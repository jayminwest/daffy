//! Wire encoding for every event payload (`core/log.md`, "Wire encoding").
//!
//! Conventions every payload type follows:
//!
//! - enum: `#[serde(rename_all = "snake_case")]`, so `EndTurn` is `"end_turn"`.
//! - enum with data: `#[serde(tag = "type", rename_all = "snake_case")]`, so a
//!   variant is `{"type": "<snake_case>", ...fields}`.
//! - timestamp: [`Timestamp`](crate::Timestamp), an integer of unix ms.
//! - duration: `#[serde(with = "wire::duration_ms")]`, an integer of ms.
//! - hash: [`Hash`](crate::Hash), `sha256:<64 lowercase hex>`.
//! - optional field: `#[serde(default, skip_serializing_if = "Option::is_none")]`.
//!   Never `null`; [`null_path`] finds one in a test.

use serde_json::Value;

/// The JSON pointer of the first `null` in `value`, if any. Payload tests assert `None`.
#[must_use]
pub fn null_path(value: &Value) -> Option<String> {
    match value {
        Value::Null => Some(String::new()),
        Value::Array(items) => {
            items.iter().enumerate().find_map(|(i, v)| null_path(v).map(|p| format!("/{i}{p}")))
        }
        Value::Object(map) => map.iter().find_map(|(k, v)| {
            null_path(v).map(|p| format!("/{}{p}", k.replace('~', "~0").replace('/', "~1")))
        }),
        Value::Bool(_) | Value::Number(_) | Value::String(_) => None,
    }
}

/// Serde adapter for a `Duration` as integer ms: `#[serde(with = "wire::duration_ms")]`.
pub mod duration_ms {
    use std::time::Duration;

    use serde::{Deserialize, Deserializer, Serializer};

    /// Writes whole milliseconds, clamped at `u64::MAX`.
    ///
    /// # Errors
    ///
    /// Only the serializer's own errors.
    pub fn serialize<S: Serializer>(d: &Duration, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_u64(u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
    }

    /// Reads a non-negative integer of milliseconds.
    ///
    /// # Errors
    ///
    /// When the value is not a non-negative integer.
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Duration, D::Error> {
        u64::deserialize(d).map(Duration::from_millis)
    }
}

/// Serde adapter for an `Option<Duration>` as integer ms. Pair it with
/// `default` and `skip_serializing_if = "Option::is_none"`.
pub mod option_duration_ms {
    use std::time::Duration;

    use serde::{Deserialize, Deserializer, Serializer};

    /// Writes whole milliseconds; `None` must be skipped, never written.
    ///
    /// # Errors
    ///
    /// Only the serializer's own errors.
    pub fn serialize<S: Serializer>(d: &Option<Duration>, s: S) -> Result<S::Ok, S::Error> {
        match d {
            Some(d) => super::duration_ms::serialize(d, s),
            None => s.serialize_none(),
        }
    }

    /// Reads a non-negative integer of milliseconds.
    ///
    /// # Errors
    ///
    /// When the value is not a non-negative integer.
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Duration>, D::Error> {
        Option::<u64>::deserialize(d).map(|ms| ms.map(Duration::from_millis))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use serde::{Deserialize, Serialize};
    use serde_json::json;

    use super::*;
    use crate::{Hash, Seq, Timestamp};

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum StopReason {
        EndTurn,
        ToolUse,
    }

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    #[serde(tag = "type", rename_all = "snake_case")]
    enum Cause {
        Agent { step_id: Seq },
        External,
    }

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Payload {
        stop: StopReason,
        cause: Cause,
        at: Timestamp,
        #[serde(with = "duration_ms")]
        took: Duration,
        #[serde(default, skip_serializing_if = "Option::is_none", with = "option_duration_ms")]
        timeout: Option<Duration>,
        hash: Hash,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    }

    fn sample(timeout: Option<Duration>, note: Option<String>) -> Payload {
        Payload {
            stop: StopReason::EndTurn,
            cause: Cause::Agent { step_id: Seq(7) },
            at: Timestamp(1_767_225_600_000),
            took: Duration::from_millis(1_500),
            timeout,
            hash: Hash::of(b""),
            note,
        }
    }

    #[test]
    fn payloads_follow_the_wire_rules() {
        let v = serde_json::to_value(sample(None, None)).unwrap();
        assert_eq!(
            v,
            json!({
                "stop": "end_turn",
                "cause": {"type": "agent", "step_id": 7},
                "at": 1_767_225_600_000_i64,
                "took": 1500,
                "hash": Hash::of(b"").as_str(),
            })
        );
        assert_eq!(null_path(&v), None);
        assert_eq!(serde_json::to_value(StopReason::ToolUse).unwrap(), json!("tool_use"));
        assert_eq!(serde_json::to_value(Cause::External).unwrap(), json!({"type": "external"}));
    }

    #[test]
    fn present_optionals_are_written_and_round_trip() {
        let p = sample(Some(Duration::from_secs(2)), Some("hi".into()));
        let v = serde_json::to_value(&p).unwrap();
        assert_eq!(v["timeout"], json!(2000));
        assert_eq!(v["note"], json!("hi"));
        assert_eq!(serde_json::from_value::<Payload>(v).unwrap(), p);
        let none = serde_json::to_value(sample(None, None)).unwrap();
        assert_eq!(serde_json::from_value::<Payload>(none).unwrap(), sample(None, None));
    }

    #[test]
    fn null_path_points_at_the_first_null() {
        assert_eq!(null_path(&json!({"a": [1, {"b/c": null}]})), Some("/a/1/b~1c".into()));
        assert_eq!(null_path(&json!(null)), Some(String::new()));
        assert_eq!(null_path(&json!({"a": [true, "x", 1]})), None);
    }

    #[test]
    fn a_none_written_without_skip_is_caught() {
        #[derive(Serialize)]
        struct Careless {
            #[serde(with = "option_duration_ms")]
            timeout: Option<Duration>,
        }
        let v = serde_json::to_value(Careless { timeout: None }).unwrap();
        assert_eq!(null_path(&v), Some("/timeout".into()));
    }
}

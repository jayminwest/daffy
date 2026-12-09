//! The output form of every `fleet.*` answer (`fleetd/fleet-tools.md`,
//! "Tools"): times as UTC RFC 3339, money as a decimal USD string, and no
//! dashboard user's email.

use serde_json::{Map, Value};

use crate::Timestamp;
use crate::timefmt::rfc3339;
use crate::units::Usd;

/// Keys whose value is someone's data, not fleetd's: passed whole.
const OPAQUE: [&str; 6] = ["input", "args", "result", "meta", "text", "payload"];

/// Whether `key` holds a time in unix milliseconds.
fn is_time(key: &str) -> bool {
    key.ends_with("_at") || matches!(key, "at" | "ts" | "next_fire" | "last_fire" | "last_contact")
}

/// Whether `key` holds an actor (`operator`, `agent:<name>`, …).
fn is_actor(key: &str) -> bool {
    key == "actor" || key == "by" || key.ends_with("_by")
}

fn field(key: &str, value: Value, out: &mut Map<String, Value>) {
    if key == "cost_micros"
        && let Some(micros) = value.as_u64()
    {
        out.insert("cost".to_owned(), Value::String(Usd(micros).to_string()));
        return;
    }
    let value = match value {
        Value::Number(n) if is_time(key) && n.is_i64() => {
            Value::String(rfc3339(Timestamp(n.as_i64().unwrap_or_default())))
        }
        Value::String(s) if is_actor(key) && s.starts_with("dashboard:") => {
            Value::String("dashboard".to_owned())
        }
        other if OPAQUE.contains(&key) => other,
        other => render(other),
    };
    out.insert(key.to_owned(), value);
}

/// `value`, a row or a list of rows as fleetd's ops serialize them, in
/// the form an agent reads: each `*_at` (and `at`, `ts`, `next_fire`,
/// `last_fire`, `last_contact`) in milliseconds becomes RFC 3339,
/// `cost_micros` becomes `cost` in USD, and an actor
/// `dashboard:<email>` becomes `dashboard`. A run's `input` and
/// `result`, a call's `args`, a version's `text` and `meta` and an
/// event's `payload` pass as they are.
#[must_use]
pub fn render(value: Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.into_iter().map(render).collect()),
        Value::Object(fields) => {
            let mut out = Map::new();
            for (key, value) in fields {
                field(&key, value, &mut out);
            }
            Value::Object(out)
        }
        other => other,
    }
}

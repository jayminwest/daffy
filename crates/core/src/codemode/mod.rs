//! Codemode and the gateway's shared data (`core/codemode.md`,
//! `fleetd/gateway.md`): what agentd and fleetd must agree on, with no IO
//! but the journal read. agentd's `codemode` tool and fleetd's `gateway`
//! feature own the rest (the child, the sends, the tables).
//!
//! - [`CallOutcome`] and [`CallError`]: the eight outcomes of a call and
//!   the `ToolError` text of each failure, rendered once by whoever decides
//!   it.
//! - [`gateway`]: the wire types of `POST /v1/tools/call` and
//!   `GET /v1/tools/search`, and the `search_tools` text.
//! - [`Journal`]: a step's `gateway_call_started`/`completed` events, and
//!   the pure replay decision of each call ([`Journal::decide`],
//!   [`Journal::check_runtime`]).
//! - [`grants`]: grant patterns and [`grants::status`], the most specific
//!   row wins.
//! - [`args_hash`]: sha256 of the canonical args, the hash that both the
//!   journal and fleetd's record compare.

pub mod gateway;
pub mod grants;
mod journal;
mod outcome;

use serde_json::Value;

use crate::Hash;

pub use grants::{GrantStatus, Revoke};
pub use journal::{Diverged, Entry, Journal, Replay, RuntimeChanged};
pub use outcome::{CallError, CallOutcome};

/// sha256 of `args` as canonical JSON: object keys sorted by their bytes,
/// no whitespace (`core/codemode.md`, "Events"). Two args that are equal
/// as JSON have one hash, whatever their key order.
#[must_use]
pub fn args_hash(args: &Value) -> Hash {
    let mut out = String::new();
    canonical(args, &mut out);
    Hash::of(out.as_bytes())
}

fn canonical(v: &Value, out: &mut String) {
    match v {
        Value::Object(map) => {
            let mut fields: Vec<_> = map.iter().collect();
            fields.sort_by(|a, b| a.0.cmp(b.0));
            out.push('{');
            for (i, (k, v)) in fields.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(k.clone()).to_string());
                out.push(':');
                canonical(v, out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, v) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                canonical(v, out);
            }
            out.push(']');
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {
            out.push_str(&v.to_string());
        }
    }
}

#[cfg(test)]
mod tests;

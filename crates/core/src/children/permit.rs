//! Permit in a child (`core/children.md`, "Permit"). A child has its
//! parent's tools array, byte for byte; these checks refuse the tools that
//! it cannot use, as a compaction fork's permit does (A3).

use super::Kind;

/// The refusal of `name` in a log of `kind`, the `Revoked` text; `Ok` for
/// a tool it may call (every tool in an agent). `send` passes here in a subagent, and
/// [`permit_send`] checks its address; `codemode` passes in both kinds, and
/// a subsession's gateway writes are refused per call ([`gateway_write`]).
///
/// # Errors
///
/// The "Permit" table's refusal text.
pub fn permit_child(kind: Kind, name: &str) -> Result<(), String> {
    match (kind, name) {
        (Kind::Agent, _) => Ok(()),
        (_, "spawn_subagent") => Err(format!(
            "tool spawn_subagent is not available in a {kind}: only an agent starts subagents."
        )),
        (Kind::Subsession, "spawn_subsession" | "end_child" | "list_children") => Err(format!(
            "tool {name} is not available in a subsession: a subsession starts nothing."
        )),
        (Kind::Subsession, "set_timer" | "cancel_timer") => {
            Err(format!("tool {name} is not available in a subsession: it ends with its task."))
        }
        (Kind::Subsession, "send") => Err(SUBSESSION_SEND.to_owned()),
        _ => Ok(()),
    }
}

const SUBSESSION_SEND: &str =
    "a subsession reports through its result. End your turn with the result.";

/// The check of a `send` to `to`, an address after `operator` is resolved,
/// in a log of `kind`: a subsession sends nothing, a subagent sends to
/// `parent` only. An agent's addresses are `core/channels.md`'s check.
///
/// # Errors
///
/// The "Permit" table's refusal text.
pub fn permit_send(kind: Kind, to: &str) -> Result<(), String> {
    match kind {
        Kind::Agent => Ok(()),
        Kind::Subsession => Err(SUBSESSION_SEND.to_owned()),
        Kind::Subagent if to == "parent" => Ok(()),
        Kind::Subagent => Err("send to parent only".to_owned()),
    }
}

/// The refusal of gateway tool `tool` that writes, in a subsession's
/// `codemode` (A19).
#[must_use]
pub fn gateway_write(tool: &str) -> String {
    format!(
        "tool {tool} writes. A subsession has gateway reads only: put the write in your result, \
         and your parent makes it."
    )
}

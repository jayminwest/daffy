//! The fork's instruction ("Fork prompt") and the checks of its final
//! message ("Fork output", `check_output`).

use crate::Timestamp;
use crate::definition::{Definition, Limits};
use crate::timefmt::Zone;

/// The default `compaction.prompt`. `{state_bytes}` and `{handoff_bytes}`
/// take the definition's limits. A test pins the four points and the format
/// that `core/compaction.md` gives it.
pub const DEFAULT_PROMPT: &str = "\
Compaction. You are a fork of this agent. When you end your turn, the agent's \
context starts again from state.md, the archive and your handoff. Your tools now \
are read, write, edit and search. Do these steps:

1. Update state.md: add what you now know, prune what is done or stale, and give \
each entry the date that it was added or last confirmed.
2. Move items that are still true but that you do not need every turn to the \
archive, as <archive> blocks in your final message, each with an about date: \
the date or date-time (ISO 8601, in your time zone) that the item is about.
3. Make state.md smaller than {state_bytes} bytes.
4. End with one <handoff> block of not more than {handoff_bytes} bytes: what you \
were in the middle of, and what you do next. Short-term only. Do not repeat what \
is in state.md.

Then end your turn. Your final message has this format; text outside the blocks \
is ignored:

<archive about=\"2026-10-20\">one item</archive>
<archive>an item with no date</archive>
<handoff>what you were in the middle of, and what you do next</handoff>";

/// The text of the fork's instruction message: `compaction.prompt`, or
/// [`DEFAULT_PROMPT`] with the limits of `def`.
#[must_use]
pub fn prompt(def: &Definition) -> String {
    match &def.compaction.prompt {
        Some(p) => p.clone(),
        None => DEFAULT_PROMPT
            .replace("{state_bytes}", &def.limits.state_bytes.0.to_string())
            .replace("{handoff_bytes}", &def.limits.handoff_bytes.0.to_string()),
    }
}

/// One `<archive>` block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveItem {
    pub text: String,
    /// Its `about` date, parsed in the definition's `timezone`.
    pub about: Option<Timestamp>,
}

/// A final message that passed every parse check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Output {
    pub archive: Vec<ArchiveItem>,
    pub handoff: String,
}

/// A final message that failed a check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rejected {
    /// Every problem, with its limit: the text the fork gets on a retry.
    pub error: String,
    /// The parsed output when the only problem is `state.md` over the cap.
    pub output: Option<Output>,
    /// `(bytes, limit)` when `state.md` is over the cap.
    pub state_over: Option<(u64, u64)>,
}

/// `check_output(text)`: the checks of "Fork output". `state_bytes` is the
/// size of `state.md` at the end of the fork.
///
/// # Errors
///
/// [`Rejected`], naming each problem and its limit.
pub fn check_output(
    text: &str,
    state_bytes: u64,
    limits: &Limits,
    zone: &Zone,
) -> Result<Output, Rejected> {
    let mut problems = Vec::new();
    let mut archive = Vec::new();
    for block in blocks(text, "archive") {
        let about = block.attr.and_then(|a| {
            let ts = zone.parse_iso(&a);
            if ts.is_none() {
                problems.push(format!(
                    "the archive about value {a:?} is not an ISO 8601 date or date-time"
                ));
            }
            ts
        });
        match block.body {
            Some(body) => archive.push(ArchiveItem { text: body.trim().to_owned(), about }),
            None => problems.push("an <archive> block has no </archive>".into()),
        }
    }
    let handoffs = blocks(text, "handoff");
    let limit = limits.handoff_bytes.0;
    let handoff = match handoffs.as_slice() {
        [] => {
            problems.push("the final message has no <handoff> block; give exactly one".into());
            String::new()
        }
        [one] => {
            if let Some(body) = &one.body {
                let body = body.trim().to_owned();
                let n = u64::try_from(body.len()).unwrap_or(u64::MAX);
                if n > limit {
                    problems
                        .push(format!("the handoff is {n} bytes; limits.handoff_bytes is {limit}"));
                }
                body
            } else {
                problems.push("the <handoff> block has no </handoff>".into());
                String::new()
            }
        }
        many => {
            problems.push(format!(
                "the final message has {} <handoff> blocks; give exactly one",
                many.len()
            ));
            String::new()
        }
    };
    let cap = limits.state_bytes.0;
    let state_over = (state_bytes > cap).then_some((state_bytes, cap));
    let parse_ok = problems.is_empty();
    if let Some((n, cap)) = state_over {
        problems.push(format!("state.md is {n} bytes; limits.state_bytes is {cap}"));
    }
    if problems.is_empty() {
        return Ok(Output { archive, handoff });
    }
    let error = format!(
        "Your final message did not pass the compaction checks: {}. Fix this, then end your turn again with the final message format.",
        problems.join("; ")
    );
    Err(Rejected { error, output: parse_ok.then_some(Output { archive, handoff }), state_over })
}

/// One `<tag ...>body</tag>` block.
struct Block {
    /// The `about` attribute.
    attr: Option<String>,
    /// `None` when the block has no closing tag.
    body: Option<String>,
}

/// The `<tag>` and `<tag about="...">` blocks of `text`, in order.
fn blocks(text: &str, tag: &str) -> Vec<Block> {
    let (open, close) = (format!("<{tag}"), format!("</{tag}>"));
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find(&open) {
        let after = &rest[i + open.len()..];
        let Some(end) = after.find('>') else { break };
        let head = &after[..end];
        if !(head.is_empty() || head.starts_with(char::is_whitespace)) {
            rest = after; // Another tag that starts with the same letters.
            continue;
        }
        let attr = attribute(head, "about");
        let inner = &after[end + 1..];
        let Some(j) = inner.find(&close) else {
            out.push(Block { attr, body: None });
            break;
        };
        out.push(Block { attr, body: Some(inner[..j].to_owned()) });
        rest = &inner[j + close.len()..];
    }
    out
}

/// The value of `name="..."` (or `'...'`) in a tag's head.
fn attribute(head: &str, name: &str) -> Option<String> {
    let i = head.find(&format!("{name}="))?;
    let v = &head[i + name.len() + 1..];
    let quote = v.chars().next().filter(|c| *c == '"' || *c == '\'')?;
    let v = &v[1..];
    Some(v[..v.find(quote)?].to_owned())
}

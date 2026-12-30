//! [`unsent_reply`] (`core/inbox.md`, "Unsent replies"): a turn that
//! answered a channel item with text and no `send` to its source. Only
//! `send` reaches a channel, so that text reached no one. agentd raises
//! the `unsent_reply` alert at `GoIdle`; its `system` item tells the model
//! at its next turn.

use crate::Seq;
use crate::channels::Address;
use crate::log::payloads::{
    AlertCode, AlertRaised, HookPoint, Outcome, OutputBody, StepKind, StepOutput, StepStarted,
    ToolOutput, Verdict,
};
use crate::log::{Event, EventKind, Result, Store};

/// The families whose items expect a reply by `send`. Not `cli`: the
/// operator at the VM reads the log. Not `subagent`: a parent need not
/// answer a report. No internal family: a timer or a result has no one to
/// answer.
pub const REPLY_FAMILIES: &[&str] = &[
    // Kept for historical log replay.
    "slack",
    "dashboard",
    "agent",
    "parent",
    "chat",
];

/// What one turn of the tail did.
#[derive(Debug, Default)]
struct Turn {
    /// The items its envelopes delivered.
    items: Vec<Seq>,
    /// The resolved address of each `send` that ended `Ok`.
    sent: Vec<Address>,
    /// The `to` of each `send` step that started, by step id.
    sends: Vec<(Seq, String)>,
    /// The model step that ended it, and the text of its response.
    ended: Option<(Seq, String)>,
    /// An `on_idle` `continue` after `ended`: the turn goes on.
    continued: bool,
    /// An `unsent_reply` alert after `ended`.
    alerted: bool,
}

impl Turn {
    fn apply(&mut self, e: &Event) {
        match &e.kind {
            EventKind::InboxDelivered(d) => {
                self.next();
                self.items.extend(d.items.iter().copied());
            }
            EventKind::StepStarted(s) if e.step_id == Some(e.seq) => self.started(e.seq, s),
            EventKind::StepCompleted(c) if c.outcome == Outcome::Ok => {
                if let Some(id) = e.step_id {
                    self.completed(id, &c.output);
                }
            }
            EventKind::HookVerdict(v)
                if v.point == HookPoint::OnIdle && v.verdict == Verdict::Continue =>
            {
                self.continued = true;
            }
            EventKind::AlertRaised(a) if a.code == AlertCode::UnsentReply => self.alerted = true,
            _ => {}
        }
    }

    /// A model step goes on with the turn; a `send` step is remembered.
    fn started(&mut self, id: Seq, s: &StepStarted) {
        match &s.kind {
            StepKind::Model => {
                self.next();
                (self.ended, self.continued, self.alerted) = (None, false, false);
            }
            StepKind::Tool { name, .. } if name == "send" => {
                let to = s.input.get("to").and_then(|v| v.as_str()).unwrap_or_default();
                self.sends.push((id, to.to_owned()));
            }
            StepKind::Tool { .. } => {}
        }
    }

    /// A step `id` that ended `Ok`: a response with no `tool_use` ends the
    /// turn; a `send` adds the address it resolved to.
    fn completed(&mut self, id: Seq, output: &StepOutput) {
        match output {
            StepOutput::Model(r) => {
                let blocks = r.content.as_array().map(Vec::as_slice).unwrap_or_default();
                if !blocks.iter().any(|b| b["type"] == "tool_use") {
                    self.ended = Some((id, text_of(blocks)));
                }
            }
            StepOutput::Tool(t) => {
                let Some((_, to)) = self.sends.iter().find(|(s, _)| *s == id) else { return };
                if let Ok(a) = Address::parse(resolved(t).unwrap_or(to)) {
                    self.sent.push(a);
                }
            }
            StepOutput::Failed { .. } => {}
        }
    }

    /// A delivery or a model step after the end of this turn starts the
    /// next one, unless a hook continued it.
    fn next(&mut self) {
        if self.ended.is_some() && !self.continued {
            *self = Self::default();
        }
    }
}

/// The address a `send` resolved to: its output is `sent to <address> as
/// <id>`, so `operator` counts as the address it named.
fn resolved(t: &ToolOutput) -> Option<&str> {
    match &t.body {
        OutputBody::Text { text } => {
            text.strip_prefix("sent to ").and_then(|r| r.split_once(" as ")).map(|(a, _)| a)
        }
        OutputBody::Blob { .. } | OutputBody::Image { .. } => None,
    }
}

/// The text blocks of a response, joined and trimmed.
fn text_of(blocks: &[serde_json::Value]) -> String {
    let texts: Vec<&str> =
        blocks.iter().filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()).collect();
    texts.join("\n").trim().to_owned()
}

/// The `unsent_reply` alert of the last turn of the tail, or `None`. It is
/// `Some` when that turn ended with text, an envelope of the turn held a
/// non-ambient item of a [`REPLY_FAMILIES`] family, no `send` of the turn
/// that ended `Ok` went to its conversation (the source, a thread of it, or
/// the source without its thread), and no `unsent_reply` came after the
/// end. A pure function of the log: a restart gives the same answer.
///
/// # Errors
///
/// Log failures.
pub fn unsent_reply(store: &Store) -> Result<Option<AlertRaised>> {
    let mut turn = Turn::default();
    for e in store.tail(store.head()?)? {
        if e.source.family() != "compaction" {
            turn.apply(&e);
        }
    }
    let Some((step, text)) = turn.ended.take() else { return Ok(None) };
    if turn.alerted || text.is_empty() {
        return Ok(None);
    }
    let missed = missed(store, &turn)?;
    Ok((!missed.is_empty()).then(|| AlertRaised::unsent_reply(step, &missed, &text)))
}

/// The sources of the turn's items that expect a reply and got no `send`,
/// each once, in delivery order.
fn missed(store: &Store, turn: &Turn) -> Result<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for seq in &turn.items {
        for e in store.read(*seq..=*seq)? {
            let EventKind::InboxReceived(item) = e.kind else { continue };
            if item.ambient || !REPLY_FAMILIES.contains(&item.source.family()) {
                continue;
            }
            let Some(source) = Address::of_source(&item.source) else { continue };
            let answered = turn.sent.iter().any(|a| a.without_thread() == source.without_thread());
            let source = source.to_string();
            if !answered && !out.contains(&source) {
                out.push(source);
            }
        }
    }
    Ok(out)
}

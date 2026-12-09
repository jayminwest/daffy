//! [`Chat`]: what `daffy chat` shows of a followed log. An item from `cli`
//! is a line the operator sent; a `send` step to a `cli` address that ends
//! `Ok` is a reply (`agentd/channels/cli.md`, "Outbound"); with `--steps`,
//! each step that ends is a line too.

use std::collections::HashMap;

use crate::channels::Address;
use crate::log::payloads::{Outcome, OutputBody, StepKind, StepOutput};
use crate::log::{Event, EventKind};
use crate::{Seq, Timestamp};

/// One line of `daffy chat`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Line {
    /// An item from `cli`: `<HH:MM> you: <text>`.
    Sent { seq: Seq, ts: Timestamp, text: String },
    /// A reply to `cli`: `<HH:MM> <agent>: <text>`.
    Reply { seq: Seq, ts: Timestamp, text: String },
    /// A step that ended: `<HH:MM> · <tool or model> <outcome> <duration>`.
    Step { seq: Seq, ts: Timestamp, name: String, outcome: Outcome, duration_ms: u64 },
}

/// A started step: its name, and the input of a `send` step.
#[derive(Debug, Clone)]
struct Open {
    name: String,
    send: Option<(String, String)>,
}

/// Reads events in seq order and gives the chat lines. It remembers the
/// steps that started, so a reply needs its `step_started` in the stream.
#[derive(Debug, Default)]
pub struct Chat {
    steps: HashMap<Seq, Open>,
    show_steps: bool,
}

impl Chat {
    /// A chat view; `steps` adds a line per step.
    #[must_use]
    pub fn new(steps: bool) -> Self {
        Self { steps: HashMap::new(), show_steps: steps }
    }

    /// The lines that `e` gives, in order.
    pub fn push(&mut self, e: &Event) -> Vec<Line> {
        let (seq, ts) = (e.seq, e.ts);
        match &e.kind {
            EventKind::InboxReceived(item) if item.source.family() == "cli" => {
                vec![Line::Sent { seq, ts, text: item.body.clone() }]
            }
            EventKind::StepStarted(s) => {
                if let Some(id) = e.step_id {
                    self.steps.insert(id, open(&s.kind, &s.input));
                }
                Vec::new()
            }
            EventKind::StepCompleted(c) => {
                let Some(open) = e.step_id.and_then(|id| self.steps.remove(&id)) else {
                    return Vec::new();
                };
                let mut out = Vec::new();
                if c.outcome == Outcome::Ok
                    && let Some((to, text)) = &open.send
                    && to_cli(to, &c.output)
                {
                    out.push(Line::Reply { seq, ts, text: text.clone() });
                }
                if self.show_steps {
                    let (name, outcome, duration_ms) = (open.name, c.outcome, c.duration_ms);
                    out.push(Line::Step { seq, ts, name, outcome, duration_ms });
                }
                out
            }
            _ => Vec::new(),
        }
    }
}

fn open(kind: &StepKind, input: &serde_json::Value) -> Open {
    match kind {
        StepKind::Model => Open { name: "model".into(), send: None },
        StepKind::Tool { name, .. } => {
            let field = |k: &str| input.get(k).and_then(|v| v.as_str()).map(str::to_owned);
            let send = match (name.as_str(), field("to"), field("text")) {
                ("send", Some(to), Some(text)) => Some((to, text)),
                _ => None,
            };
            Open { name: name.clone(), send }
        }
    }
}

/// Whether a `send` went to a `cli` address. The output names the resolved
/// address (`sent to <address> as <id>`), so `operator` counts when it
/// resolved to `cli`.
fn to_cli(to: &str, output: &StepOutput) -> bool {
    let resolved = match output {
        StepOutput::Tool(t) => match &t.body {
            OutputBody::Text { text } => {
                text.strip_prefix("sent to ").and_then(|r| r.split_once(" as ")).map(|(a, _)| a)
            }
            OutputBody::Blob { .. } | OutputBody::Image { .. } => None,
        },
        _ => None,
    };
    let family = |a: &str| Address::parse(a).is_ok_and(|a| a.family() == "cli");
    resolved.map_or_else(|| family(to), family)
}

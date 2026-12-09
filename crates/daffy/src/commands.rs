//! One function per command: each is one socket request (`daffy chat` and
//! `daffy log` stream; see `stream`). They return data; `output` prints it.

use std::fmt::Write as _;
use std::io::BufRead;

use daffy_core::control::{PausedView, Purged, Request, Status, StepView};
use serde_json::json;

use crate::cli::AgentCommand as Command;
use crate::client::Client;
use crate::output::{Ctx, Output};
use crate::stream;

/// Runs `command`. `None`: it wrote its output as it went.
pub fn execute(
    command: &Command,
    client: &Client,
    input: Box<dyn BufRead + Send>,
    ctx: &mut Ctx<'_>,
) -> anyhow::Result<Option<Output>> {
    let seq = |req: Request| -> anyhow::Result<Option<Output>> {
        let seq = client.seq(&req)?;
        Ok(Some(Output::new(json!({ "seq": seq }), String::new())))
    };
    match command {
        Command::Send { text } => {
            seq(Request::Send { id: uuid::Uuid::new_v4().to_string(), text: text.join(" ") })
        }
        Command::Pause { reason } => seq(Request::Pause { reason: reason_of(reason) }),
        Command::Resume => seq(Request::Resume {}),
        Command::Compact { emergency, reason } => {
            seq(Request::Compact { emergency: *emergency, reason: reason_of(reason) })
        }
        Command::Purge { reason } => {
            let mut input = input;
            let prompt = "Paste the exact text to purge, then Enter (it is not shown):";
            let needle = crate::secret::read_line(&mut input, ctx, prompt)?;
            let v = client.call(&Request::Purge { needle, reason: reason.clone() })?;
            let p: Purged = serde_json::from_value(v)
                .map_err(|e| anyhow::anyhow!("agentd gave a bad purge answer: {e}"))?;
            let noun = if p.events == 1 { "event" } else { "events" };
            let human = format!("purged {} {noun} (events_purged at seq {})", p.events, p.seq);
            Ok(Some(Output::new(serde_json::to_value(p)?, human)))
        }
        Command::Status => {
            let s = client.status()?;
            Ok(Some(Output::new(serde_json::to_value(&s)?, human(&s))))
        }
        Command::Log { since, follow, kinds } => {
            let kinds = (!kinds.is_empty()).then(|| kinds.clone());
            stream::log(client, daffy_core::Seq(*since), kinds, *follow, ctx)
        }
        Command::Chat { since, steps } => {
            stream::chat(client, since.map(daffy_core::Seq), *steps, input, ctx)?;
            Ok(None)
        }
    }
}

fn reason_of(words: &[String]) -> String {
    if words.is_empty() { "no reason given".into() } else { words.join(" ") }
}

/// `status` for people: one `name: value` line per field.
fn human(s: &Status) -> String {
    let paused = s.paused.as_ref().map_or_else(
        || "no".to_owned(),
        |PausedView { by, reason, since }| {
            format!(
                "by {} since {since}: {reason}",
                serde_json::to_value(by).unwrap_or_default().as_str().unwrap_or("?")
            )
        },
    );
    let step = s.step.as_ref().map_or_else(
        || "none".to_owned(),
        |StepView { step_id, kind, tool, started }| {
            let what = tool.as_deref().unwrap_or(kind);
            format!("{step_id} {what}, started {started}")
        },
    );
    let activity = serde_json::to_value(s.activity).unwrap_or_default();
    let mut out = String::new();
    let compaction =
        s.compaction.map_or_else(|| "none".to_owned(), |seq| format!("open since {seq}"));
    let rows: [(&str, String); 12] = [
        ("agent", s.agent.clone()),
        ("activity", activity.as_str().unwrap_or("?").to_owned()),
        ("paused", paused),
        ("step", step),
        ("compaction", compaction),
        ("pending items", s.pending_items.to_string()),
        ("next timer", s.next_timer.clone().unwrap_or_else(|| "none".into())),
        ("head", s.head.to_string()),
        ("last", s.last.to_string()),
        ("context tokens", s.context_tokens.to_string()),
        ("definition", s.definition.clone().unwrap_or_else(|| "none".into())),
        ("binary", s.binary.clone()),
    ];
    for (name, value) in rows {
        let _ = writeln!(out, "{name}: {value}");
    }
    out.trim_end().to_owned()
}

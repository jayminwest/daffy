//! The detail of each agent event kind (`core/log.md`, "Event kinds").

use std::fmt::Write as _;
use std::time::Duration;

use serde::Serialize;
use serde_json::Value;

use super::{LogLine, Tone};
use crate::control::WireEvent;
use crate::log::EventKind;
use crate::log::payloads::{
    AgentdStarted, AppEvent, CallOutcome, FileChanged, GatewayCallCompleted, InboxItem, ModelInput,
    Outcome, OutputBody, StepCompleted, StepKind, StepOutput, StepStarted,
};
use crate::timefmt::{self, Zone};

/// The input fields that name what a tool step works on, in order of
/// preference: the first one the input has is its detail.
const LEAD: [&str; 7] = ["path", "command", "to", "query", "timer", "reason", "text"];

/// `w` as a line, the time in `zone`. A kind or payload this binary cannot
/// read shows its payload JSON.
#[must_use]
pub fn agent(w: &WireEvent, zone: &Zone) -> LogLine {
    let (detail, tone) = match w.event() {
        Ok(e) => summary(&e.kind, zone),
        Err(_) => (w.payload.to_string(), Tone::Plain),
    };
    LogLine::new(w.ts, zone, w.seq, &w.kind, None, &detail, tone)
}

fn summary(kind: &EventKind, zone: &Zone) -> (String, Tone) {
    use EventKind as K;
    let detail = match kind {
        K::AgentdStarted(p) => started(p),
        K::AgentdStopping(p) => format!("reason {}", name(&p.reason)),
        K::DefinitionLoaded(p) => format!("{}, {} lines", p.version, p.text.lines().count()),
        K::AgentPaused(p) => format!("by {}: {}", name(&p.by), p.reason),
        K::AgentResumed(p) => format!("by {}", name(&p.by)),
        K::AlertRaised(p) => return (format!("{}: {}", name(&p.code), p.text), Tone::Alarm),
        K::StepStarted(p) => step_started(p),
        K::StepCompleted(p) => return step_completed(p),
        K::StepPoisoned(p) => {
            let error = p.last_error.as_deref().unwrap_or("none recorded");
            return (format!("attempts {}, last error: {error}", p.attempts), Tone::Alarm);
        }
        K::GatewayCallStarted(p) => match lead(&p.args) {
            Some(lead) => format!("call {} {} {lead}", p.n, p.tool),
            None => format!("call {} {}", p.n, p.tool),
        },
        K::GatewayCallCompleted(p) => return call_completed(p),
        K::HookVerdict(p) => {
            let error = p.error.as_ref().map(|e| format!(" (on_error: {e})")).unwrap_or_default();
            let point = name(&p.point);
            format!("{point} {}: {}, {}{error}", p.hook, name(&p.verdict), p.reason)
        }
        K::InboxReceived(p) => item(p),
        K::WakeDecided(p) => {
            let detail = format!("item {}: {}, {}", p.item, name(&p.verdict), p.reason);
            return (detail, Tone::Quiet);
        }
        K::InboxDelivered(p) => {
            let items: Vec<String> = p.items.iter().map(ToString::to_string).collect();
            format!("{} items ({}), {} more", p.items.len(), items.join(" "), p.more)
        }
        K::TimerSet(p) => {
            let repeat = p.repeat.as_ref().map(|r| format!(", every {r}")).unwrap_or_default();
            let at = timefmt::absolute(p.fire_at, zone);
            return (format!("{at}{repeat}: {}", p.reason), Tone::Quiet);
        }
        K::TimerCancelled(p) => return (format!("timer {}: {}", p.timer, p.reason), Tone::Quiet),
        K::CompactionStarted(p) => {
            format!("{}: head {}, model {}", name(&p.reason), p.old_head, p.model)
        }
        K::CompactionCompleted(p) => format!(
            "started {}: head {}, {} fork steps, handoff {} bytes{}",
            p.started,
            p.new_head,
            p.fork_steps,
            p.handoff.len(),
            p.tokens.map(|t| format!(", tokens {} -> {}", t.before, t.after)).unwrap_or_default()
        ),
        K::CompactionFailed(p) => {
            return (format!("started {}: {}", p.started, p.error), Tone::Warn);
        }
        K::StateChanged(p) => match &p.text {
            Some(t) => format!("{} lines, cause {}", t.lines().count(), name(&p.cause)),
            None => format!("an earlier text again, cause {}", name(&p.cause)),
        },
        K::ArchiveAdded(p) => format!("from state {}: {}", p.from_version, p.text),
        K::FileChanged(p) => file(p),
        K::EventsPurged(p) => format!("{} events: {}", p.seqs.len(), p.reason),
        K::SubsessionStarted(p) => {
            let worktree =
                p.worktree.as_ref().map(|w| format!(", worktree {w}")).unwrap_or_default();
            format!(
                "{} {}, model {}, unit {}{worktree}",
                name(&p.context),
                p.step_id,
                p.model,
                p.unit
            )
        }
        K::SubsessionSeeded(p) => format!("{} of {}: {}", p.step_id, p.parent, p.task),
        K::SubagentStarted(p) => format!("{}, definition {}", p.name, p.definition),
        K::SubagentEnded(p) => format!("{}: {}", p.name, p.reason),
        K::AppEvent(p) => app(p),
    };
    (detail, Tone::Plain)
}

/// A payload enum's wire name: `operator`, `tool_use`.
fn name<T: Serialize>(v: &T) -> String {
    serde_json::to_value(v).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default()
}

fn started(p: &AgentdStarted) -> String {
    let down = timefmt::duration(Duration::from_millis(p.down_ms));
    let mut out = format!("{}, definition {}, down {down}", p.binary, p.definition);
    if p.in_flight > 0 {
        let _ = write!(out, ", {} steps recovered", p.in_flight);
    }
    if p.poisoned > 0 {
        let _ = write!(out, ", {} poisoned", p.poisoned);
    }
    out
}

fn step_started(p: &StepStarted) -> String {
    let what = match &p.kind {
        StepKind::Model => match serde_json::from_value::<ModelInput>(p.input.clone()) {
            Ok(m) => format!("model {}, request {} bytes", m.model, m.bytes),
            Err(_) => "model".to_owned(),
        },
        StepKind::Tool { name, .. } => match lead(&p.input) {
            Some(lead) => format!("{name} {lead}"),
            None => name.clone(),
        },
    };
    if p.attempt > 1 { format!("{what}, attempt {}", p.attempt) } else { what }
}

/// What a tool input works on: its first [`LEAD`] field, else the input.
fn lead(input: &Value) -> Option<String> {
    let Some(fields) = input.as_object() else { return Some(input.to_string()) };
    if fields.is_empty() {
        return None;
    }
    let found = LEAD.iter().find_map(|k| match fields.get(*k)? {
        Value::String(s) => Some(s.clone()),
        v @ Value::Number(_) => Some(v.to_string()),
        _ => None,
    });
    Some(found.unwrap_or_else(|| input.to_string()))
}

fn call_completed(p: &GatewayCallCompleted) -> (String, Tone) {
    let result = p.result.as_str().map_or_else(|| p.result.to_string(), str::to_owned);
    let detail = format!("call {} {} {}: {result}", p.n, p.outcome, secs(p.duration_ms));
    let tone = if p.outcome == CallOutcome::Ok { Tone::Plain } else { Tone::Warn };
    (detail, tone)
}

fn step_completed(p: &StepCompleted) -> (String, Tone) {
    let mut head = format!("{} {}", name(&p.outcome), secs(p.duration_ms));
    if p.verified {
        head.push_str(" (verified)");
    }
    let body = match &p.output {
        StepOutput::Model(r) => {
            let u = &r.usage;
            let served =
                r.upstream.as_ref().map_or_else(String::new, |s| format!(", upstream {s}"));
            format!(
                "{} in, {} out, cache read {}, stop {}{served}",
                u.input_tokens,
                u.output_tokens,
                u.cache_read_tokens,
                r.stop_reason.as_str()
            )
        }
        StepOutput::Tool(t) => {
            let by = t.blocked_by.as_ref().map(|b| format!("blocked by {b}: ")).unwrap_or_default();
            match &t.body {
                OutputBody::Text { text } | OutputBody::Image { text, .. } => format!("{by}{text}"),
                OutputBody::Blob { size, .. } => format!("{by}{size} bytes in a blob"),
            }
        }
        StepOutput::Failed { error } => error.clone(),
    };
    let tone = match p.outcome {
        Outcome::Ok => Tone::Plain,
        Outcome::Poisoned => Tone::Alarm,
        _ => Tone::Warn,
    };
    (format!("{head}: {body}"), tone)
}

/// `ms` as seconds to a tenth: `1.2s`.
fn secs(ms: u64) -> String {
    format!("{}.{}s", ms / 1000, ms % 1000 / 100)
}

fn item(p: &InboxItem) -> String {
    let from = p.sender.as_ref().map(|s| format!(" from {s}")).unwrap_or_default();
    let ambient = if p.ambient { " (ambient)" } else { "" };
    format!("{}{from}{ambient}: {}", p.source, p.body)
}

fn app(p: &AppEvent) -> String {
    let thread = p.thread.as_ref().map(|t| format!(", thread {t}")).unwrap_or_default();
    format!("{} {} {}{thread}", p.app, p.app_version, p.event_type)
}

fn file(p: &FileChanged) -> String {
    let path = p.path.display();
    let what = match (&p.old_hash, p.size) {
        (_, None) => "gone".to_owned(),
        (None, Some(size)) => format!("new, {size} bytes"),
        (Some(_), Some(size)) => format!("{size} bytes"),
    };
    format!("{path}: {what}, cause {}", name(&p.cause))
}

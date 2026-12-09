//! A subsession's one item in its parent's inbox (`core/children.md`,
//! "Result item", "Lost"), and the A22 cut.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json, json};

use crate::definition::{Definition, Provider};
use crate::log::payloads::InboxItem;
use crate::log::{LogError, Source, Store};
use crate::provider::estimate;
use crate::{Seq, Timestamp};

/// How a subsession ended, with what its body needs. Its JSON, with
/// `status` the tag, is part of the result file a subsession writes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum End {
    /// Its first `GoIdle`: `result` is the text of its last model step, `step`.
    Done { result: String, step: Seq },
    /// A pause by `Agentd` in the subsession, with its reason.
    Failed { reason: String, last_step: Option<Seq> },
    /// `end_child`, with its reason.
    Ended { reason: String, last_step: Option<Seq> },
    /// Its unit is gone with no result (OOM, VM reboot).
    Lost { last_step: Option<Seq> },
}

impl End {
    /// `meta.status`.
    #[must_use]
    pub fn status(&self) -> &'static str {
        match self {
            Self::Done { .. } => "done",
            Self::Failed { .. } => "failed",
            Self::Ended { .. } => "ended",
            Self::Lost { .. } => "lost",
        }
    }
}

/// What agentd knows of a subsession that ended: its end and the rest of
/// the item's `meta`. A subsession writes it as its result file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
    pub end: End,
    pub started_at: Timestamp,
    pub ended_at: Timestamp,
    /// Steps in its log.
    pub steps: u32,
    pub cost_micros: u64,
    /// Its own `tools.workdir`, when it had a worktree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    pub model: String,
}

/// Where a text over a token cap is cut.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TokenCut {
    /// Bytes of the text that stay; never inside a character.
    pub at: usize,
    /// Tokens of the text that stay.
    pub shown: u64,
    /// Tokens of the whole text.
    pub total: u64,
}

/// Where `text` passes `max` tokens, as `provider::estimate` counts them,
/// or `None` when it is within. The result's cut and the cut of a
/// subagent's `send` to `parent` (A22).
#[must_use]
pub fn cut_tokens(text: &str, max: u64, provider: &Provider) -> Option<TokenCut> {
    let len = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
    let total = estimate(len(text.len()), provider);
    if total <= max {
        return None;
    }
    let bytes = max.saturating_mul(u64::from(provider.bytes_per_token.max(1)));
    let at = text.floor_char_boundary(usize::try_from(bytes).unwrap_or(usize::MAX));
    Some(TokenCut { at, shown: estimate(len(at), provider), total })
}

/// The source and dedupe key of the item of subsession `step_id`.
fn source(step_id: Seq) -> String {
    format!("subsession:{step_id}")
}

/// The line that names a subsession's last committed step.
fn last(step_id: Seq, last_step: Option<Seq>) -> String {
    match last_step {
        Some(seq) => format!(" Its last committed step is {seq} of subsession {step_id}'s log."),
        None => " It committed no step.".to_owned(),
    }
}

/// The body of the item.
fn body(step_id: Seq, end: &End, def: &Definition) -> String {
    match end {
        End::Done { result, .. } if result.trim().is_empty() => {
            format!("subsession {step_id} is done. Its last message has no text.")
        }
        End::Done { result, step } => {
            let Some(cut) = cut_tokens(result, def.children.result_max, &def.provider) else {
                return result.clone();
            };
            let mut out = result[..cut.at].to_owned();
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            let _ = write!(
                out,
                "[cut: {} of {} tokens shown. Full result: step {step} of subsession {step_id}'s log.]",
                cut.shown, cut.total
            );
            out
        }
        End::Failed { reason, last_step } => {
            format!("subsession {step_id} failed: {reason}.{}", last(step_id, *last_step))
        }
        End::Ended { reason, last_step } => {
            format!("subsession {step_id} ended: {reason}.{}", last(step_id, *last_step))
        }
        End::Lost { last_step } => format!(
            "subsession {step_id} lost: its unit is gone and wrote no result.{} Read its log \
             before you spawn it again.",
            last(step_id, *last_step)
        ),
    }
}

/// The one `subsession:<step_id>` item of a subsession that ended. A
/// result over `children.result_max` tokens is cut with the A22 marker;
/// the cut never fails the item: the work is done.
#[must_use]
pub fn result_item(step_id: Seq, outcome: &Outcome, def: &Definition) -> InboxItem {
    let mut meta = Map::new();
    meta.insert("step_id".into(), json!(step_id.get()));
    meta.insert("status".into(), json!(outcome.end.status()));
    meta.insert("started_at".into(), json!(outcome.started_at.as_millis()));
    meta.insert("ended_at".into(), json!(outcome.ended_at.as_millis()));
    meta.insert("steps".into(), json!(outcome.steps));
    meta.insert("cost_micros".into(), json!(outcome.cost_micros));
    if let Some(w) = &outcome.worktree {
        meta.insert("worktree".into(), json!(w));
    }
    meta.insert("model".into(), json!(outcome.model));
    InboxItem {
        source: Source::new(source(step_id)),
        sender: None,
        sent_at: outcome.ended_at,
        dedupe_key: source(step_id),
        body: body(step_id, &outcome.end, def),
        meta: Json::Object(meta),
        ambient: false,
    }
}

/// The subsessions of `store` that are lost: each `subsession_started`
/// with no `subsession:<step_id>` item whose step id is not in `running`
/// (the units that run now), in seq order. agentd calls it at startup and
/// at each poll, and gives each a `lost` item.
///
/// # Errors
///
/// Log failures.
pub fn lost(store: &Store, running: &[Seq]) -> crate::log::Result<Vec<Seq>> {
    let db = store.db();
    let mut stmt = db.prepare_cached(
        "SELECT json_extract(payload, '$.source') FROM events
         WHERE kind = 'inbox_received' AND json_extract(payload, '$.source') LIKE 'subsession:%'",
    )?;
    let items: BTreeSet<String> =
        stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    let mut stmt = db.prepare_cached(
        "SELECT json_extract(payload, '$.step_id') FROM events
         WHERE kind = 'subsession_started' ORDER BY seq",
    )?;
    let started: Vec<i64> = stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    let mut out = Vec::new();
    for id in started {
        let id = Seq(u64::try_from(id).map_err(|_| LogError::Corrupt {
            detail: format!("subsession_started has step_id {id}"),
        })?);
        if !items.contains(&source(id)) && !running.contains(&id) && !out.contains(&id) {
            out.push(id);
        }
    }
    Ok(out)
}

//! The `search` tool (`core/tools.md`, `core/state.md`). It reaches the log
//! only through a [`Recall`].

use std::sync::{Arc, Mutex};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::Timestamp;
use crate::log::{LogError, Result, Store};
use crate::timefmt::Zone;
use crate::tools::{EffectPolicy, Output, Registry, StepCtx, Tool, ToolDef, ToolError};

use super::search::{SearchHit, SearchQuery, render, search};

/// What the `search` tool needs from agentd: a reader of the log.
pub trait Recall: Send + Sync {
    /// [`search`] on the log.
    ///
    /// # Errors
    ///
    /// Log failures.
    fn search(&self, query: &SearchQuery) -> Result<Vec<SearchHit>>;
}

/// A [`Recall`] over a shared [`Store`].
pub struct StoreRecall(pub Arc<Mutex<Store>>);

impl Recall for StoreRecall {
    fn search(&self, query: &SearchQuery) -> Result<Vec<SearchHit>> {
        let store = self
            .0
            .lock()
            .map_err(|_| LogError::Storage { detail: "the store lock is poisoned".into() })?;
        search(store.db(), query)
    }
}

/// `search`. Policy: Rerun (it only reads).
pub struct SearchTool {
    recall: Arc<dyn Recall>,
    zone: Zone,
    /// `limits.search_results`.
    default_limit: u32,
}

/// Adds `search` over `recall`; times show in `zone`; `default_limit` is
/// `limits.search_results`.
///
/// # Errors
///
/// As [`Registry::add`]: a tool of the same name is already there.
pub fn add_tool(
    registry: &mut Registry,
    recall: Arc<dyn Recall>,
    zone: Zone,
    default_limit: u32,
) -> crate::Result<()> {
    registry.add(Box::new(SearchTool { recall, zone, default_limit }))
}

#[derive(Deserialize)]
struct Input {
    text: String,
    since: Option<String>,
    until: Option<String>,
    #[serde(default)]
    sources: Vec<String>,
    #[serde(default)]
    include_generated: bool,
    limit: Option<u32>,
}

/// `at` as RFC 3339, `YYYY-MM-DD HH:MM` or `YYYY-MM-DD` in `zone`.
fn parse_time(at: &str, zone: &Zone) -> Option<Timestamp> {
    if let Ok(ts) = at.parse::<jiff::Timestamp>() {
        return Some(Timestamp(ts.as_millisecond()));
    }
    zone.parse_local(at).or_else(|| zone.parse_local(&format!("{at} 00:00")))
}

impl SearchTool {
    fn time(
        &self,
        field: &str,
        at: Option<&str>,
    ) -> std::result::Result<Option<Timestamp>, ToolError> {
        at.map(|at| {
            parse_time(at, &self.zone).ok_or_else(|| {
                ToolError(format!(
                    "{field} {at:?} is not RFC 3339, YYYY-MM-DD HH:MM or YYYY-MM-DD. Example: 2026-10-20"
                ))
            })
        })
        .transpose()
    }
}

impl Tool for SearchTool {
    fn def(&self) -> ToolDef {
        ToolDef {
            name: "search".into(),
            description: "Search your log and archive: earlier messages, your replies, tool \
                          output, past versions of state.md and archive items. Every word of \
                          text must match. Best match first. Text that compaction generated \
                          (handoffs, compaction steps) is left out unless include_generated; \
                          then it is labeled generated: it is not evidence."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "text": {"type": "string", "description": "The words to find."},
                    "since": {"type": "string", "description": "Only hits at or after: RFC 3339, YYYY-MM-DD HH:MM or YYYY-MM-DD in your time zone."},
                    "until": {"type": "string", "description": "Only hits at or before, in the same forms as since."},
                    "sources": {"type": "array", "items": {"type": "string"}, "description": "Only these source families: cli, slack, agent, timer, system, agentd."},
                    "include_generated": {"type": "boolean", "description": "Include text that compaction generated. Default false."},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 100, "description": "At most this many hits."}
                },
                "required": ["text"],
                "additionalProperties": false
            }),
            policy: EffectPolicy::Rerun,
            background: false,
        }
    }

    fn run(&self, v: &Value, ctx: &StepCtx<'_>) -> std::result::Result<Output, ToolError> {
        let i: Input = Input::deserialize(v).map_err(|e| ToolError(format!("input: {e}")))?;
        let query = SearchQuery {
            since: self.time("since", i.since.as_deref())?,
            until: self.time("until", i.until.as_deref())?,
            sources: i.sources,
            include_generated: i.include_generated,
            limit: i.limit.unwrap_or(self.default_limit),
            text: i.text,
        };
        let hits = self.recall.search(&query).map_err(|e| ToolError(e.to_string()))?;
        Ok(Output::text(render(&query.text, &hits, ctx.clock.now(), &self.zone)))
    }
}

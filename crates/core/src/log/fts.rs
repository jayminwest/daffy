//! The search index (`core/log.md`, "Search index"): an SQLite FTS5 table
//! with BM25 over a text projection of each payload. It exists from M0, so a
//! later milestone needs no rebuild to search old events.
//!
//! [`indexed_text`] says, for each kind, which fields go in the index
//! (`core/state.md`, "search"): archive text, `state_changed` text, inbox
//! bodies, model output text and tool output in events. Never blob content.
//! Handoffs are indexed too; the `search` tool labels them `Generated`.

use rusqlite::{Connection, params};
use serde_json::Value;

use super::payloads::{OutputBody, StepOutput};
use super::{Event, EventKind, Projection, Result, Store, store};

/// The FTS5 table. `rowid` and `seq` are the event's seq.
pub const TABLE: &str = "events_fts";

/// The search index as a [`Projection`].
#[derive(Debug, Clone, Copy)]
pub struct SearchIndex;

impl Projection for SearchIndex {
    fn name(&self) -> &'static str {
        TABLE
    }

    fn version(&self) -> u32 {
        1
    }

    fn tables(&self) -> &'static [&'static str] {
        &[TABLE]
    }

    fn schema(&self) -> &'static str {
        "CREATE VIRTUAL TABLE events_fts USING fts5(
           seq UNINDEXED,
           kind UNINDEXED,
           text,
           tokenize = 'unicode61 remove_diacritics 2'
         )"
    }

    fn apply(&self, db: &Connection, event: &Event) -> Result<()> {
        let Some(text) = indexed_text(&event.kind) else { return Ok(()) };
        let seq = i64::try_from(event.seq.get()).unwrap_or(i64::MAX);
        db.execute(
            "INSERT INTO events_fts (rowid, seq, kind, text) VALUES (?1, ?1, ?2, ?3)",
            params![seq, event.kind.name(), text],
        )?;
        Ok(())
    }
}

/// The text of `kind` that goes in the index, if any. Every kind is named,
/// so a new kind must decide.
#[must_use]
pub fn indexed_text(kind: &EventKind) -> Option<String> {
    use EventKind as K;
    let text = match kind {
        K::ArchiveAdded(a) => a.text.clone(),
        K::StateChanged(s) => s.text.clone()?,
        K::InboxReceived(i) => i.body.clone(),
        K::CompactionCompleted(c) => c.handoff.clone(),
        K::StepCompleted(s) => match &s.output {
            StepOutput::Model(r) => model_text(&r.content),
            StepOutput::Tool(t) => match &t.body {
                OutputBody::Text { text } | OutputBody::Image { text, .. } => text.clone(),
                OutputBody::Blob { .. } => return None,
            },
            StepOutput::Failed { .. } => return None,
        },
        K::AgentdStarted(_)
        | K::AgentdStopping(_)
        | K::DefinitionLoaded(_)
        | K::AgentPaused(_)
        | K::AgentResumed(_)
        | K::AlertRaised(_)
        | K::StepStarted(_)
        | K::StepPoisoned(_)
        | K::GatewayCallStarted(_)
        | K::GatewayCallCompleted(_)
        | K::HookVerdict(_)
        | K::WakeDecided(_)
        | K::InboxDelivered(_)
        | K::TimerSet(_)
        | K::TimerCancelled(_)
        | K::CompactionStarted(_)
        | K::CompactionFailed(_)
        | K::FileChanged(_)
        | K::EventsPurged(_)
        | K::SubsessionStarted(_)
        | K::SubsessionSeeded(_)
        | K::SubagentStarted(_)
        | K::SubagentEnded(_) => return None,
    };
    (!text.trim().is_empty()).then_some(text)
}

/// The `text` blocks of a model response's content array, one per line.
fn model_text(content: &Value) -> String {
    let blocks = content.as_array().map_or(&[][..], Vec::as_slice);
    let texts: Vec<&str> = blocks
        .iter()
        .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|b| b.get("text").and_then(Value::as_str))
        .collect();
    texts.join("\n")
}

/// `query` as an FTS5 query that never has a syntax error: each word is a
/// quoted phrase, and every word must match.
pub(crate) fn fts_query(query: &str) -> String {
    let words: Vec<String> =
        query.split_whitespace().map(|w| format!("\"{}\"", w.replace('"', "\"\""))).collect();
    words.join(" ")
}

impl Store {
    /// Full-text search over the index, best BM25 match first, at most
    /// `limit` events. Each word of `query` must match; there is no query
    /// syntax to get wrong. Events keep their original `ts`.
    ///
    /// # Errors
    ///
    /// As [`Store::read`].
    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<Event>> {
        let query = fts_query(query);
        if query.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut stmt = self.conn.prepare_cached(
            "SELECT rowid FROM events_fts WHERE events_fts MATCH ?1
             ORDER BY bm25(events_fts), rowid LIMIT ?2",
        )?;
        let seqs: Vec<i64> = stmt
            .query_map(params![query, limit], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut out = Vec::with_capacity(seqs.len());
        for seq in seqs {
            out.extend(store::read_on(&self.conn, seq, seq)?);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::log::NewEvent;
    use crate::log::payloads::{AlertCode, AlertRaised, InboxItem, Response, StopReason, Usage};
    use crate::log::tests::fixture;
    use crate::{Hash, Timestamp};

    fn inbox(body: &str) -> NewEvent {
        NewEvent::new(EventKind::InboxReceived(InboxItem {
            source: crate::log::Source::new("cli"),
            sender: None,
            sent_at: Timestamp(0),
            dedupe_key: body.into(),
            body: body.into(),
            meta: json!({}),
            ambient: false,
        }))
    }

    /// core/log.md: a search result carries the original `ts` of the event.
    #[test]
    fn a_search_hit_is_the_event_with_its_original_ts() {
        let (fx, mut store) = fixture();
        let first = store.append(inbox("the deploy of the billing service failed")).unwrap();
        fx.clock.advance(std::time::Duration::from_secs(3_600));
        store.append(inbox("lunch at noon")).unwrap();
        fx.clock.advance(std::time::Duration::from_secs(3_600));

        let hits = store.search("billing deploy", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].seq, first);
        assert_eq!(hits[0].ts, crate::FakeClock::START);
        assert_eq!(store.search("billing lunch", 10).unwrap(), vec![], "every word must match");
    }

    #[test]
    fn bm25_puts_the_better_match_first_and_limit_caps_the_hits() {
        let (_fx, mut store) = fixture();
        store.append(inbox("cache once in a long sentence about other things here")).unwrap();
        let best = store.append(inbox("cache cache cache")).unwrap();
        let hits = store.search("cache", 1).unwrap();
        assert_eq!(hits.iter().map(|e| e.seq).collect::<Vec<_>>(), [best]);
        assert_eq!(store.search("cache", 10).unwrap().len(), 2);
        assert_eq!(store.search("cache", 0).unwrap(), vec![]);
    }

    #[test]
    fn any_query_text_is_valid() {
        let (_fx, mut store) = fixture();
        let seq = store.append(inbox(r#"say "hi" to AND-OR (NEAR) x*"#)).unwrap();
        for q in [r#""hi""#, "AND-OR", "(NEAR)", "x*", "  ", "", "\"", "NOT"] {
            let hits = store.search(q, 5).unwrap();
            assert!(hits.iter().all(|e| e.seq == seq), "{q}");
        }
        assert_eq!(store.search("AND-OR", 5).unwrap().len(), 1);
    }

    #[test]
    fn each_kind_indexes_only_its_text_fields() {
        let alert =
            EventKind::AlertRaised(AlertRaised { code: AlertCode::Paused, text: "x".into() });
        assert_eq!(indexed_text(&alert), None);
        let response = |content| {
            EventKind::StepCompleted(crate::log::payloads::StepCompleted {
                outcome: crate::log::payloads::Outcome::Ok,
                output: StepOutput::Model(Response {
                    id: "m".into(),
                    content,
                    stop_reason: StopReason::EndTurn,
                    usage: Usage {
                        input_tokens: 0,
                        output_tokens: 0,
                        cache_read_tokens: 0,
                        cache_write_tokens: 0,
                        cost: None,
                    },
                    upstream: None,
                }),
                duration_ms: 0,
                verified: false,
            })
        };
        let content = json!([
            {"type": "text", "text": "first"},
            {"type": "tool_use", "id": "t", "name": "read", "input": {"path": "secret"}},
            {"type": "text", "text": "second"},
        ]);
        assert_eq!(indexed_text(&response(content)).as_deref(), Some("first\nsecond"));
        assert_eq!(indexed_text(&response(json!([{"type": "tool_use"}]))), None);
        assert_eq!(indexed_text(&response(json!("not an array"))), None);

        // Blob content is never indexed (core/log.md, "Not in scope").
        let blob = crate::log::tests::samples::full()
            .into_iter()
            .find(|k| matches!(k, EventKind::StepCompleted(_)))
            .unwrap();
        assert_eq!(indexed_text(&blob), None);
        let state = |text: Option<&str>| {
            EventKind::StateChanged(crate::log::payloads::StateChanged {
                hash: Hash::of(b"s"),
                text: text.map(Into::into),
                cause: crate::log::payloads::ChangeCause::Step,
            })
        };
        assert_eq!(indexed_text(&state(Some("# goals"))).as_deref(), Some("# goals"));
        assert_eq!(indexed_text(&state(None)), None);
    }
}

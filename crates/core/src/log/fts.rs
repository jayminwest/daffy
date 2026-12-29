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

use super::payloads::{AppEvent, OutputBody, StepOutput};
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
        K::AppEvent(a) => app_text(a),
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

/// The most string leaves of an app event's `data` that the index takes: an
/// app event is a line, not a document.
const DATA_LEAVES: usize = 20;

/// The longest string leaf of `data` that the index takes, in characters.
const DATA_LEAF_MAX: usize = 200;

/// The `app_event` fields that go in the index: the app, its version, the
/// event type, the thread, and the string leaves of `data`. Bounded, so a
/// huge JSON blob cannot bloat the index.
fn app_text(e: &AppEvent) -> String {
    let mut parts = vec![e.app.clone(), e.app_version.clone(), e.event_type.clone()];
    if let Some(thread) = &e.thread {
        parts.push(thread.clone());
    }
    let mut data = Vec::new();
    leaves(&e.data, &mut data);
    parts.extend(data);
    parts.join("\n")
}

/// The first [`DATA_LEAVES`] string leaves of `v` that hold text, each cut
/// at [`DATA_LEAF_MAX`] characters. Numbers, booleans and nulls are not text.
fn leaves(v: &Value, out: &mut Vec<String>) {
    if out.len() >= DATA_LEAVES {
        return;
    }
    match v {
        Value::String(s) => {
            let text = s.trim();
            if !text.is_empty() {
                out.push(text.chars().take(DATA_LEAF_MAX).collect());
            }
        }
        Value::Array(items) => items.iter().for_each(|item| leaves(item, out)),
        Value::Object(fields) => fields.values().for_each(|field| leaves(field, out)),
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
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

    fn app_event(thread: Option<&str>) -> NewEvent {
        NewEvent::new(EventKind::AppEvent(AppEvent {
            app: "shop".into(),
            app_version: "1.4.0".into(),
            event_type: "release.verified".into(),
            thread: thread.map(Into::into),
            causation: None,
            data: json!({"note": "the checkout flow passed", "tags": ["billing", "deploy"]}),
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

    /// core/log.md, "Search index": an app event is searchable by its own
    /// fields and by the text of `data`.
    #[test]
    fn an_app_event_is_indexed_by_its_fields_and_its_data_text() {
        let (_fx, mut store) = fixture();
        let full = store.append(app_event(Some("t-42"))).unwrap();
        store.append(app_event(None)).unwrap();
        for query in ["shop", "1.4.0", "release.verified", "checkout", "billing", "deploy"] {
            let hits: Vec<_> = store.search(query, 10).unwrap().iter().map(|e| e.seq).collect();
            assert!(hits.contains(&full), "{query}: {hits:?}");
        }
        assert_eq!(store.search("checkout", 10).unwrap().len(), 2);
        // The thread is only there when the app set one.
        let thread: Vec<_> = store.search("t-42", 10).unwrap().iter().map(|e| e.seq).collect();
        assert_eq!(thread, [full]);
    }

    /// A huge `data` blob stays out of the index: a bounded number of
    /// bounded string leaves, and no number, boolean or null.
    #[test]
    fn a_huge_app_event_data_blob_is_bounded_before_the_index() {
        let many: Vec<String> = (0..50).map(|i| format!("leaf{i}")).collect();
        let kind = EventKind::AppEvent(AppEvent {
            app: "shop".into(),
            app_version: "1.4.0".into(),
            event_type: "digest".into(),
            thread: None,
            causation: None,
            data: json!({
                "big": "x".repeat(10_000),
                "blank": "  ",
                "many": many,
                "n": 987_654_321,
                "ok": true,
                "none": null,
            }),
        });
        let text = indexed_text(&kind).unwrap();
        assert!(text.contains(&"x".repeat(DATA_LEAF_MAX)), "a long leaf is cut, not dropped");
        assert!(!text.contains(&"x".repeat(DATA_LEAF_MAX + 1)), "a long leaf is cut");
        assert!(text.len() < 1_000, "{} bytes: {text}", text.len());
        assert!(text.matches("leaf").count() <= DATA_LEAVES, "{text}");
        assert!(!text.contains("leaf49"), "the tail of a long array stays out");
        assert!(!text.contains("987654321"), "a number is not text");

        // An app event with no text at all has nothing to index.
        let named = |app: &str| {
            EventKind::AppEvent(AppEvent {
                app: app.into(),
                app_version: String::new(),
                event_type: String::new(),
                thread: None,
                causation: None,
                data: json!({}),
            })
        };
        assert_eq!(indexed_text(&named("")), None);
        assert_eq!(indexed_text(&named("shop")).as_deref().map(str::trim), Some("shop"));
    }
}

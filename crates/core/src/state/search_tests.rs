//! `core/state.md` archive and search tests.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tempfile::TempDir;

use super::search::{Earlier, render, search};
use super::*;
use crate::log::payloads::{
    ArchiveAdded, CompactionCompleted, EffectPolicy, ModelId, Outcome, Prefix, Response,
    StepCompleted, StepKind, StepOutput, StepStarted, StopReason, Usage,
};
use crate::log::{Source, StepLink, Store};
use crate::timefmt::Zone;
use crate::tools::{PlainFiles, Registry, StepCtx};
use crate::{Clock as _, FakeClock, Hash, Timestamp};

struct Fx {
    _dir: TempDir,
    clock: Arc<FakeClock>,
    store: Store,
}

fn fx() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::default());
    let store = Store::create(&dir.path().join("agent.db"), "pm", clock.clone()).unwrap();
    Fx { _dir: dir, clock, store }
}

impl Fx {
    fn hour(&self) {
        self.clock.advance(Duration::from_secs(3_600));
    }

    fn version(&mut self, text: &str, step: StepLink) -> Seq {
        self.store
            .transaction(|tx| {
                let s =
                    changed(tx.db(), Hash::of(text.as_bytes()), text.into(), ChangeCause::Step)?;
                tx.append(NewEvent::new(EventKind::StateChanged(s)).step(step))
            })
            .unwrap()
    }

    fn archive(&mut self, text: &str, about: Option<Timestamp>) -> Seq {
        let item = ArchiveAdded { text: text.into(), about, from_version: Seq(1) };
        self.store.transaction(|tx| archive::add(tx, item, Source::new("compaction:1"))).unwrap()
    }

    fn handoff(&mut self, text: &str) -> Seq {
        let done = CompactionCompleted {
            started: Seq(1),
            new_head: Seq(1),
            prefix: Prefix {
                definition: "sha256:00".into(),
                model: ModelId("m".into()),
                upstream: None,
                thinking: None,
                cache_ttl: "1h".into(),
                reasoning: None,
                identity: "pm".into(),
                tools: "[]".into(),
                system: None,
                plugin: None,
            },
            state_version: Seq(1),
            handoff: text.into(),
            fork_steps: 1,
            tokens: None,
        };
        self.store.append(NewEvent::new(EventKind::CompactionCompleted(done))).unwrap()
    }

    /// A model step from `source` whose reply is `text`. Returns its step id.
    fn model_step(&mut self, source: &str, text: &str) -> Seq {
        let started = StepStarted {
            kind: StepKind::Model,
            input: json!({}),
            policy: EffectPolicy::Rerun,
            attempt: 1,
        };
        let id = self
            .store
            .append(
                NewEvent::new(EventKind::StepStarted(started))
                    .source(Source::new(source))
                    .step(StepLink::This),
            )
            .unwrap();
        let done = StepCompleted {
            outcome: Outcome::Ok,
            output: StepOutput::Model(Response {
                id: "m".into(),
                content: json!([{"type": "text", "text": text}]),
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
        };
        self.store
            .append(NewEvent::new(EventKind::StepCompleted(done)).step(StepLink::Of(id)))
            .unwrap();
        id
    }

    fn search(&self, query: &SearchQuery) -> Vec<SearchHit> {
        search(self.store.db(), query).unwrap()
    }
}

fn labels(hits: &[SearchHit]) -> Vec<(Seq, Label)> {
    hits.iter().map(|h| (h.seq, h.label)).collect()
}

/// Given an archive item and a handoff that both match a query, then
/// `search` returns the archive item with label `Archive`, and not the
/// handoff. Given `include_generated`, the handoff returns as `Generated`.
/// M2 done-when 6 (R16), for a handoff.
#[test]
fn a_handoff_is_left_out_by_default_and_labeled_generated_when_included() {
    let mut fx = fx();
    let item = fx.archive("the billing deploy moved to friday", Some(Timestamp(5)));
    let handoff = fx.handoff("next: check the billing deploy");
    let mut q = SearchQuery::new("billing deploy", 10);
    let hits = fx.search(&q);
    assert_eq!(labels(&hits), [(item, Label::Archive)]);
    assert_eq!(hits[0].about, Some(Timestamp(5)));
    assert!(hits.iter().all(|h| h.label != Label::Generated), "invariant 6");

    q.include_generated = true;
    let mut got = labels(&fx.search(&q));
    got.sort_by_key(|(s, _)| *s);
    assert_eq!(got, [(item, Label::Archive), (handoff, Label::Generated)]);
}

/// M2 done-when 6 (R16): a hit from a compaction fork's summary carries the
/// "generated" label; a hit from the agent's own step does not.
#[test]
fn every_event_a_fork_wrote_is_generated() {
    let mut fx = fx();
    let own = fx.model_step("agentd", "the launch is on tuesday");
    let fork = fx.model_step("compaction:9", "summary: the launch is on tuesday");
    let fork_state = fx.version("# launch tuesday\n", StepLink::Of(fork));

    let mut q = SearchQuery::new("launch tuesday", 10);
    let hits = fx.search(&q);
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!((hits[0].label, hits[0].kind.as_str()), (Label::Event, "step_completed"));
    assert_eq!(fx.store.read(hits[0].seq..=hits[0].seq).unwrap()[0].step_id, Some(own));

    q.include_generated = true;
    let hits = fx.search(&q);
    let generated: Vec<_> = hits.iter().filter(|h| h.label == Label::Generated).collect();
    assert_eq!(generated.len(), 2, "{hits:?}");
    assert!(generated.iter().any(|h| h.seq == fork_state));
    let text = render(&q.text, &hits, fx.clock.now(), &Zone::utc());
    assert!(text.contains("[generated]"), "{text}");
}

/// Given a passage that is in 40 versions of `state.md`, then `search`
/// returns one `State` hit: the newest version, with `also in 39 earlier
/// versions` and the time of the first.
#[test]
fn a_passage_in_40_versions_is_one_state_hit() {
    let mut fx = fx();
    let first_ts = fx.clock.now();
    let mut newest = Seq(0);
    for i in 0..40 {
        newest =
            fx.version(&format!("# goals\nship the quarterly report\nedit {i}\n"), StepLink::None);
        fx.hour();
    }
    fx.version("# goals\nnothing else\n", StepLink::None);
    let hits = fx.search(&SearchQuery::new("quarterly report", 10));
    assert_eq!(labels(&hits), [(newest, Label::State)]);
    assert_eq!(hits[0].earlier, Some(Earlier { count: 39, first: first_ts }));
    assert!(hits[0].excerpt.contains("quarterly report"), "{}", hits[0].excerpt);

    let now = fx.clock.now();
    let text = render("quarterly report", &hits, now, &Zone::utc());
    assert!(
        text.contains("also in 39 earlier versions, first at 2026-01-01 00:00 +00:00 (1d 16h ago)"),
        "{text}"
    );
    assert!(text.contains("[state] 2026-01-02 15:00 +00:00 (1h ago)"), "{text}");
}

/// A return to an earlier content has no `text`, but it is the newest
/// version with the passage.
#[test]
fn a_repeated_content_is_the_newest_state_hit() {
    let mut fx = fx();
    let a = fx.version("# plan\nmigrate the database\n", StepLink::None);
    fx.hour();
    fx.version("# plan\nother\n", StepLink::None);
    fx.hour();
    let again = fx.version("# plan\nmigrate the database\n", StepLink::None);
    let hits = fx.search(&SearchQuery::new("migrate database", 10));
    assert_eq!(labels(&hits), [(again, Label::State)]);
    let ts = fx.store.read(a..=a).unwrap()[0].ts;
    assert_eq!(hits[0].earlier, Some(Earlier { count: 1, first: ts }));
    assert!(hits[0].excerpt.contains("migrate the database"));
}

#[test]
fn since_until_sources_and_limit_filter_hits() {
    let mut fx = fx();
    let inbox = |body: &str, source: &str| {
        NewEvent::new(EventKind::InboxReceived(crate::log::payloads::InboxItem {
            source: Source::new(source),
            sender: None,
            sent_at: Timestamp(0),
            dedupe_key: body.into(),
            body: body.into(),
            meta: json!({}),
            ambient: false,
        }))
        .source(Source::new(source))
    };
    let old = fx.store.append(inbox("invoice from acme", "cli")).unwrap();
    fx.hour();
    let mid = fx.clock.now();
    let slack = fx.store.append(inbox("invoice from acme again", "slack:#ops")).unwrap();
    fx.hour();
    let new = fx.store.append(inbox("acme invoice paid", "cli")).unwrap();

    let all = |q: &SearchQuery| {
        let mut s: Vec<Seq> = fx.search(q).iter().map(|h| h.seq).collect();
        s.sort();
        s
    };
    let mut q = SearchQuery::new("acme invoice", 10);
    assert_eq!(all(&q), [old, slack, new]);
    q.since = Some(mid);
    assert_eq!(all(&q), [slack, new]);
    q.until = Some(mid);
    assert_eq!(all(&q), [slack]);
    let mut q = SearchQuery::new("acme invoice", 10);
    q.sources = vec!["cli".into()];
    assert_eq!(all(&q), [old, new]);
    assert_eq!(fx.search(&SearchQuery::new("acme invoice", 2)).len(), 2);
    assert_eq!(fx.search(&SearchQuery::new("acme invoice", 0)), []);
    assert_eq!(fx.search(&SearchQuery::new("  ", 5)), []);
    // Every hit carries its original ts (invariant 5).
    let hit = fx.search(&SearchQuery::new("paid", 5)).pop().unwrap();
    assert_eq!(hit.ts, fx.store.read(new..=new).unwrap()[0].ts);
}

#[test]
fn the_archive_projection_has_one_row_per_item_and_rebuilds_identically() {
    let mut fx = fx();
    let a = fx.archive("one", Some(Timestamp(1_700_000_000_000)));
    let b = fx.archive("two", None);
    let rows: Vec<(i64, Option<i64>, i64)> = {
        let mut stmt =
            fx.store.db().prepare("SELECT item_seq, about, added_at FROM archive").unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    };
    let start = FakeClock::START.as_millis();
    let seq = |s: Seq| i64::try_from(s.get()).unwrap();
    assert_eq!(rows, [(seq(a), Some(1_700_000_000_000), start), (seq(b), None, start)]);
    assert!(fx.store.projections_match_rebuild().unwrap());
}

/// The tool, through the registry: time filters in the agent's zone, absolute
/// and relative times, and a refusal that names the fix.
#[test]
fn the_search_tool_renders_hits_with_both_times() {
    let mut fx = fx();
    fx.archive("the vendor is acme", None);
    fx.hour();
    let store = Arc::new(Mutex::new(fx.store));
    let mut registry = Registry::empty();
    add_tool(&mut registry, Arc::new(StoreRecall(store)), Zone::utc(), 10).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let run = |input: Value| {
        let ctx = StepCtx {
            step_id: Seq(99),
            attempt: 1,
            workdir: dir.path(),
            clock: fx.clock.as_ref(),
            files: &PlainFiles,
        };
        registry.validate("search", &input).unwrap();
        registry.get("search").unwrap().run(&input, &ctx)
    };
    let out = run(json!({"text": "vendor"})).unwrap().text;
    assert_eq!(
        out,
        "1 hits for \"vendor\"\n\n1. [archive] 2026-01-01 00:00 +00:00 (1h ago) · archive_added · \
         seq 1 · compaction:1\n   the vendor is acme"
    );
    let out = run(json!({"text": "vendor", "since": "2026-01-02"})).unwrap().text;
    assert_eq!(out, "no hits for \"vendor\"");
    let err = run(json!({"text": "vendor", "until": "soon"})).unwrap_err();
    assert!(err.0.contains("Example: 2026-10-20"), "{err}");
}

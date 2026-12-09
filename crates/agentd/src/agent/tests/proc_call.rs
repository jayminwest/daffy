//! A procedure call's loop in the procedure profile (`core/harness.md`,
//! "Profiles"): it compacts on `Threshold` only, and a call whose context
//! reaches `compaction.max_tokens` fails with the reason.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use daffy_core::children::{End, Outcome as ChildOutcome};
use daffy_core::log::EventKind;
use daffy_core::log::payloads::{CompactionReason, Usage};
use daffy_core::provider::{Provider, ProviderError, Response};
use serde_json::json;

use super::compaction::{Recorder, handoff};
use super::{Harness, calls, done, events, faux};
use crate::agent::Agent;
use crate::channels::cli::Control as _;
use crate::proc::call::{AgentCall, create, read_result};

/// The data directory of call 1 of run 1, with its call file: a
/// definition with `read` and `extra`.
fn call(h: &Harness, extra: &str) -> PathBuf {
    let definition = format!(
        "name = \"run-1/c1-1\"\nidentity = \"you count\"\nmodel = \"m\"\n\
         provider.upstream = \"x\"\ntools.enabled = [\"read\"]\n{extra}"
    );
    let c = AgentCall { run: 1, epoch: 1, n: 1, tries: 1, definition, prompt: "count".into() };
    let dir = c.dir(h.data());
    c.write(&dir).unwrap();
    dir
}

fn start(h: &Harness, dir: &Path, provider: &Arc<dyn Provider>) -> Agent {
    let prepared = create(dir, None, &h.clock(), &h.env()).unwrap_or_else(|e| panic!("{e:?}"));
    h.try_start_with(provider, |o| {
        o.data = dir.to_owned();
        o.subsession = Some(prepared.clone());
    })
    .unwrap_or_else(|e| panic!("{e:?}"))
}

/// A `read` call whose usage reports `input` tokens.
fn big(input: u64) -> Result<Response, ProviderError> {
    let mut r = calls(&[("t1", "read", json!({"path": "f.txt"}))]);
    if let Ok(r) = r.as_mut() {
        r.usage = Usage { input_tokens: input, ..Usage::default() };
    }
    r
}

/// The compaction reasons after the log's `Init`.
fn reasons(agent: &Agent) -> Vec<CompactionReason> {
    events(agent)
        .into_iter()
        .filter_map(|e| match e.kind {
            EventKind::CompactionStarted(s) if s.reason != CompactionReason::Init => Some(s.reason),
            _ => None,
        })
        .collect()
}

fn result(dir: &Path) -> ChildOutcome {
    read_result(dir).unwrap_or_else(|e| panic!("{e}"))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_at_the_threshold_compacts_and_runs_to_its_end() {
    let h = Harness::bare();
    let dir = call(&h, "[compaction]\ncompact_at = 4000\nkeep_tokens = 500\n");
    let rec = Recorder::new(vec![big(5_000), handoff("<handoff>count on</handoff>"), done()]);
    let p: Arc<dyn Provider> = rec.clone();
    let mut agent = start(&h, &dir, &p);
    agent.run().await.unwrap();
    assert_eq!(reasons(&agent), [CompactionReason::Threshold]);
    assert!(matches!(result(&dir).end, End::Done { .. }), "{:?}", result(&dir));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_at_max_tokens_fails_and_does_not_compact() {
    let h = Harness::bare();
    let extra = "[compaction]\ncompact_at = 3600\nkeep_tokens = 1\nmax_tokens = 4000\n";
    let dir = call(&h, extra);
    let mut agent = start(&h, &dir, &faux(vec![big(5_000)]));
    agent.run().await.unwrap();
    assert_eq!(reasons(&agent), [], "a fork at max_tokens would have no room");
    let End::Failed { reason, .. } = result(&dir).end else { panic!("{:?}", result(&dir)) };
    assert!(reason.contains("at compaction.max_tokens (4000)"), "{reason}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_ignores_a_compaction_the_operator_asks_for() {
    let h = Harness::bare();
    let dir = call(&h, "");
    let mut agent = start(&h, &dir, &faux(vec![done()]));
    agent.shared().compact(false, "").unwrap();
    agent.run().await.unwrap();
    assert_eq!(reasons(&agent), []);
    assert!(matches!(result(&dir).end, End::Done { .. }));
}

#[test]
fn a_call_with_fleetd_sends_its_model_requests_to_fleetd() {
    // A run VM has no provider key: whatever base_url the definition has,
    // the call's is fleetd's /v1, and one with no --fleetd keeps its own.
    let h = Harness::new("");
    let dir = call(&h, "provider.base_url = \"https://openrouter.ai/api/v1\"\n");
    let p = create(&dir, Some("https://fleetd.example/"), &h.clock(), &h.env()).unwrap();
    assert_eq!(p.loaded.def.provider.base_url, "https://fleetd.example/v1");
    let h = Harness::new("");
    let dir = call(&h, "provider.base_url = \"https://openrouter.ai/api/v1\"\n");
    let p = create(&dir, None, &h.clock(), &h.env()).unwrap();
    assert_eq!(p.loaded.def.provider.base_url, "https://openrouter.ai/api/v1");
}

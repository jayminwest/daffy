//! Replication through the core (`agentd/replication.md`, "Tests"): an
//! agent's `Store`, a `Replica`, and the pushes between them, with no HTTP.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tempfile::TempDir;

use super::*;
use crate::log::payloads::{
    CompactionCompleted, EffectPolicy, InboxItem, ModelId, Outcome, OutputBody, Prefix,
    StepCompleted, StepKind, StepOutput, StepStarted, ToolCall, ToolOutput,
};
use crate::log::{EventKind, NewEvent, Source, StepLink, Store};
use crate::units::Size;
use crate::{Clock, FakeClock, Seq};

struct Fx {
    dir: TempDir,
    clock: Arc<FakeClock>,
    agent: Store,
    replica: Replica,
}

fn fx() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::default());
    let agent = Store::create(&dir.path().join("agent.db"), "pm", clock.clone()).unwrap();
    let replica = Replica::create(&dir.path().join("pm.db"), 1, clock.clone()).unwrap();
    Fx { dir, clock, agent, replica }
}

fn item(body: &str) -> NewEvent {
    NewEvent::new(EventKind::InboxReceived(InboxItem {
        source: Source::new("cli"),
        sender: None,
        sent_at: FakeClock::START,
        dedupe_key: format!("k-{body}"),
        body: body.into(),
        meta: json!({}),
        ambient: false,
    }))
    .source(Source::new("cli"))
}

fn compaction(head: Seq) -> NewEvent {
    NewEvent::new(EventKind::CompactionCompleted(CompactionCompleted {
        started: head,
        new_head: head,
        prefix: Prefix {
            definition: "v1".into(),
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
        state_version: head,
        handoff: "h".into(),
        fork_steps: 0,
        tokens: None,
    }))
}

/// Pushes until the replica has every row; returns the requests sent.
fn sync(agent: &Store, replica: &mut Replica, max_bytes: u64) -> Vec<Push> {
    let state = replica.row().unwrap().state();
    let mut after = check_start(agent, &state).unwrap().unwrap();
    let mut sent = Vec::new();
    loop {
        let push = batch(agent, &after, max_bytes).unwrap();
        let done = push.events.is_empty();
        let ok = replica.accept("pm", &push).unwrap();
        after = After { seq: ok.replicated_seq, hash: ok.last_hash };
        sent.push(push);
        if done {
            return sent;
        }
    }
}

fn rows(store: &Store) -> Vec<crate::log::Row> {
    store.rows(Seq(0), u64::MAX).unwrap()
}

fn refused<T: std::fmt::Debug>(r: Result<T, AcceptError>) -> Reject {
    match r {
        Err(AcceptError::Refused(r)) => r.error,
        other => panic!("want a refusal, got {other:?}"),
    }
}

fn path(fx: &Fx, name: &str) -> PathBuf {
    fx.dir.path().join(name)
}

#[test]
fn a_hundred_events_replicate_row_for_row_with_equal_projections() {
    let mut f = fx();
    for i in 0..100 {
        f.agent.append(item(&format!("item {i}"))).unwrap();
    }
    let sent = sync(&f.agent, &mut f.replica, 2_000);
    assert!(sent.len() > 2, "batch_bytes splits the log: {} pushes", sent.len());
    assert_eq!(rows(f.replica.store()), rows(&f.agent));
    assert!(f.replica.store().projections_match_rebuild().unwrap());
    let row = f.replica.row().unwrap();
    assert_eq!((row.replicated_seq, row.agent_seq), (Seq(100), Seq(100)));
    assert_eq!(row.last_hash, f.agent.row(Seq(100)).unwrap().unwrap().hash());
    assert_eq!(f.replica.store().search("item 42", 5).unwrap().len(), 1);
    assert_eq!(f.replica.store().agent().unwrap().name, "pm");
}

#[test]
fn a_resend_stores_each_event_once_and_a_heartbeat_only_touches_contact() {
    let mut f = fx();
    for i in 0..5 {
        f.agent.append(item(&i.to_string())).unwrap();
    }
    let push = batch(&f.agent, &After::start(), u64::MAX).unwrap();
    f.replica.accept("pm", &push).unwrap();
    // The answer was lost: the same request again.
    let again = f.replica.accept("pm", &push).unwrap();
    assert_eq!(again.replicated_seq, Seq(5));
    f.agent.append(item("5")).unwrap();
    // A resend from the start with one new event.
    let more = f.replica.accept("pm", &batch(&f.agent, &After::start(), u64::MAX).unwrap());
    assert_eq!(more.unwrap().replicated_seq, Seq(6));
    assert_eq!(rows(f.replica.store()), rows(&f.agent));

    f.clock.advance(Duration::from_secs(30));
    let after = After { seq: Seq(6), hash: f.replica.row().unwrap().last_hash };
    let beat = Push { agent_seq: Seq(9), ..batch(&f.agent, &after, u64::MAX).unwrap() };
    assert_eq!(beat.events, []);
    f.replica.accept("pm", &beat).unwrap();
    let row = f.replica.row().unwrap();
    assert_eq!((row.replicated_seq, row.agent_seq), (Seq(6), Seq(9)));
    assert_eq!(row.last_contact, f.clock.now());
}

#[test]
fn a_copy_on_another_vm_is_wrong_agent_and_changes_nothing() {
    let mut f = fx();
    f.agent.append(item("a")).unwrap();
    sync(&f.agent, &mut f.replica, u64::MAX);
    let before = f.replica.row().unwrap();
    f.agent.append(item("b")).unwrap();
    let after = After { seq: Seq(1), hash: before.last_hash.clone() };
    let push = batch(&f.agent, &after, u64::MAX).unwrap();
    // VM `b` runs a copy of pm's DB and calls with its own name.
    assert_eq!(refused(f.replica.accept("b", &push)), Reject::WrongAgent);
    // A log named `b` on pm's replica too.
    let named_b = Push { agent: PushAgent { name: "b".into(), ..push.agent.clone() }, ..push };
    assert_eq!(refused(f.replica.accept("b", &named_b)), Reject::WrongAgent);
    assert_eq!(f.replica.row().unwrap(), before);
}

#[test]
fn a_new_replica_is_made_only_for_a_push_it_would_accept() {
    let mut f = fx();
    f.agent.append(item("a")).unwrap();
    let push = batch(&f.agent, &After::start(), u64::MAX).unwrap();
    Replica::check_new("pm", &push).unwrap();
    // A copy of pm's DB on VM `b`, which is an agent too.
    assert_eq!(refused(Replica::check_new("b", &push)), Reject::WrongAgent);
    let ahead = After { seq: Seq(1), hash: f.agent.row(Seq(1)).unwrap().unwrap().hash() };
    let late = Push { after: ahead, ..push.clone() };
    assert_eq!(refused(Replica::check_new("pm", &late)), Reject::Behind);
    let wrong = Push { after: After { seq: Seq(0), hash: crate::Hash::of(b"x") }, ..push };
    assert_eq!(refused(Replica::check_new("pm", &wrong)), Reject::Diverged);
}

#[test]
fn after_a_restore_the_old_epoch_is_refused_and_the_file_has_the_new_one() {
    let mut f = fx();
    for i in 0..3 {
        f.agent.append(item(&i.to_string())).unwrap();
    }
    sync(&f.agent, &mut f.replica, u64::MAX);
    assert!(!f.replica.restore_pending().unwrap());
    let restore = f.replica.restore().unwrap();
    assert_eq!((restore.epoch, restore.replicated_seq), (2, Seq(3)));
    assert_eq!(restore.ts, Some(FakeClock::START));
    assert!(f.replica.restore_pending().unwrap());

    // The old disk keeps writing with epoch 1.
    f.agent.append(item("lost")).unwrap();
    let before = rows(f.replica.store());
    let after = After { seq: Seq(3), hash: f.replica.row().unwrap().last_hash };
    let push = batch(&f.agent, &after, u64::MAX).unwrap();
    assert_eq!(refused(f.replica.accept("pm", &push)), Reject::StaleEpoch);
    assert_eq!(rows(f.replica.store()), before);
    // And at its next start it sees the higher epoch.
    let why = check_start(&f.agent, &f.replica.row().unwrap().state()).unwrap().unwrap_err();
    assert!(why.starts_with("stale_epoch"), "{why}");

    let file = path(&f, "restored.db");
    f.replica.restore_file(&file).unwrap();
    let mut restored = Store::open(&file, f.clock.clone()).unwrap();
    restored.check_integrity().unwrap();
    restored.migrate().unwrap();
    assert_eq!(restored.agent().unwrap().epoch, 2);
    assert_eq!(rows(&restored), before);
    let r = restored.restored().unwrap().unwrap();
    assert_eq!((r.epoch, r.replicated_seq, r.agent_seq), (2, Seq(3), Seq(3)));
    // The restored agent pushes with epoch 2; the download closes.
    let state = f.replica.row().unwrap().state();
    let after = check_start(&restored, &state).unwrap().unwrap();
    f.replica.accept("pm", &batch(&restored, &after, u64::MAX).unwrap()).unwrap();
    assert!(!f.replica.restore_pending().unwrap());
    // After its first event the restore is old news.
    restored.append(item("new")).unwrap();
    assert_eq!(restored.restored().unwrap(), None);
}

#[test]
fn a_restore_of_an_agent_that_never_pushed_is_invalid() {
    let mut f = fx();
    assert!(matches!(f.replica.restore(), Err(AcceptError::Invalid(_))));
}

#[test]
fn a_push_past_the_replica_is_behind_and_another_row_is_diverged() {
    let mut f = fx();
    for i in 0..4 {
        f.agent.append(item(&i.to_string())).unwrap();
    }
    let all = batch(&f.agent, &After::start(), u64::MAX).unwrap();
    let first = Push { events: all.events[..2].to_vec(), ..all.clone() };
    f.replica.accept("pm", &first).unwrap();
    let ahead = After { seq: Seq(3), hash: f.agent.row(Seq(3)).unwrap().unwrap().hash() };
    let push = batch(&f.agent, &ahead, u64::MAX).unwrap();
    assert_eq!(refused(f.replica.accept("pm", &push)), Reject::Behind);

    // A clone with the same name wrote other rows.
    let clone_dir = tempfile::tempdir().unwrap();
    let mut clone = Store::create(&clone_dir.path().join("a.db"), "pm", f.clock.clone()).unwrap();
    clone.append(item("0")).unwrap();
    clone.append(item("other")).unwrap();
    clone.append(item("x")).unwrap();
    let state = f.replica.row().unwrap().state();
    let why = check_start(&clone, &state).unwrap().unwrap_err();
    assert!(why.starts_with("diverged"), "{why}");
    // Its resend from the start overlaps with another row 2.
    let resend = batch(&clone, &After::start(), u64::MAX).unwrap();
    let Err(AcceptError::Refused(r)) = f.replica.accept("pm", &resend) else { panic!("refused") };
    assert_eq!(r.error, Reject::Diverged);
    // No purge explains it: the clone stops.
    assert_eq!(resume(&clone, &resend.after, &r).unwrap(), None);
    // And a cursor with a wrong hash.
    let wrong = After { seq: Seq(2), hash: crate::Hash::of(b"x") };
    let push = batch(&f.agent, &wrong, u64::MAX).unwrap();
    assert_eq!(refused(f.replica.accept("pm", &push)), Reject::Diverged);
    // A log that ends before the replica's seq.
    let short_dir = tempfile::tempdir().unwrap();
    let short = Store::create(&short_dir.path().join("s.db"), "pm", f.clock.clone()).unwrap();
    assert!(check_start(&short, &state).unwrap().unwrap_err().starts_with("diverged"));
}

#[test]
fn a_gap_in_seqs_or_a_bad_blob_is_invalid() {
    let mut f = fx();
    for i in 0..3 {
        f.agent.append(item(&i.to_string())).unwrap();
    }
    let all = batch(&f.agent, &After::start(), u64::MAX).unwrap();
    let gap = Push { events: vec![all.events[0].clone(), all.events[2].clone()], ..all.clone() };
    assert!(matches!(f.replica.accept("pm", &gap), Err(AcceptError::Invalid(_))));
    let blob = WireBlob { hash: crate::Hash::of(b"a"), size: 1, bytes_b64: "Yg==".into() };
    let bad = Push { blobs: vec![blob], ..all };
    assert!(matches!(f.replica.accept("pm", &bad), Err(AcceptError::Invalid(_))));
    assert_eq!(f.replica.row().unwrap().replicated_seq, Seq(0));
}

/// A tool step whose output is a blob.
fn blob_step(store: &mut Store, text: &str) -> crate::Hash {
    let step = store
        .append(
            NewEvent::new(EventKind::StepStarted(StepStarted {
                kind: StepKind::Tool {
                    name: "read".into(),
                    call: ToolCall { model_step: Seq(1), tool_use_id: "t".into() },
                },
                input: json!({}),
                policy: EffectPolicy::Rerun,
                attempt: 1,
            }))
            .step(StepLink::This),
        )
        .unwrap();
    store
        .transaction(|tx| {
            let body = tx.output_body(text.to_owned(), Size(16))?;
            let OutputBody::Blob { blob, .. } = &body else { panic!("want a blob") };
            let blob = blob.clone();
            tx.append(
                NewEvent::new(EventKind::StepCompleted(StepCompleted {
                    outcome: Outcome::Ok,
                    output: StepOutput::Tool(ToolOutput {
                        body,
                        is_error: false,
                        view: None,
                        blocked_by: None,
                    }),
                    duration_ms: 1,
                    verified: false,
                }))
                .step(StepLink::Of(step)),
            )?;
            Ok(blob)
        })
        .unwrap()
}

#[test]
fn an_event_with_a_blob_brings_the_blob() {
    let mut f = fx();
    let hash = blob_step(&mut f.agent, &"long output ".repeat(20));
    let sent = sync(&f.agent, &mut f.replica, u64::MAX);
    assert_eq!(sent[0].blobs.len(), 1);
    let bytes = f.replica.store().get_blob(&hash).unwrap().unwrap();
    assert_eq!(bytes, f.agent.get_blob(&hash).unwrap().unwrap());
    f.replica.store().check_integrity().unwrap();
}

/// daffy-2445: a purge rewrites no blob, so the replica deletes a blob as
/// the agent did, when a compaction moves the head past its event.
#[test]
fn a_compaction_past_a_blob_deletes_it_on_the_replica_too() {
    let mut f = fx();
    let hash = blob_step(&mut f.agent, &"sk-in-a-blob ".repeat(20));
    sync(&f.agent, &mut f.replica, u64::MAX);
    assert!(f.replica.store().get_blob(&hash).unwrap().is_some());
    let head = f.agent.last_seq().unwrap().next();
    f.agent
        .transaction(|tx| {
            tx.append(compaction(head))?;
            tx.gc_blobs(head)
        })
        .unwrap();
    assert_eq!(f.agent.get_blob(&hash).unwrap(), None);
    sync(&f.agent, &mut f.replica, u64::MAX);
    assert_eq!(f.replica.store().get_blob(&hash).unwrap(), None);
    f.replica.store().check_integrity().unwrap();
}

#[test]
fn a_purge_reaches_the_replica_and_no_request_holds_the_secret() {
    let mut f = fx();
    f.agent.append(item("the key is hunter2-secret, keep it")).unwrap();
    f.agent.append(item("unrelated")).unwrap();
    sync(&f.agent, &mut f.replica, u64::MAX);
    let head = f.agent.last_seq().unwrap().next();
    f.agent.append(compaction(head)).unwrap();

    let purged = f.agent.purge("hunter2-secret", "leaked key").unwrap().unwrap();
    let sent = sync(&f.agent, &mut f.replica, u64::MAX);
    let wire = serde_json::to_string(&sent).unwrap();
    assert!(!wire.contains("hunter2"), "{wire}");
    for store in [&f.agent, f.replica.store()] {
        assert!(rows(store).iter().all(|r| !r.payload.contains("hunter2")));
        assert_eq!(store.search("hunter2", 10).unwrap(), []);
    }
    assert_eq!(rows(f.replica.store()), rows(&f.agent));
    assert!(f.replica.store().projections_match_rebuild().unwrap());
    assert!(f.agent.projections_match_rebuild().unwrap());
    let rewrites: Vec<Seq> = sent.iter().flat_map(|p| p.rewrites.iter().map(|r| r.seq)).collect();
    assert_eq!(rewrites, [Seq(1)]);
    assert!(sent.iter().any(|p| p.events.iter().any(|e| e.seq == purged)));
}

#[test]
fn a_purge_of_nothing_writes_nothing() {
    let mut f = fx();
    f.agent.append(item("plain")).unwrap();
    assert_eq!(f.agent.purge("absent", "r").unwrap(), None);
    assert_eq!(f.agent.purge("", "r").unwrap(), None);
    // Before the first compaction there is no event before the head.
    assert_eq!(f.agent.purge("plain", "r").unwrap(), None);
    // An event at or after the head keeps its text.
    f.agent.append(compaction(Seq(2))).unwrap();
    f.agent.append(item("tail plain")).unwrap();
    let purged = f.agent.purge("plain", "r").unwrap().unwrap();
    let held: Vec<Seq> =
        rows(&f.agent).into_iter().filter(|r| r.payload.contains("plain")).map(|r| r.seq).collect();
    assert_eq!(held, [Seq(3)]);
    let EventKind::EventsPurged(p) = &f.agent.read(purged..=purged).unwrap()[0].kind else {
        panic!("want events_purged")
    };
    assert_eq!((p.seqs.as_slice(), p.reason.as_str()), ([Seq(1)].as_slice(), "r"));
}

#[test]
fn rewrites_must_match_events_purged() {
    let mut f = fx();
    f.agent.append(item("secret")).unwrap();
    let head = f.agent.last_seq().unwrap().next();
    f.agent.append(compaction(head)).unwrap();
    f.agent.purge("secret", "r").unwrap().unwrap();
    let push = batch(&f.agent, &After::start(), u64::MAX).unwrap();
    assert_eq!(push.rewrites.len(), 1);
    let none = Push { rewrites: Vec::new(), ..push.clone() };
    assert!(matches!(f.replica.accept("pm", &none), Err(AcceptError::Invalid(_))));
    let extra = Rewrite { seq: Seq(2), payload: push.events[1].payload.clone() };
    let more = Push { rewrites: [push.rewrites.clone(), vec![extra]].concat(), ..push };
    assert!(matches!(f.replica.accept("pm", &more), Err(AcceptError::Invalid(_))));
}

#[test]
fn a_local_purge_not_yet_sent_is_not_a_divergence_at_start() {
    let mut f = fx();
    f.agent.append(item("secret")).unwrap();
    sync(&f.agent, &mut f.replica, u64::MAX);
    // Replicated up to seq 1; then (offline) a compaction and a purge of 1.
    f.agent.append(item("x")).unwrap();
    let head = Seq(3);
    f.agent.append(compaction(head)).unwrap();
    f.agent.purge("secret", "r").unwrap().unwrap();
    let state = f.replica.row().unwrap().state();
    let after = check_start(&f.agent, &state).unwrap().unwrap();
    assert_eq!(after.seq, Seq(1));
    sync(&f.agent, &mut f.replica, u64::MAX);
    assert_eq!(rows(f.replica.store()), rows(&f.agent));
}

#[test]
fn a_resend_that_races_a_purge_resumes_at_the_replicas_row() {
    let mut f = fx();
    f.agent.append(item("secret")).unwrap();
    f.agent.append(item("x")).unwrap();
    f.agent.append(compaction(Seq(3))).unwrap();
    // fleetd stores seqs 1-3, and its answer is lost.
    let first = batch(&f.agent, &After::start(), u64::MAX).unwrap();
    f.replica.accept("pm", &first).unwrap();
    // A purge of seq 1 before the resend; one row per request, so the
    // resend does not hold the `events_purged`.
    let purged = f.agent.purge("secret", "r").unwrap().unwrap();
    let resend = batch(&f.agent, &After::start(), 1).unwrap();
    assert_eq!((resend.events.len(), resend.rewrites.len()), (1, 0));
    let Err(AcceptError::Refused(r)) = f.replica.accept("pm", &resend) else { panic!("refused") };
    assert_eq!(r.error, Reject::Diverged);
    let after = resume(&f.agent, &resend.after, &r).unwrap().unwrap();
    assert_eq!(after, After { seq: Seq(3), hash: f.replica.row().unwrap().last_hash });
    let next = batch(&f.agent, &after, u64::MAX).unwrap();
    assert_eq!(next.events.first().map(|e| e.seq), Some(purged));
    f.replica.accept("pm", &next).unwrap();
    assert_eq!(rows(f.replica.store()), rows(&f.agent));
    assert_eq!(f.replica.store().search("secret", 5).unwrap(), []);
    // A refusal of a push from the replica's own row is final.
    let r = Refusal { replicated_seq: Seq(4), ..*r };
    assert_eq!(
        resume(&f.agent, &After { seq: Seq(4), hash: r.last_hash.clone() }, &r).unwrap(),
        None
    );
}

#[test]
fn an_unknown_replica_state_lets_the_first_push_start() {
    let f = fx();
    let state =
        State { epoch: None, replicated_seq: Seq(0), last_hash: crate::log::Row::none_hash() };
    assert_eq!(check_start(&f.agent, &state).unwrap().unwrap(), After::start());
}

#[test]
fn the_row_hash_is_of_the_canonical_array() {
    let row = crate::log::Row {
        seq: Seq(1),
        ts: crate::Timestamp(2),
        kind: "k".into(),
        v: 1,
        source: "agentd".into(),
        step_id: None,
        payload: "{\"a\":1}".into(),
    };
    let want = crate::Hash::of(br#"[1,2,"k",1,"agentd",null,"{\"a\":1}"]"#);
    assert_eq!(row.hash(), want);
}

/// "Replica file corrupt": a file that is not SQLite does not open, and
/// the error is the one `replica_corrupt` names.
#[test]
fn a_garbage_replica_file_is_corrupt() {
    let fx = fx();
    let file = path(&fx, "garbage");
    std::fs::write(&file, vec![0x5a; 8192]).unwrap();
    let e = Replica::open(&file, fx.clock.clone()).err().unwrap();
    assert!(is_corrupt(&e), "{e:?}");
    let text = corrupt_text("pm", &e);
    assert!(text.contains("daffy replica rebuild pm"), "{text}");
    assert!(!is_corrupt(&LogError::Storage { detail: "x".into() }));
}

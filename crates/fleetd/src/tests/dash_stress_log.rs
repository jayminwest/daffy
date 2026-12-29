//! pm's log in the stress fixture (`dash_stress`, `fleetd/dashboard-design.md`,
//! "Stress fixture"): the 10 KB step input and the 18 KB blob, 300 inbox
//! items to 4 KB (the newest a procedure's notice with a result of
//! [`RESULT`] bytes of JSON on one line), the compactions, the last
//! envelope, 60 children, and reads of [`VIEWED`] files of the workdir, so
//! Context folds "Files in view" (more than ten). And [`init`], the start
//! of a child's and an agent call's log.

use std::path::Path;

use daffy_core::children::ChildContext;
use daffy_core::fleet::procedures::notify;
use daffy_core::log::payloads::{
    ChangeCause, CompactionCompleted, CompactionReason, CompactionStarted, CompactionTokens,
    DefinitionLoaded, EffectPolicy, FileHash, InboxDelivered, InboxItem, ModelId, Outcome,
    OutputBody, Prefix, StateChanged, StepCompleted, StepKind, StepOutput, StepStarted,
    SubsessionStarted, TimerSet, ToolCall, ToolOutput,
};
use daffy_core::log::{EventKind, NewEvent, Source, StepLink};
use daffy_core::tools::{FileView, GitInfo};
use daffy_core::{Clock, Hash, Seq, Timestamp};
use serde_json::{Value, json};

use super::dash_stress::{MODEL, TOOLS, definition, markdown, prose};
use super::dash_stress_charts::{self as charts, Item};
use super::dash_stress_procs::NAME;
use super::dashboard_reads::World;

/// The files pm has read: more than the ten "Files in view" lists.
pub(super) const VIEWED: usize = 14;
/// The bytes of the procedure notice's result: JSON on one line.
pub(super) const RESULT: usize = 6000;

/// A tool step's input of 10 KB: a string of 6 KB with line breaks and a
/// string that is a JSON array of 15 objects.
pub(super) fn big_input() -> Value {
    let script: Vec<String> = (1..=60).map(|i| prose(&format!("// step {i}:"), 98)).collect();
    let rows: Vec<Value> = (1..=15)
        .map(|i| json!({"id": i, "name": format!("lane-{i}"), "status": "merged", "notes": prose("", 220)}))
        .collect();
    json!({
        "code": script.join("\n"),
        "args": serde_json::to_string(&rows).unwrap(),
        "timeout": "60s",
    })
}

/// 18 KB of JSON on one line.
pub(super) fn blob_text() -> String {
    let rows: Vec<Value> = (0..120)
        .map(|i| json!({"seq": i, "kind": "step_completed", "detail": prose("", 100)}))
        .collect();
    serde_json::to_string(&json!({"events": rows})).unwrap()
}

/// pm's prefix: 15 tools, each with a description to 600 characters.
fn prefix() -> Prefix {
    let tools: Vec<Value> = TOOLS
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let about = prose(&format!("{t}:"), 120 + i * 34);
            json!({"name": t, "description": about, "input_schema": {"type": "object"}})
        })
        .collect();
    Prefix {
        definition: "v166".into(),
        model: ModelId(MODEL.into()),
        upstream: Some("anthropic".into()),
        thinking: None,
        cache_ttl: "1h".into(),
        reasoning: None,
        identity: prose("You are pm.", 9000),
        tools: serde_json::to_string(&tools).unwrap(),
        system: None,
        plugin: None,
    }
}

pub(super) fn tool_started(name: &str, input: Value) -> NewEvent {
    let call = ToolCall { model_step: Seq(1), tool_use_id: format!("tu-{name}") };
    let started = StepStarted {
        kind: StepKind::Tool { name: name.into(), call },
        input,
        policy: EffectPolicy::Rerun,
        attempt: 1,
    };
    NewEvent::new(EventKind::StepStarted(started)).step(StepLink::This)
}

pub(super) fn completed(step: u64, body: OutputBody) -> NewEvent {
    viewed(step, body, None)
}

/// A tool step's completion with the view of the file it read.
fn viewed(step: u64, body: OutputBody, view: Option<FileView>) -> NewEvent {
    let output = StepOutput::Tool(ToolOutput { body, is_error: false, view, blocked_by: None });
    let done = StepCompleted { outcome: Outcome::Ok, output, duration_ms: 1200, verified: false };
    NewEvent::new(EventKind::StepCompleted(done)).step(StepLink::Of(Seq(step)))
}

/// One of 300 inbox items, received `at`: 8 sources, addresses of 40
/// characters, bodies to 4 KB.
fn inbox(i: usize, at: Timestamp) -> NewEvent {
    let sources = [
        "system",
        "cli",
        "tool",
        "timer",
        "slack:C0123456/1742.10",
        "dashboard",
        "subsession:1001",
        "subagent:reviewer",
    ];
    let source = Source::new(sources[i % sources.len()]);
    NewEvent::new(EventKind::InboxReceived(InboxItem {
        source: source.clone(),
        sender: Some(format!("{i:0>3}-a-long-sender-address-of@example.com")),
        sent_at: at,
        dedupe_key: format!("item-{i}"),
        body: body(i),
        meta: json!({}),
        ambient: false,
    }))
    .source(source)
}

/// The body of inbox item `i`: markdown, and in every third a thread
/// address and a URL that break nowhere, as the live pm's (daffy-c42f66).
fn body(i: usize) -> String {
    let text = markdown(i, 120 + (i * 37) % 3980);
    if !i.is_multiple_of(3) {
        return text;
    }
    format!(
        "Reply in slack:C0EXAMPLE01/1796791710.768749 about \
         https://github.com/example/daffy/pull/{i}/files#diff-a1b2c3d4\n{text}"
    )
}

/// A threshold compaction of pm started at `started`. Each keeps head 3,
/// so the tail (with the blob) and the Context page stay as long.
fn compacted(started: Seq) -> CompactionCompleted {
    CompactionCompleted {
        started,
        new_head: Seq(3),
        prefix: prefix(),
        state_version: Seq(2),
        handoff: prose("next:", 1200),
        fork_steps: 3,
        tokens: Some(CompactionTokens { before: 271_200, after: 18_700 }),
    }
}

/// `agentd init`'s events from seq `first`, as each child's and agent
/// call's log starts: an empty `state.md` and the Init compaction with no
/// handoff, so their Context pages show the Request table with its short
/// parts (`(state.md is empty)`, the empty handoff's note; daffy-2bacd4).
pub(super) fn init(first: u64) -> [NewEvent; 3] {
    let state = StateChanged {
        hash: Hash::of(b""),
        text: Some(String::new()),
        cause: ChangeCause::External,
    };
    let started = CompactionStarted {
        reason: CompactionReason::Init,
        old_head: Seq(0),
        model: ModelId(MODEL.into()),
    };
    let done = CompactionCompleted {
        started: Seq(first + 1),
        new_head: Seq(first + 1),
        prefix: prefix(),
        state_version: Seq(first),
        handoff: String::new(),
        fork_steps: 0,
        tokens: None,
    };
    [
        NewEvent::new(EventKind::StateChanged(state)),
        NewEvent::new(EventKind::CompactionStarted(started)),
        NewEvent::new(EventKind::CompactionCompleted(done)),
    ]
}

/// pm's log, each event with its time. Seq 5 is the step with the 10 KB
/// input, seq 6 its completion with the 18 KB blob (the pages of
/// `audit-pages.txt` name them), all six on the first day of the chart
/// range; then the inbox items (the newest a procedure's notice) and model
/// steps of the range (`dash_stress_charts`); the rest now, with the
/// reads of [`VIEWED`] files.
/// Newest in the tail, from `step`: a first line of 59 characters beside
/// block names to 28, as the live tail's 53 beside five-digit seqs
/// (daffy-c42f66).
fn newest_steps(step: u64) -> [NewEvent; 4] {
    let task = json!({"task": prose("review lane h:", 300), "context": "fork"});
    let script = prose("const r = await execute('github.read', {});", 400);
    let result =
        format!("test result: ok. 412 passed; 0 failed; 3 ignored; in 8.31s\n{}", prose("", 400));
    [
        tool_started("spawn_subsession", task),
        completed(step, OutputBody::Text { text: "started subsession 1061".into() }),
        tool_started("codemode", json!({ "script": script })),
        completed(step + 2, OutputBody::Text { text: result }),
    ]
}

pub(super) fn pm_events(w: &World, work: &str) -> Vec<(Timestamp, NewEvent)> {
    let now = w.clock.now();
    let state = markdown(0, 6000);
    let text = format!("version = 166\n{}", definition(work, 166));
    let changed = StateChanged {
        hash: Hash::of(state.as_bytes()),
        text: Some(state),
        cause: ChangeCause::Step,
    };
    let started = CompactionStarted {
        reason: CompactionReason::Threshold,
        old_head: Seq(1),
        model: ModelId(MODEL.into()),
    };
    let first = vec![
        NewEvent::new(EventKind::DefinitionLoaded(DefinitionLoaded {
            version: "v166".into(),
            text,
        })),
        NewEvent::new(EventKind::StateChanged(changed)),
        NewEvent::new(EventKind::CompactionStarted(started)),
        NewEvent::new(EventKind::CompactionCompleted(compacted(Seq(3)))),
        tool_started("codemode", big_input()),
        // The blob's body: [`replica`] stores the text and refers to it.
        completed(5, OutputBody::Text { text: blob_text() }),
    ];
    let start = now.as_millis() - charts::DAYS * charts::DAY_MS;
    let mut events: Vec<(Timestamp, NewEvent)> =
        first.into_iter().zip(0..).map(|(e, i)| (Timestamp(start + i * 60_000), e)).collect();
    let arrivals = charts::inbox_times(now.as_millis());
    let newest = arrivals.len() - 1;
    let item = |(i, t): (usize, Timestamp)| {
        let e = if i == newest { notice(t) } else { inbox(i, t) };
        (t, Item::Event(Box::new(e)))
    };
    let mut range: Vec<_> = arrivals.into_iter().enumerate().map(item).collect();
    let steps = charts::model_steps(now.as_millis()).into_iter();
    range.extend(steps.map(|(t, m)| (t, Item::Model(m))));
    range.extend(charts::pm_harness(now.as_millis()));
    range.extend(
        charts::compactions(now.as_millis()).into_iter().map(|t| (t, Item::Compaction(compacted))),
    );
    events.extend(charts::timeline(events.len() as u64 + 1, range));
    let received: Vec<Seq> = events
        .iter()
        .zip(1..)
        .filter_map(|((_, e), seq)| {
            matches!(e.kind, EventKind::InboxReceived(_)).then_some(Seq(seq))
        })
        .take(100)
        .collect();
    let envelope = format!(
        "<envelope now=\"2026-12-04 10:00 +00:00 (Fri)\">\n{}\n</envelope>",
        markdown(1, 4000)
    );
    let delivered =
        InboxDelivered { items: received, now: w.clock.now(), more: 200, text: envelope };
    let mut tail = vec![NewEvent::new(EventKind::InboxDelivered(delivered))];
    // Log lines with details to 400 characters.
    let fire_at = Timestamp(w.clock.now().as_millis() + 3_600_000);
    let timer = TimerSet { fire_at, repeat: Some("1d".into()), reason: prose("re-check:", 400) };
    tail.push(NewEvent::new(EventKind::TimerSet(timer)).step(StepLink::This));
    let first = (events.len() + tail.len()) as u64 + 1;
    tail.extend(reads(first, Path::new(work)));
    tail.extend(newest_steps((events.len() + tail.len()) as u64 + 1));
    for id in 1001..=1060 {
        tail.push(NewEvent::new(EventKind::SubsessionStarted(SubsessionStarted {
            step_id: Seq(id),
            context: if id % 2 == 0 { ChildContext::Fork } else { ChildContext::Fresh },
            model: ModelId("anthropic/claude-haiku-4.5".into()),
            tools: TOOLS[..6].iter().map(|t| (*t).into()).collect(),
            worktree: Some(format!("/home/agent/work/.daffy/worktrees/sub-{id}")),
            unit: format!("daffy-sub-{id}"),
        })));
    }
    events.extend(tail.into_iter().map(|e| (now, e)));
    events
}

/// pm's `read` steps of [`files_in_view`], the first at seq `first`.
fn reads(first: u64, work: &Path) -> Vec<NewEvent> {
    let mut out = Vec::new();
    for (i, view) in files_in_view(work).into_iter().enumerate() {
        let read = first + out.len() as u64;
        let path = view.path.to_string_lossy().into_owned();
        out.push(tool_started("read", json!({ "path": path })));
        let text = prose(&format!("{path}:"), 200 + i * 40);
        out.push(viewed(read, OutputBody::Text { text }, Some(view)));
    }
    out
}

/// The [`VIEWED`] files pm read, written under `work` at paths to 100
/// characters; every fourth changed since (its view `stale`).
fn files_in_view(work: &Path) -> Vec<FileView> {
    let dirs = ["crates/fleetd/src/features/dashboard/ui/chart", "spec/fleetd", "xtask/src/audit"];
    (0..VIEWED)
        .map(|i| {
            let name = format!("{}_{i}.rs", prose("page", 8 + (i * 11) % 40).replace(' ', "_"));
            let path = work.join(dirs[i % dirs.len()]).join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let bytes = prose(&format!("// file {i}"), 400 + i * 900);
            std::fs::write(&path, &bytes).unwrap();
            let meta = std::fs::metadata(&path).unwrap();
            let seen = if i % 4 == 3 { format!("{bytes} (before)") } else { bytes };
            let since = meta.modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap();
            FileView {
                path,
                hash: FileHash::Content(Hash::of(seen.as_bytes())),
                size: meta.len(),
                mtime: i64::try_from(since.as_nanos()).unwrap(),
                git: (i % 2 == 0)
                    .then(|| GitInfo { commit: "8c5d462a".repeat(5), dirty: i % 3 == 0 }),
            }
        })
        .collect()
}

/// The inbox item of run 3 of the fixture's procedure, notifying pm at
/// `at`: its result [`RESULT`] bytes of JSON on one line, as
/// `notify::item` makes it of the `inbound` row.
fn notice(at: Timestamp) -> NewEvent {
    let mut prs = Vec::new();
    let mut result = json!({});
    for i in 1.. {
        prs.push(json!({"pr": 4100 + i, "title": prose("fix:", 60), "lanes": ["a", "b"],
            "merged": true, "checks": {"check-all": "pass", "vm-tests": "pass"}}));
        result = json!({"merged": prs, "summary": prose("Merged", 300)});
        if result.to_string().len() >= RESULT {
            break;
        }
    }
    let row = json!({"run": 3, "procedure": NAME, "status": "succeeded",
        "ended_at": at.as_millis(), "result": result.to_string()});
    let item = notify::item(&row).unwrap();
    let source = item.source.clone();
    NewEvent::new(EventKind::InboxReceived(item)).source(source)
}

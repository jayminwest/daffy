//! `daffy` against a real agentd control socket (`agentd/channels/cli.md`,
//! "Tests"): a real log in a temp data directory, agentd's `cli` channel on
//! a tokio runtime, and the CLI in-process.

use std::sync::{Arc, Mutex};

use agentd::channels::cli::{CliChannel, Config, StoreControl};
use daffy_core::channels::{Channel, StoreInbox};
use daffy_core::definition;
use daffy_core::hooks::{Hooks, Sink};
use daffy_core::inbox::Inbox;
use daffy_core::log::payloads::{
    CompactionCompleted, EffectPolicy, ModelId, Outcome, OutputBody, Prefix, StepCompleted,
    StepKind, StepOutput, StepStarted, ToolCall, ToolOutput,
};
use daffy_core::log::{Event, EventKind, NewEvent, Outputs, StepLink, Store};
use daffy_core::timefmt::Zone;
use daffy_core::{FakeClock, Seq, Timestamp};
use serde_json::json;
use tempfile::TempDir;

use super::{Pipe, daffy, daffy_with, json, opts, path};
use crate::cli::{Io, run_with};
use crate::output::exit;

/// 2025-10-25 13:46:40 UTC.
const T0: i64 = 1_761_400_000_000;

struct Agent {
    _rt: tokio::runtime::Runtime,
    dir: TempDir,
    store: Arc<Mutex<Store>>,
    _channel: CliChannel,
}

impl Agent {
    fn new() -> Self {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(FakeClock::new(Timestamp(T0)));
        let store = Store::create(&dir.path().join("agent.db"), "pm", clock.clone()).unwrap();
        let store = Arc::new(Mutex::new(store));
        let text = "name = \"pm\"\nrole = \"r\"\nidentity = \"i\"\nmodel = \"m\"\nprovider.upstream = \"anthropic\"\n";
        let def = definition::parse(text).unwrap_or_else(|e| panic!("{}", definition::render(&e)));
        let control = Arc::new(StoreControl {
            store: store.clone(),
            zone: Zone::utc(),
            prefix: None,
            requested: Arc::default(),
            clock: clock.clone(),
        });
        let config = Config::of(dir.path(), "0.0.0 (test)", nix::unistd::getuid().as_raw());
        let channel = CliChannel::new(config, &def, control, clock.clone(), rt.handle().clone());
        let sink: Sink = Arc::new(|_: &str| {});
        let p = dir.path().to_owned();
        let hooks = Hooks::new(&def.hooks, "pm", p.clone(), p, clock, sink);
        let mut inbox = Inbox::new(Outputs::new(dir.path()));
        inbox.open();
        let handle = Arc::new(StoreInbox { store: store.clone(), inbox, def, hooks });
        channel.start(handle).unwrap();
        Self { _rt: rt, dir, store, _channel: channel }
    }

    fn data(&self) -> &str {
        path(self.dir.path())
    }

    fn run(&self, args: &[&str]) -> super::Run {
        let mut all = args.to_vec();
        all.extend(["--data", self.data()]);
        daffy(&all)
    }

    /// `run` with `stdin`.
    fn run_with(&self, args: &[&str], stdin: &str) -> super::Run {
        let mut all = args.to_vec();
        all.extend(["--data", self.data()]);
        super::daffy_with(&all, stdin, super::opts())
    }

    fn events(&self) -> Vec<Event> {
        self.store.lock().unwrap().read(..).unwrap()
    }

    /// A compaction that moves the head past every event so far.
    fn compacted(&self) {
        let mut store = self.store.lock().unwrap();
        let head = store.last_seq().unwrap().next();
        let prefix = Prefix {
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
        };
        let done = CompactionCompleted {
            started: head,
            new_head: head,
            prefix,
            state_version: head,
            handoff: "h".into(),
            fork_steps: 0,
            tokens: None,
        };
        store.append(NewEvent::new(EventKind::CompactionCompleted(done))).unwrap();
    }

    /// The step runner's log of a `send` to `cli`.
    fn reply(&self, text: &str) {
        let mut store = self.store.lock().unwrap();
        let started = StepStarted {
            kind: StepKind::Tool {
                name: "send".into(),
                call: ToolCall { model_step: Seq(1), tool_use_id: "t".into() },
            },
            input: json!({"to": "operator", "text": text}),
            policy: EffectPolicy::Verify,
            attempt: 1,
        };
        let id = store
            .append(NewEvent::new(EventKind::StepStarted(started)).step(StepLink::This))
            .unwrap();
        let output = StepOutput::Tool(ToolOutput {
            body: OutputBody::Text { text: format!("sent to cli as {id}") },
            is_error: false,
            view: None,
            blocked_by: None,
        });
        let done =
            StepCompleted { outcome: Outcome::Ok, output, duration_ms: 1_200, verified: false };
        store.append(NewEvent::new(EventKind::StepCompleted(done)).step(StepLink::Of(id))).unwrap();
    }
}

#[test]
fn send_prints_nothing_and_json_gives_the_seq() {
    let a = Agent::new();
    let r = a.run(&["send", "hello"]);
    assert_eq!((r.code, r.out.as_str(), r.err.as_str()), (exit::OK, "", ""));
    let doc = json(&a.run(&["send", "--json", "again"]));
    assert_eq!((doc["success"].as_bool(), doc["command"].as_str()), (Some(true), Some("send")));
    let item = a.events().into_iter().rfind(|e| matches!(e.kind, EventKind::InboxReceived(_)));
    assert_eq!(doc["seq"].as_u64(), item.map(|e| e.seq.get()));
}

#[test]
fn pause_testing_logs_agent_paused_by_operator_and_status_shows_paused() {
    let a = Agent::new();
    assert_eq!(a.run(&["pause", "testing"]).code, exit::OK);
    assert!(
        a.events()
            .iter()
            .any(|e| matches!(&e.kind, EventKind::AgentPaused(p) if p.reason == "testing"))
    );
    let doc = json(&a.run(&["status", "--json"]));
    assert_eq!(
        (doc["activity"].as_str(), doc["paused"]["by"].as_str()),
        (Some("paused"), Some("operator"))
    );
    let r = a.run(&["status"]);
    assert!(
        r.out.contains("\nactivity: paused\npaused: by operator since 2025-10-25 13:46 +00:00"),
        "{}",
        r.out
    );
    assert_eq!(a.run(&["resume"]).code, exit::OK);
    assert!(a.run(&["status"]).out.contains("paused: no\n"));
}

#[test]
fn pause_on_a_paused_agent_with_json_is_one_conflict_envelope_and_exit_4() {
    let a = Agent::new();
    a.run(&["pause", "testing"]);
    let r = a.run(&["pause", "--json"]);
    let doc = json(&r);
    assert_eq!(r.code, exit::CONFLICT);
    assert_eq!(doc["success"], false);
    assert_eq!(doc["code"], "conflict");
    assert_eq!(doc["error"], "already paused by operator since 13:46: testing");
    assert_eq!(doc["hint"], "run 'daffy resume' first");
    assert_eq!(r.err, "");
}

#[test]
fn compact_emergency_on_an_agent_that_is_not_paused_exits_4() {
    let a = Agent::new();
    let r = a.run(&["compact", "--emergency"]);
    assert_eq!(r.code, exit::CONFLICT);
    assert!(r.err.contains("run 'daffy pause' first"), "{}", r.err);
    let r = a.run(&["compact"]);
    assert_eq!(
        (r.code, r.out.as_str()),
        (exit::OK, ""),
        "an operator compaction waits for the loop"
    );
}

#[test]
fn chat_with_since_before_a_reply_logged_with_no_client_prints_it() {
    let a = Agent::new();
    a.run(&["send", "hello"]);
    a.reply("hi there");
    let r = a.run(&["chat", "--since", "0"]);
    assert_eq!((r.code, r.out.as_str()), (exit::OK, "13:46 you: hello\n13:46 pm: hi there\n"));
    let r = a.run(&["chat", "--since", "0", "--steps", "--json"]);
    let lines: Vec<serde_json::Value> =
        r.out.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(lines.len(), 3, "{}", r.out);
    assert_eq!(
        (lines[0]["from"].as_str(), lines[1]["from"].as_str()),
        (Some("operator"), Some("pm"))
    );
    assert_eq!(
        (lines[2]["step"].as_str(), lines[2]["outcome"].as_str()),
        (Some("send"), Some("ok"))
    );
    let r = a.run(&["chat", "--since", "0", "--steps"]);
    assert!(r.out.ends_with("13:46 · send ok 1.2s\n"), "{}", r.out);
}

#[test]
fn chat_sends_each_stdin_line_and_shows_it() {
    let a = Agent::new();
    a.run(&["send", "before"]);
    let r = daffy_with(&["chat", "--data", a.data()], "one\n\ntwo\n", opts());
    assert_eq!((r.code, r.out.as_str()), (exit::OK, "13:46 you: one\n13:46 you: two\n"));
    let bodies: Vec<String> = a
        .events()
        .into_iter()
        .filter_map(|e| match e.kind {
            EventKind::InboxReceived(i) => Some(i.body),
            _ => None,
        })
        .collect();
    assert_eq!(bodies, ["before", "one", "two"]);
}

#[test]
fn log_prints_events_and_json_is_one_envelope() {
    let a = Agent::new();
    a.run(&["send", "hello"]);
    a.run(&["pause", "x"]);
    let r = a.run(&["log"]);
    let lines: Vec<&str> = r.out.lines().collect();
    assert_eq!(lines.len(), 4, "{}", r.out);
    assert_eq!(lines[0], "-- 2025-10-25 Sat --");
    assert_eq!(lines[1], "13:46:40  1      inbox_received        cli from operator: hello");
    assert!(lines[3].ends_with("agent_paused          by operator: x"), "{}", lines[3]);
    let doc = json(&a.run(&["log", "--json", "--kinds", "agent_paused", "--since", "1"]));
    let events = doc["events"].as_array().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["kind"], "agent_paused");
    assert_eq!(events[0]["payload"], json!({"by": "operator", "reason": "x"}));
    let r = a.run(&["log", "--kinds", "nope"]);
    assert_eq!(r.code, exit::INVALID);
}

/// The kinds of a `daffy log --json` run's events.
fn logged_kinds(r: &super::Run) -> Vec<String> {
    let doc = json(r);
    let events = doc["events"].as_array().unwrap();
    events.iter().map(|e| e["kind"].as_str().unwrap().to_owned()).collect()
}

#[test]
fn log_groups_select_their_kinds_and_combine_with_kinds() {
    let a = Agent::new();
    a.run(&["send", "hello"]);
    a.run(&["pause", "x"]);
    let trigger = a.run(&["log", "--json", "--groups", "trigger"]);
    assert_eq!(logged_kinds(&trigger), ["inbox_received", "wake_decided"]);
    // `--group` is the same flag; a group and `--kinds` combine, each kind once.
    let both = a.run(&["log", "--json", "--group", "lifecycle", "--kinds", "inbox_received"]);
    assert_eq!(logged_kinds(&both), ["inbox_received", "agent_paused"]);
    // A group that names no kind (the dashboard's Other) selects no event.
    let other = a.run(&["log", "--json", "--groups", "other"]);
    assert_eq!(logged_kinds(&other), Vec::<String>::new());
}

#[test]
fn an_unknown_log_group_names_the_valid_ones() {
    let a = Agent::new();
    let r = a.run(&["log", "--group", "nope"]);
    assert_eq!(r.code, exit::INVALID);
    assert!(r.err.contains("unknown event group \"nope\""), "{}", r.err);
    let valid = "use one of: lifecycle, steps, gateway, trigger, context, children, app, other";
    assert!(r.err.contains(valid), "{}", r.err);
}

#[test]
fn log_follow_into_a_closed_pipe_exits_0() {
    let a = Agent::new();
    for i in 0..5 {
        a.run(&["send", &format!("m{i}")]);
    }
    let mut out = Pipe { left: 10 };
    let mut err = Vec::new();
    let argv = ["daffy", "log", "--follow", "--json", "--data", a.data()];
    let io = Io { input: Box::new(std::io::empty()), out: &mut out, err: &mut err, color: false };
    assert_eq!(run_with(argv, io, opts()), exit::OK);
    assert_eq!(String::from_utf8_lossy(&err), "");
}

#[test]
fn status_for_people_lists_each_field() {
    let a = Agent::new();
    let r = a.run(&["status"]);
    assert_eq!(r.code, exit::OK);
    let names: Vec<&str> =
        r.out.lines().filter_map(|l| l.split_once(": ").map(|(n, _)| n)).collect();
    assert_eq!(
        names,
        [
            "agent",
            "activity",
            "paused",
            "step",
            "compaction",
            "pending items",
            "next timer",
            "head",
            "last",
            "context tokens",
            "definition",
            "binary"
        ]
    );
    assert!(r.out.ends_with("binary: 0.0.0 (test)\n"), "{}", r.out);
}

#[test]
fn purge_takes_the_text_from_stdin_and_never_prints_it() {
    let a = Agent::new();
    a.run(&["send", "the key is -sk-live-42 "]);
    let purge = |stdin: &str| a.run_with(&["purge", "--reason", "leaked key"], stdin);
    let r = purge("-sk-live-42 \n");
    assert_eq!(r.code, exit::CONFLICT, "only the tail holds it: {}", r.err);
    assert!(r.err.contains("daffy compact") && !r.err.contains("sk-live"), "{}", r.err);
    a.compacted();
    // Only the line end goes: the trailing space is part of the match.
    let r = purge("-sk-live-42 \r\n");
    assert_eq!(r.code, exit::OK, "{}", r.err);
    let last = a.events().pop().unwrap();
    assert_eq!(r.out, format!("purged 1 event (events_purged at seq {})\n", last.seq));
    let EventKind::EventsPurged(p) = &last.kind else { panic!("want events_purged") };
    assert_eq!((p.seqs.len(), p.reason.as_str()), (1, "leaked key"));
    assert!(a.events().iter().all(|e| !e.kind.to_payload().unwrap().contains("sk-live")));
    let r = a.run_with(&["purge", "--json", "--reason", "again"], "-sk-live-42 \n");
    let doc = json(&r);
    assert_eq!((doc["success"].as_bool(), doc["code"].as_str()), (Some(false), Some("not_found")));
    assert!(!doc.to_string().contains("sk-live"), "{doc}");
    assert_eq!(purge("").code, exit::INVALID, "no text on stdin");
    assert_eq!(a.run_with(&["purge"], "x\n").code, exit::USAGE, "--reason is required");
    let r = a.run_with(&["purge", "-sk-live-42", "--reason", "r"], "");
    assert_eq!(r.code, exit::USAGE, "the text is never an argument: {}", r.err);
}

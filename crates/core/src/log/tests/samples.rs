//! One sample payload of every event kind, with each optional field set
//! (`full`) or left out (`minimal`).

use serde_json::json;

use crate::definition::Reasoning;
use crate::log::payloads::*;
use crate::log::{EventKind, Source};
use crate::{Hash, Seq, Timestamp};

const T: Timestamp = Timestamp(1_767_225_600_000);

fn view(full: bool) -> FileView {
    FileView {
        path: "/work/notes.md".into(),
        hash: FileHash::Content(Hash::of(b"notes")),
        size: 5,
        mtime: 1_767_225_600_000_000_001,
        git: full.then(|| GitInfo { commit: "3f9c2e1".into(), dirty: true }),
    }
}

fn prefix(full: bool) -> Prefix {
    Prefix {
        definition: "sha256:0123456789ab".into(),
        model: ModelId("anthropic/claude-opus-5.5".into()),
        upstream: None,
        thinking: full.then(|| json!({"type": "enabled", "budget_tokens": 1024})),
        reasoning: full.then_some(Reasoning::High),
        cache_ttl: "1h".into(),
        identity: "You are pm.".into(),
        tools: "[]".into(),
        system: None,
        plugin: None,
    }
}

fn opt<T>(full: bool, v: T) -> Option<T> {
    full.then_some(v)
}

/// Every kind once, in `EventKind::CURRENT` order.
#[expect(clippy::too_many_lines, reason = "one literal per event kind")]
fn sample(full: bool) -> Vec<EventKind> {
    use EventKind as K;
    vec![
        K::AgentdStarted(AgentdStarted {
            binary: "0.1.0 (abc1234)".into(),
            definition: "sha256:0123456789ab".into(),
            down_ms: 7_200_000,
            in_flight: 1,
            poisoned: 0,
        }),
        K::AgentdStopping(AgentdStopping { reason: StopCause::Operator }),
        K::DefinitionLoaded(DefinitionLoaded {
            version: "sha256:0123456789ab".into(),
            text: "name = \"pm\"\n".into(),
        }),
        K::AgentPaused(AgentPaused { by: PauseBy::Agentd, reason: "model step failed".into() }),
        K::AgentResumed(AgentResumed { by: PauseBy::Operator }),
        K::AlertRaised(AlertRaised { code: AlertCode::DiskLow, text: "/data has 5% free.".into() }),
        K::StepStarted(StepStarted {
            kind: StepKind::Tool {
                name: "bash".into(),
                call: ToolCall { model_step: Seq(3), tool_use_id: "toolu_1".into() },
            },
            input: json!({"command": "ls"}),
            policy: EffectPolicy::Verify,
            attempt: 1,
        }),
        K::StepCompleted(StepCompleted {
            outcome: Outcome::Ok,
            output: if full {
                StepOutput::Tool(ToolOutput {
                    body: OutputBody::Blob { blob: Hash::of(b"big"), size: 3 },
                    is_error: false,
                    view: Some(view(true)),
                    blocked_by: Some("no-rm-rf".into()),
                })
            } else {
                StepOutput::Model(Response {
                    id: "msg_1".into(),
                    content: json!([{"type": "text", "text": "hi"}]),
                    stop_reason: StopReason::EndTurn,
                    usage: Usage {
                        input_tokens: 10,
                        output_tokens: 2,
                        cache_read_tokens: 8,
                        cache_write_tokens: 0,
                        cost: None,
                    },
                    upstream: None,
                })
            },
            duration_ms: 1_500,
            verified: full,
        }),
        K::StepPoisoned(StepPoisoned { attempts: 3, last_error: opt(full, "oom".into()) }),
        K::GatewayCallStarted(GatewayCallStarted {
            step_id: Seq(30),
            attempt: 1,
            n: 2,
            tool: "github.create_issue".into(),
            args: json!({"owner": "acme", "title": "bug"}),
            args_hash: Hash::of(br#"{"owner":"acme","title":"bug"}"#),
            runtime: "quickjs-0.9.0/sandbox-1".into(),
        }),
        K::GatewayCallCompleted(GatewayCallCompleted {
            step_id: Seq(30),
            n: 2,
            outcome: CallOutcome::Ok,
            result: json!({"number": 7}),
            duration_ms: 420,
        }),
        K::HookVerdict(HookVerdict {
            point: HookPoint::PostStep,
            hook: "redact".into(),
            verdict: Verdict::Replace,
            reason: "secret".into(),
            error: opt(full, "exit 1".into()),
            duration_ms: 12,
            replaced_hash: opt(full, Hash::of(b"before")),
            js: opt(
                full,
                crate::plugin::PluginRun {
                    source: Hash::of(b"return { verdict: 'allow' };"),
                    runtime: "rquickjs-0.15.0/sandbox-2".into(),
                    logs: "out: ok".into(),
                    duration_ms: 3,
                },
            ),
        }),
        K::InboxReceived(InboxItem {
            source: Source::new("slack:#daffy"),
            sender: opt(full, "U0123 (Jaymin)".into()),
            sent_at: T,
            dedupe_key: "1712.33".into(),
            body: "status?".into(),
            meta: json!({"ts": "1712.33"}),
            ambient: false,
        }),
        K::WakeDecided(WakeDecided {
            item: Seq(9),
            verdict: WakeVerdict::Defer,
            reason: "x".into(),
        }),
        K::InboxDelivered(InboxDelivered {
            items: vec![Seq(9), Seq(11)],
            now: T,
            more: 0,
            text: "<inbox now=...>".into(),
        }),
        K::TimerSet(TimerSet {
            fire_at: T,
            repeat: opt(full, "1d".into()),
            reason: "check".into(),
        }),
        K::TimerCancelled(TimerCancelled { timer: Seq(12), reason: "done".into() }),
        K::CompactionStarted(CompactionStarted {
            reason: CompactionReason::ModelSwitch,
            old_head: Seq(1),
            model: ModelId("anthropic/claude-opus-5.5".into()),
        }),
        K::CompactionCompleted(CompactionCompleted {
            started: Seq(20),
            new_head: Seq(18),
            prefix: prefix(full),
            state_version: Seq(19),
            handoff: "next: reply to Jaymin".into(),
            fork_steps: 2,
            tokens: opt(full, CompactionTokens { before: 101_400, after: 18_700 }),
        }),
        K::CompactionFailed(CompactionFailed { started: Seq(20), error: "timeout".into() }),
        K::StateChanged(StateChanged {
            hash: Hash::of(b"# state"),
            text: opt(full, "# state".into()),
            cause: ChangeCause::Step,
        }),
        K::ArchiveAdded(ArchiveAdded {
            text: "fact".into(),
            about: opt(full, T),
            from_version: Seq(19),
        }),
        K::FileChanged(FileChanged {
            path: "/work/big.bin".into(),
            old_hash: opt(full, FileHash::SizeMtime { size: 1 << 30, mtime: 5 }),
            new_hash: opt(full, FileHash::Content(Hash::of(b"new"))),
            size: opt(full, 3),
            mtime: opt(full, 6),
            cause: ChangeCause::External,
        }),
        K::EventsPurged(EventsPurged { seqs: vec![Seq(4)], reason: "leaked key".into() }),
        K::SubsessionStarted(SubsessionStarted {
            step_id: Seq(31),
            context: ChildContext::Fork,
            model: ModelId("anthropic/claude-opus-5.5".into()),
            tools: vec!["read".into(), "bash".into()],
            worktree: opt(full, "/work/.daffy/worktrees/31".into()),
            unit: "daffy-sub-31".into(),
        }),
        K::SubsessionSeeded(SubsessionSeeded {
            parent: "pm".into(),
            step_id: Seq(31),
            task: "review the diff".into(),
            prefix: Hash::of(b"seed"),
        }),
        K::SubagentStarted(SubagentStarted {
            name: "lead".into(),
            definition: "v1 (sha256:0123456789ab)".into(),
        }),
        K::SubagentEnded(SubagentEnded { name: "lead".into(), reason: "milestone done".into() }),
        K::AppEvent(AppEvent {
            app: "shop".into(),
            app_version: "1.4.0".into(),
            event_type: "release.verified".into(),
            thread: opt(full, "t-42".into()),
            causation: opt(full, AppCausation { from: Some("42".into()), depth: 1 }),
            data: json!({"ok": true, "note": "the checkout flow passed"}),
        }),
    ]
}

/// Every kind with every optional field set.
pub fn full() -> Vec<EventKind> {
    sample(true)
}

/// Every kind with every optional field left out.
pub fn minimal() -> Vec<EventKind> {
    sample(false)
}

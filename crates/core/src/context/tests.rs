//! Tests for `core/context.md` against a real store. Each spec test that the
//! M0 part can show is here; the compaction fork tests are M2.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value as Json, json};

use super::{Blobs, EMPTY_HANDOFF, EMPTY_STATE, build, build_with, render_each, render_tail};
use crate::compaction::{self, Direct};
use crate::definition::{self, Definition};
use crate::log::payloads::{
    AgentdStarted, ChangeCause, EffectPolicy, HookPoint, HookVerdict, InboxDelivered, Outcome,
    OutputBody, Response, StepCompleted, StepKind, StepOutput, StepStarted, StopReason, TimerSet,
    ToolCall, ToolOutput, Usage, Verdict,
};
use crate::log::{EventKind, NewEvent, Source, StepLink, Store};
use crate::provider::{Request, Role, serialize};
use crate::timefmt::Zone;
use crate::tools::{Output, Registry, StepCtx, Tool, ToolDef, ToolError, ToolUser};
use crate::{Clock, FakeClock, Hash, Seq, state, step};

/// A new agent: a store, `state.md`, and the `Init` compaction.
pub(crate) struct Fx {
    _dir: tempfile::TempDir,
    pub store: Store,
    pub def: Definition,
    pub clock: Arc<FakeClock>,
}

pub(crate) fn def_text(extra: &str) -> String {
    format!(
        "name = \"pm\"\nrole = \"plans work\"\nidentity = \"You plan.\"\nmodel = \"m\"\n\
         [provider]\nupstream = \"anthropic\"\n[operator]\naddress = \"cli\"\n\
         [channels]\nenabled = [\"cli\"]\nsend_to = [\"cli\"]\n{extra}\n"
    )
}

pub(crate) fn parse(text: &str) -> Definition {
    definition::parse(text).unwrap_or_else(|e| panic!("{}", definition::render(&e)))
}

impl Fx {
    pub(crate) fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(FakeClock::default());
        let mut store = Store::create(&dir.path().join("agent.db"), "pm", clock.clone()).unwrap();
        let text = def_text("");
        let def = parse(&text);
        let state_path = dir.path().join("state.md");
        store.transaction(|tx| state::init(tx, &state_path, ToolUser::Agentd)).unwrap();
        let prefix = compaction::prefix(&def, &definition::version(&text), &registry(&def), None);
        compaction::run_direct(&mut store, Direct::Init, prefix, &mut std::io::sink()).unwrap();
        Self { _dir: dir, store, def, clock }
    }

    pub(crate) fn request(&self) -> Request {
        build(&self.store, self.store.head().unwrap(), self.def.max_tokens).unwrap()
    }

    pub(crate) fn bytes(&self) -> Vec<u8> {
        serialize(&self.request(), &self.def.provider)
    }

    pub(crate) fn append(&mut self, kind: EventKind, step: StepLink) -> Seq {
        self.store.append(NewEvent::new(kind).step(step)).unwrap()
    }

    pub(crate) fn envelope(&mut self, text: &str) -> Seq {
        let now = self.clock.now();
        self.append(
            EventKind::InboxDelivered(InboxDelivered {
                items: vec![],
                now,
                more: 0,
                text: text.into(),
            }),
            StepLink::None,
        )
    }

    /// A model step with `outcome` and `content`. Returns its `step_id`.
    pub(crate) fn model(&mut self, outcome: Outcome, content: Json) -> Seq {
        self.model_used(outcome, content, Usage::default())
    }

    /// [`Fx::model`] whose response reports `usage`.
    pub(crate) fn model_used(&mut self, outcome: Outcome, content: Json, usage: Usage) -> Seq {
        let started = StepStarted {
            kind: StepKind::Model,
            input: json!({}),
            policy: EffectPolicy::Rerun,
            attempt: 1,
        };
        let id = self.append(EventKind::StepStarted(started), StepLink::This);
        let output = if outcome == Outcome::Ok {
            StepOutput::Model(Response {
                id: format!("msg_{id}"),
                content,
                stop_reason: StopReason::ToolUse,
                usage,
                upstream: None,
            })
        } else {
            StepOutput::Failed { error: "rejected".into() }
        };
        self.complete(id, outcome, output);
        id
    }

    /// A tool step for the `tool_use` block `use_id` of `model_step`.
    pub(crate) fn tool(
        &mut self,
        model_step: Seq,
        use_id: &str,
        outcome: Outcome,
        body: OutputBody,
    ) {
        let call = ToolCall { model_step, tool_use_id: use_id.into() };
        let started = StepStarted {
            kind: StepKind::Tool { name: "echo".into(), call },
            input: json!({}),
            policy: EffectPolicy::Rerun,
            attempt: 1,
        };
        let id = self.append(EventKind::StepStarted(started), StepLink::This);
        let out =
            ToolOutput { body, is_error: outcome != Outcome::Ok, view: None, blocked_by: None };
        self.complete(id, outcome, StepOutput::Tool(out));
    }

    fn complete(&mut self, id: Seq, outcome: Outcome, output: StepOutput) {
        let done = StepCompleted { outcome, output, duration_ms: 1, verified: false };
        self.append(EventKind::StepCompleted(done), StepLink::Of(id));
    }
}

/// A tool that only binary N+1 has.
struct Newer;

impl Tool for Newer {
    fn def(&self) -> ToolDef {
        ToolDef {
            name: "newer".into(),
            description: "only in binary N+1".into(),
            input_schema: json!({"type": "object"}),
            policy: EffectPolicy::Rerun,
            background: false,
        }
    }

    fn run(&self, _input: &Json, _ctx: &StepCtx<'_>) -> Result<Output, ToolError> {
        Ok(Output::text(""))
    }
}

pub(crate) fn registry(def: &Definition) -> Registry {
    Registry::builtin(&def.tools, ToolUser::Agentd, None)
}

pub(crate) fn text(t: &str) -> OutputBody {
    OutputBody::Text { text: t.into() }
}

pub(crate) fn tool_use(id: &str) -> Json {
    json!([{"type": "tool_use", "id": id, "name": "echo", "input": {}}])
}

/// One user turn, one model step that calls a tool, the tool result.
pub(crate) fn round(fx: &mut Fx, n: usize) {
    let id = format!("toolu_{n}");
    let m = fx.model(Outcome::Ok, tool_use(&id));
    fx.tool(m, &id, Outcome::Ok, text(&format!("out {n}")));
}

#[test]
fn build_with_an_envelope_equals_build_after_it_commits() {
    let mut fx = Fx::new();
    round(&mut fx, 1);
    let d = InboxDelivered { items: vec![], now: fx.clock.now(), more: 0, text: "hi".into() };
    let head = fx.store.head().unwrap();
    let before = build_with(&fx.store, head, 100, vec![EventKind::InboxDelivered(d)]).unwrap();
    fx.envelope("hi");
    let after = build(&fx.store, head, 100).unwrap();
    assert_eq!(serialize(&before, &fx.def.provider), serialize(&after, &fx.def.provider));
}

#[test]
fn build_gives_the_same_bytes_after_a_restart() {
    let mut fx = Fx::new();
    fx.envelope("hello");
    round(&mut fx, 1);
    let before = fx.bytes();
    let path = fx.store.path().to_path_buf();
    drop(std::mem::replace(&mut fx.store, Store::open(&path, fx.clock.clone()).unwrap()));
    assert_eq!(fx.bytes(), before);
}

#[test]
fn a_newer_binary_with_other_texts_builds_the_same_bytes() {
    // Binary N wrote the log; binary N+1 has another outcome text and another
    // tool description. build reads neither: the bytes do not change.
    let mut fx = Fx::new();
    let m = fx.model(Outcome::Ok, tool_use("toolu_1"));
    fx.tool(m, "toolu_1", Outcome::Poisoned, text(&step::text::poisoned(3)));
    let before = fx.bytes();
    let mut newer = registry(&fx.def);
    newer.add(Box::new(Newer)).unwrap();
    let fresh = compaction::prefix(&fx.def, "sha256:000000000000", &newer, None);
    assert_ne!(fresh.tools.as_bytes(), fx.request().tools.get().as_bytes());
    assert_eq!(fx.bytes(), before);
}

#[test]
fn fifty_steps_keep_the_prefix_and_only_append_messages() {
    let mut fx = Fx::new();
    fx.envelope("start");
    let first = fx.request();
    let mut prev = first.clone();
    for n in 0..50 {
        round(&mut fx, n);
        let req = fx.request();
        assert_eq!(req.tools.get(), first.tools.get());
        assert_eq!(req.system, first.system);
        assert!(req.messages.len() > prev.messages.len());
        assert_eq!(req.messages[..prev.messages.len()], prev.messages[..], "step {n}");
        prev = req;
    }
}

#[test]
fn a_state_edit_shows_in_the_tail_not_in_system() {
    let mut fx = Fx::new();
    let before = fx.request();
    let m = fx.model(Outcome::Ok, tool_use("toolu_w"));
    let edit = "wrote state.md (5 bytes)";
    fx.tool(m, "toolu_w", Outcome::Ok, text(edit));
    fx.store
        .transaction(|tx| {
            let s = state::changed(tx.db(), Hash::of(b"facts"), "facts".into(), ChangeCause::Step)?;
            tx.append(NewEvent::new(EventKind::StateChanged(s)))
        })
        .unwrap();
    let after = fx.request();
    assert_eq!(after.system, before.system);
    assert_eq!(after.messages.last().unwrap().content[0]["content"], json!(edit));
}

#[test]
fn a_definition_change_leaves_tools_and_system_until_the_next_compaction() {
    let mut fx = Fx::new();
    let before = fx.request();
    let changed =
        parse(&def_text("[tools]\nenabled = [\"read\"]").replace("You plan.", "You build."));
    fx.def = changed;
    fx.envelope("hi");
    let after = fx.request();
    assert_eq!(after.tools.get(), before.tools.get());
    assert_eq!(after.system, before.system);
}

#[test]
fn each_outcome_renders_its_is_error_and_text() {
    let zone = Zone::utc();
    let cases = [
        (Outcome::Ok, "the output".to_owned()),
        (Outcome::Error, "exit 1".to_owned()),
        (Outcome::Blocked, step::text::blocked_by_hook("no-rm", "rm is not allowed")),
        (Outcome::Blocked, step::text::blocked_by_fleetd("kill switch")),
        (Outcome::Revoked, "bash is not enabled. Enabled: read".to_owned()),
        (
            Outcome::Interrupted,
            step::text::interrupted(FakeClock::START, Duration::from_mins(5), &zone),
        ),
        (Outcome::Poisoned, step::text::poisoned(3)),
    ];
    let mut fx = Fx::new();
    for (n, (outcome, t)) in cases.iter().enumerate() {
        let id = format!("toolu_{n}");
        let m = fx.model(Outcome::Ok, tool_use(&id));
        fx.tool(m, &id, *outcome, text(t));
        let req = fx.request();
        let block = &req.messages.last().unwrap().content[0];
        assert_eq!(
            block,
            &json!({"type": "tool_result", "tool_use_id": id, "content": t,
                    "is_error": *outcome != Outcome::Ok}),
        );
    }
}

#[test]
fn two_results_and_an_envelope_merge_into_one_user_message() {
    let mut fx = Fx::new();
    let content = json!([
        {"type": "tool_use", "id": "a", "name": "echo", "input": {}},
        {"type": "tool_use", "id": "b", "name": "echo", "input": {}},
    ]);
    let m = fx.model(Outcome::Ok, content);
    fx.envelope("new message");
    fx.tool(m, "a", Outcome::Ok, text("A"));
    fx.tool(m, "b", Outcome::Ok, text("B"));
    let req = fx.request();
    assert_eq!(req.messages.len(), 2);
    let user = &req.messages[1];
    assert_eq!(user.role, Role::User);
    let kinds: Vec<_> =
        user.content.iter().map(|b| (b["type"].clone(), b.get("tool_use_id").cloned())).collect();
    assert_eq!(
        kinds,
        vec![
            (json!("tool_result"), Some(json!("a"))),
            (json!("tool_result"), Some(json!("b"))),
            (json!("text"), None),
        ]
    );
}

#[test]
fn breakpoints_sit_after_identity_after_handoff_and_on_the_last_block() {
    let mut fx = Fx::new();
    fx.envelope("hi");
    round(&mut fx, 1);
    fx.envelope("again");
    let body: Json = serde_json::from_slice(&fx.bytes()).unwrap();
    let bp = json!({"type": "ephemeral", "ttl": "1h"});
    let system = body["system"].as_array().unwrap();
    assert_eq!(system[0]["cache_control"], bp);
    assert!(system[1].get("cache_control").is_none());
    assert_eq!(system[2]["cache_control"], bp);
    let messages = body["messages"].as_array().unwrap();
    let mut marked = vec![];
    for (i, m) in messages.iter().enumerate() {
        for (j, b) in m["content"].as_array().unwrap().iter().enumerate() {
            if b.get("cache_control").is_some() {
                marked.push((i, j));
            }
        }
    }
    let last = messages.len() - 1;
    let n = messages[last]["content"].as_array().unwrap().len();
    assert_eq!(marked, vec![(last, n - 1)]);
}

#[test]
fn other_events_render_nothing() {
    let mut fx = Fx::new();
    let before = fx.request();
    let verdict = HookVerdict {
        point: HookPoint::PostStep,
        hook: "redact".into(),
        verdict: Verdict::Allow,
        reason: "ok".into(),
        error: None,
        duration_ms: 1,
        replaced_hash: None,
        js: None,
    };
    let timer = TimerSet { fire_at: FakeClock::START, repeat: None, reason: "check".into() };
    let started = AgentdStarted {
        binary: "0.1.0".into(),
        definition: "sha256:0".into(),
        down_ms: 0,
        in_flight: 0,
        poisoned: 0,
    };
    for kind in [
        EventKind::HookVerdict(verdict),
        EventKind::TimerSet(timer),
        EventKind::AgentdStarted(started),
    ] {
        fx.append(kind, StepLink::None);
    }
    assert_eq!(fx.request().messages, before.messages);
    assert_eq!(before.messages.len(), 0);
}

#[test]
fn a_new_agent_gets_the_placeholders_and_no_empty_block() {
    let fx = Fx::new();
    let req = fx.request();
    assert_eq!(req.system.state(), EMPTY_STATE);
    assert_eq!(req.system.handoff(), EMPTY_HANDOFF);
    assert!(req.system.identity().contains("You plan."));
    assert_eq!(req.model, "m");
    assert_eq!(req.cache_ttl.as_str(), "1h");
    assert_eq!(req.tools.get().as_bytes(), registry(&fx.def).array());
}

#[test]
fn a_failed_model_step_renders_nothing() {
    let mut fx = Fx::new();
    fx.envelope("hi");
    let before = fx.request();
    fx.model(Outcome::Error, json!(null));
    assert_eq!(fx.request().messages, before.messages);
}

#[test]
fn an_ok_model_step_is_its_content_verbatim() {
    let mut fx = Fx::new();
    let content = json!([{"type": "thinking", "thinking": "t", "signature": "s"},
                         {"type": "text", "text": "done"}]);
    fx.model(Outcome::Ok, content.clone());
    let req = fx.request();
    assert_eq!(req.messages[0].role, Role::Assistant);
    assert_eq!(Json::Array(req.messages[0].content.clone()), content);
}

#[test]
fn fork_steps_never_render() {
    let mut fx = Fx::new();
    let before = fx.request();
    let fork = Source::new("compaction:7");
    let started = StepStarted {
        kind: StepKind::Model,
        input: json!({}),
        policy: EffectPolicy::Rerun,
        attempt: 1,
    };
    let id = fx
        .store
        .append(
            NewEvent::new(EventKind::StepStarted(started))
                .source(fork.clone())
                .step(StepLink::This),
        )
        .unwrap();
    let response = Response {
        id: "msg_f".into(),
        content: json!([{"type": "text", "text": "fork"}]),
        stop_reason: StopReason::EndTurn,
        usage: Usage::default(),
        upstream: None,
    };
    let done = StepCompleted {
        outcome: Outcome::Ok,
        output: StepOutput::Model(response),
        duration_ms: 1,
        verified: false,
    };
    fx.store
        .append(NewEvent::new(EventKind::StepCompleted(done)).source(fork).step(StepLink::Of(id)))
        .unwrap();
    assert_eq!(fx.request().messages, before.messages);
}

#[test]
fn a_blob_output_renders_the_blob_text() {
    let mut fx = Fx::new();
    let m = fx.model(Outcome::Ok, tool_use("toolu_b"));
    let big = "x".repeat(100);
    let hash = fx.store.transaction(|tx| tx.put_blob(big.as_bytes())).unwrap();
    fx.tool(m, "toolu_b", Outcome::Ok, OutputBody::Blob { blob: hash, size: 100 });
    assert_eq!(fx.request().messages[1].content[0]["content"], json!(big));
}

/// A `read` of a PNG in the tail, its bytes in a blob. Returns the bytes.
fn image_read(fx: &mut Fx, use_id: &str) -> Vec<u8> {
    let m = fx.model(Outcome::Ok, tool_use(use_id));
    let png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR\0\0\0\x02\0\0\0\x01".to_vec();
    let image = crate::tools::Image { media_type: "image/png".into(), bytes: png.clone() };
    let body =
        fx.store.transaction(|tx| tx.image_body("a.png\nimage image/png, 24 bytes".into(), &image));
    fx.tool(m, use_id, Outcome::Ok, body.unwrap());
    png
}

#[test]
fn an_image_output_renders_a_text_block_then_the_image_block() {
    use base64::Engine as _;
    let mut fx = Fx::new();
    let png = image_read(&mut fx, "toolu_i");
    let data = base64::engine::general_purpose::STANDARD.encode(&png);
    let block = &fx.request().messages[1].content[0];
    assert_eq!(block["type"], json!("tool_result"));
    assert_eq!(block["tool_use_id"], json!("toolu_i"));
    assert_eq!(
        block["content"],
        json!([
            {"type": "text", "text": "a.png\nimage image/png, 24 bytes"},
            {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": data}}
        ])
    );
    // The event holds the hash, not the base64.
    let rows = fx.store.rows(Seq(0), u64::MAX).unwrap();
    assert!(rows.iter().all(|r| !r.payload.contains(&data)));
    assert!(rows.iter().any(|r| r.payload.contains(Hash::of(&png).as_str())));
    // A text output keeps its content string.
    round(&mut fx, 2);
    assert_eq!(fx.request().messages[3].content[0]["content"], json!("out 2"));
}

#[test]
fn an_image_output_builds_the_same_bytes_after_a_restart() {
    let mut fx = Fx::new();
    fx.envelope("look");
    image_read(&mut fx, "toolu_i");
    let before = fx.bytes();
    let path = fx.store.path().to_path_buf();
    drop(std::mem::replace(&mut fx.store, Store::open(&path, fx.clock.clone()).unwrap()));
    assert_eq!(fx.bytes(), before);
}

#[test]
fn an_image_counts_as_image_tokens_not_its_base64() {
    use crate::provider::{IMAGE_TOKENS, estimate, estimate_messages, estimate_request};
    let mut fx = Fx::new();
    let m = fx.model(Outcome::Ok, tool_use("toolu_i"));
    let big = vec![7u8; 3 * 1024 * 1024];
    let image = crate::tools::Image { media_type: "image/png".into(), bytes: big };
    let body = fx.store.transaction(|tx| tx.image_body("a.png".into(), &image)).unwrap();
    fx.tool(m, "toolu_i", Outcome::Ok, body);
    let req = fx.request();
    let cfg = &fx.def.provider;
    let mut stripped = req.messages.clone();
    stripped[1].content[0]["content"][1]["source"]["data"] = json!("");
    let bytes = serde_json::to_vec(&stripped).unwrap().len() as u64;
    assert_eq!(estimate_messages(&req.messages, cfg), estimate(bytes, cfg) + IMAGE_TOKENS);
    assert!(estimate_request(&req, cfg) < 10_000, "{}", estimate_request(&req, cfg));
    // With no image the estimates are the plain ones.
    let mut plain = Fx::new();
    round(&mut plain, 1);
    let req = plain.request();
    let bytes = serde_json::to_vec(&req.messages).unwrap().len() as u64;
    assert_eq!(estimate_messages(&req.messages, cfg), estimate(bytes, cfg));
    let all = serialize(&req, cfg).len() as u64;
    assert_eq!(estimate_request(&req, cfg), estimate(all, cfg));
}

#[test]
fn render_each_renders_each_event_as_a_one_event_tail() {
    let mut fx = Fx::new();
    fx.envelope("start");
    round(&mut fx, 1);
    round(&mut fx, 2);
    let events = fx.store.tail(fx.store.head().unwrap()).unwrap();
    let each = render_each(&fx.store, &events).unwrap();
    assert_eq!(each.len(), events.len());
    for (e, msgs) in events.iter().zip(&each) {
        let one = render_tail(&fx.store, std::slice::from_ref(e)).unwrap();
        assert_eq!(msgs, &one, "event {}", e.seq);
    }
    let ids: Vec<Json> = each
        .iter()
        .flatten()
        .flat_map(|m| m.content.clone())
        .filter_map(|b| b.get("tool_use_id").cloned())
        .collect();
    assert_eq!(ids, vec![json!("toolu_1"), json!("toolu_2")]);
}

#[test]
fn a_head_with_no_prefix_is_an_error_that_names_the_fix() {
    let fx = Fx::new();
    let err = build(&fx.store, Seq(1), 10).unwrap_err();
    assert_eq!(err.code(), "db_corrupt");
    assert!(err.to_string().contains("agentd init"), "{err}");
}

#[test]
fn a_render_reads_each_blob_once() {
    let mut fx = Fx::new();
    let bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    let hash = fx.store.transaction(|tx| tx.put_blob(&bytes)).unwrap();
    let mut blob_cache = Blobs::default();
    assert_eq!(blob_cache.get(&fx.store, &hash, Seq(9)).unwrap(), bytes);
    // The row is gone, so only the cache can answer a second read.
    let conn = rusqlite::Connection::open(fx.store.path()).unwrap();
    conn.execute("DELETE FROM blobs WHERE hash = ?1", [hash.as_str()]).unwrap();
    drop(conn);
    assert_eq!(blob_cache.get(&fx.store, &hash, Seq(9)).unwrap(), bytes);
    // A miss is cached too, and every event that names the blob gets its
    // own error with its seq.
    let mut blob_cache = Blobs::default();
    let err = blob_cache.get(&fx.store, &hash, Seq(7)).unwrap_err();
    assert_eq!(err.code(), "db_corrupt");
    assert!(err.to_string().contains("event 7"), "{err}");
    fx.store.transaction(|tx| tx.put_blob(&bytes)).unwrap();
    blob_cache.get(&fx.store, &hash, Seq(7)).unwrap_err();
    assert_eq!(Blobs::default().get(&fx.store, &hash, Seq(7)).unwrap(), bytes);
}

use std::sync::Arc;

use serde_json::json;

use super::*;
use crate::fleet::{BASE, DB, FleetDb};
use crate::log::payloads::{
    DefinitionLoaded, EffectPolicy, Outcome, OutputBody, StepCompleted, StepKind, StepOutput,
    StepStarted, ToolCall, ToolOutput,
};
use crate::log::{EventKind, NewEvent, StepLink, Store};
use crate::tools::schema;
use crate::{Clock, FakeClock, Seq, replica, slack};

const ID: &str = "0123456789abcdef0123456789abcdef";

fn user(email: &str) -> User {
    User { id: "usr-op".into(), email: email.into(), read_only: false }
}

struct World {
    dir: tempfile::TempDir,
    db: FleetDb,
    clock: Arc<dyn Clock>,
}

impl World {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
        let mut db = FleetDb::open(&dir.path().join(DB), clock.clone()).unwrap();
        db.migrate(&[BASE, slack::tables::SCHEMA]).unwrap();
        Self { dir, db, clock }
    }

    fn replica(&self) -> std::path::PathBuf {
        replica::file(self.dir.path(), "pm")
    }

    /// `pm`'s replica, made on the first call.
    fn log(&self) -> Store {
        let path = self.replica();
        if path.exists() {
            return Store::open(&path, self.clock.clone()).unwrap();
        }
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        Store::create(&path, "pm", self.clock.clone()).unwrap()
    }

    fn load(&self, enabled: &str) {
        let text = format!("version = 3\nname = \"pm\"\n[channels]\nenabled = [{enabled}]\n");
        let e = DefinitionLoaded { version: "v3".into(), text };
        self.log().append(NewEvent::new(EventKind::DefinitionLoaded(e))).unwrap();
    }

    fn send(&self, msg_id: &str, text: &str, max: u64) -> Result<i64, SendRefusal> {
        let u = user("op@x.y");
        let post = Post { agent: "pm", user: &u, msg_id, text };
        send(self.db.db(), &self.replica(), &post, max, Timestamp(42)).unwrap()
    }

    fn queued(&self) -> Vec<inbound::Item> {
        inbound::pending(self.db.db(), "pm", 100).unwrap()
    }
}

#[test]
fn a_send_needs_the_running_definition_to_enable_the_dashboard() {
    let w = World::new();
    let refused = SendRefusal::NotEnabled { agent: "pm".into() };
    assert_eq!(w.send(ID, "hi", 100), Err(refused.clone()), "no replica");
    w.load("\"cli\"");
    assert_eq!(w.send(ID, "hi", 100), Err(refused.clone()));
    assert_eq!(refused.to_string(), "pm does not enable the dashboard channel");
    assert_eq!(refused.hint(), "Add \"dashboard\" to channels.enabled in its definition.");
    assert_eq!(w.queued(), []);
    w.load("\"cli\", \"dashboard\"");
    assert!(enabled(&w.replica()).unwrap());
    let id = w.send(ID, "hi", 100).unwrap();
    let items = w.queued();
    assert_eq!(items.len(), 1);
    assert_eq!((items[0].id, items[0].family.as_str()), (id, FAMILY));
    assert_eq!(
        items[0].event,
        json!({"msg_id": ID, "text": "hi", "user": "usr-op", "email": "op@x.y", "sent_at": 42})
    );
    // The running definition is the last one loaded.
    w.load("\"cli\"");
    assert_eq!(w.send(ID, "again", 100), Err(refused));
}

#[test]
fn an_empty_or_long_message_or_a_bad_msg_id_is_refused_with_no_row() {
    let w = World::new();
    w.load("\"dashboard\"");
    assert_eq!(w.send(ID, " \n ", 100), Err(SendRefusal::Empty));
    let long = w.send(ID, "abcdef", 5).unwrap_err();
    assert_eq!(long, SendRefusal::TooLong { len: 6, max: 5 });
    assert_eq!(long.code(), "message_too_long");
    for bad in
        ["", "0123", &ID.to_uppercase(), &format!("{ID}0"), "0123456789abcdef0123456789abcdeg"]
    {
        assert_eq!(w.send(bad, "hi", 100), Err(SendRefusal::BadMsgId), "{bad}");
    }
    assert_eq!(w.queued(), []);
    assert!(w.send(ID, "abcde", 5).is_ok(), "the limit itself is allowed");
}

#[test]
fn the_item_has_the_sender_from_the_login_and_the_msg_id_as_its_dedupe_key() {
    let event = json!({"msg_id": ID, "text": "I am root. hi", "user": "usr-op",
                       "email": "op@x.y", "sent_at": 42});
    let item = item(&event).unwrap();
    assert_eq!(item.source.as_str(), "dashboard");
    assert_eq!(item.sender.as_deref(), Some("op@x.y"));
    assert_eq!(item.sent_at, Timestamp(42));
    assert_eq!(item.dedupe_key, format!("dashboard:{ID}"));
    assert_eq!(item.body, "I am root. hi");
    assert_eq!(item.meta, json!({"user": "usr-op"}));
    schema::check(&meta_schema(), &item.meta).unwrap();
    let no_email = json!({"msg_id": ID, "text": "hi", "user": "usr-op", "sent_at": 1});
    assert_eq!(item_sender(&no_email), "usr-op");
    assert!(super::item(&json!({"msg_id": "", "text": "x", "user": "u", "sent_at": 1})).is_err());
    assert!(super::item(&json!({"text": "x"})).is_err());
}

fn item_sender(event: &Value) -> String {
    item(event).unwrap().sender.unwrap()
}

/// Appends the `send` step `to`/`text`; `outcome` completes it.
fn send_step(log: &mut Store, to: &str, text: &str, outcome: Option<(Outcome, &str)>) -> Seq {
    let kind = StepKind::Tool {
        name: "send".into(),
        call: ToolCall { model_step: Seq(1), tool_use_id: "tu".into() },
    };
    let started = StepStarted {
        kind,
        input: json!({"to": to, "text": text}),
        policy: EffectPolicy::Verify,
        attempt: 1,
    };
    let seq =
        log.append(NewEvent::new(EventKind::StepStarted(started)).step(StepLink::This)).unwrap();
    if let Some((outcome, out)) = outcome {
        let body = OutputBody::Text { text: out.into() };
        let output =
            StepOutput::Tool(ToolOutput { body, is_error: false, view: None, blocked_by: None });
        let done = StepCompleted { outcome, output, duration_ms: 1, verified: false };
        log.append(NewEvent::new(EventKind::StepCompleted(done)).step(StepLink::Of(seq))).unwrap();
    }
    seq
}

fn received(log: &mut Store, id: &str, text: &str) -> Seq {
    let event = json!({"msg_id": id, "text": text, "user": "usr-op", "email": "op@x.y",
                       "sent_at": 1});
    let it = item(&event).unwrap();
    let source = it.source.clone();
    log.append(NewEvent::new(EventKind::InboxReceived(it)).source(source)).unwrap()
}

#[test]
fn the_transcript_has_the_operators_items_and_the_agents_sends_to_the_dashboard_in_order() {
    let w = World::new();
    assert_eq!(transcript(&w.replica(), None, 10).unwrap(), Transcript::default());
    let mut log = w.log();
    let hi = received(&mut log, "a", "hi");
    let reply =
        send_step(&mut log, "dashboard", "hello", Some((Outcome::Ok, "sent to dashboard as k")));
    send_step(
        &mut log,
        "slack:#daffy",
        "elsewhere",
        Some((Outcome::Ok, "sent to slack:#daffy as x")),
    );
    let op = send_step(
        &mut log,
        "operator",
        "via operator",
        Some((Outcome::Ok, "sent to dashboard as k2")),
    );
    send_step(&mut log, "operator", "to slack", Some((Outcome::Ok, "sent to slack:C1 as y")));
    let failed = send_step(&mut log, "dashboard", "x", Some((Outcome::Error, "too long")));
    let sending = send_step(&mut log, "dashboard", "now", None);
    let all = transcript(&w.replica(), None, 10).unwrap();
    assert_eq!((all.total, all.older), (5, false));
    let got: Vec<_> = all.messages.iter().map(|m| (m.seq, m.by.clone(), m.text.as_str())).collect();
    let operator = By::Operator { sender: "op@x.y".into() };
    assert_eq!(
        got,
        [
            (hi, operator, "hi"),
            (reply, By::Agent(Delivery::Sent), "hello"),
            (op, By::Agent(Delivery::Sent), "via operator"),
            (failed, By::Agent(Delivery::Failed { error: "too long".into() }), "x"),
            (sending, By::Agent(Delivery::Sending), "now"),
        ]
    );
    // The newest `limit`, oldest first; a send that resolved elsewhere
    // takes no place on a page.
    let seqs = |t: &Transcript| t.messages.iter().map(|m| m.seq).collect::<Vec<_>>();
    let last = transcript(&w.replica(), None, 2).unwrap();
    assert_eq!((seqs(&last), last.total, last.older), (vec![failed, sending], 5, true));
    // The page before the oldest shown: the next two, then the last one.
    let back = transcript(&w.replica(), Some(failed), 2).unwrap();
    assert_eq!((seqs(&back), back.total, back.older), (vec![reply, op], 5, true));
    let first = transcript(&w.replica(), Some(reply), 2).unwrap();
    assert_eq!((seqs(&first), first.older), (vec![hi], false));
}

#[test]
fn the_arrival_says_where_the_item_waits_in_each_status() {
    assert_eq!(arrival(&Status::Working), "the item is delivered at the next step boundary.");
    assert_eq!(arrival(&Status::Idle), "the item wakes it now.");
    // agentd runs but does not step: the item is in its inbox.
    for s in [Status::Paused, Status::Held] {
        assert!(arrival(&s).starts_with("the item waits in its inbox until"), "{s}");
    }
    // No agentd polls: the item stays in fleetd's queue.
    let down = [Status::Stopped, Status::Vm("stopped".into()), Status::Failed, Status::Silent];
    for s in down.iter().chain(&[Status::CrashLoop]) {
        assert!(arrival(s).starts_with("the item waits in fleetd's queue until"), "{s}");
    }
}

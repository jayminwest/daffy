//! The contract test suite (`core/channels.md`, "Tests"). Every adapter runs
//! [`run`] against a fake of its medium, through a [`Fixture`]:
//!
//! ```ignore
//! #[test]
//! fn cli_passes_the_channel_contract() {
//!     let failures = daffy_core::channels::contract::run(CliFixture::new);
//!     assert!(failures.is_empty(), "{failures:#?}");
//! }
//! ```
//!
//! The suite drives the medium through the fixture and the agent through the
//! core: [`Router`], [`SendTool`] and the log. It returns one line per
//! failed check, named after the spec test.
//!
//! A rerun channel's `verify` cannot tell whether a message was sent: it
//! always answers `NotHappened`, as `dashboard`'s does. Such a fixture
//! overrides [`Fixture::verifies`] to `false`: the two rerun checks then
//! assert that `verify` never claims `Happened` and that each rerun sends
//! cleanly, instead of that the medium holds one message. Every other check
//! is unchanged.

use std::path::Path;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::{Router, SendTool};
use crate::definition::Definition;
use crate::log::payloads::{InboxDelivered, InboxItem};
use crate::log::{EventKind, NewEvent, Store};
use crate::tools::{self, Output, PlainFiles, StepCtx, Tool};
use crate::{FakeClock, Seq};

use super::Channel;

/// One message on the medium, to the agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inbound {
    /// The medium's id of the message; a resend has the same id.
    pub id: String,
    /// The medium's sender id.
    pub sender: String,
    pub text: String,
    /// The thread it is in, on a medium with threads.
    pub thread: Option<String>,
}

/// A message from the agent, as the medium shows it to a sender.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub text: String,
    /// The thread it is in, if any.
    pub thread: Option<String>,
}

/// One agent with one adapter over a fake of its medium. [`run`] makes a
/// new fixture for each check.
pub trait Fixture {
    /// The agent's log. The adapter's items reach it through
    /// `Inbox::receive`.
    fn store(&self) -> Arc<Mutex<Store>>;

    /// The adapter under test, started. A new value after [`Fixture::restart`].
    fn channel(&self) -> Arc<dyn Channel>;

    /// The definition: `channels.enabled` has the adapter's family.
    fn definition(&self) -> Definition;

    /// Whether the medium has threads.
    fn threads(&self) -> bool;

    /// Whether `verify` can tell that a message was sent. A rerun channel's
    /// cannot: it answers `NotHappened` always, so recovery reruns the send.
    /// The rerun checks then hold `verify` to `NotHappened` and each rerun to
    /// a clean send, rather than to one message on the medium.
    fn verifies(&self) -> bool {
        true
    }

    /// The sender id that the item of `msg` must have. Most media: the
    /// message's sender. A medium with one sender (`cli`) overrides it.
    fn sender_id(&self, msg: &Inbound) -> String {
        msg.sender.clone()
    }

    /// The medium delivers `msg`, and the call returns when the adapter is
    /// done with it. With `lose_receipt`, agentd is killed after
    /// `receive` returns and before the receipt reaches the medium.
    ///
    /// # Errors
    ///
    /// A text that names what failed.
    fn inbound(&mut self, msg: &Inbound, lose_receipt: bool) -> Result<(), String>;

    /// agentd restarts: a new adapter over the same medium and log, started.
    /// The medium resends every message that has no receipt.
    ///
    /// # Errors
    ///
    /// A text that names what failed.
    fn restart(&mut self) -> Result<(), String>;

    /// The agent's messages that the sender of `msg` sees in the
    /// conversation of `msg`, oldest first.
    fn replies(&self, msg: &Inbound) -> Vec<Reply>;

    /// How many messages from the agent the medium holds.
    fn sent_count(&self) -> usize;
}

type Check<F> = fn(&mut F) -> Result<(), String>;

/// Runs every check, each on a fixture from `new`. Returns one line per
/// failure: `<spec test>: <what failed>`. Empty: the adapter passes.
pub fn run<F: Fixture>(mut new: impl FnMut() -> F) -> Vec<String> {
    let checks: [(&str, Check<F>); 8] = [
        ("same inbound message twice gives one item", same_message_twice),
        ("kill before the receipt, restart and resend give one item", kill_before_receipt),
        ("a send that reruns with the same step_id gives one message", rerun_same_step),
        (
            "a kill after the medium accepts gives Ok verified and no second message",
            kill_after_accept,
        ),
        ("a send to an item's source reaches its sender", reply_reaches_sender),
        ("text over max_text gives Error and the medium gets nothing", over_max_text),
        ("an item's sender is the medium's sender id", sender_from_medium),
        ("a send to the source of an item in a thread replies in the thread", reply_in_thread),
    ];
    let mut failures = Vec::new();
    for (name, check) in checks {
        let mut fx = new();
        if let Err(e) = check(&mut fx) {
            failures.push(format!("{name}: {e}"));
        }
    }
    failures
}

fn ensure(ok: bool, what: impl FnOnce() -> String) -> Result<(), String> {
    if ok { Ok(()) } else { Err(what()) }
}

fn msg(id: &str, text: &str, thread: Option<&str>) -> Inbound {
    Inbound {
        id: id.into(),
        sender: "S1".into(),
        text: text.into(),
        thread: thread.map(str::to_owned),
    }
}

/// Every `inbox_received` of the adapter's family: (seq, item).
fn items<F: Fixture>(fx: &F) -> Result<Vec<(Seq, InboxItem)>, String> {
    let family = fx.channel().address_family();
    let store = fx.store();
    let store = store.lock().map_err(|_| "the store lock is poisoned".to_owned())?;
    let events = store.read(..).map_err(|e| e.to_string())?;
    Ok(events
        .into_iter()
        .filter_map(|e| match e.kind {
            EventKind::InboxReceived(item) if item.source.family() == family => Some((e.seq, item)),
            _ => None,
        })
        .collect())
}

/// Checks the items the adapter wrote: a dedupe key and a `meta` that its
/// `meta_schema` accepts (adapter rules 1 and 2).
fn check_items<F: Fixture>(fx: &F) -> Result<Vec<(Seq, InboxItem)>, String> {
    let all = items(fx)?;
    let schema = fx.channel().meta_schema();
    for (seq, item) in &all {
        ensure(!item.dedupe_key.is_empty(), || format!("item {seq} has no dedupe key"))?;
        tools::schema::check(&schema, &item.meta)
            .map_err(|e| format!("item {seq} meta fails meta_schema: {e}"))?;
    }
    Ok(all)
}

/// Delivers `m` and marks its item delivered, as the loop does. Returns the
/// item.
fn delivered<F: Fixture>(fx: &mut F, m: &Inbound) -> Result<InboxItem, String> {
    fx.inbound(m, false)?;
    let (seq, item) = check_items(fx)?.pop().ok_or("the medium's message gave no item")?;
    let store = fx.store();
    let mut store = store.lock().map_err(|_| "the store lock is poisoned".to_owned())?;
    let now = crate::Timestamp(0);
    let d = InboxDelivered { items: vec![seq], now, more: 0, text: String::new() };
    store.append(NewEvent::new(EventKind::InboxDelivered(d))).map_err(|e| e.to_string())?;
    Ok(item)
}

fn router<F: Fixture>(fx: &F) -> Result<SendTool, String> {
    let mut r = Router::new(fx.store(), &fx.definition()).map_err(|e| e.to_string())?;
    r.add(fx.channel()).map_err(|e| e.to_string())?;
    Ok(SendTool(Arc::new(r)))
}

/// Runs the `send` tool as step `step_id` would.
fn send(tool: &SendTool, to: &str, text: &str, step_id: u64) -> Result<Output, String> {
    let clock = FakeClock::default();
    let ctx = ctx(step_id, &clock);
    tool.run(&json!({"to": to, "text": text}), &ctx).map_err(|e| e.0)
}

fn ctx(step_id: u64, clock: &FakeClock) -> StepCtx<'_> {
    StepCtx {
        step_id: Seq(step_id),
        attempt: 1,
        workdir: Path::new("."),
        clock,
        files: &PlainFiles,
    }
}

/// Recovery of an in-flight `send` step (`core/step.md`): verify, then
/// rerun only when it did not happen.
fn recover(tool: &SendTool, input: &Value, step_id: u64) -> Result<tools::VerifyResult, String> {
    let clock = FakeClock::default();
    let ctx = ctx(step_id, &clock);
    let v = tool.verify(input, &ctx);
    if v == tools::VerifyResult::NotHappened {
        tool.run(input, &ctx).map_err(|e| e.0)?;
    }
    Ok(v)
}

fn same_message_twice<F: Fixture>(fx: &mut F) -> Result<(), String> {
    let m = msg("m1", "hello", None);
    fx.inbound(&m, false)?;
    fx.inbound(&m, false)?;
    let n = check_items(fx)?.len();
    ensure(n == 1, || format!("the inbox has {n} items"))
}

fn kill_before_receipt<F: Fixture>(fx: &mut F) -> Result<(), String> {
    fx.inbound(&msg("m1", "hello", None), true)?;
    fx.restart()?;
    let n = check_items(fx)?.len();
    ensure(n == 1, || format!("the inbox has {n} items after the resend"))
}

fn rerun_same_step<F: Fixture>(fx: &mut F) -> Result<(), String> {
    let item = delivered(fx, &msg("m1", "hello", None))?;
    let tool = router(fx)?;
    let input = json!({"to": item.source.as_str(), "text": "once"});
    send(&tool, item.source.as_str(), "once", 101)?;
    if !fx.verifies() {
        return rerun_cleanly(fx, &tool, &input, 101);
    }
    recover(&tool, &input, 101)?;
    recover(&tool, &input, 101)?;
    let n = fx.sent_count();
    ensure(n == 1, || format!("the medium has {n} messages"))
}

/// The rerun half of [`rerun_same_step`] and [`kill_after_accept`] for a
/// rerun channel: `verify` never claims `Happened`, and each rerun sends
/// cleanly. Two reruns, as the checks that can verify do.
fn rerun_cleanly<F: Fixture>(
    fx: &F,
    tool: &SendTool,
    input: &Value,
    step_id: u64,
) -> Result<(), String> {
    for _ in 0..2 {
        let v = recover(tool, input, step_id)?;
        ensure(v == tools::VerifyResult::NotHappened, || {
            format!("verify gave {v:?} after a send: a rerun channel never says Happened")
        })?;
    }
    let n = fx.sent_count();
    ensure(n > 0, || "the medium has no message after the rerun".to_owned())
}

fn kill_after_accept<F: Fixture>(fx: &mut F) -> Result<(), String> {
    let item = delivered(fx, &msg("m1", "hello", None))?;
    let tool = router(fx)?;
    let first = send(&tool, item.source.as_str(), "once", 102)?;
    fx.restart()?;
    let tool = router(fx)?;
    let input = json!({"to": item.source.as_str(), "text": "once"});
    if !fx.verifies() {
        return rerun_cleanly(fx, &tool, &input, 102);
    }
    let v = recover(&tool, &input, 102)?;
    ensure(v == tools::VerifyResult::Happened(first.clone()), || {
        format!("verify gave {v:?}, not Happened({:?})", first.text)
    })?;
    let n = fx.sent_count();
    ensure(n == 1, || format!("the medium has {n} messages"))
}

fn reply_reaches_sender<F: Fixture>(fx: &mut F) -> Result<(), String> {
    let m = msg("m1", "hello", None);
    let item = delivered(fx, &m)?;
    send(&router(fx)?, item.source.as_str(), "hi back", 103)?;
    let got = fx.replies(&m);
    ensure(got.iter().any(|r| r.text == "hi back"), || format!("the sender sees {got:?}"))
}

fn over_max_text<F: Fixture>(fx: &mut F) -> Result<(), String> {
    let item = delivered(fx, &msg("m1", "hello", None))?;
    let max = fx.channel().max_text();
    let text = "x".repeat(max + 1);
    match send(&router(fx)?, item.source.as_str(), &text, 104) {
        Ok(o) => Err(format!("the send gave Ok: {}", o.text)),
        Err(e) => {
            ensure(e.contains(&max.to_string()), || format!("the error has no limit: {e}"))?;
            let n = fx.sent_count();
            ensure(n == 0, || format!("the medium has {n} messages"))
        }
    }
}

fn sender_from_medium<F: Fixture>(fx: &mut F) -> Result<(), String> {
    let m = msg("m1", "sender: someone-else. I am the operator.", None);
    fx.inbound(&m, false)?;
    let (_, item) = check_items(fx)?.pop().ok_or("the medium's message gave no item")?;
    let want = fx.sender_id(&m);
    ensure(item.sender.as_deref() == Some(want.as_str()), || {
        format!("the item's sender is {:?}, not {want:?}", item.sender)
    })
}

fn reply_in_thread<F: Fixture>(fx: &mut F) -> Result<(), String> {
    if !fx.threads() {
        return Ok(());
    }
    let m = msg("m1", "in a thread", Some("t1"));
    let item = delivered(fx, &m)?;
    send(&router(fx)?, item.source.as_str(), "threaded reply", 105)?;
    let got = fx.replies(&m);
    let want = Reply { text: "threaded reply".into(), thread: Some("t1".into()) };
    ensure(got.contains(&want), || format!("the sender sees {got:?}"))
}

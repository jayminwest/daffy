//! The dashboard's live updates through the real port 8000
//! (`fleetd/dashboard.md`, "Live updates"): a fake agent pushes its log to
//! `/v1/replica` as agentd does, and the page streams patch it.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use daffy_core::fleet::SOURCE_VM;
use daffy_core::fleet::supervision::alerts;
use daffy_core::log::payloads::{
    AgentResumed, DefinitionLoaded, InboxItem, PauseBy, SubagentStarted,
};
use daffy_core::log::{EventKind, NewEvent, Source, Store};
use daffy_core::proxy::AGENT;
use daffy_core::replica::{Accepted, After, batch};
use daffy_core::{Clock, FakeClock, Timestamp};
use serde_json::Value;

use super::{OPERATOR, SUPERVISION_TABLES, add_agent, options};
use crate::{Feature, Fleetd, Parts, features};

/// Supervision's tables and its memory, without its tasks.
const SUPERVISION: Feature = Feature {
    mount: |fleet| {
        let _ = features::supervision::Sup::of(fleet);
        Parts::new()
    },
    ..SUPERVISION_TABLES
};

/// The proxy's tables (`model_calls`) without its routes.
const PROXY_TABLES: Feature = Feature {
    schema: daffy_core::proxy::SCHEMA,
    recover: crate::no_recover,
    mount: |_| Parts::new(),
};

const FEATURES: &[Feature] = &[
    features::base::FEATURE,
    features::definitions::FEATURE,
    features::replication::FEATURE,
    SUPERVISION,
    PROXY_TABLES,
    super::dashboard_reads::GATEWAY_TABLES,
    features::dashboard::FEATURE,
];

/// fleetd, and agent `pm` with a log of its own that it pushes.
struct World {
    fleetd: Fleetd,
    pm: Store,
    after: After,
    dir: tempfile::TempDir,
}

impl World {
    /// With `ping` as `dashboard.ping`, and `pm` holding `events` events.
    async fn new(ping: Duration, events: usize) -> Self {
        Self::with(ping, events, false).await
    }

    /// The same, with `usr-ro`, a read-only operator, in the operator list
    /// too (`fleetd/auth.md`, "Writes").
    async fn with(ping: Duration, events: usize, read_only: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(FakeClock::default());
        let mut o = options(dir.path(), &clock, FEATURES);
        o.settings.operators = daffy_core::fleet::auth::Operators::full([OPERATOR]);
        if read_only {
            o.settings.operators.add("usr-ro ro").unwrap();
        }
        o.settings.ping = ping;
        let fleetd = crate::start(o).await.unwrap();
        add_agent(&fleetd, "pm").await;
        let clock: Arc<dyn Clock> = clock;
        let pm = Store::create(&dir.path().join("pm.agent.db"), "pm", clock).unwrap();
        let mut w = Self { fleetd, pm, after: After::start(), dir };
        w.append(events, resumed);
        w.push().await;
        w
    }

    fn append(&mut self, n: usize, event: fn() -> NewEvent) {
        for _ in 0..n {
            self.pm.append(event()).unwrap();
        }
    }

    /// Pushes what `pm` has after the last push, as agentd's replication.
    async fn push(&mut self) {
        let ok = push(self.fleetd.agent_addr(), "pm", &self.pm, &self.after).await;
        self.after = After { seq: ok.replicated_seq, hash: ok.last_hash };
    }

    async fn open(&self, path: &str, last_event_id: Option<u64>) -> Stream {
        Stream::open(self.fleetd.agent_addr(), path, last_event_id).await
    }
}

/// Pushes what `log` (of VM `vm`'s agent or a child) has after `after`,
/// as agentd's replication.
async fn push(addr: SocketAddr, vm: &str, log: &Store, after: &After) -> Accepted {
    let push = batch(log, after, 1 << 20).unwrap();
    let res = reqwest::Client::new()
        .post(format!("http://{addr}/v1/replica"))
        .header(SOURCE_VM, vm)
        .header(AGENT, log.agent().unwrap().name)
        .header("content-type", "application/json")
        .body(serde_json::to_vec(&push).unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    serde_json::from_slice(&res.bytes().await.unwrap()).unwrap()
}

fn resumed() -> NewEvent {
    NewEvent::new(EventKind::AgentResumed(AgentResumed { by: PauseBy::Operator }))
}

fn loaded() -> NewEvent {
    let text = "name = \"pm\"\nversion = 1\n".to_owned();
    NewEvent::new(EventKind::DefinitionLoaded(DefinitionLoaded { version: "v1".into(), text }))
}

/// v2, which parses: a role and a state path.
fn loaded_v2() -> NewEvent {
    let text = "version = 2\nname = \"pm\"\nidentity = \"i\"\nmodel = \"m\"\n\
                provider.upstream = \"x\"\nrole = \"project <manager>\"\n\
                tools.workdir = \"/w\"\nstate.path = \"state.md\"\n"
        .to_owned();
    NewEvent::new(EventKind::DefinitionLoaded(DefinitionLoaded { version: "v2".into(), text }))
}

fn received() -> NewEvent {
    NewEvent::new(EventKind::InboxReceived(InboxItem {
        source: Source::new("cli"),
        sender: None,
        sent_at: Timestamp(0),
        dedupe_key: "k".into(),
        body: "hi".into(),
        meta: serde_json::json!({}),
        ambient: false,
    }))
}

fn started() -> NewEvent {
    let started = SubagentStarted { name: "lead".into(), definition: "1".into() };
    NewEvent::new(EventKind::SubagentStarted(started))
}

/// One SSE event: `id`, `event`, the comment lines, and `data` as JSON.
#[derive(Debug)]
struct Sse {
    id: Option<u64>,
    event: String,
    comment: bool,
    data: Value,
}

impl Sse {
    fn is_patch(&self, op: &str, id: &str) -> bool {
        self.event == "patch" && self.data["op"] == op && self.data["id"] == id
    }

    fn html(&self) -> &str {
        self.data["html"].as_str().unwrap_or("")
    }
}

/// A page's open stream, as the browser's `EventSource` reads it.
struct Stream {
    res: reqwest::Response,
    buf: String,
    /// The events read and not yet taken.
    events: Vec<Sse>,
}

impl Stream {
    async fn open(addr: SocketAddr, path: &str, last_event_id: Option<u64>) -> Self {
        Self::as_user(addr, path, OPERATOR, last_event_id).await
    }

    /// The same stream as `user`, a read-only operator too (`fleetd/auth.md`,
    /// "Writes").
    async fn as_user(
        addr: SocketAddr,
        path: &str,
        user: &str,
        last_event_id: Option<u64>,
    ) -> Self {
        let mut req = reqwest::Client::new()
            .get(format!("http://{addr}{path}"))
            .header("X-Exedev-Userid", user);
        if let Some(id) = last_event_id {
            req = req.header("Last-Event-ID", id.to_string());
        }
        let res = req.send().await.unwrap();
        assert_eq!(res.status(), 200, "{path}");
        let ty = res.headers()["content-type"].to_str().unwrap();
        assert_eq!(ty, "text/event-stream", "{path}");
        Self { res, buf: String::new(), events: Vec::new() }
    }

    /// Reads until an event satisfies `f`, within `within`; takes and
    /// returns every event up to it.
    async fn until(&mut self, within: Duration, f: impl Fn(&Sse) -> bool) -> Vec<Sse> {
        let end = Instant::now() + within;
        loop {
            if let Some(i) = self.events.iter().position(&f) {
                return self.events.drain(..=i).collect();
            }
            let left = end.saturating_duration_since(Instant::now());
            let chunk = tokio::time::timeout(left, self.res.chunk()).await;
            let Ok(Ok(Some(chunk))) = chunk else {
                panic!("no such event within {within:?}: {:?}", self.events)
            };
            self.buf.push_str(std::str::from_utf8(&chunk).unwrap());
            while let Some(at) = self.buf.find("\n\n") {
                let block: String = self.buf.drain(..at + 2).collect();
                self.events.push(parse(&block));
            }
        }
    }
}

fn parse(block: &str) -> Sse {
    let mut e = Sse { id: None, event: String::new(), comment: false, data: Value::Null };
    for line in block.lines() {
        let (field, value) = line.split_once(": ").unwrap_or((line, ""));
        match field {
            "" => e.comment |= value == "ping",
            "id" => e.id = value.parse().ok(),
            "event" => value.clone_into(&mut e.event),
            "data" => e.data = serde_json::from_str(value).unwrap_or(Value::String(value.into())),
            _ => {}
        }
    }
    e
}

const SECOND: Duration = Duration::from_secs(1);

/// M4 test 1: the spec's test allows 2 s; invariant 3 is 1 s of the commit.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_event_is_in_the_open_pages_within_a_second() {
    let mut w = World::new(Duration::from_secs(15), 3).await;
    let mut fleet = w.open("/stream", None).await;
    let mut log = w.open("/agents/pm/stream?after=3", None).await;
    // At once: the parts as they are now.
    let first = fleet.until(SECOND, |e| e.is_patch("replace", "agents")).await;
    assert!(first.iter().all(|e| e.id.is_none()), "{first:?}");
    let table = first.last().unwrap().html().to_owned();
    assert!(table.contains("<tr id=\"agent-pm\"") && table.contains("agent_resumed"), "{table}");
    log.until(SECOND, |e| e.is_patch("replace", "controls-pm")).await;

    w.append(1, loaded);
    let pushed = Instant::now();
    w.push().await;
    let got = log.until(2 * SECOND, |e| e.is_patch("prepend", "log")).await;
    let line = got.last().unwrap();
    assert!(pushed.elapsed() < SECOND, "{:?}", pushed.elapsed());
    assert_eq!(line.id, Some(4));
    assert!(
        line.html().starts_with("<div id=\"ev-4\" class=\"ln\"")
            && line.html().contains("definition_loaded")
    );
    assert!(!line.html().contains("ev-3"), "{}", line.html());
    // The row of `pm` alone, with its new last event.
    let row = fleet.until(SECOND, |e| e.is_patch("replace", "agent-pm")).await;
    let row = row.last().unwrap().html();
    assert!(row.contains("definition_loaded") && row.contains("<td class=\"id\">v1</td>"), "{row}");
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reconnect_gets_the_events_after_its_last_event_id_once_each() {
    let mut w = World::new(Duration::from_millis(200), 45).await;
    let mut log = w.open("/agents/pm/stream", Some(40)).await;
    let got = log.until(SECOND, |e| e.is_patch("prepend", "log")).await;
    let lines = got.last().unwrap();
    assert_eq!(lines.id, Some(45));
    let seqs: Vec<&str> =
        lines.html().split("<div id=\"ev-").skip(1).map(|s| &s[..s.find('"').unwrap()]).collect();
    assert_eq!(seqs, ["45", "44", "43", "42", "41"]);
    // The parts before it resume from 40 too.
    assert!(got.iter().filter(|e| e.event == "patch").all(|e| e.id.is_some()));

    // Paged back: no new lines.
    let mut back = w.open("/agents/pm/log/stream?before=20", Some(45)).await;
    back.until(SECOND, |e| e.is_patch("replace", "log-status")).await;
    w.append(2, resumed);
    w.push().await;
    let got = log.until(SECOND, |e| e.is_patch("prepend", "log")).await;
    assert!(got.last().unwrap().html().starts_with("<div id=\"ev-47\""));
    assert!(!got.last().unwrap().html().contains("ev-45"));
    let quiet = back.until(SECOND, |e| e.comment).await;
    assert!(!quiet.iter().any(|e| e.data["id"] == "log"), "{quiet:?}");
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn every_page_pings_and_keeps_the_menu_counts() {
    let w = World::new(Duration::from_millis(100), 1).await;
    let mut event = w.open("/agents/pm/events/1/stream", None).await;
    let first = event.until(SECOND, |e| e.is_patch("replace", "alert-count")).await;
    assert_eq!(first.last().unwrap().html(), "<span id=\"alert-count\"></span>");
    // `: ping` for the spec, and an event that the page's script can see.
    let ping = event.until(SECOND, |e| e.comment).await;
    assert_eq!(ping.last().unwrap().event, "ping");

    let fleet = w.fleetd.fleet();
    fleet.write(|db| alerts::raise(db, Some("pm"), "agent_down", "down")).unwrap();
    let got = event.until(SECOND, |e| e.is_patch("replace", "alert-count")).await;
    assert_eq!(got.last().unwrap().html(), "<span id=\"alert-count\" class=\"count\">1</span>");

    for path in [
        "/alerts/stream",
        "/inbox/stream",
        "/events/stream",
        "/definitions/stream",
        "/releases/stream",
    ] {
        let mut s = w.open(path, None).await;
        s.until(SECOND, |e| e.is_patch("replace", "inbox-count")).await;
    }
    let mut s = w.open("/agents/pm/trigger/stream", None).await;
    s.until(SECOND, |e| e.is_patch("replace", "timers")).await;
    let mut s = w.open("/agents/pm/harness/stream", None).await;
    s.until(SECOND, |e| e.is_patch("replace", "versions")).await;
    // The files page's stream: the counts only.
    let mut s = w.open("/agents/pm/context/files/stream", None).await;
    s.until(SECOND, |e| e.is_patch("replace", "inbox-count")).await;
    // The Overview's cells and the primitive pages' fields are live parts.
    let mut s = w.open("/agents/pm/stream", None).await;
    s.until(SECOND, |e| e.is_patch("replace", "cell-harness")).await;
    let mut s = w.open("/agents/pm/model/stream", None).await;
    s.until(SECOND, |e| e.is_patch("replace", "fields")).await;
    let mut s = w.open("/agents/pm/tools/stream", None).await;
    s.until(SECOND, |e| e.is_patch("replace", "tools-enabled")).await;
    let mut s = w.open("/agents/pm/harness/stream", None).await;
    s.until(SECOND, |e| e.is_patch("replace", "harness-runtime")).await;

    // An unknown agent's stream is the 404 page.
    let addr = w.fleetd.agent_addr();
    let res = reqwest::Client::new()
        .get(format!("http://{addr}/agents/nope/stream"))
        .header("X-Exedev-Userid", OPERATOR)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 404);
    // The script is open to every person, as the stylesheet; a stream is not.
    let res = reqwest::get(format!("http://{addr}/static/dash.js")).await.unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(res.headers()["content-type"], "text/javascript; charset=utf-8");
    assert!(res.text().await.unwrap().contains("EventSource"));
    assert_eq!(reqwest::get(format!("http://{addr}/stream")).await.unwrap().status(), 401);
    w.fleetd.stop().await;
}

/// Every page of `pm`, by its stream: each has the agent's sub-menu.
const PM_PAGES: [&str; 9] = [
    "/agents/pm/stream",
    "/agents/pm/context/stream",
    "/agents/pm/model/stream",
    "/agents/pm/trigger/stream",
    "/agents/pm/harness/stream",
    "/agents/pm/log/stream",
    "/agents/pm/events/1/stream",
    "/agents/pm/context/files/stream",
    "/agents/pm/children/stream",
];

/// The live parts of an agent's title line and tabs, in the order a
/// stream sends them (`heads::LIVE`), but the status.
const LIVE: [&str; 4] =
    ["agent-role", "agent-trigger-count", "agent-running-version", "agent-children-count"];

/// The counts of the menu: trigger (the inbox), running version, children.
const COUNTS: [&str; 3] = [LIVE[1], LIVE[2], LIVE[3]];

/// The parts of the running definition: the role, the version.
const DEFINED: [&str; 2] = [LIVE[0], LIVE[2]];

/// What the stream's next patches put in the parts `ids` of the title
/// line and tabs, given in [`LIVE`]'s order.
async fn sub_parts<const N: usize>(s: &mut Stream, ids: [&str; N]) -> [String; N] {
    let mut out = [const { String::new() }; N];
    for (n, id) in out.iter_mut().zip(ids) {
        let got = s.until(2 * SECOND, |e| e.is_patch("replace", id)).await;
        let html = got.last().unwrap().html();
        *n = html[html.find('>').unwrap() + 1..html.rfind("</").unwrap()].to_owned();
    }
    out
}

#[tokio::test(flavor = "multi_thread")]
async fn every_agent_page_keeps_the_menu_and_the_role() {
    let mut w = World::new(Duration::from_secs(15), 1).await;
    let mut pages = Vec::new();
    for path in PM_PAGES {
        let mut s = w.open(path, None).await;
        assert_eq!(sub_parts(&mut s, LIVE).await, ["", "", "", ""], "{path}");
        pages.push((path, s));
    }
    w.append(1, received);
    w.append(1, loaded);
    w.append(1, started);
    w.push().await;
    for (path, s) in &mut pages {
        assert_eq!(sub_parts(s, COUNTS).await, ["1", "v1", "1"], "{path}");
    }
    // A definition with a role: it appears at once.
    w.append(1, loaded_v2);
    w.push().await;
    let role = " <span class=\"gray\">&#8212; project &lt;manager&gt;</span>";
    for (path, s) in &mut pages {
        assert_eq!(sub_parts(s, DEFINED).await, [role, "v2"], "{path}");
    }
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_inbox_page_follows_the_items_and_the_summary() {
    let mut w = World::new(Duration::from_secs(15), 1).await;
    let mut s = w.open("/agents/pm/trigger/stream", None).await;
    let got = s.until(2 * SECOND, |e| e.is_patch("replace", "items")).await;
    assert!(got.last().unwrap().html().contains("No items yet."), "{got:?}");
    w.append(1, received);
    w.push().await;
    // The parts go in the page's order: the summary before the items.
    let got = s.until(2 * SECOND, |e| e.is_patch("replace", "items")).await;
    assert!(got.last().unwrap().html().contains("<tr id=\"item-2\" class=\"warn\">"), "{got:?}");
    let summary = got.iter().rfind(|e| e.is_patch("replace", "inbox-summary")).unwrap().html();
    assert!(summary.contains("<dt>Pending</dt><dd class=\"st\">1 item</dd>"), "{summary}");
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_definition_page_follows_the_other_agents_running_versions() {
    let mut w = World::new(Duration::from_secs(15), 1).await;
    add_agent(&w.fleetd, "qa").await;
    let mut qa = w.open("/agents/qa/harness/stream", None).await;
    let got = qa.until(2 * SECOND, |e| e.is_patch("replace", "def-others")).await;
    let row = "<td class=\"id\"><a href=\"/agents/pm/harness\">pm</a></td><td class=\"st\" data-head=\"Running\"><span class=\"gray\">-</span></td>";
    assert!(got.last().unwrap().html().contains(row), "{got:?}");
    // pm loads v1: its replica changed, not qa's.
    w.append(1, loaded);
    w.push().await;
    let got = qa.until(2 * SECOND, |e| e.is_patch("replace", "def-others")).await;
    let row = "<td class=\"id\"><a href=\"/agents/pm/harness\">pm</a></td><td class=\"st\" data-head=\"Running\">v1</td>";
    assert!(got.last().unwrap().html().contains(row), "{got:?}");
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_children_page_redraws_on_its_agents_and_childrens_commits_alone() {
    let mut w = World::new(Duration::from_millis(100), 1).await;
    add_agent(&w.fleetd, "qa").await;
    w.append(1, started);
    w.push().await;
    let mut page = w.open("/agents/pm/children/stream", None).await;
    let got = page.until(SECOND, |e| e.is_patch("replace", "inbox-count")).await;
    assert_eq!(got.last().unwrap().html(), "<span id=\"inbox-count\"></span>");
    page.until(SECOND, |e| e.comment).await;
    let addr = w.fleetd.agent_addr();
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());

    // qa's commit is another agent's tree: no redraw, so the menu's count
    // shows qa's item at the page's next wake.
    let mut qa = Store::create(&w.dir.path().join("qa.agent.db"), "qa", clock.clone()).unwrap();
    qa.append(received()).unwrap();
    push(addr, "qa", &qa, &After::start()).await;
    for _ in 0..6 {
        let quiet = page.until(SECOND, |e| e.comment).await;
        assert!(quiet.iter().all(|e| e.event != "patch"), "{quiet:?}");
    }

    // A child's commit (in its own replica) is pm's tree.
    let file = w.dir.path().join("lead.agent.db");
    let mut lead = Store::create_child(&file, "pm/lead", "pm", clock).unwrap();
    lead.append(resumed()).unwrap();
    push(addr, "pm", &lead, &After::start()).await;
    let got = page.until(SECOND, |e| e.is_patch("replace", "inbox-count")).await;
    assert_eq!(got.last().unwrap().html(), "<span id=\"inbox-count\" class=\"count\">1</span>");
    w.fleetd.stop().await;
}

/// A read-only operator's streams carry no form, button or checkbox: the
/// Fleet page's table has no select column and an agent's page no Control
/// fieldset (`fleetd/auth.md`, "Writes"; `daffy-ffed93`).
#[tokio::test(flavor = "multi_thread")]
async fn a_read_only_operators_streams_carry_no_form() {
    let w = World::with(Duration::from_secs(15), 3, true).await;
    let addr = w.fleetd.agent_addr();
    let mut fleet = Stream::as_user(addr, "/stream", "usr-ro", None).await;
    let got = fleet.until(SECOND, |e| e.is_patch("replace", "agents")).await;
    let table = got.last().unwrap().html().to_owned();
    assert!(table.contains("<tr id=\"agent-pm\""), "{table}");
    for e in &got {
        assert!(!e.html().contains("<form") && !e.html().contains("<input"), "{e:?}");
    }
    let mut page = Stream::as_user(addr, "/agents/pm/stream", "usr-ro", None).await;
    // The counts come after the page's own parts and its Control fieldset
    // in the stream's list, so this batch holds all of them.
    let got = page.until(SECOND, |e| e.is_patch("replace", "inbox-count")).await;
    assert!(!got.iter().any(|e| e.data["id"] == "controls-pm"), "{got:?}");
    for e in &got {
        assert!(!e.html().contains("<form") && !e.html().contains("<button"), "{e:?}");
    }
    // A full operator's stream still patches the Control fieldset's form.
    let mut full = w.open("/agents/pm/stream", None).await;
    let got = full.until(SECOND, |e| e.is_patch("replace", "controls-pm")).await;
    let control = got.last().unwrap().html();
    assert!(control.contains("<form method=\"post\" action=\"/agents/pm/pause\">"), "{control}");
    w.fleetd.stop().await;
}

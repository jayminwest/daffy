//! The dashboard's read pages through the real port 8000
//! (`fleetd/dashboard.md`, "Fleet page", "Agent log page", "Pages"): each
//! agent's replica is made by a push from an agent log, as replication
//! makes it.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use daffy_core::fleet::procedures::notify::ProcPush;
use daffy_core::fleet::supervision::{acks, alerts};
use daffy_core::fleet::{Actor, AgentName};
use daffy_core::log::payloads::{
    DefinitionLoaded, EffectPolicy, InboxItem, StepKind, StepStarted, TimerSet,
};
use daffy_core::log::{EventKind, NewEvent, Source, StepLink, Store};
use daffy_core::procedure::journal::RunId;
use daffy_core::replica::{self, After, Replica, batch};
use daffy_core::{Clock, FakeClock, Timestamp};
use serde_json::json;

use super::{OPERATOR, SUPERVISION_TABLES, add_agent, options, socket};
use crate::{Feature, Fleetd, Parts, Settings, features};

/// The proxy's tables (`model_calls`: cost and cache) without its routes.
pub(super) const PROXY_TABLES: Feature = Feature {
    schema: daffy_core::proxy::SCHEMA,
    recover: crate::no_recover,
    mount: |_| Parts::new(),
};

/// The gateway's tables (the Tools pages) without its routes and tasks.
pub(super) const GATEWAY_TABLES: Feature = Feature {
    schema: daffy_core::fleet::gateway::SCHEMA,
    recover: crate::no_recover,
    mount: |_| Parts::new(),
};

/// Supervision's tables and its memory from the start (an agent never
/// heard from is silent after `silent_after`), without its tasks.
const SUPERVISION: Feature = Feature {
    mount: |fleet| {
        let _ = features::supervision::Sup::of(fleet);
        Parts::new()
    },
    ..SUPERVISION_TABLES
};

const FEATURES: &[Feature] = &[
    features::base::FEATURE,
    features::definitions::FEATURE,
    SUPERVISION,
    PROXY_TABLES,
    GATEWAY_TABLES,
    features::inbound::FEATURE,
    features::chat::FEATURE,
    features::dashboard::FEATURE,
    features::procedures::FEATURE,
    features::procedures::RUNS,
    features::procedure_vms::FEATURE,
    features::proc_runner::FEATURE,
    features::proc_runner::LOGS,
    features::proc_caps::FEATURE,
];

pub(super) struct World {
    pub(super) fleetd: Fleetd,
    pub(super) clock: Arc<FakeClock>,
    dir: tempfile::TempDir,
}

impl World {
    /// fleetd with `page_events` log lines per page.
    async fn new(page_events: u32) -> Self {
        Self::with(page_events, |_| {}).await
    }

    /// fleetd with `page_events` log lines per page and the settings
    /// `settings` changes.
    pub(super) async fn with(page_events: u32, settings: impl FnOnce(&mut Settings)) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(FakeClock::default());
        let mut o = options(dir.path(), &clock, FEATURES);
        o.settings.operators = daffy_core::fleet::auth::Operators::full([OPERATOR]);
        o.settings.page_events = page_events;
        settings(&mut o.settings);
        let fleetd = crate::start(o).await.unwrap();
        Self { fleetd, clock, dir }
    }

    /// `agent`'s replica (or a child's, by its path): `events` pushed from
    /// a log of their own.
    pub(super) fn replica(&self, agent: &str, events: Vec<NewEvent>) {
        let clock: Arc<dyn Clock> = self.clock.clone();
        let log_dir = tempfile::tempdir().unwrap();
        let file = log_dir.path().join("a.db");
        let mut log = match agent.rsplit_once('/') {
            Some((parent, _)) => Store::create_child(&file, agent, parent, clock.clone()).unwrap(),
            None => Store::create(&file, agent, clock.clone()).unwrap(),
        };
        for e in events {
            log.append(e).unwrap();
        }
        let file = replica::file(self.dir.path(), agent);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let mut r = Replica::create(&file, 1, clock).unwrap();
        r.accept(agent, &batch(&log, &After::start(), 1 << 20).unwrap()).unwrap();
    }

    pub(super) async fn get(&self, path: &str) -> (u16, String) {
        get(self.fleetd.agent_addr(), path).await
    }
}

async fn get(addr: SocketAddr, path: &str) -> (u16, String) {
    let res = reqwest::Client::new()
        .get(format!("http://{addr}{path}"))
        .header("X-Exedev-Userid", OPERATOR)
        .send()
        .await
        .unwrap();
    (res.status().as_u16(), res.text().await.unwrap())
}

pub(super) fn item(body: &str) -> NewEvent {
    NewEvent::new(EventKind::InboxReceived(InboxItem {
        source: Source::new("cli"),
        sender: Some("me@x.y".into()),
        sent_at: Timestamp(0),
        dedupe_key: body.into(),
        body: body.into(),
        meta: json!({}),
        ambient: false,
    }))
}

pub(super) fn loaded(version: u64) -> NewEvent {
    NewEvent::new(EventKind::DefinitionLoaded(DefinitionLoaded {
        version: format!("v{version}"),
        text: format!("version = {version}\nname = \"x\"\n"),
    }))
}

pub(super) fn tool_step() -> NewEvent {
    NewEvent::new(EventKind::StepStarted(StepStarted {
        kind: StepKind::Tool {
            name: "bash".into(),
            call: daffy_core::log::payloads::ToolCall {
                model_step: daffy_core::Seq(1),
                tool_use_id: "t".into(),
            },
        },
        input: json!({"command": "sleep 1"}),
        policy: EffectPolicy::Rerun,
        attempt: 1,
    }))
    .step(StepLink::This)
}

/// The `<tr>` of `agent` in the agents table.
fn row<'a>(page: &'a str, agent: &str) -> &'a str {
    let start = page.find(&format!("<tr id=\"agent-{agent}\"")).unwrap_or_else(|| panic!("{page}"));
    let len = page[start..].find("</tr>").unwrap();
    &page[start..start + len]
}

/// The Fleet page below 700 px: who needs the operator and why, then who
/// works; the replication row, the open alerts, the table and the bulk
/// buttons behind "All 4 agents".
fn phone_lists(page: &str) {
    let phone = &page[page.find("<div id=\"phone-fleet\" class=\"narrow\">").unwrap()..];
    let phone = &phone[..phone.find("</p>\n</div>").unwrap()];
    for part in [
        "<h2>Need attention (2)</h2>",
        "<tr class=\"bad\"><td class=\"prose\"><a href=\"/agents/zed\"><b>zed</b></a>\
         <div class=\"small gray\">no contact 1m</div></td><td class=\"st\"><span class=\"redb\">SILENT</span></td>\
         <td class=\"time\">1m</td></tr>",
        "<tr class=\"warn\"><td class=\"prose\"><a href=\"/agents/ann\"><b>ann</b></a>\
         <div class=\"small gray\">review</div></td><td class=\"st\"><span class=\"amb\">HELD</span></td>",
        "<h2>Working (1)</h2>",
        "<tr><td class=\"id\"><a href=\"/agents/bob\">bob</a></td><td class=\"id\">step_started</td>\
         <td class=\"num\">$0.00</td></tr>",
        "<p class=\"gray\">1 idle. <a href=\"#all\">All 4 agents\u{2026}</a>",
    ] {
        assert!(phone.contains(part), "{part}\n{phone}");
    }
    assert!(!phone.contains("cat"), "idle, no mark: only counted\n{phone}");
    let all = page.find("<div id=\"all\" class=\"wide\">").unwrap();
    assert!(all < page.find("id=\"open-alerts\"").unwrap(), "{page}");
    for part in ["<table class=\"g full zebra\" id=\"agents\">", "id=\"bulk\""] {
        assert!(page[all..].contains(part), "{part}\n{page}");
    }
    assert!(page.contains("<div id=\"tile-lag\">"), "a phone has every tile, two a row\n{page}");
}

#[tokio::test(flavor = "multi_thread")]
#[expect(clippy::too_many_lines, reason = "verifies every fleet-page column in one fixture")]
async fn the_fleet_page_puts_agents_that_need_the_operator_first_with_every_column() {
    let w = World::new(200).await;
    for agent in ["cat", "bob", "ann", "zed"] {
        add_agent(&w.fleetd, agent).await;
    }
    // `zed` was added and never heard from: silent once silent_after passed.
    w.clock.advance(Duration::from_secs(91));
    w.replica("ann", vec![loaded(1)]);
    w.replica("bob", vec![loaded(1), tool_step()]);
    w.replica("cat", vec![loaded(1), item("one"), item("two")]);
    let fleet = w.fleetd.fleet();
    let ann = AgentName::parse("ann").unwrap();
    fleet
        .write(|db| Ok(daffy_core::fleet::supervision::hold(db, &ann, &Actor::Operator, "review")))
        .unwrap()
        .unwrap();
    let text = "name = \"cat\"\nidentity = \"i\"\nmodel = \"m\"\nprovider.upstream = \"x\"\n\
                [limits]\ndaily_cost = \"2\"\n";
    let line = json!({"op": "def_push", "agent": "cat", "text": text}).to_string();
    assert_eq!(socket::ask(w.fleetd.socket(), &[&line]).await[0]["version"], 2);
    let now = w.clock.now().as_millis();
    fleet
        .write(|db| {
            db.db().execute(
                "INSERT INTO model_calls (agent, step_id, started_at, model, request_hash, bytes,
                 input_tokens, output_tokens, cache_read, cache_write, cost_micros)
                 VALUES ('cat', 1, ?1, 'm', 'h', 1, 10, 5, 30, 0, 500000)",
                [now],
            )?;
            Ok(())
        })
        .unwrap();
    fleet.write(|db| alerts::raise(db, Some("cat"), "budget", "over")).unwrap();
    fleet.write(|db| alerts::raise(db, None, "disk_low", "full")).unwrap();

    let (status, page) = w.get("/").await;
    assert_eq!(status, 200, "{page}");
    let at: Vec<usize> = ["zed", "ann", "bob", "cat"]
        .iter()
        .map(|a| page.find(&format!("<tr id=\"agent-{a}\"")).unwrap())
        .collect();
    assert!(at.windows(2).all(|p| p[0] < p[1]), "silent, held, working, idle: {page}");
    let zed = row(&page, "zed");
    assert!(
        zed.contains("class=\"bad\"")
            && zed.contains("<td class=\"st\"><span class=\"redb\">SILENT</span></td>")
    );
    let ann = row(&page, "ann");
    assert!(
        ann.contains("class=\"warn\"")
            && ann.contains("<td class=\"st\"><span class=\"amb\">HELD</span></td>")
    );
    assert!(
        row(&page, "bob").contains("<td class=\"st\"><span class=\"blu\">WORKING</span></td>")
            && !row(&page, "bob").contains("class=\"bad\"")
    );
    let cat = row(&page, "cat");
    for cell in [
        "<td class=\"st\"><input type=\"checkbox\" name=\"agents\" value=\"cat\" form=\"bulk\"",
        "<a href=\"/agents/cat\">cat</a>",
        "<td class=\"st\"><span class=\"gray\">idle</span></td>",
        "<td class=\"id\"><span class=\"amb\">v1 (v2 saved)</span></td>",
        "<td class=\"num wide\">3</td>",
        "<td class=\"num\"><span class=\"gray\">0</span></td>",
        "<td class=\"id wide\">inbox_received</td>",
        "<td class=\"time wide\">&lt;1m</td>",
        "<td class=\"num\">2</td>",
        "<td class=\"num\">$0.50 (25% of $2.00)</td>",
        "<td class=\"num wide\">75%</td>",
        "<td class=\"num\"><span class=\"redb\" title=\"budget\">1</span></td>",
    ] {
        assert!(cat.contains(cell), "{cell}\n{cat}");
    }
    assert!(
        zed.contains("<td class=\"num wide\"><span class=\"gray\">-</span></td>"),
        "no calls: no cache rate"
    );
    assert!(row(&page, "bob").contains(
        "<td class=\"num\"></td><td class=\"st wide\"><span class=\"gray\">-</span></td>\
         <td class=\"num\">$0.00</td>"
    ));
    for part in [
        // The summary as stat tiles; the two forms behind details.
        "<div class=\"tiles\" role=\"group\" aria-label=\"Fleet summary\">",
        "<div id=\"tile-agents\"><span>Agents</span><b>4</b><div class=\"legend\">",
        "<title>silent: 1 (25%)</title>",
        "<title>held: 1 (25%)</title>",
        "<div id=\"tile-cost\"><span>Cost, last 24 h</span><b>$0.50</b>\
         <span class=\"gray\">fleet budget off</span></div>\
         <details id=\"fleet-budget\"><summary>set budget</summary><form class=\"bar\"",
        "<div id=\"tile-calls\"><span>Model calls, last 24 h</span><b>1</b>\
         <span class=\"gray\">40 in, 5 out</span></div>",
        "<div id=\"tile-cache\"><span>Cache hit, last 24 h</span><b>75%</b><svg class=\"plot meter\">",
        "<div id=\"tile-lag\"><span>Replication lag</span><b>0</b>\
         <span class=\"gray\">every agent at lag 0</span></div>",
        "<div id=\"kill-switch\"><span>Kill switch</span><b class=\"grn\">OFF</b>\
         <span class=\"gray\">model calls allowed</span></div>\
         <details id=\"kill-form\"><summary>turn on</summary><form class=\"bar\" method=\"post\" action=\"/fleet/kill\"",
        "<h2 id=\"open-alerts-title\">Open alerts (2)</h2>",
        "<h2 id=\"agents-title\">Agents (4)</h2>",
        "<td class=\"id\">fleet</td><td class=\"id\"><span class=\"redb\">disk_low</span></td><td class=\"prose\">full</td>",
        "<td class=\"id\"><span class=\"redb\">budget</span></td><td class=\"prose\">over</td>",
        // The agents' select column: its head selects every row (dash.js).
        "<th class=\"st\"><input type=\"checkbox\" data-all=\"bulk\" aria-label=\"select all\" hidden></th>",
        "action=\"/alerts/ack\"><input type=\"hidden\" name=\"ids\"",
        "<button name=\"op\" value=\"hold\">Hold</button>",
    ] {
        assert!(page.contains(part), "{part}\n{page}");
    }
    let at = |id: &str| page.find(&format!("<h2 id=\"{id}\">")).unwrap();
    assert!(at("agents-title") < at("open-alerts-title"), "the agents first: {page}");
    phone_lists(&page);
    w.fleetd.stop().await;
}

/// `pm` with a definition, two items, a timer and a poisoned alert.
async fn pm_with_a_timer() -> World {
    let w = World::new(2).await;
    add_agent(&w.fleetd, "pm").await;
    let fire_at = Timestamp(FakeClock::START.as_millis() + 3_600_000);
    let timer = TimerSet { fire_at, repeat: None, reason: "standup <now>".into() };
    w.replica(
        "pm",
        vec![
            loaded(1),
            item("the deploy failed"),
            item("lunch"),
            NewEvent::new(EventKind::TimerSet(timer)).step(StepLink::This),
        ],
    );
    w.fleetd.fleet().write(|db| alerts::raise(db, Some("pm"), "poisoned", "step 3 <x>")).unwrap();
    w
}

#[tokio::test(flavor = "multi_thread")]
async fn the_overview_has_the_controls_the_cells_and_the_recent_lines() {
    let w = pm_with_a_timer().await;
    let (status, page) = w.get("/agents/pm").await;
    assert_eq!(status, 200, "{page}");
    for part in [
        "<b class=\"red\">poisoned</b> step 3 &lt;x&gt; <span class=\"gray\">Raised ",
        // The summary grid, two pairs a row, beside the Control fieldset;
        // a phone shows status, VM, seq (with lag), cost and the marks.
        "<div class=\"cols\">\n<div class=\"grow\">\n<dl class=\"kv\" id=\"summary\"",
        "<dt>Status</dt><dd class=\"st\"><b>IDLE</b></dd>\n<dt>VM</dt><dd class=\"id\"><span class=\"gray\">-</span></dd>",
        "<dt>Seq</dt><dd class=\"id\">4 (replicated 4, lag 0)</dd>",
        "<dt class=\"wide\">Definition</dt><dd class=\"st wide\">v1</dd>",
        "<dt class=\"wide\">Inbox</dt><dd class=\"st wide\">2</dd>",
        "<dt class=\"wide\">Alerts</dt><dd class=\"prose wide\">1 (poisoned)</dd>",
        "<div class=\"fix\">\n<fieldset id=\"controls-pm\">",
        // One cell per primitive, each a link to its page.
        "<div class=\"cells\">",
        "id=\"cell-context\"",
        "<a href=\"/agents/pm/context\">Context</a>",
        "<a href=\"/agents/pm/model\">Model</a>",
        "<a href=\"/agents/pm/trigger\">Trigger</a>",
        "<a href=\"/agents/pm/tools\">Tools</a>",
        "<a href=\"/agents/pm/harness\">Harness</a>",
        // The last lines of the log (all four here), and the Log link.
        "<h2 class=\"wide\">Recent log</h2>",
        "<div id=\"ev-4\" class=\"ln gray\"><span class=\"time\" title=\"2026-01-01 00:00 +00:00\">\
         00:00:00</span><span class=\"num\"><a href=\"/agents/pm/events/4\">4</a></span>\
         <span class=\"id\">timer_set</span><span class=\"code\">2026-01-01 01:00 +00:00: standup \
         &lt;now&gt;</span></div>",
        "id=\"ev-1\"",
        "<a href=\"/agents/pm/log\">Log</a>: every event",
        // The title line has the status, and on a phone the page ends with
        // the send box (artboard PhoneAgent), here disabled: pm does not
        // enable it.
        "</span>pm <span id=\"head-status\" class=\"st gray\">IDLE</span>",
        "<form id=\"send\" class=\"narrow\" method=\"post\" action=\"/agents/pm/send\">\
         <fieldset><legend>Message pm</legend>",
        "rows=\"2\" disabled></textarea>",
    ] {
        assert!(page.contains(part), "{part}\n{page}");
    }
    assert!(!page.contains("id=\"older\""), "no paging on the Overview: {page}");

    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_log_page_filters_and_pages_back_and_the_timers_are_the_triggers() {
    let w = pm_with_a_timer().await;
    let (status, page) = w.get("/agents/pm/log").await;
    assert_eq!(status, 200, "{page}");
    for part in [
        "<b class=\"red\">poisoned</b> step 3",
        "<p id=\"log-status\">",
        "<div class=\"ln gray\"><span class=\"time\">TIME</span><span class=\"num\">SEQ</span>\
         <span class=\"id\">KIND</span><span class=\"code\">DETAIL</span></div>",
        "<a id=\"older\" href=\"/agents/pm/log?before=3\">Older</a>",
        "<input type=\"checkbox\" name=\"kind\" value=\"inbox_received\">",
    ] {
        assert!(page.contains(part), "{part}\n{page}");
    }
    assert!(!page.contains("id=\"ev-2\""), "two lines per page: {page}");
    assert!(!page.contains("id=\"controls-pm\""), "the controls are the Overview's: {page}");
    // The timers moved to the Trigger page.
    let (status, page) = w.get("/agents/pm/trigger").await;
    assert_eq!(status, 200, "{page}");
    for part in [
        "<h2>Timers (1 pending)</h2>",
        "\">1h</span></td><td class=\"st wide\">once</td><td class=\"prose\">standup &lt;now&gt;</td>\
         <td class=\"id wide\"><a href=\"/agents/pm/events/4\">seq 4</a></td>",
    ] {
        assert!(page.contains(part), "{part}\n{page}");
    }
    // The line is `daffy log`'s, from the same function: a summary, not
    // the payload, which is on the event's page. The old query follows its
    // 301 to the log.
    let (_, page) = w.get("/agents/pm?before=3").await;
    assert!(
        page.contains(
            "<div id=\"ev-2\" class=\"ln\"><span class=\"time\" title=\"2026-01-01 00:00 +00:00\">\
             00:00:00</span><span class=\"num\"><a href=\"/agents/pm/events/2\">2</a></span>\
             <span class=\"id\">inbox_received</span><span class=\"code\">cli from me@x.y: the deploy \
             failed</span></div>"
        ),
        "{page}"
    );
    assert!(!page.contains("&quot;body&quot;"), "{page}");
    assert!(page.contains("id=\"ev-1\"") && !page.contains("id=\"ev-3\""), "{page}");
    // Kinds and words filter; the filter stays in the Older link.
    let (_, page) = w.get("/agents/pm/log?kind=inbox_received&q=deploy").await;
    assert!(page.contains("id=\"ev-2\"") && !page.contains("id=\"ev-3\""), "{page}");
    assert!(
        page.contains("value=\"inbox_received\" checked>") && page.contains("value=\"deploy\"")
    );
    let (_, page) = w.get("/agents/pm/log?kind=inbox_received").await;
    assert!(
        page.contains("href=\"/agents/pm/log?kind=inbox_received&amp;before=2\">Older"),
        "{page}"
    );
    // A group of kinds is one checkbox; every kind is under single kinds.
    // Seven named groups have kinds (including App); Other is empty.
    assert_eq!(page.matches("name=\"group\"").count(), 7, "{page}");
    assert_eq!(page.matches("name=\"kind\"").count(), EventKind::CURRENT.len(), "{page}");
    assert!(page.contains("<details open><summary>single kinds</summary>"), "{page}");
    let (_, page) = w.get("/agents/pm/log?group=trigger").await;
    assert!(page.contains("name=\"group\" value=\"trigger\" checked> Trigger</label>"), "{page}");
    assert!(page.contains("<details><summary>single kinds</summary>"), "{page}");
    assert!(page.contains("href=\"/agents/pm/log?group=trigger&amp;before=3\">Older"), "{page}");
    // The inbox items and the timer are Trigger's; event 1 is not.
    let (_, page) = w.get("/agents/pm/log?group=trigger&before=3").await;
    assert!(page.contains("id=\"ev-2\"") && !page.contains("id=\"ev-1\""), "{page}");

    let (status, page) = w.get("/agents/pm/events/2").await;
    assert_eq!(status, 200);
    assert!(page.contains("&quot;kind&quot;: &quot;inbox_received&quot;"), "{page}");
    assert!(page.contains("<a href=\"/agents/pm/log?before=3\">In the log</a>"));
    for path in [
        "/agents/pm/events/99",
        "/agents/pm/events/x",
        "/agents/nobody",
        "/agents/nobody/events/1",
        "/agents/nobody/log",
    ] {
        let (status, page) = w.get(path).await;
        assert_eq!(status, 404, "{path}: {page}");
        assert!(page.contains("<ul id=\"agent-list\">"), "{path}");
    }
    w.fleetd.stop().await;
}

/// The /alerts list of [`the_lists_show_waiting_items_alerts_events_and_definitions`]:
/// the open alert first and red, with its select and Ack; the acked one
/// with who acked it.
async fn alerts_list(w: &World, open: daffy_core::Seq, seen: daffy_core::Seq) {
    let (_, page) = w.get("/alerts").await;
    assert!(page.contains("<p id=\"open-count\" class=\"gray\">1 open."), "{page}");
    let at = |s: u64| page.find(&format!("<tr id=\"alert-{s}\"")).unwrap();
    assert!(at(open.get()) < at(seen.get()), "newest first");
    assert!(page.contains("<table class=\"g full stack\" id=\"alerts\">"), "{page}");
    assert!(
        page.contains(&format!("<tr id=\"alert-{open}\" class=\"bad\"><td class=\"st\"><input"))
    );
    assert!(page.contains(&format!("<tr id=\"alert-{seen}\"><td class=\"st\"></td>")), "{page}");
    assert!(
        page.contains("<td class=\"id\" data-head=\"Code\"><span class=\"redb\">"),
        "an open alert's code: {page}"
    );
    assert!(page.contains("<input type=\"checkbox\" data-all=\"ack\""), "select all: {page}");
    assert!(page.contains("<div class=\"bar\"><span>With selected:</span><form id=\"ack\""));
    assert!(page.contains(&format!("value=\"{open}\" form=\"ack\"")));
    assert!(!page.contains(&format!("value=\"{seen}\" form=\"ack\"")), "acked: no select");
    assert!(
        page.contains(
            "<td class=\"st\" data-head=\"Ack\">operator 2026-01-01 00:00 +00:00: ok</td>"
        ),
        "{page}"
    );
    let ack = format!("name=\"ids\" value=\"{open}\"><input type=\"hidden\" name=\"back\"");
    assert!(page.contains(&ack), "an open alert's Ack: {page}");
    assert!(!page.contains(&format!("name=\"ids\" value=\"{seen}\">")), "acked: no Ack");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_lists_show_waiting_items_alerts_events_and_definitions() {
    let w = World::new(2).await;
    add_agent(&w.fleetd, "pm").await;
    add_agent(&w.fleetd, "ops").await;
    w.replica("pm", vec![loaded(1), item("hello <b>")]);
    let fleet = w.fleetd.fleet();
    let seen = fleet.write(|db| alerts::raise(db, Some("pm"), "agent_down", "down")).unwrap();
    let open = fleet.write(|db| alerts::raise(db, None, "disk_low", "full")).unwrap();
    let acked = fleet.write(|db| Ok(acks::ack(db, &[seen], &Actor::Operator, "ok"))).unwrap();
    assert_eq!(acked.unwrap(), [seen]);

    let (_, page) = w.get("/inbox").await;
    assert!(page.contains("oldest first. 1 items wait across 1 agents.</p>"), "{page}");
    let row = "<tr id=\"item-pm-2\" class=\"warn\"><td class=\"time wide\">\
               <span title=\"2026-01-01 00:00 +00:00\">01-01 00:00:00</span></td>";
    assert!(page.contains(row), "a pending item: {page}");
    assert!(page.contains("data-head=\"State\"><span class=\"amb\">pending</span></td>"), "{page}");
    assert!(page.contains("<td class=\"prose\" data-head=\"Body\">hello &lt;b&gt;</td>"), "{page}");
    assert!(page.contains("<a href=\"/agents/pm/events/2\">2</a>"), "{page}");
    let by = "<td class=\"id\"><a href=\"/agents/pm/trigger\">pm</a></td><td class=\"num\">1</td>\
              <td class=\"time\">&lt;1m</td>";
    assert!(
        page.contains("<table class=\"g full\" id=\"by-agent\"") && page.contains(by),
        "{page}"
    );

    alerts_list(&w, open, seen).await;

    let (_, page) = w.get("/events").await;
    let last = fleet.reader().unwrap().last_event().unwrap().unwrap().seq;
    assert!(page.contains("<h1>Fleet events</h1>"), "{page}");
    assert!(page.contains("<span class=\"id\">KIND</span><span class=\"id\">BY</span>"), "{page}");
    let line = format!(
        "<div id=\"event-{last}\" class=\"ln\"><span class=\"time\" title=\"2026-01-01 00:00 +00:00\">\
         00:00:00</span><span class=\"num\">{last}</span>"
    );
    assert!(page.contains(&line), "{page}");
    assert!(page.contains(&format!("pm alert {seen}: ok</span></div>")), "{page}");
    let alert = format!("<div id=\"event-{open}\" class=\"ln bad\"");
    assert!(page.contains(&alert) && page.contains("disk_low: full</span></div>"), "{page}");
    let older = format!("href=\"/events?before={}\">Older", last.get() - 1);
    assert!(page.contains(&older), "{page}");
    let (_, page) = w.get(&format!("/events?before={}", last.get() - 1)).await;
    assert!(!page.contains(&format!("id=\"event-{last}\"")), "{page}");

    let push = ProcPush {
        procedure: "nightly".into(),
        run: RunId(3),
        status: "failed".into(),
        title: "daffy proc nightly: failed".into(),
        body: "run 3: boom".into(),
    };
    let pushed = fleet.write(|db| db.append(&Actor::Fleetd, None, &push)).unwrap();
    let (_, page) = w.get("/alerts").await;
    // A run's push (daffy-e0d2d1): its delivery, no ack, its procedure linked.
    let row = format!(
        "<tr id=\"alert-{pushed}\"><td class=\"st\"></td><td class=\"time wide\" data-head=\"Raised\">\
         <span title=\"2026-01-01 00:00 +00:00\">"
    );
    assert!(page.contains(&row), "{page}");
    let cells = "<td class=\"id\" data-head=\"Agent\"><a href=\"/procedures/nightly\">proc:nightly</a></td>\
                 <td class=\"id\" data-head=\"Code\">failed</td><td class=\"prose\" data-head=\"Text\">run 3: boom\
                 </td><td class=\"st\" data-head=\"Ack\"><span class=\"gray\">-</span></td>\
                 <td class=\"st wide\" data-head=\"Delivery\">pending</td>";
    assert!(page.contains(cells), "{page}");
    assert!(!page.contains(&format!("value=\"{pushed}\" form=\"ack\"")), "a push: no select");

    let (_, page) = w.get("/definitions").await;
    assert!(
        page.contains(
            "<tr id=\"def-ops\" class=\"warn\"><td class=\"id\"><a href=\"/agents/ops\">ops</a></td>\
             <td class=\"id\" data-head=\"Running\"><span class=\"gray\">-</span></td>\
             <td class=\"id\" data-head=\"Latest\"><a href=\"/agents/ops/harness\">v1</a></td>"
        ),
        "{page}"
    );
    assert!(
        page.contains("<tr id=\"def-pm\"><td class=\"id\"><a href=\"/agents/pm\">pm</a></td><td class=\"id\" data-head=\"Running\">v1</td>"),
        "{page}"
    );
    assert!(
        page.contains(
            "<td class=\"id\" data-head=\"Latest\"><a href=\"/agents/pm/harness\">v1</a></td>"
        ),
        "{page}"
    );
    w.fleetd.stop().await;
}

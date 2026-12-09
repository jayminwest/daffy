//! `fleetd/dashboard.md`, "The dashboard channel": the send box, the
//! inbound row the agent polls, and the transcript, through the real port
//! 8000 with a fake agent writing the replica.

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use daffy_core::fleet::SOURCE_VM;
use daffy_core::fleet::dashboard_channel;
use daffy_core::log::payloads::{
    DefinitionLoaded, EffectPolicy, InboxDelivered, InboxItem, Outcome, OutputBody, StepCompleted,
    StepKind, StepOutput, StepStarted, ToolCall, ToolOutput,
};
use daffy_core::log::{EventKind, NewEvent, Source, StepLink, Store};
use daffy_core::units::Size;
use daffy_core::{Clock, FakeClock, Seq, Timestamp, replica};
use serde_json::{Value, json};

use super::{OPERATOR, add_agent, options};
use crate::{Feature, Fleetd, features};

const DASH: &str = "https://fleet.exe.xyz:8000";

const FEATURES: &[Feature] = &[
    features::base::FEATURE,
    features::definitions::FEATURE,
    super::SUPERVISION_TABLES,
    features::slack::FEATURE,
    features::dashboard::FEATURE,
];

/// fleetd with Slack's inbound queue and the dashboard; the longest
/// message is 16 bytes.
async fn fleetd(dir: &Path) -> Fleetd {
    fleetd_paged(dir, 200).await
}

/// As [`fleetd`], with `page` as `dashboard.page_events`.
async fn fleetd_paged(dir: &Path, page: u32) -> Fleetd {
    let mut o = options(dir, &Arc::default(), FEATURES);
    o.settings.operators = daffy_core::fleet::auth::Operators::full([OPERATOR]);
    o.settings.max_text = Size(16);
    o.settings.page_events = page;
    crate::start(o).await.unwrap()
}

struct Answer {
    status: u16,
    location: String,
    body: String,
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap()
}

const ME: [(&str, &str); 2] = [("X-Exedev-Userid", OPERATOR), ("X-Exedev-Email", "op@x.y")];

async fn answer(res: reqwest::Response) -> Answer {
    let status = res.status().as_u16();
    let location = res.headers().get("location").map_or("", |v| v.to_str().unwrap()).to_owned();
    Answer { status, location, body: res.text().await.unwrap() }
}

async fn inbox(addr: SocketAddr, agent: &str) -> Answer {
    get(addr, &format!("/agents/{agent}/trigger")).await
}

async fn get(addr: SocketAddr, path: &str) -> Answer {
    let mut req = client().get(format!("http://{addr}{path}"));
    for (name, value) in ME {
        req = req.header(name, value);
    }
    answer(req.send().await.unwrap()).await
}

async fn send(addr: SocketAddr, agent: &str, msg_id: &str, text: &str) -> Answer {
    let mut req =
        client().post(format!("http://{addr}/agents/{agent}/send")).header("Origin", DASH);
    for (name, value) in ME {
        req = req.header(name, value);
    }
    answer(req.form(&[("msg_id", msg_id), ("text", text)]).send().await.unwrap()).await
}

/// The send box's `msg_id`.
fn msg_id(page: &str) -> String {
    let at = page.find("name=\"msg_id\" value=\"").expect("a send box") + 21;
    page[at..at + 32].to_owned()
}

/// `agent`'s inbound items, as its long-poll gets them (`wait` seconds).
async fn poll(addr: SocketAddr, agent: &str, wait: u64) -> Vec<Value> {
    let url = format!("http://{addr}/v1/inbound?wait={wait}");
    let res = reqwest::Client::new().get(url).header(SOURCE_VM, agent).send().await.unwrap();
    if res.status() == 204 {
        return Vec::new();
    }
    let v: Value = serde_json::from_str(&res.text().await.unwrap()).unwrap();
    v["items"].as_array().unwrap().clone()
}

/// The fake agent: `pm`'s replica.
fn replica(dir: &Path) -> Store {
    let path = replica::file(dir, "pm");
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
    if path.exists() {
        return Store::open(&path, clock).unwrap();
    }
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    Store::create(&path, "pm", clock).unwrap()
}

fn load(log: &mut Store, enabled: &str) {
    let text = format!("version = 2\nname = \"pm\"\nchannels.enabled = [{enabled}]\n");
    let e = DefinitionLoaded { version: "v2".into(), text };
    log.append(NewEvent::new(EventKind::DefinitionLoaded(e))).unwrap();
}

/// The agent's `send` to `dashboard`, completed.
fn reply(log: &mut Store, text: &str) {
    let call = ToolCall { model_step: Seq(1), tool_use_id: "tu".into() };
    let started = StepStarted {
        kind: StepKind::Tool { name: "send".into(), call },
        input: json!({"to": "dashboard", "text": text}),
        policy: EffectPolicy::Verify,
        attempt: 1,
    };
    let step =
        log.append(NewEvent::new(EventKind::StepStarted(started)).step(StepLink::This)).unwrap();
    let body = OutputBody::Text { text: "sent to dashboard as pm/1/9".into() };
    let output =
        StepOutput::Tool(ToolOutput { body, is_error: false, view: None, blocked_by: None });
    let done = StepCompleted { outcome: Outcome::Ok, output, duration_ms: 1, verified: false };
    log.append(NewEvent::new(EventKind::StepCompleted(done)).step(StepLink::Of(step))).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_from_the_page_reaches_the_agents_poll_and_the_reply_shows_in_the_transcript() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = fleetd(dir.path()).await;
    let addr = fleetd.agent_addr();
    add_agent(&fleetd, "pm").await;
    let mut log = replica(dir.path());
    load(&mut log, "\"cli\", \"dashboard\"");
    let page = inbox(addr, "pm").await;
    assert_eq!(page.status, 200, "{}", page.body);
    assert!(page.body.contains("<div id=\"transcript\">\n<p class=\"gray\">No messages yet.</p>"));
    assert!(page.body.contains("<legend>Send a message to pm</legend>"), "{}", page.body);
    assert!(!page.body.contains("disabled"), "{}", page.body);
    let id = msg_id(&page.body);
    assert!(dashboard_channel::valid_msg_id(&id), "{id}");
    assert_ne!(msg_id(&inbox(addr, "pm").await.body), id, "a new id per render");
    // The agent waits on its long-poll; the send wakes it.
    let polled = tokio::spawn(async move { poll(addr, "pm", 30).await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    let sent = send(addr, "pm", &id, "hi").await;
    assert_eq!((sent.status, sent.location.as_str()), (303, "/agents/pm/trigger"), "{}", sent.body);
    let items = tokio::time::timeout(Duration::from_secs(10), polled).await.unwrap().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["family"], "dashboard");
    let event = &items[0]["event"];
    assert_eq!((event["msg_id"].as_str(), event["text"].as_str()), (Some(id.as_str()), Some("hi")));
    assert_eq!((event["user"].as_str(), event["email"].as_str()), (Some(OPERATOR), Some("op@x.y")));
    // The agent receives it and replies; the page shows both, in order.
    let item = dashboard_channel::item(event).unwrap();
    assert_eq!(item.sender.as_deref(), Some("op@x.y"));
    let source = item.source.clone();
    log.append(NewEvent::new(EventKind::InboxReceived(item)).source(source)).unwrap();
    reply(&mut log, "hello <op>");
    let page = inbox(addr, "pm").await;
    // On a phone a message's first line says who wrote it.
    let (hi, back) = (
        page.body.find("op@x.y</td><td class=\"prose\"><span class=\"narrow gray\">op@x.y, "),
        page.body.find("pm</td><td class=\"prose\"><span class=\"narrow gray\">pm, "),
    );
    assert!(hi.is_some() && back.is_some() && hi < back, "{}", page.body);
    assert!(page.body.contains("</span>hi</td>"), "{}", page.body);
    assert!(page.body.contains("</span>hello &lt;op&gt;</td>"), "{}", page.body);
    assert!(page.body.contains("<p class=\"pager\">2 of 2 messages.</p>"), "{}", page.body);
    // Each seq opens its event.
    assert!(page.body.contains("<a href=\"/agents/pm/events/"), "{}", page.body);
    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_send_is_409_with_the_fix_and_the_text_kept_and_queues_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = fleetd(dir.path()).await;
    let addr = fleetd.agent_addr();
    add_agent(&fleetd, "pm").await;
    let fix = "pm does not enable the dashboard channel. Add &quot;dashboard&quot; to \
               channels.enabled in its definition.";
    // No replica yet, then a definition without `dashboard`.
    let page = inbox(addr, "pm").await;
    assert!(page.body.contains(fix), "{}", page.body);
    let mut log = replica(dir.path());
    load(&mut log, "\"cli\"");
    let page = inbox(addr, "pm").await;
    assert!(
        page.body.contains(&format!("<span id=\"send-hint\" class=\"small amb\">{fix}</span>")),
        "{}",
        page.body
    );
    assert!(page.body.contains("name=\"text\" rows=\"4\" disabled>"), "{}", page.body);
    assert!(page.body.contains("<button disabled>Send</button>"), "{}", page.body);
    // A box that cannot send is one line until opened; a refused post
    // opens it on its text.
    let folded = "<details class=\"more\"><summary>Send a message to pm: pm does not enable the \
                  dashboard channel</summary>\n<form id=\"send\"";
    assert!(page.body.contains(folded), "{}", page.body);
    let id = msg_id(&page.body);
    let refused = send(addr, "pm", &id, "hi").await;
    assert_eq!(refused.status, 409, "{}", refused.body);
    assert!(refused.body.contains(&folded.replace("more\">", "more\" open>")), "{}", refused.body);
    // The refusal is under the agent's menu, above the transcript.
    let (why, menu) =
        (refused.body.find("(dashboard_not_enabled)"), refused.body.find("agent-menu"));
    let messages = refused.body.find("<h2>Messages");
    assert!(why.is_some() && menu < why && why < messages, "{}", refused.body);
    load(&mut log, "\"dashboard\"");
    for (text, code) in [(" ", "empty_message"), ("<seventeen bytes>", "message_too_long")] {
        let refused = send(addr, "pm", &id, text).await;
        assert_eq!(refused.status, 409, "{text}");
        assert!(refused.body.contains(&format!("({code})")), "{}", refused.body);
        // The text stays in the box, with the same msg_id.
        assert_eq!(msg_id(&refused.body), id);
        let kept = format!(">{}</textarea>", text.replace('<', "&lt;").replace('>', "&gt;"));
        assert!(refused.body.contains(&kept), "{}", refused.body);
    }
    let refused = send(addr, "pm", "not-hex", "hi").await;
    assert!(refused.body.contains("(bad_msg_id)"), "{}", refused.body);
    // A script's bare post, no body and no Content-Type: a refusal, not 415.
    let mut req = client().post(format!("http://{addr}/agents/pm/send")).header("Origin", DASH);
    for (name, value) in ME {
        req = req.header(name, value);
    }
    let bare = answer(req.send().await.unwrap()).await;
    assert_eq!(bare.status, 409, "{}", bare.body);
    assert_ne!(msg_id(&refused.body), "not-hex");
    assert_eq!(poll(addr, "pm", 0).await, Vec::<Value>::new());
    // An unknown agent is 404; a post from another origin changes nothing.
    assert_eq!(send(addr, "nobody", &id, "hi").await.status, 404);
    assert_eq!(inbox(addr, "nobody").await.status, 404);
    let res = client()
        .post(format!("http://{addr}/agents/pm/send"))
        .header("X-Exedev-Userid", OPERATOR)
        .header("Origin", "https://other.exe.xyz")
        .form(&[("msg_id", id.as_str()), ("text", "hi")])
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 403);
    assert_eq!(poll(addr, "pm", 0).await, Vec::<Value>::new());
    assert_eq!(send(addr, "pm", &id, "sixteen bytes ok").await.status, 303);
    assert_eq!(poll(addr, "pm", 0).await.len(), 1);
    fleetd.stop().await;
}

/// An item from `source`, as `inbox::receive` appends it.
fn received(log: &mut Store, source: &str, body: &str) -> Seq {
    let item = InboxItem {
        source: Source::new(source),
        sender: Some("U0123".into()),
        sent_at: Timestamp(0),
        dedupe_key: body.into(),
        body: body.into(),
        meta: json!({}),
        ambient: false,
    };
    log.append(NewEvent::new(EventKind::InboxReceived(item)).source(Source::new(source))).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_page_has_the_items_newest_first_the_summary_the_last_envelope_and_the_status() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = fleetd_paged(dir.path(), 2).await;
    let addr = fleetd.agent_addr();
    add_agent(&fleetd, "pm").await;
    let mut log = replica(dir.path());
    load(&mut log, "\"dashboard\"");
    let page = inbox(addr, "pm").await.body;
    assert!(
        page.contains("<div id=\"items\">\n<p class=\"gray\">No items yet.</p>\n</div>"),
        "{page}"
    );
    assert!(page.contains("<p id=\"envelope\" class=\"gray\">No envelope delivered yet.</p>"));
    assert!(
        page.contains("<dt>Last delivery</dt><dd class=\"st\"><span class=\"gray\">-</span></dd>"),
        "{page}"
    );

    let first = received(&mut log, "dashboard", "draft the outline");
    let timer = received(&mut log, "timer", "hourly check");
    let envelope = "<envelope>\n<item id=\"2\">draft the outline</item>\n</envelope>";
    let d = InboxDelivered {
        items: vec![first, timer],
        now: Timestamp(0),
        more: 0,
        text: envelope.into(),
    };
    let delivered = log.append(NewEvent::new(EventKind::InboxDelivered(d))).unwrap();
    let slack = received(&mut log, "slack:C1/1.0", "also <check> the seed");
    let page = inbox(addr, "pm").await.body;
    // The newest page: the pending item yellow; the older one a link away.
    assert!(page.contains(&format!("<tr id=\"item-{slack}\" class=\"warn\">")), "{page}");
    assert!(
        page.contains("<td class=\"prose\" data-head=\"Body\">also &lt;check&gt; the seed</td>"),
        "{page}"
    );
    assert!(page.contains(&format!("<tr id=\"item-{timer}\">")), "{page}");
    assert!(
        page.contains(
            "<td class=\"st\" data-head=\"State\">delivered</td>\
             <td class=\"prose\" data-head=\"Body\">hourly check</td>"
        ),
        "{page}"
    );
    assert!(!page.contains(&format!("id=\"item-{first}\"")), "{page}");
    let pager = format!(
        "<p class=\"pager\">2 of 3 items. <a href=\"/agents/pm/trigger?before={timer}\">older</a></p>"
    );
    assert!(page.contains(&pager), "{page}");
    // The summary, and the envelope as the context got it.
    for row in [
        "<dt>Pending</dt><dd class=\"st\">1 item</dd>",
        "<dt>Received, 24 h</dt><dd class=\"st\">3 items</dd>",
        "<dt>By source, 24 h</dt><dd class=\"prose\">dashboard 1, slack 1, timer 1</dd>",
        "<dt>Dropped (wake), 24 h</dt><dd class=\"st\">0 items</dd>",
    ] {
        assert!(page.contains(row), "{row}\n{page}");
    }
    let last = format!("seq <a href=\"/agents/pm/events/{delivered}\">{delivered}</a></dd>");
    assert!(page.contains(&last), "{page}");
    let pre = "<div id=\"envelope\">\n<pre class=\"code\">&lt;envelope&gt;\n&lt;item \
               id=&quot;2&quot;&gt;draft the outline&lt;/item&gt;\n&lt;/envelope&gt;</pre>\n</div>";
    assert!(page.contains(pre), "{page}");
    // The send box says when a message arrives: pm has no step in flight.
    let hint = "<span id=\"send-hint\" class=\"small gray\">pm is IDLE: the item wakes it now.";
    assert!(page.contains(hint), "{page}");

    let back = get(addr, &format!("/agents/pm/trigger?before={timer}")).await;
    assert_eq!(back.status, 200);
    assert!(back.body.contains(&format!("<tr id=\"item-{first}\">")), "{}", back.body);
    let pager = "<p class=\"pager\">1 of 3 items. <a href=\"/agents/pm/trigger\">newer</a></p>";
    assert!(back.body.contains(pager), "{}", back.body);
    // Each pager's links keep the other pager's page and the range.
    let both = get(addr, &format!("/agents/pm/trigger?msg_before=40&before={timer}&days=7")).await;
    assert_eq!(both.status, 200);
    let items = "<a href=\"/agents/pm/trigger?msg_before=40&amp;days=7\">newer</a>";
    assert!(both.body.contains(items), "{}", both.body);
    let messages = format!("<a href=\"/agents/pm/trigger?before={timer}&amp;days=7\">newer</a>");
    assert!(both.body.contains(&messages), "{}", both.body);
    let newest = get(addr, "/agents/pm/trigger?msg_before=40&days=all").await;
    let older = format!(
        "<a href=\"/agents/pm/trigger?before={timer}&amp;msg_before=40&amp;days=all\">older</a>"
    );
    assert!(newest.body.contains(&older), "{}", newest.body);
    fleetd.stop().await;
}

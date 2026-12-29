//! The Context and Trigger pages (`fleetd/dashboard.md`, "Context page",
//! "Trigger page") through the real port 8000, from a replica pushed as
//! replication makes it.

use daffy_core::fleet::supervision::alerts;
use daffy_core::log::payloads::{
    ChangeCause, CompactionCompleted, CompactionReason, CompactionStarted, CompactionTokens,
    DefinitionLoaded, InboxDelivered, ModelId, Prefix, StateChanged, TimerSet,
};
use daffy_core::log::{EventKind, NewEvent, StepLink};
use daffy_core::{Clock as _, FakeClock, Hash, Seq, Timestamp};

use super::add_agent;
use super::dashboard_reads::{World, item};

const PM: &str = "version = 1\nname = \"pm\"\nidentity = \"You are pm.\"\nmodel = \"m\"\n\
                  provider.upstream = \"x\"\ntools.workdir = \"/w\"\n\
                  operator.slack = \"U1\"\n\
                  [channels]\nenabled = [\"cli\", \"slack\"]\nsend_to = [\"cli\", \"slack:#ops\"]\n\
                  [channels.slack]\nallow_from = [\"U1\", \"U2\"]\n";

/// pm: its definition, `state.md`, a compaction whose prefix has a context
/// function's two blocks, an item delivered (seq 5, 6), one that waits
/// (seq 7) and a timer.
async fn pm() -> World {
    pm_with("# State\n\nsoak <green>\n", "v1").await
}

/// [`pm`] with `state` its `state.md` and `version` its prefix's
/// definition version (empty: a seeded prefix, as a subsession's).
async fn pm_with(state: &str, version: &str) -> World {
    let w = World::with(10, |_| {}).await;
    add_agent(&w.fleetd, "pm").await;
    let identity = if version.is_empty() { "You are pm.\nan older line" } else { "You are pm." };
    let prefix = Prefix {
        definition: version.into(),
        model: ModelId("m".into()),
        upstream: None,
        thinking: None,
        cache_ttl: "1h".into(),
        reasoning: None,
        identity: identity.into(),
        tools: "[]".into(),
        system: Some(vec!["who you are".into(), "the rules".into()]),
        plugin: None,
    };
    let fire_at = Timestamp(FakeClock::START.as_millis() + 3_600_000);
    let timer = TimerSet { fire_at, repeat: None, reason: "standup".into() };
    let events = vec![
        NewEvent::new(EventKind::DefinitionLoaded(DefinitionLoaded {
            version: "v1".into(),
            text: PM.into(),
        })),
        NewEvent::new(EventKind::StateChanged(StateChanged {
            hash: Hash::of(state.as_bytes()),
            text: Some(state.into()),
            cause: ChangeCause::External,
        })),
        NewEvent::new(EventKind::CompactionStarted(CompactionStarted {
            reason: CompactionReason::Threshold,
            old_head: Seq(0),
            model: ModelId("m".into()),
        })),
        NewEvent::new(EventKind::CompactionCompleted(CompactionCompleted {
            started: Seq(3),
            new_head: Seq(3),
            prefix,
            state_version: Seq(2),
            handoff: String::new(),
            fork_steps: 0,
            tokens: Some(CompactionTokens { before: 101_400, after: 18_700 }),
        })),
        item("the deploy failed\nlogs attached"),
        NewEvent::new(EventKind::InboxDelivered(InboxDelivered {
            items: vec![Seq(5)],
            now: w.clock.now(),
            more: 0,
            text: "<envelope>the deploy failed</envelope>".into(),
        })),
        item("lunch?"),
        NewEvent::new(EventKind::TimerSet(timer)).step(StepLink::This),
    ];
    w.replica("pm", events);
    w
}

#[tokio::test(flavor = "multi_thread")]
async fn the_context_page_shows_the_request_by_part_the_tail_compaction_and_state_md() {
    let w = pm().await;
    let (status, page) = w.get("/agents/pm/context").await;
    assert_eq!(status, 200, "{page}");
    assert!(page.contains("</nav>\n<p id=\"context-note\" class=\"status\">"), "{page}");
    for part in [
        "<p id=\"context-note\" class=\"status\">What pm&#39;s next request sends: \
         <code>build</code> at the replica&#39;s head (seq <a href=\"/agents/pm/events/4\">4</a>)",
        "The system blocks are the context function&#39;s (<code>context.js</code>)",
        // A context function's blocks are the system rows, breakpoints
        // after the first and the last, then the rolling one of the tail.
        "<table class=\"g full zebra\" id=\"request\">",
        "<td class=\"id\">tools</td>",
        "<tr><td class=\"id\">system 1<span class=\"gray\"> (context.js)</span></td>\
         <td class=\"num wide\">11</td>",
        "<td class=\"st wide\">1 (1h)</td><td class=\"st wide\">compaction only</td>\
         <td class=\"code\">who you are</td>",
        "<td class=\"id\">system 2<span class=\"gray\"> (context.js)</span></td>",
        "<td class=\"st wide\">2 (1h)</td><td class=\"st wide\">compaction only</td>",
        "<td class=\"st wide\">3 (1h, rolling)</td><td class=\"st wide\">each step appends</td>",
        // The item that waits is what an envelope would deliver now.
        "<td class=\"st wide\">each delivery</td><td class=\"code\">lunch?</td>",
        "<tr><td class=\"id\">total</td>",
        // The tail: the delivered envelope, linked to its event.
        // On a phone its rows are blocks, the first line under the rest.
        "<table class=\"g full stack\" id=\"tail\">",
        "<td class=\"id\"><a href=\"/agents/pm/events/6\">6</a></td>\
         <td class=\"id wide\" data-head=\"Role\">user</td><td class=\"id\" data-head=\"Block\">envelope</td>\
         <td class=\"num wide\" data-head=\"Tokens\">31</td>\
         <td class=\"code\" data-head=\"First line\">&lt;envelope&gt;the deploy failed&lt;/envelope&gt;</td>",
        // Compaction and the next one.
        "<dl class=\"kv\" id=\"compaction\"",
        "<dt>Head</dt><dd class=\"prose\"><a href=\"/agents/pm/events/4\">4</a>, threshold, ",
        // Before and after: the tokens the compaction found and left.
        ", 101.4k \u{2192} 18.7k</dd>",
        "<dt>Running</dt><dd class=\"st\"><span class=\"gray\">no</span></dd>",
        "<dl class=\"kv\" id=\"next\"",
        // state.md from the replica, with its link to the files page.
        "<div id=\"state\">",
        "<code>~/state.md</code>",
        "<a href=\"/agents/pm/context/files?path=~/state.md\">Open in Files</a>",
        "<pre class=\"code\"># State\n\nsoak &lt;green&gt;\n</pre>\n</div>",
        "<p id=\"in-view\"><span class=\"gray\">None.</span> \
         <a href=\"/agents/pm/context/files?path=/w\">browse /w</a>",
        "<dl class=\"kv\" id=\"fields\" data-label=",
        "<dt>compaction.compact_at</dt>",
    ] {
        assert!(page.contains(part), "{part}\n{page}");
    }
    // The fields (an identity can be kilobytes) are in the main pane, beside
    // compaction alone.
    let (fields, side) = (page.find("id=\"fields\"").unwrap(), page.find("class=\"fix\"").unwrap());
    assert!(fields < side && side < page.find("id=\"compaction\"").unwrap(), "{page}");
    // The tail pages back.
    let (status, back) = w.get("/agents/pm/context?before=6").await;
    assert_eq!(status, 200, "{back}");
    assert!(
        back.contains("<p class=\"pager\"><a href=\"/agents/pm/context\">newer</a></p>"),
        "{back}"
    );
    assert!(back.contains("No older blocks."), "{back}");
    assert!(
        !back.contains("<td class=\"id\"><a href=\"/agents/pm/events/6\">6</a></td>"),
        "{back}"
    );
    // The Overview's Context cell has them too.
    let (status, overview) = w.get("/agents/pm").await;
    assert_eq!(status, 200, "{overview}");
    assert!(overview.contains(", threshold, 101.4k \u{2192} 18.7k</dd>"), "{overview}");
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_empty_state_md_has_no_box_and_a_seeded_prefix_names_no_version() {
    let w = pm_with("", "").await;
    let (status, page) = w.get("/agents/pm/context").await;
    assert_eq!(status, 200, "{page}");
    let state = &page[page.find("<div id=\"state\">").unwrap()..];
    let state = &state[..state.find("</div>").unwrap()];
    assert!(state.contains("0 bytes of state_bytes"), "{state}");
    assert!(!state.contains("<pre"), "{state}");
    let next = &page[page.find("id=\"next\"").unwrap()..];
    let next = &next[..next.find("</dl>").unwrap()];
    assert!(next.contains("prefix seeded by the parent, running v1"), "{next}");
    assert!(!next.contains("prefix of ,"), "{next}");
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_trigger_page_says_what_woke_the_agent_and_shows_its_channels_and_fields() {
    let w = pm().await;
    let fleet = w.fleetd.fleet();
    fleet
        .write(|db| alerts::raise(db, Some("pm"), "channel_down", "channel slack is down"))
        .unwrap();
    let (status, page) = w.get("/agents/pm/trigger").await;
    assert_eq!(status, 200, "{page}");
    // Design test 17: the status line is the first block under the tabs.
    assert!(page.contains("</nav>\n<p id=\"woke\" class=\"status\">"), "{page}");
    for part in [
        "<p id=\"woke\" class=\"status\"><b>Woke on</b> item \
         <a href=\"/agents/pm/events/5\">5</a>, <code>cli</code> from me@x.y, received 00:00: \
         &quot;the deploy failed&quot;. Delivered at seq <a href=\"/agents/pm/events/6\">6</a>. Done ",
        "<h2>Timers (1 pending)</h2>",
        "<table class=\"g full stack\" id=\"channels\">",
        "<tr><td class=\"id\">cli</td><td class=\"st\" data-head=\"State\"><span class=\"grn\">up</span>\
         </td><td class=\"code\" data-head=\"Allowed senders\"><span class=\"gray\">-</span></td>\
         <td class=\"code\" data-head=\"Sends to\">cli</td></tr>",
        "<tr><td class=\"id\">slack</td><td class=\"st\" data-head=\"State\"><span class=\"red\">down \
         since 2026-01-01 00:00 +00:00</span></td><td class=\"code\" data-head=\"Allowed senders\">U1, U2\
         </td><td class=\"code\" data-head=\"Sends to\">slack:#ops</td></tr>",
        "<dl class=\"kv\" id=\"fields\" data-label=",
        "<dt>channels.enabled</dt>",
        // The M4 inbox page is still there.
        "id=\"transcript\"",
        "<h2>Inbox items</h2>",
    ] {
        assert!(page.contains(part), "{part}\n{page}");
    }
    // One item waits: not idle.
    assert!(!page.contains(" Idle"), "{page}");
    w.fleetd.stop().await;
}

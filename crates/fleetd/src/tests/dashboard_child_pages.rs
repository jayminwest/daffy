//! A child's seven pages through the real port 8000 (`fleetd/dashboard.md`,
//! "Child pages", M9): a done subsession of pm and a subagent of it, each
//! page read only, from the child's own replica, with the line to pm's
//! page where pm's has a form.

use daffy_core::Seq;
use daffy_core::children::ChildContext;
use daffy_core::log::payloads::{
    DefinitionLoaded, EffectPolicy, InboxItem, ModelId, StepKind, StepStarted, SubagentStarted,
    SubsessionStarted, ToolCall,
};
use daffy_core::log::{EventKind, NewEvent, Source, StepLink};
use serde_json::json;

use super::dashboard_reads::{World, item, tool_step};
use super::{OPERATOR, add_agent};

const PARENT: &str = "version = 4\nname = \"pm\"\nidentity = \"i\"\nmodel = \"m\"\n\
    provider.upstream = \"anthropic\"\n\
    tools.enabled = [\"bash\", \"read\", \"spawn_subsession\", \"set_timer\"]\n";

fn loaded(text: &str) -> NewEvent {
    let version = daffy_core::definition::version(text);
    NewEvent::new(EventKind::DefinitionLoaded(DefinitionLoaded { version, text: text.into() }))
}

/// pm: its definition, spawn step 2 of sub-2 (tools narrowed to `read`),
/// the subagent lead, and sub-2's result item at seq 5.
fn pm() -> Vec<NewEvent> {
    let call = ToolCall { model_step: Seq(1), tool_use_id: "t".into() };
    let spawn = StepStarted {
        kind: StepKind::Tool { name: "spawn_subsession".into(), call },
        input: json!({"task": "review the diff", "context": "fork"}),
        policy: EffectPolicy::Verify,
        attempt: 1,
    };
    let started = SubsessionStarted {
        step_id: Seq(2),
        context: ChildContext::Fork,
        model: ModelId("m".into()),
        tools: vec!["read".into()],
        worktree: None,
        unit: "daffy-sub-2".into(),
    };
    let source = Source::new("subsession:2");
    let result = InboxItem {
        source: source.clone(),
        sender: None,
        sent_at: daffy_core::Timestamp(0),
        dedupe_key: "subsession:2".into(),
        body: "No findings.".into(),
        meta: json!({"step_id": 2, "status": "done", "ended_at": 0}),
        ambient: false,
    };
    let lead = SubagentStarted { name: "lead".into(), definition: "1".into() };
    vec![
        loaded(PARENT),
        NewEvent::new(EventKind::StepStarted(spawn)).step(StepLink::This),
        NewEvent::new(EventKind::SubsessionStarted(started)).step(StepLink::Of(Seq(2))),
        NewEvent::new(EventKind::SubagentStarted(lead)),
        NewEvent::new(EventKind::InboxReceived(result)).source(source),
    ]
}

/// GET `path` without following a redirect: the status and `Location`.
async fn head(w: &World, path: &str) -> (u16, String) {
    let client = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build();
    let res = client
        .unwrap()
        .get(format!("http://{}{path}", w.fleetd.agent_addr()))
        .header("X-Exedev-Userid", OPERATOR)
        .send()
        .await
        .unwrap();
    let at = res.headers().get("location").and_then(|v| v.to_str().ok()).unwrap_or("");
    (res.status().as_u16(), at.to_owned())
}

/// The page's `<main>`.
fn main_of(page: &str) -> &str {
    let start = page.find("<main>").unwrap_or(0);
    let end = page[start..].find("</main>").map_or(page.len(), |i| start + i + "</main>".len());
    &page[start..end]
}

#[tokio::test(flavor = "multi_thread")]
async fn each_childs_seven_pages_are_its_own_and_read_only() {
    let w = World::with(200, |_| {}).await;
    add_agent(&w.fleetd, "pm").await;
    w.replica("pm", pm());
    w.replica("pm/sub-2", vec![item("review the diff in full"), tool_step()]);
    let lead = PARENT.replace("\"pm\"", "\"pm/lead\"").replace("version = 4", "version = 1");
    w.replica("pm/lead", vec![loaded(&lead), tool_step()]);

    let mut pages = std::collections::BTreeMap::new();
    for child in ["sub-2", "lead"] {
        for tab in ["", "/context", "/model", "/trigger", "/tools", "/harness", "/log"] {
            let path = format!("/agents/pm/children/{child}{tab}");
            let (status, page) = w.get(&path).await;
            assert_eq!(status, 200, "{path}\n{page}");
            let main = main_of(&page).to_owned();
            let title =
                format!("<a href=\"/agents/pm/children\">Children</a> &gt; </span>{child} <span");
            assert!(main.contains(&title), "{path}\n{main}");
            assert!(!main.contains("<form"), "{path}: no form\n{main}");
            pages.insert(format!("{child}{tab}"), main);
        }
    }
    let line = |tab: &str| format!("Read only: act through <a href=\"/agents/pm{tab}\">pm</a>.");
    for (page, tab) in [
        ("sub-2", ""),
        ("sub-2/trigger", "/trigger"),
        ("sub-2/tools", "/tools"),
        ("sub-2/harness", "/harness"),
        ("lead/trigger", "/trigger"),
        ("lead/harness", "/harness"),
    ] {
        assert!(pages[page].contains(&line(tab)), "{page}\n{}", pages[page]);
    }

    let overview = &pages["sub-2"];
    let result =
        "<code>subsession:2</code>, <b>DONE</b>, at seq <a href=\"/agents/pm/events/5\">5</a>";
    assert!(overview.contains(result), "{overview}");
    assert!(!pages["lead"].contains("id=\"result\">Result"), "a subagent has no result item");

    let trigger = &pages["sub-2/trigger"];
    assert!(
        trigger.contains("<pre class=\"code\">review the diff in full</pre>"),
        "its task, in full, a code block: {trigger}"
    );
    for none in ["id=\"timers\"", "id=\"channels\"", "id=\"items\""] {
        assert!(!trigger.contains(none), "{none}\n{trigger}");
    }
    assert!(pages["lead/trigger"].contains("id=\"timers\""), "{}", pages["lead/trigger"]);

    let harness = &pages["sub-2/harness"];
    for want in [
        "<th class=\"id\">Field</th><th class=\"code wide\">pm v4</th><th class=\"code\">this subsession</th>",
        "tools.enabled",
        "Permit in a subsession",
        "refused: tool spawn_subagent",
        "Effective definition (read only)",
        "pm&#39;s running version at spawn step <a href=\"/agents/pm/events/2\">2</a>",
    ] {
        assert!(harness.contains(want), "{want}\n{harness}");
    }
    // One column, Runtime above the rest.
    assert!(!harness.contains("class=\"cols\""), "{harness}");
    let (runtime, narrowed) = (harness.find("<h2>Runtime"), harness.find("<h2>Narrowed"));
    assert!(runtime.is_some() && runtime < narrowed, "{harness}");
    let lead = &pages["lead/harness"];
    assert!(lead.contains("Permit in a subagent") && lead.contains("Running definition"), "{lead}");
    assert!(!lead.contains("Narrowed by the spawn"), "{lead}");

    // The log's old URL; a page or child that is not there.
    let moved = head(&w, "/agents/pm/children/sub-2?before=3").await;
    assert_eq!(moved, (301, "/agents/pm/children/sub-2/log?before=3".to_owned()));
    for missing in ["/agents/pm/children/sub-2/nope", "/agents/pm/children/lead/sub-9/log"] {
        assert_eq!(w.get(missing).await.0, 404, "{missing}");
    }
    w.fleetd.stop().await;
}

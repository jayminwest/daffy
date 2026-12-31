//! The children pages through the real port 8000 (`fleetd/dashboard.md`,
//! "Children", M7 done-when 8): an agent with a running subsession, a done
//! one, an ended subagent and a lost subsession, and a running subagent
//! with a subsession of its own. Each replica is made by a push, as
//! replication makes it. [`fixture`] is also the dash-shots fleet's.

use daffy_core::children::ChildContext;
use daffy_core::log::payloads::{
    DefinitionLoaded, EffectPolicy, InboxItem, ModelId, Outcome, OutputBody, StepCompleted,
    StepKind, StepOutput, StepStarted, SubagentEnded, SubagentStarted, SubsessionStarted, ToolCall,
    ToolOutput,
};
use daffy_core::log::{EventKind, NewEvent, Source, StepLink};
use daffy_core::{Clock, Seq};
use serde_json::{Value, json};

use super::dashboard_reads::World;

/// A child log's events, each new step's id its seq in that log (from 1).
#[derive(Default)]
struct Log(Vec<NewEvent>);

impl Log {
    fn push(&mut self, e: NewEvent) -> Seq {
        self.0.push(e);
        Seq(self.0.len() as u64)
    }

    /// A `tool` step on `input`; completed with `text` unless `None`.
    fn tool(mut self, tool: &str, input: Value, text: Option<&str>) -> Self {
        let call = ToolCall { model_step: Seq(1), tool_use_id: "tu".into() };
        let started = StepStarted {
            kind: StepKind::Tool { name: tool.into(), call },
            input,
            policy: EffectPolicy::Verify,
            attempt: 1,
        };
        let id = self.push(NewEvent::new(EventKind::StepStarted(started)).step(StepLink::This));
        if let Some(text) = text {
            let body = OutputBody::Text { text: text.into() };
            let output = StepOutput::Tool(ToolOutput {
                body,
                is_error: false,
                view: None,
                blocked_by: None,
            });
            let done =
                StepCompleted { outcome: Outcome::Ok, output, duration_ms: 1200, verified: false };
            self.push(NewEvent::new(EventKind::StepCompleted(done)).step(StepLink::Of(id)));
        }
        self
    }
}

fn bash(command: &str) -> Value {
    json!({ "command": command })
}

fn started(step_id: u64, context: ChildContext, worktree: bool) -> NewEvent {
    let worktree = worktree.then(|| format!("/home/agent/work/.daffy/worktrees/sub-{step_id}"));
    NewEvent::new(EventKind::SubsessionStarted(SubsessionStarted {
        step_id: Seq(step_id),
        context,
        model: ModelId("anthropic/claude-haiku".into()),
        tools: vec!["read".into(), "bash".into()],
        worktree,
        unit: format!("daffy-sub-{step_id}"),
    }))
}

/// The `subsession:<step_id>` item of a subsession that ended.
fn ended(step_id: u64, status: &str, body: &str, at: i64) -> NewEvent {
    let source = Source::new(format!("subsession:{step_id}"));
    NewEvent::new(EventKind::InboxReceived(InboxItem {
        source: source.clone(),
        sender: None,
        sent_at: daffy_core::Timestamp(at),
        dedupe_key: format!("subsession:{step_id}"),
        body: body.into(),
        meta: json!({"step_id": step_id, "status": status, "ended_at": at}),
        ambient: false,
    }))
    .source(source)
}

fn subagent(name: &str) -> NewEvent {
    let started = SubagentStarted { name: name.into(), definition: "1".into() };
    NewEvent::new(EventKind::SubagentStarted(started))
}

fn loaded(path: &str) -> NewEvent {
    let text = format!(
        "version = 1\nname = \"{path}\"\nidentity = \"i\"\nmodel = \"anthropic/claude-sonnet\"\n\
         provider.upstream = \"x\"\n"
    );
    NewEvent::new(EventKind::DefinitionLoaded(DefinitionLoaded { version: "v1".into(), text }))
}

/// pm's children (sub-31 running, sub-35 done, reviewer ended, sub-40
/// lost after step 3 of its log, lead running with its sub-7) and their
/// replicas and model calls: the events to add to pm's log.
pub(super) fn fixture(w: &World) -> Vec<NewEvent> {
    let now = w.clock.now().as_millis();
    w.replica(
        "pm/sub-31",
        Log::default()
            .tool("read", json!({"path": "spec/fleetd/dashboard.md"}), Some("412 lines"))
            .tool("bash", bash("cargo test -p fleetd children"), None)
            .0,
    );
    w.replica(
        "pm/sub-35",
        Log::default()
            .tool("read", json!({"path": "crates/core/src/children/mod.rs"}), Some("280 lines"))
            .tool("bash", bash("cargo clippy -p daffy-core"), Some("ok"))
            .0,
    );
    w.replica(
        "pm/sub-40",
        Log::default()
            .tool("read", json!({"path": "nix/tests/agent.nix"}), Some("610 lines"))
            .tool("bash", bash("nix build .#checks.x86_64-linux.agent"), None)
            .0,
    );
    let mut reviewer = vec![loaded("pm/reviewer")];
    reviewer.extend(Log::default().tool("bash", bash("git diff main"), Some("12 files")).0);
    w.replica("pm/reviewer", reviewer);
    let mut lead = vec![loaded("pm/lead"), started(7, ChildContext::Fresh, false)];
    lead.extend(Log::default().tool("bash", bash("cargo xtask check-all"), None).0);
    w.replica("pm/lead", lead);
    w.replica("pm/lead/sub-7", Log::default().tool("read", json!({"path": "README.md"}), None).0);
    let fleet = w.fleetd.fleet();
    for (path, cost) in [
        ("pm/sub-31", 410_000),
        ("pm/sub-35", 1_250_000),
        ("pm/sub-40", 380_000),
        ("pm/reviewer", 90_000),
        ("pm/lead", 600_000),
        ("pm/lead/sub-7", 20_000),
    ] {
        fleet
            .write(|db| {
                db.db().execute(
                    "INSERT INTO model_calls (agent, step_id, started_at, model, request_hash,
                     bytes, upstream, input_tokens, output_tokens, cache_read, cache_write,
                     cost_micros)
                     VALUES (?1, 1, ?2, 'm', 'h', 1, 'Anthropic', 100, 10, 0, 0, ?3)",
                    rusqlite::params![path, now, cost],
                )?;
                Ok(())
            })
            .unwrap();
    }
    let reviewer_ended = SubagentEnded { name: "reviewer".into(), reason: "review done".into() };
    vec![
        started(35, ChildContext::Fresh, true),
        subagent("reviewer"),
        started(40, ChildContext::Fork, false),
        ended(35, "done", "All 3 findings fixed.", now),
        NewEvent::new(EventKind::SubagentEnded(reviewer_ended)),
        ended(40, "lost", "subsession 40 was lost. Its last committed step: 1.", now),
        subagent("lead"),
        started(31, ChildContext::Fork, true),
    ]
}

/// The `<tr>` of `child` on the children page.
fn row<'a>(page: &'a str, child: &str) -> &'a str {
    let link = format!("href=\"/agents/pm/children/{child}\"");
    let at = page.find(&link).unwrap_or_else(|| panic!("{child}\n{page}"));
    let start = page[..at].rfind("<tr").unwrap();
    let end = at + page[at..].find("</tr>").unwrap();
    &page[start..end]
}

/// Each child's row on the children page: its kind, status in its color,
/// model, lifetime cost, how long it ran and its worktree under the base.
fn each_row_holds_its_child(page: &str) {
    for (child, kind, status, model, cost) in [
        (
            "sub-31",
            "subsession, fork",
            "<span class=\"blu\">RUNNING",
            "anthropic/claude-haiku",
            "$0.41",
        ),
        (
            "sub-35",
            "subsession, fresh",
            "<span class=\"grn\">DONE",
            "anthropic/claude-haiku",
            "$1.25",
        ),
        (
            "sub-40",
            "subsession, fork",
            "<span class=\"red\">LOST",
            "anthropic/claude-haiku",
            "$0.38",
        ),
        ("reviewer", "subagent", "<span class=\"amb\">ENDED", "anthropic/claude-sonnet", "$0.09"),
        ("lead", "subagent", "<span class=\"blu\">WORKING", "anthropic/claude-sonnet", "$0.62"),
        (
            "lead/sub-7",
            "subsession, fresh",
            "<span class=\"blu\">RUNNING",
            "anthropic/claude-haiku",
            "$0.02",
        ),
    ] {
        let r = row(page, child);
        let status_cell = format!("<td class=\"st\">{status}</span></td>");
        for want in [kind, status_cell.as_str(), model, cost, "Anthropic"] {
            assert!(r.contains(want), "{child}: {want}\n{r}");
        }
        assert_eq!(r.starts_with("<tr class=\"bad\">"), status.ends_with("LOST"), "{r}");
    }
    // The worktrees' common base is named once; each row has the rest.
    assert!(
        page.contains("Worktrees under <code>/home/agent/work/.daffy/worktrees/</code>"),
        "{page}"
    );
    assert!(row(page, "sub-35").contains("<td class=\"code wide\">sub-35</td>"), "{page}");
    assert!(row(page, "sub-31").contains("<td class=\"num wide\">&lt;1m</td>"), "ran");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_children_page_shows_each_child_and_each_childs_page_its_steps() {
    let w = World::with(200, |_| {}).await;
    super::add_agent(&w.fleetd, "pm").await;
    let pm = fixture(&w);
    w.replica("pm", pm);

    let (status, page) = w.get("/agents/pm/children").await;
    assert_eq!(status, 200, "{page}");
    let n = "<span id=\"agent-children-count\" class=\"count\">3</span>";
    assert!(page.contains(&format!("aria-current=\"page\">Children{n}</span>")), "{page}");
    assert!(page.contains("6 children, 3 running."), "{page}");
    each_row_holds_its_child(&page);
    assert!(row(&page, "lead/sub-7").contains("\u{21b3} <a"), "under its subagent");
    // Running first; a subagent's own subsessions right after it.
    let at = |c: &str| page.find(&format!("/agents/pm/children/{c}\"")).unwrap();
    assert!(at("sub-31") < at("lead") && at("lead") < at("lead/sub-7"), "{page}");
    for done in ["sub-35", "sub-40", "reviewer"] {
        assert!(at("lead/sub-7") < at(done), "{done}\n{page}");
    }

    for (child, line) in [
        ("sub-31", "cargo test -p fleetd children"),
        ("sub-35", "cargo clippy -p daffy-core"),
        ("reviewer", "git diff main"),
        ("lead/sub-7", "README.md"),
    ] {
        let (status, page) = w.get(&format!("/agents/pm/children/{child}")).await;
        assert_eq!(status, 200, "{child}\n{page}");
        assert!(page.contains(line), "{child}: its steps\n{page}");
        let last = child.rsplit('/').next().unwrap();
        assert!(page.contains("<a href=\"/agents/pm/children\">Children</a> &gt; "), "{page}");
        assert!(page.contains(&format!(" &gt; </span>{last} <span id=\"head-status\"")), "{page}");
        assert!(!page.contains("id=\"lost\""), "{child}\n{page}");
        let start = page.find("<main>").unwrap();
        let main = &page[start..start + page[start..].find("</main>").unwrap()];
        assert!(!main.contains("<form"), "the children pages have no form: {main}");
        assert!(main.contains("<dt>Upstream</dt>"), "{child}: its summary\n{main}");
        assert!(main.contains("Anthropic"), "{child}: the served upstream\n{main}");
    }

    // The lost one names its last committed step, step 1 (a read), above
    // the step it was in when it was lost.
    let (status, page) = w.get("/agents/pm/children/sub-40").await;
    assert_eq!(status, 200, "{page}");
    let lost = &page[page.find("id=\"lost\"").expect("the lost box")..];
    let lost = &lost[..lost.find("<dl").unwrap_or(lost.len())];
    assert!(
        lost.contains("is step <a href=\"/agents/pm/children/sub-40/events/1\">1</a>"),
        "{lost}"
    );
    assert!(lost.contains("nix/tests/agent.nix"), "{lost}");
    assert!(!lost.contains("nix build"), "the step in flight is not committed: {lost}");
    assert!(page.contains("nix build"), "the log has it: {page}");
    assert!(page.find("id=\"lost\"") < page.find("id=\"child-summary\""), "at the top");

    let (status, page) = w.get("/agents/pm/children/sub-40/events/2").await;
    assert_eq!(status, 200, "{page}");
    assert!(
        page.contains("&gt; <a href=\"/agents/pm/children/sub-40\">sub-40</a> &gt; "),
        "{page}"
    );
    assert!(page.contains("</span>event 2 <span id=\"head-status\""), "{page}");
    assert!(page.contains("<a href=\"/agents/pm/children/sub-40/log?before=3\">In the log</a>"));
    assert!(page.contains("&quot;step_completed&quot;"), "{page}");

    for missing in [
        "/agents/pm/children/sub-99",
        "/agents/pm/children/nope",
        "/agents/pm/children/sub-40/events/99",
        "/agents/pm/children/sub-40/events/x",
        "/agents/qa/children",
        "/agents/qa/children/sub-40",
    ] {
        assert_eq!(w.get(missing).await.0, 404, "{missing}");
    }
    // The Fleet page's cost of pm includes its children's.
    let (_, page) = w.get("/").await;
    assert!(page.contains("$2.75"), "{page}");
    w.fleetd.stop().await;
}

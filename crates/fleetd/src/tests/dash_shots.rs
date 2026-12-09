//! The fixture fleet of `cargo xtask dash-shots` (`fleetd/dashboard.md`,
//! "Look"): agents in the states the artboards show, and every page that
//! `spec/fleetd/dashboard-mocks/shots.json` names. The test checks that
//! each page renders. With `DASH_SHOTS_OUT=<dir>` it also writes each page
//! to `<dir>/<name>.html`, and the stylesheet to `<dir>/static/`, for the
//! screenshots.

use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

use daffy_core::fleet::gateway::admin;
use daffy_core::fleet::gateway::catalog::{self, Tool};
use daffy_core::fleet::supervision::{self, acks, alerts};
use daffy_core::fleet::{Actor, AgentName};
use daffy_core::log::payloads::{
    AlertRaised, ChangeCause, CompactionCompleted, CompactionReason, CompactionStarted,
    CompactionTokens, DefinitionLoaded, EffectPolicy, InboxDelivered, InboxItem, ModelId, Outcome,
    OutputBody, StateChanged, StepCompleted, StepKind, StepOutput, StepPoisoned, StepStarted,
    TimerSet, ToolCall, ToolOutput,
};
use daffy_core::log::{EventKind, NewEvent, Source, StepLink};
use daffy_core::proxy::calls;
use daffy_core::replica;
use daffy_core::tools::{Registry, ToolUser};
use daffy_core::units::Usd;
use daffy_core::{Clock, Hash, Seq, Timestamp, compaction, definition};
use serde_json::{Value, json};

use super::ERROR_BOX;
use super::dashboard_reads::{World, item, loaded, tool_step};
use super::files::{fake_exe_api, read_step};
use super::{OPERATOR, add_agent, socket};
use crate::features::dashboard::page::CSS;

const SHOTS: &str = include_str!("../../../../spec/fleetd/dashboard-mocks/shots.json");
/// The artboards' stylesheet and the dashboard's.
const MOCK_CSS: &str = include_str!("../../../../spec/fleetd/dashboard-mocks/daffy.css");
const CSS_FILE: &str = include_str!("../features/dashboard/daffy.css");

/// The directory the test writes the pages to, if set.
const OUT: &str = "DASH_SHOTS_OUT";

/// pm's definition: `v1` is this text, `v2` adds the daily cost. pm runs
/// `v1`, so its Definition page shows the diff to `v2` (artboard
/// `Definition`).
fn pm_definition(work: &str) -> String {
    format!(
        "name = \"pm\"\nrole = \"project manager for the fixture fleet\"\nidentity = \"You are pm.\"\n\
         model = \"m\"\nprovider.upstream = \"x\"\ntools.workdir = \"{work}\"\n\
         state.path = \"state.md\"\nchannels.enabled = [\"cli\", \"dashboard\"]\n"
    )
}

/// An alert as long as an upstream error body.
const LONG_ALERT: &str = "the model upstream answered 529 three times. Body: {\"type\":\"error\",\"error\":\
{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"},\"request_id\":\"req_0123456789abcdef\"}. \
Retries used up at 3; the step stays in flight and agentd retries after its backoff. \
Upstream headers: retry-after 30, x-should-retry true, content-length 142, server cloudflare.";

async fn def(w: &World, op: &str, agent: &str, text: &str) {
    let line = json!({"op": op, "agent": agent, "text": text}).to_string();
    let answer = socket::ask(w.fleetd.socket(), &[&line]).await.remove(0);
    assert!(answer.get("code").is_none(), "{agent}: {answer}");
}

/// An `inbox_received` as `inbox::receive` appends it: the event's source
/// is the item's (the inbox page's transcript selects on it).
fn inbox(source: &str, sender: &str, body: &str) -> NewEvent {
    NewEvent::new(EventKind::InboxReceived(InboxItem {
        source: Source::new(source),
        sender: Some(sender.into()),
        sent_at: Timestamp(0),
        dedupe_key: body.into(),
        body: body.into(),
        meta: json!({}),
        ambient: false,
    }))
    .source(Source::new(source))
}

fn timer(w: &World, after: Duration, repeat: Option<&str>, reason: &str) -> NewEvent {
    let fire_at = Timestamp(w.clock.now().as_millis() + i64::try_from(after.as_millis()).unwrap());
    let t = TimerSet { fire_at, repeat: repeat.map(Into::into), reason: reason.into() };
    NewEvent::new(EventKind::TimerSet(t)).step(StepLink::This)
}

/// pm's `state.md` (seq 2) and a threshold compaction (seq 3, 4) whose
/// prefix the definition `text` renders: the Context page shows a request.
fn compacted(text: &str) -> [NewEvent; 3] {
    let state = "# State\n\nSoak hour 19/24, all green.\n";
    let def = definition::parse(text).unwrap();
    let registry = Registry::builtin(&def.tools, ToolUser::Agentd, None);
    let done = CompactionCompleted {
        started: Seq(3),
        new_head: Seq(3),
        prefix: compaction::prefix(&def, "v1", &registry, None),
        state_version: Seq(2),
        handoff: "next: draft the dashboard spec outline for the operator.".into(),
        fork_steps: 3,
        tokens: Some(CompactionTokens { before: 271_200, after: 18_700 }),
    };
    let started = CompactionStarted {
        reason: CompactionReason::Threshold,
        old_head: Seq(1),
        model: ModelId(def.model),
    };
    let changed = StateChanged {
        hash: Hash::of(state.as_bytes()),
        text: Some(state.into()),
        cause: ChangeCause::Step,
    };
    [
        NewEvent::new(EventKind::StateChanged(changed)),
        NewEvent::new(EventKind::CompactionStarted(started)),
        NewEvent::new(EventKind::CompactionCompleted(done)),
    ]
}

/// pm's `read` of `path`: started (seq `at`) and completed with its view.
fn read_pair(at: u64, path: &Path) -> [NewEvent; 2] {
    let call = ToolCall { model_step: Seq(1), tool_use_id: "tu-read".into() };
    let started = StepStarted {
        kind: StepKind::Tool { name: "read".into(), call },
        input: json!({"path": path}),
        policy: EffectPolicy::Rerun,
        attempt: 1,
    };
    [
        NewEvent::new(EventKind::StepStarted(started)).step(StepLink::This),
        read_step(path).step(StepLink::Of(Seq(at))),
    ]
}

/// pm's `send` to `dashboard`: started (seq `at`) and completed.
fn reply(at: u64, text: &str) -> [NewEvent; 2] {
    let call = ToolCall { model_step: Seq(1), tool_use_id: "tu".into() };
    let started = StepStarted {
        kind: StepKind::Tool { name: "send".into(), call },
        input: json!({"to": "dashboard", "text": text}),
        policy: EffectPolicy::Verify,
        attempt: 1,
    };
    let body = OutputBody::Text { text: "sent to dashboard as pm/1/9".into() };
    let output =
        StepOutput::Tool(ToolOutput { body, is_error: false, view: None, blocked_by: None });
    let done = StepCompleted { outcome: Outcome::Ok, output, duration_ms: 1, verified: false };
    [
        NewEvent::new(EventKind::StepStarted(started)).step(StepLink::This),
        NewEvent::new(EventKind::StepCompleted(done)).step(StepLink::Of(Seq(at))),
    ]
}

/// pm's poisoned `bash` step `id` (its first `step_started` is seq `id`),
/// as core/step ends it: three attempts, `step_poisoned`, the failed
/// completion and the `poisoned` alert. The agent page's alert box links
/// to the step and has the clear.
fn poisoned(id: u64) -> Vec<NewEvent> {
    let call = ToolCall { model_step: Seq(1), tool_use_id: "tu-kill".into() };
    let started = |attempt| StepStarted {
        kind: StepKind::Tool { name: "bash".into(), call: call.clone() },
        input: json!({"command": "cargo xtask kill --runs 200"}),
        policy: EffectPolicy::Rerun,
        attempt,
    };
    let of = StepLink::Of(Seq(id));
    let mut out = vec![NewEvent::new(EventKind::StepStarted(started(1))).step(StepLink::This)];
    for attempt in 2..=3 {
        out.push(NewEvent::new(EventKind::StepStarted(started(attempt))).step(of));
    }
    let p = StepPoisoned { attempts: 3, last_error: Some("agentd exited (signal 9)".into()) };
    let text = "not run: this call crashed agentd 3 times";
    let body = OutputBody::Text { text: text.into() };
    let output =
        StepOutput::Tool(ToolOutput { body, is_error: true, view: None, blocked_by: None });
    let done =
        StepCompleted { outcome: Outcome::Poisoned, output, duration_ms: 1, verified: false };
    out.extend([
        NewEvent::new(EventKind::StepPoisoned(p)).step(of),
        NewEvent::new(EventKind::StepCompleted(done)).step(of),
        NewEvent::new(EventKind::AlertRaised(AlertRaised::poisoned(Seq(id), "bash", 3))),
    ]);
    out
}

/// The fixture fleet: pm (working, a dashboard conversation, timers, a
/// poisoned step and its alert, children: `dashboard_children::fixture`),
/// code-4 (a long alert), bench (never heard from: silent), research-3
/// (held), code-3 (a newer definition saved), triage (items waiting).
/// pm's workdir is `work`.
#[expect(clippy::too_many_lines, reason = "dashboard screenshot fixture setup")]
async fn fixture(work: &Path) -> World {
    std::fs::create_dir_all(work.join("spec")).unwrap();
    std::fs::write(work.join("state.md"), "# State\n\nSoak hour 19/24, all green.\n").unwrap();
    let milestones = "## Dashboard\n\nGoal: the operator sees and controls the fleet.\n";
    std::fs::write(work.join("spec/milestones.md"), milestones).unwrap();
    let (exe_api, _) = fake_exe_api().await;
    let w = World::with(200, |s| s.exe_api_url = exe_api).await;
    let text = pm_definition(work.to_str().unwrap());
    def(&w, "def_add", "pm", &text).await;
    let v2 = format!("{text}limits.daily_cost = \"10\"\n");
    def(&w, "def_push", "pm", &v2).await;
    for agent in ["code-4", "bench", "research-3", "code-3", "triage"] {
        add_agent(&w.fleetd, agent).await;
    }
    let code3 = "name = \"code-3\"\nidentity = \"i\"\nmodel = \"m\"\nprovider.upstream = \"x\"\n\
                 tools.enabled = [\"read\"]\n";
    def(&w, "def_push", "code-3", code3).await;
    // bench was added and never heard from: silent once silent_after passed.
    w.clock.advance(Duration::from_secs(91));

    let pm_loaded = DefinitionLoaded { version: "v1".into(), text: format!("version = 1\n{text}") };
    let mut pm = vec![NewEvent::new(EventKind::DefinitionLoaded(pm_loaded.clone()))];
    pm.extend(compacted(&pm_loaded.text));
    pm.push(inbox("dashboard", "op@example.com", "can you draft the dashboard spec outline?"));
    pm.extend(reply(6, "Outline: pages, sources, actions. Draft in spec/fleetd/dashboard.md."));
    pm.push(timer(&w, Duration::from_hours(1), None, "re-check CI on the main build"));
    pm.push(timer(&w, Duration::from_hours(24), Some("1d"), "nightly check"));
    let read = u64::try_from(pm.len()).unwrap() + 1;
    pm.extend(read_pair(read, &work.join("spec/milestones.md")));
    let step = u64::try_from(pm.len()).unwrap() + 1;
    pm.extend(poisoned(step));
    pm.push(inbox("slack:C0123/1742.10", "U0123", "@pm also check the cachix seed"));
    pm.push(tool_step());
    pm.extend(super::dashboard_children::fixture(&w));
    // The operator's item (seq 5) went to the context; the Slack one waits.
    let text = "<envelope now=\"2026-01-01 00:01 +00:00 (Thu)\" last_activity=\"1m ago\">\n\
                <item id=\"5\" source=\"dashboard\" from=\"op@example.com\"\n      \
                sent=\"2026-01-01 00:00 +00:00 (1m ago)\">\n\
                can you draft the dashboard spec outline?\n</item>\n</envelope>";
    let envelope =
        InboxDelivered { items: vec![Seq(5)], now: w.clock.now(), more: 0, text: text.into() };
    pm.push(NewEvent::new(EventKind::InboxDelivered(envelope)));
    w.replica("pm", pm);
    w.replica("code-4", vec![loaded(1), item("the deploy failed")]);
    w.replica("research-3", vec![loaded(1)]);
    w.replica("code-3", vec![loaded(1)]);
    let triage = vec![
        loaded(1),
        inbox("slack:C0456/1658.01", "U0456", "filed a seed from the drain report"),
        inbox("agent:ci-watch", "ci-watch", "build green on main. NixOS VM tests 41/41."),
    ];
    w.replica("triage", triage);

    let fleet = w.fleetd.fleet();
    let held = AgentName::parse("research-3").unwrap();
    fleet
        .write(|db| Ok(supervision::hold(db, &held, &Actor::Operator, "waiting on design review")))
        .unwrap()
        .unwrap();
    fleet.write(|db| calls::set_fleet_budget(db, &Actor::Operator, Some(Usd(80_000_000)))).unwrap();
    let now = w.clock.now().as_millis();
    for (agent, cost, cache_read) in [("pm", 6_120_000, 58_904), ("code-3", 3_400_000, 9_000)] {
        fleet
            .write(|db| {
                db.db().execute(
                    "INSERT INTO model_calls (agent, step_id, started_at, model, request_hash,
                     bytes, input_tokens, output_tokens, cache_read, cache_write, cost_micros)
                     VALUES (?1, 1, ?2, 'm', 'h', 1, 2311, 1204, ?3, 0, ?4)",
                    rusqlite::params![agent, now, cache_read, cost],
                )?;
                Ok(())
            })
            .unwrap();
    }
    // pm's poisoned alert, copied from its replica as the watch copies it.
    let pm = AgentName::parse("pm").unwrap();
    let file = replica::file(fleet.data(), "pm");
    assert_eq!(fleet.write(|db| alerts::scan(db, &pm, &file)).unwrap(), 1);
    fleet.write(|db| alerts::raise(db, Some("code-4"), "upstream_failed", LONG_ALERT)).unwrap();
    fleet.write(|db| alerts::raise(db, None, "disk_low", "<data> has 9% free.")).unwrap();
    let down = fleet.write(|db| alerts::raise(db, Some("bench"), "silent", "no contact")).unwrap();
    let acked = fleet.write(|db| Ok(acks::ack(db, &[down], &Actor::Operator, "parked"))).unwrap();
    assert_eq!(acked.unwrap(), [down]);
    tools(&w);
    let call = reply(1, "Two PRs merged: the dashboard's procedures and the schedule.");
    super::proc_shots::procedures(&w, call.into()).await;
    w
}

/// The Tools pages' fixture: backend github with three tools, pm granted
/// all but one, and two of pm's calls.
fn tools(w: &World) {
    let schema = json!({"type": "object", "properties": {"owner": {"type": "string"}}});
    let tool = |name: &str, description: &str| Tool {
        name: name.into(),
        description: description.into(),
        input_schema: schema.clone(),
        read_only: false,
    };
    let listed = [
        tool("create_issue", "Create a new issue in a GitHub repository.\nNeeds owner and repo."),
        Tool { read_only: true, ..tool("get_me", "Get the authenticated user.") },
        tool("delete_repository", "Delete a repository."),
    ];
    let url = "https://github-mcp.int.exe.xyz/mcp/";
    let (fleet, op) = (w.fleetd.fleet(), Actor::Operator);
    fleet
        .write(|db| {
            db.transaction(|tx| {
                catalog::add_backend(tx, "github", url, &op)?;
                catalog::refreshed(tx, "github", &listed, &op)
            })
        })
        .unwrap();
    let dash = Actor::Dashboard("op@example.com".into());
    fleet.write(|db| Ok(admin::grant(db, "pm", "github.*", &dash))).unwrap().unwrap();
    let revoke =
        |db: &mut _| admin::revoke(db, "pm", "github.delete_repository", &dash, "too broad");
    fleet.write(|db| Ok(revoke(db))).unwrap().unwrap();
    let now = w.clock.now().as_millis();
    for (n, outcome) in [(1, "ok"), (2, "revoked")] {
        fleet
            .write(|db| {
                db.db().execute(
                    "INSERT INTO gateway_calls (key, agent, step_id, n, tool, args_hash,
                       started_at, state, outcome, duration_ms)
                     VALUES (?1, 'pm', 9, ?2, 'github.get_me', 'h', ?3, 'done', ?4, 412)",
                    rusqlite::params![format!("pm/1/9/{n}"), n, now, outcome],
                )?;
                Ok(())
            })
            .unwrap();
    }
}

/// `path` as a browser asks for it: with the `theme` cookie, and the
/// operator's login, none, or that of a person who is not an operator.
async fn fetch(addr: SocketAddr, path: &str, theme: &str, login: &str) -> (u16, String) {
    let mut req = reqwest::Client::new()
        .get(format!("http://{addr}{path}"))
        .header("Accept", "text/html")
        .header("Cookie", format!("theme={theme}"));
    match login {
        "none" => {}
        "other" => req = req.header("X-Exedev-Userid", "usr-other"),
        _ => req = req.header("X-Exedev-Userid", OPERATOR),
    }
    let res = req.send().await.unwrap();
    (res.status().as_u16(), res.text().await.unwrap())
}

/// `page` as a file next to `static/`: the stylesheet's path relative.
fn write(dir: &Path, name: &str, page: &str) {
    let page = page.replace(&format!("href=\"{CSS}\""), &format!("href=\"{}\"", &CSS[1..]));
    std::fs::write(dir.join(format!("{name}.html")), page).unwrap();
}

/// M9 done-when 7: every page of an agent and of a child ("Primitive
/// pages", "Child pages") is a shot, and no agent page waits in `planned`.
#[test]
fn every_primitive_page_is_a_shot_and_none_is_planned() {
    let shots: Value = serde_json::from_str(SHOTS).unwrap();
    let paths = |key: &str| -> Vec<String> {
        let rows = shots[key].as_array().unwrap();
        rows.iter().map(|s| s["path"].as_str().unwrap().to_owned()).collect()
    };
    let have = paths("shots");
    let tabs = ["", "/context", "/model", "/trigger", "/tools", "/harness", "/log"];
    for base in ["/agents/pm", "/agents/pm/children/sub-40"] {
        for want in tabs.iter().map(|t| format!("{base}{t}")) {
            assert!(have.contains(&want), "no shot of {want}");
        }
    }
    assert!(have.iter().any(|p| p == "/agents/pm/context/files"), "no shot of the files page");
    let planned = paths("planned");
    assert!(!planned.iter().any(|p| p.starts_with("/agents/")), "planned: {planned:?}");
}

/// dash-shots compares like with like: the artboards are drawn by the
/// dashboard's own stylesheet, byte for byte (`fleetd/dashboard.md`, "Look").
#[test]
fn the_artboards_stylesheet_is_the_dashboards() {
    assert!(
        MOCK_CSS == CSS_FILE,
        "copy crates/fleetd/src/features/dashboard/daffy.css to spec/fleetd/dashboard-mocks/"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn every_page_of_the_shots_renders_from_the_fixture_fleet() {
    // A short workdir (not $TMPDIR's /var/folders/... on macOS): the Files
    // shots show it as the artboard shows /home/agent/work/daffy.
    let work = tempfile::Builder::new().prefix("daffy-").tempdir_in("/tmp").unwrap();
    let work = work.path().canonicalize().unwrap();
    let w = fixture(&work).await;
    let addr = w.fleetd.agent_addr();
    let out = std::env::var_os(OUT).map(std::path::PathBuf::from);
    let shots: Value = serde_json::from_str(SHOTS).unwrap();
    let shots = shots["shots"].as_array().unwrap();
    assert_ne!(shots.len(), 0);
    for shot in shots {
        let name = shot["name"].as_str().unwrap();
        let path = shot["path"].as_str().unwrap().replace("{workdir}", work.to_str().unwrap());
        let theme = shot["theme"].as_str().unwrap_or("dark");
        let login = shot["login"].as_str().unwrap_or("operator");
        let (status, page) = fetch(addr, &path, theme, login).await;
        let want = match login {
            "none" => 401,
            "other" => 403,
            _ => 200,
        };
        assert_eq!(status, want, "{name}: {path}\n{page}");
        assert!(page.contains(&format!("data-theme=\"{theme}\"")), "{name}\n{page}");
        assert!(page.contains(&format!("href=\"{CSS}\"")), "{name}\n{page}");
        assert!(!page.contains(ERROR_BOX), "{name}: an error box\n{page}");
        if path.starts_with("/agents/pm/children/") {
            // A child's pages are under pm's Children, with its own tabs.
            let crumb = "<a href=\"/agents/pm/children\">Children</a> &gt; ";
            assert!(page.contains(crumb), "{name}\n{page}");
            assert!(page.contains("<nav id=\"agent-menu\" class=\"tabs\">"), "{name}\n{page}");
        } else if path.starts_with("/agents/pm") {
            // Each of pm's pages starts with its title line and tabs.
            let role = "<span id=\"agent-role\"> <span class=\"gray\">&#8212; \
                        project manager for the fixture fleet</span></span></h1>";
            assert!(page.contains(role), "{name}\n{page}");
            let version = "Harness<span id=\"agent-running-version\" class=\"gray\">v";
            assert!(page.contains(version), "{name}\n{page}");
        }
        if path == "/agents/pm/trigger" {
            // The items beside the envelope pm got: the Slack one waits.
            assert!(page.contains("<div id=\"envelope\">\n<pre class=\"code\">"), "{page}");
            assert!(page.contains("<tr id=\"item-18\" class=\"warn\">"), "{page}");
            assert!(page.contains("id=\"send-hint\" class=\"small gray\">pm is "), "{page}");
        }
        if path == "/agents/pm/context" {
            // A real request at the compaction's head: parts, the tail's
            // read and the head's tokens before and after.
            for part in [
                "id=\"request\">",
                "tool_result read",
                ", threshold, ",
                "271.2k \u{2192} 18.7k</dd>",
            ] {
                assert!(page.contains(part), "{name}: {part}\n{page}");
            }
        }
        if path == "/agents/pm/harness" {
            assert!(page.contains("id=\"def-diff\""), "pm runs v1: the diff to v2\n{page}");
        }
        if path == "/agents/pm/tools" {
            // Revoke… opens to a form: a prose cell, which may take lines.
            let revoke = "<td class=\"prose\" data-head=\"Action\"><details><summary>Revoke";
            assert!(page.contains(revoke), "{name}\n{page}");
        }
        if path == "/agents/pm" {
            // pm's poisoned alert is its replica's: the box has the step.
            let step = ">bash: attempts 3, last error: agentd exited (signal 9)</div>";
            for part in [step, ">View step</a>", "Clear poisoned step "] {
                assert!(page.contains(part), "{name}: {part}\n{page}");
            }
        }
        if let Some(dir) = &out {
            write(dir, name, &page);
        }
    }
    if let Some(dir) = &out {
        let (status, css) = fetch(addr, CSS, "dark", "none").await;
        assert_eq!(status, 200);
        std::fs::create_dir_all(dir.join("static")).unwrap();
        std::fs::write(dir.join(&CSS[1..]), css).unwrap();
    }
    w.fleetd.stop().await;
}

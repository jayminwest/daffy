//! The stress fixture of `cargo xtask dash-audit` (`fleetd/dashboard-design.md`,
//! "Stress fixture"): a fleet whose values are the live extremes of
//! 2026-12-04, so that a page that passes on it passes on a real fleet.
//! Short fixture data is what let the pages of 0.1.0 pass review. The test
//! checks that each page of `dashboard-mocks/audit-pages.txt` renders. With
//! `DASH_AUDIT_OUT=<dir>` it also writes each page in each theme to
//! `<dir>`, the stylesheet to `<dir>/static/` and `manifest.json` (path,
//! theme, file, and `killed` for a page of the list's tag `killed`, which
//! is rendered after the others with the kill switch on);
//! `DASH_AUDIT_PAGES=<file>` names another page list.

use std::fmt::Write as _;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

use daffy_core::fleet::gateway::admin;
use daffy_core::fleet::gateway::catalog::{self, Tool};
use daffy_core::fleet::supervision::{self as sup, alerts};
use daffy_core::fleet::{Actor, AgentName};
use daffy_core::log::payloads::{DefinitionLoaded, OutputBody, StepOutput};
use daffy_core::log::{EventKind, NewEvent, Store};
use daffy_core::replica::{self, After, Replica, batch};
use daffy_core::{Clock, FakeClock, Timestamp};
use serde_json::{Value, json};

use super::dash_stress_charts as charts;
use super::dash_stress_log::{
    self as dash_stress_log, big_input, blob_text, completed, init, pm_events, tool_started,
};
use super::dashboard_reads::World;
use super::files::fake_exe_api;
use super::{ERROR_BOX, OPERATOR, add_agent, socket};
use crate::features::dashboard::page::CSS;

const PAGES: &str = include_str!("../../../../spec/fleetd/dashboard-mocks/audit-pages.txt");
/// The directory the test writes the pages to, if set.
const OUT: &str = "DASH_AUDIT_OUT";
/// A page list other than `PAGES`, if set.
const PAGES_FILE: &str = "DASH_AUDIT_PAGES";
const THEMES: [&str; 2] = ["dark", "light"];

/// The 15 enabled tools, as on the live pm: names to 16 characters.
pub(super) const TOOLS: [&str; 15] = [
    "read",
    "write",
    "edit",
    "bash",
    "search",
    "send",
    "set_timer",
    "cancel_timer",
    "codemode",
    "spawn_subsession",
    "spawn_subagent",
    "end_child",
    "list_children",
    "web_fetch",
    "notify",
];
pub(super) const MODEL: &str = "anthropic/claude-opus-5.5";

/// `n` characters of prose: words, never one long word.
pub(super) fn prose(seed: &str, n: usize) -> String {
    let words = [
        "the",
        "operator",
        "reviews",
        "each",
        "lane",
        "before",
        "merge;",
        "a",
        "failing",
        "gate",
        "stops",
        "push,",
        "and",
        "agent",
        "files",
        "follow-up",
        "seed",
        "with",
        "evidence",
        "from",
        "log.",
    ];
    let mut out = String::from(seed);
    for w in words.iter().cycle() {
        if out.len() + w.len() + 1 > n {
            break;
        }
        out.push(' ');
        out.push_str(w);
    }
    out
}

/// A markdown message of about `n` bytes: a heading, lists, a code line.
pub(super) fn markdown(i: usize, n: usize) -> String {
    let mut out = format!("## Report {i}\n\n");
    let mut k = 0;
    while out.len() < n {
        k += 1;
        let _ = writeln!(out, "- item {k}: {}", prose("", 90));
        if k % 6 == 0 {
            let _ = writeln!(out, "\n    cargo xtask check-all --bail   # run {k}\n");
        }
    }
    out
}

/// pm's definition: 60 fields, an identity of 9 KB on 40 lines, a model id
/// of 25 characters; `max_tokens` makes each of the 166 versions differ.
pub(super) fn definition(work: &str, version: u32) -> String {
    let identity: Vec<String> = (1..=40).map(|i| prose(&format!("{i}."), 228)).collect();
    let tools = TOOLS.map(|t| format!("\"{t}\"")).join(", ");
    format!(
        "name = \"pm\"\n\
         role = \"project manager: plans milestones, triages seeds, reviews the lanes and reports to the operator\"\n\
         identity = \"\"\"\n{}\n\"\"\"\n\
         model = \"{MODEL}\"\nmax_tokens = {}\ncache_ttl = \"1h\"\ntimezone = \"America/Denver\"\n\
         provider.upstream = \"anthropic\"\nprovider.connect_timeout = \"10s\"\n\
         provider.idle_timeout = \"120s\"\nprovider.total_timeout = \"15m\"\n\
         tools.enabled = [{tools}]\ntools.workdir = \"{work}\"\n\
         tools.bash.timeout = \"2m\"\ntools.bash.max_timeout = \"30m\"\n\
         tools.background.max_runtime = \"6h\"\n\
         tools.codemode.timeout = \"60s\"\ntools.codemode.max_calls = 200\ntools.codemode.parallel = 8\n\
         channels.enabled = [\"cli\", \"dashboard\"]\nchannels.down_alert = \"10m\"\n\
         operator.address = \"slack:#daffy-operators-of-the-stress-fleet\"\n\
         hooks.timeout = \"30s\"\nhooks.idle_max_continues = 3\n\
         state.path = \"state.md\"\nfiles.require_view = true\nfiles.git = true\n\
         loop.max_parallel = 4\nloop.stop_grace = \"30s\"\n\
         replication.heartbeat = \"30s\"\nreplication.lag_alert = \"10m\"\n\
         children.max_subsessions = 64\nchildren.max_subagents = 8\nchildren.worktree = true\n",
        identity.join("\n"),
        16_000 + version,
    )
}

async fn op(w: &World, line: &Value) -> Value {
    socket::ask(w.fleetd.socket(), &[&line.to_string()]).await.remove(0)
}

/// 166 versions of pm's definition, each with a comment to 80 characters.
async fn versions(w: &World, work: &str) {
    let answer = op(w, &json!({"op": "def_add", "agent": "pm", "text": definition(work, 1)})).await;
    assert_eq!(answer["added"], true, "{answer}");
    for v in 2..=166 {
        let comment = prose(&format!("v{v}:"), 20 + (v as usize * 7) % 61);
        let line = json!({"op": "def_push", "agent": "pm", "text": definition(work, v), "comment": comment});
        let answer = op(w, &line).await;
        assert!(answer.get("code").is_none(), "v{v}: {answer}");
    }
}

/// `agent`'s replica, as `World::replica` makes it, but a tool output
/// over 16 KB goes to a blob, as agentd stores it, and each event is
/// written at its time.
pub(super) fn replica(w: &World, agent: &str, events: Vec<(Timestamp, NewEvent)>) {
    let clock: Arc<dyn Clock> = w.clock.clone();
    let at = Arc::new(FakeClock::new(events.first().map_or(w.clock.now(), |(t, _)| *t)));
    let log_clock: Arc<dyn Clock> = at.clone();
    let log_dir = tempfile::tempdir().unwrap();
    let file = log_dir.path().join("a.db");
    let mut log = match agent.rsplit_once('/') {
        Some((parent, _)) => Store::create_child(&file, agent, parent, log_clock).unwrap(),
        None => Store::create(&file, agent, log_clock).unwrap(),
    };
    for (t, mut e) in events {
        at.set(t);
        log.transaction(|tx| {
            if let EventKind::StepCompleted(done) = &mut e.kind
                && let StepOutput::Tool(out) = &mut done.output
                && let OutputBody::Text { text } = &out.body
                && text.len() > 16 * 1024
            {
                let size = text.len() as u64;
                out.body = OutputBody::Blob { blob: tx.put_blob(text.as_bytes())?, size };
            }
            tx.append(e)
        })
        .unwrap();
    }
    let file = replica::file(w.fleetd.fleet().data(), agent);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let mut r = Replica::create(&file, 1, clock).unwrap();
    r.accept(agent, &batch(&log, &After::start(), 1 << 22).unwrap()).unwrap();
}

/// The fleet's tables: 50 model calls (pm's at 5-digit steps, as a fleet
/// long at work has), a backend of 15 tools granted to pm, an alert of 2 KB
/// with a JSON body.
fn tables(w: &World) {
    let (fleet, now) = (w.fleetd.fleet(), w.clock.now().as_millis());
    let calls = (0..50).map(|i| ("pm", MODEL, i)).chain(
        ["anthropic/claude-sonnet-4.5", "openai/gpt-5.1-codex-max", MODEL]
            .iter()
            .zip(0..)
            .map(|(m, i)| ("code-1", *m, i)),
    );
    for (agent, model, i) in calls {
        fleet
            .write(|db| {
                db.db().execute(
                    "INSERT INTO model_calls (agent, step_id, started_at, model, request_hash,
                     bytes, input_tokens, output_tokens, cache_read, cache_write, cost_micros)
                     VALUES (?1, ?2, ?3, ?4, 'h', 412000, 2311, 1204, 158904, 2000, 612000)",
                    rusqlite::params![agent, i + 11_601, now - 60_000 * i, model],
                )?;
                Ok(())
            })
            .unwrap();
    }
    let listed: Vec<Tool> = TOOLS
        .iter()
        .enumerate()
        .map(|(i, t)| Tool {
            name: (*t).into(),
            description: prose(&format!("{t}:"), 120 + i * 34),
            input_schema: json!({"type": "object", "properties": {"owner": {"type": "string"}}}),
            read_only: i % 3 == 0,
        })
        .collect();
    let op = Actor::Operator;
    fleet
        .write(|db| {
            db.transaction(|tx| {
                catalog::add_backend(tx, "github", "https://github-mcp.int.exe.xyz/mcp/", &op)?;
                catalog::refreshed(tx, "github", &listed, &op)
            })
        })
        .unwrap();
    let dash = Actor::Dashboard("op@example.com".into());
    fleet.write(|db| Ok(admin::grant(db, "pm", "github.*", &dash))).unwrap().unwrap();
    let body: Vec<Value> = (0..12)
        .map(|i| json!({"type": "overloaded_error", "attempt": i, "message": prose("", 100)}))
        .collect();
    let alert =
        format!("the model upstream answered 529. Body: {}", serde_json::to_string(&body).unwrap());
    fleet.write(|db| alerts::raise(db, Some("pm"), "upstream_failed", &alert)).unwrap();
    fleet.write(|db| alerts::raise(db, None, "disk_low", "<data> has 9% free.")).unwrap();
}

/// The live backends of 2026-12-09 (daffy-2bacd4): one with a URL of 53
/// characters, one whose tools' input schema nests six levels; and one
/// whose refresh failed, so Tools shows its alert and bad row (daffy-edcbb2,
/// daffy-eef98d).
fn backends(w: &World) {
    let fleet = w.fleetd.fleet();
    // lab.run's schema as the live lab's: keys to 20 characters six levels in.
    let null_or = |v: Value| json!({"anyOf": [v, {"type": "null"}], "default": null});
    let resources = json!({"type": "object", "title": "ResourcesArg", "properties": {
        "cpu": {"title": "Cpu", "type": "number"},
        "gpu": null_or(json!({"enum": ["L4", "A100-80GB", "H100"], "type": "string"})),
        "memory_gib": {"title": "Memory Gib", "type": "number"},
    }});
    let schema = json!({
        "$defs": {"ResourcesArg": resources},
        "properties": {
            "cmd": null_or(json!({"items": {"type": "string"}, "type": "array"})),
            "files": null_or(json!({"additionalProperties": {"type": "string"}, "type": "object"})),
            "resources": null_or(json!({"$ref": "#/$defs/ResourcesArg"})),
        },
        "required": ["name"],
        "title": "runArguments",
        "type": "object",
    });
    let tool = |name: &str, schema: &Value| Tool {
        name: name.into(),
        // A first line as the live lab's, then more.
        description: format!("{}\n\n{}", prose(&format!("{name}:"), 75), prose("", 200)),
        input_schema: schema.clone(),
        read_only: name.ends_with("list"),
    };
    let actions = [tool("actions_list", &json!({"type": "object"}))];
    let lab = [tool("run", &schema), tool("read", &schema)];
    let op = Actor::Operator;
    let backends: [(&str, &str, &[Tool]); 2] = [
        ("github-actions", "https://github-mcp.int.exe.xyz/mcp/x/actions/readonly", &actions),
        ("lab", "https://lab.int.exe.xyz/mcp", &lab),
    ];
    for (name, url, tools) in backends {
        fleet
            .write(|db| {
                db.transaction(|tx| {
                    catalog::add_backend(tx, name, url, &op)?;
                    catalog::refreshed(tx, name, tools, &op)
                })
            })
            .unwrap();
    }
    let error = "refresh: POST https://search.int.exe.xyz/mcp: error sending request: \
                 connection refused (os error 111)";
    fleet
        .write(|db| {
            db.transaction(|tx| {
                catalog::add_backend(tx, "search", "https://search.int.exe.xyz/mcp", &op)
            })?;
            catalog::refresh_failed(db.db(), "search", error)
        })
        .unwrap();
}

/// pm's gateway calls as the live pm's of 2026-12-09 (daffy-c42f66): tools
/// named to 27 characters, in steps of five digits.
fn gateway_calls(w: &World) {
    let (fleet, now) = (w.fleetd.fleet(), w.clock.now().as_millis());
    let calls = (0..12_i64).map(|i| {
        let tool = if i % 3 == 0 { "github-actions.actions_list" } else { "github.read" };
        (11_817 - i / 2, i % 2 + 1, tool, now - 60_000 * i)
    });
    fleet
        .write(|db| {
            for (step, n, tool, at) in calls {
                db.db().execute(
                    "INSERT INTO gateway_calls (key, agent, step_id, n, tool, args_hash,
                     started_at, state, outcome, duration_ms)
                     VALUES (?1, 'pm', ?2, ?3, ?4, 'h', ?5, 'done', 'ok', 835)",
                    rusqlite::params![format!("pm/1/{step}/{n}"), step, n, tool, at],
                )?;
            }
            Ok(())
        })
        .unwrap();
}

/// The stress fleet: pm with every extreme, code-1 with three models, 27
/// more `code-*` and one agent with a name of 44 characters, each with a
/// log of the chart range. pm's workdir is `work`.
pub(super) async fn fixture(work: &Path) -> World {
    std::fs::write(work.join("state.md"), markdown(0, 6000)).unwrap();
    // Names as long as the live workdir's: a link lists as `CLAUDE.md -> AGENTS.md`
    // (daffy-c42f66).
    std::fs::write(work.join("AGENTS.md"), markdown(2, 30_000)).unwrap();
    std::os::unix::fs::symlink("AGENTS.md", work.join("CLAUDE.md")).unwrap();
    let (exe_api, _) = fake_exe_api().await;
    let w = World::with(200, |s| s.exe_api_url = exe_api).await;
    let work = work.to_str().unwrap();
    versions(&w, work).await;
    let now = w.clock.now();
    let others: Vec<String> =
        (1..29).map(|i| format!("code-{i}")).chain([charts::LONG.to_owned()]).collect();
    for (k, name) in others.iter().enumerate() {
        add_agent(&w.fleetd, name).await;
        replica(&w, name, charts::agent_events(now.as_millis(), k + 1));
    }
    replica(&w, "pm", pm_events(&w, work));
    for id in 1001..=1060 {
        let read = tool_started(
            "read",
            json!({"path": format!("crates/fleetd/src/features/dashboard/page_{id}.rs")}),
        );
        let done = completed(4, OutputBody::Text { text: prose("", 400) });
        let log = init(1).into_iter().chain([read, done]).map(|e| (now, e)).collect();
        replica(&w, &format!("pm/sub-{id}"), log);
    }
    let call = || {
        let text = format!("version = 166\n{}", definition(work, 166));
        let loaded = DefinitionLoaded { version: "v166".into(), text };
        let blob = completed(5, OutputBody::Text { text: blob_text() });
        let steps = [NewEvent::new(EventKind::DefinitionLoaded(loaded))].into_iter().chain(init(2));
        steps.chain([tool_started("codemode", big_input()), blob]).map(|e| (now, e)).collect()
    };
    super::dash_stress_procs::procedure(&w, call).await;
    tables(&w);
    backends(&w);
    gateway_calls(&w);
    charts::model_calls(w.fleetd.fleet(), now.as_millis());
    charts::fleet_history(w.fleetd.fleet(), now.as_millis());
    super::dash_stress_chat::seed(&w);
    let pm = AgentName::parse("pm").unwrap();
    let file = replica::file(w.fleetd.fleet().data(), "pm");
    w.fleetd.fleet().write(|db| alerts::scan(db, &pm, &file)).unwrap();
    w
}

/// `path` as a browser asks for it, with the `theme` cookie and the operator's login.
async fn fetch(addr: SocketAddr, path: &str, theme: &str) -> (u16, String) {
    let res = reqwest::Client::new()
        .get(format!("http://{addr}{path}"))
        .header("Accept", "text/html")
        .header("Cookie", format!("theme={theme}"))
        .header("X-Exedev-Userid", OPERATOR)
        .send()
        .await
        .unwrap();
    (res.status().as_u16(), res.text().await.unwrap())
}

/// The pages of a page list: one a line, its first word, and whether it has
/// the tag `killed`; `#` starts a comment.
fn paths(list: &str) -> Vec<(&str, bool)> {
    list.lines()
        .filter_map(|l| {
            let mut words = l.split('#').next()?.split_whitespace();
            Some((words.next()?, words.any(|t| t == "killed")))
        })
        .collect()
}

/// The terminal shows the page too (`daffy-tui`, `tui/tui.md`): every
/// tag and class is one its layout knows, and no line is wider than the
/// terminal, on a phone's width and a desktop's, folded and open, with the
/// key hints and without.
fn in_a_terminal(url: &str, page: &str) {
    for (width, open, hints) in [(40, false, true), (80, true, false), (160, false, true)] {
        let shown = daffy_tui::render(page, width, open, hints);
        assert_eq!(shown.unknown, Vec::<String>::new(), "{url}: markup daffy-tui does not know");
        let wide = shown.lines.iter().find(|l| l.chars().count() > width);
        assert_eq!(wide, None, "{url} at {width} columns");
        assert!(shown.lines.len() > 5, "{url} at {width} columns: {:?}", shown.lines);
        let frame = daffy_tui::preview(page, 24, width);
        assert_eq!(frame.len(), 24, "{url} at {width} columns");
        assert!(frame.iter().all(|line| line.chars().count() <= width), "{url} at {width}");
        assert!(frame[23].contains("NORMAL"), "{url}: {frame:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn every_page_of_the_audit_renders_from_the_stress_fleet() {
    let work = tempfile::Builder::new().prefix("daffy-").tempdir_in("/tmp").unwrap();
    let work = work.path().canonicalize().unwrap();
    let w = fixture(&work).await;
    let addr = w.fleetd.agent_addr();
    let out = std::env::var_os(OUT).map(std::path::PathBuf::from);
    let list = std::env::var_os(PAGES_FILE)
        .map_or_else(|| PAGES.to_owned(), |f| std::fs::read_to_string(f).unwrap());
    let mut manifest = Vec::new();
    let pages: Vec<_> = paths(&list).into_iter().enumerate().collect();
    // The pages as the fleet is, then those of the tag `killed`.
    for killed in [false, true] {
        if killed {
            let by = Actor::Operator;
            w.fleetd.fleet().write(|db| sup::kill(db, &by, "stress: runaway")).unwrap();
        }
        for (i, (path, _)) in pages.iter().filter(|(_, (_, k))| *k == killed) {
            let url = path.replace("{workdir}", work.to_str().unwrap());
            for theme in THEMES {
                let (status, page) = fetch(addr, &url, theme).await;
                assert_eq!(status, 200, "{url}\n{page}");
                // A failed run's error is a box of its page's own.
                let own = page.replace(&format!("<div id=\"run-error\">\n{ERROR_BOX}"), "");
                assert!(!own.contains(ERROR_BOX), "{url}: an error box\n{page}");
                if theme == THEMES[0] {
                    in_a_terminal(&url, &page);
                }
                if let Some(dir) = &out {
                    let name = format!("p{i:02}-{theme}.html");
                    let page = page
                        .replace(&format!("href=\"{CSS}\""), &format!("href=\"{}\"", &CSS[1..]));
                    std::fs::write(dir.join(&name), page).unwrap();
                    let mut m = json!({"path": path, "theme": theme, "file": name});
                    if killed {
                        m["killed"] = json!(true);
                    }
                    manifest.push(m);
                }
            }
        }
    }
    if let Some(dir) = &out {
        let (status, css) = fetch(addr, CSS, "dark").await;
        assert_eq!(status, 200);
        std::fs::create_dir_all(dir.join("static")).unwrap();
        std::fs::write(dir.join(&CSS[1..]), css).unwrap();
        std::fs::write(dir.join("manifest.json"), json!({"pages": manifest}).to_string()).unwrap();
    }
    // Tables of messages page by `dashboard.page_rows` (daffy-14e7f5).
    let (_, page) = fetch(addr, "/inbox", "dark").await;
    assert_eq!(page.matches("<tr id=\"item-").count(), 50, "{page}");
    assert!(page.contains("<p class=\"pager\">50 of "), "{page}");
    let (_, page) = fetch(addr, "/agents/pm/trigger", "dark").await;
    assert_eq!(page.matches("<tr id=\"item-").count(), 50, "{page}");
    assert!(page.contains("<p class=\"pager\">50 of 300 items."), "{page}");
    // Context lists ten files in view and folds the rest (daffy-206916);
    // the newest item, a procedure's notice, shows its result closed
    // (daffy-21b56e).
    let (_, page) = fetch(addr, "/agents/pm/context", "dark").await;
    let more = format!("<summary>{} more files</summary>", dash_stress_log::VIEWED - 10);
    assert!(page.contains(&more), "{page}");
    // A child's and an agent call's Context show the Request table of
    // their Init compaction, the empty handoff's note as it is
    // (daffy-2bacd4, daffy-edcbb2).
    for path in ["/agents/pm/children/sub-1001/context", "/runs/1/calls/e2-c13-1/context"] {
        let (_, page) = fetch(addr, path, "dark").await;
        let note = format!("<td class=\"code\">{}</td>", daffy_core::context::EMPTY_HANDOFF);
        assert!(page.contains(&note), "{path}\n{page}");
    }
    let (_, page) = fetch(addr, "/agents/pm/trigger", "dark").await;
    let first = &page[page.find("<tr id=\"item-").unwrap()..];
    let first = &first[..first.find("</tr>").unwrap()];
    assert!(first.contains(&format!("procedure:{}", super::dash_stress_procs::NAME)), "{first}");
    assert!(first.contains("Result:<div class=\"json\"><ul><li><details><summary>"), "{first}");
    // The kill switch is on now: its tile's action is open (daffy-5d174b).
    let (_, page) = fetch(addr, "/", "dark").await;
    assert!(page.contains("<details id=\"kill-form\" open>"), "{page}");
    w.fleetd.stop().await;
}

/// The fixture holds the extremes of "Stress fixture": what the pages
/// show (and the audit measures) is that long.
#[test]
fn the_stress_values_are_as_long_as_the_live_extremes() {
    let def = definition("/tmp/w", 1);
    let identity = &def[def.find("\"\"\"\n").unwrap() + 4..def.rfind("\n\"\"\"").unwrap()];
    assert_eq!(identity.lines().count(), 40);
    assert!((9000..9300).contains(&identity.len()), "{}", identity.len());
    assert_eq!(MODEL.len(), 25);
    assert_eq!(TOOLS.iter().map(|t| t.len()).max(), Some(16));
    assert!(prose("t:", 120 + 14 * 34).len() > 590);
    let input = big_input().to_string();
    assert!((9_500..11_500).contains(&input.len()), "{}", input.len());
    let rows: Value = serde_json::from_str(big_input()["args"].as_str().unwrap()).unwrap();
    assert_eq!(rows.as_array().unwrap().len(), 15);
    let blob = blob_text();
    assert!(!blob.contains('\n') && (17_000..20_000).contains(&blob.len()), "{}", blob.len());
    assert!((3_900..4_300).contains(&markdown(1, 4000).len()));
    assert_eq!(
        paths("# c\n/ \n/agents/pm/x file # f\n\n/ killed\n"),
        [("/", false), ("/agents/pm/x", false), ("/", true)]
    );
}

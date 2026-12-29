//! `fleetd/dashboard.md`, the definition editor ("Actions": Validate, Save,
//! Revert; "Tests": M4 test 2 and the stale save), through the real port
//! 8000. The agent is a fake: the sync long-poll and a replica file.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use daffy_core::fleet::SOURCE_VM;
use daffy_core::fleet::definitions::{self, stamp};
use daffy_core::log::payloads::{AgentdStarted, DefinitionLoaded};
use daffy_core::log::{EventKind, NewEvent, Store};
use daffy_core::{Clock, FakeClock, Seq, replica};
use serde_json::Value;

use super::{OPERATOR, add_agent, probe};

const DASH: &str = "https://fleet.exe.xyz:8000";
const ME: [(&str, &str); 3] =
    [("X-Exedev-Userid", OPERATOR), ("X-Exedev-Email", "op@x.y"), ("Origin", DASH)];

/// The text `add_agent` saves as v1, before the stamp.
const PM: &str = "name = \"pm\"\nidentity = \"i\"\nmodel = \"m\"\nprovider.upstream = \"x\"\n";

struct Answer {
    status: u16,
    location: String,
    body: String,
}

async fn send(addr: SocketAddr, path: &str, form: Option<&[(&str, &str)]>) -> Answer {
    // A 303 is the answer under test: never follow it.
    let client =
        reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let url = format!("http://{addr}{path}");
    let mut req = match form {
        Some(f) => client.post(url).form(f),
        None => client.get(url),
    };
    for (name, value) in ME {
        req = req.header(name, value);
    }
    let res = req.send().await.unwrap();
    let status = res.status().as_u16();
    let location = res.headers().get("location").map(|v| v.to_str().unwrap().to_owned());
    Answer { status, location: location.unwrap_or_default(), body: res.text().await.unwrap() }
}

/// A script's bare `POST` to `path`: no body, no Content-Type.
async fn bare(addr: SocketAddr, path: &str) -> u16 {
    let mut req = reqwest::Client::new().post(format!("http://{addr}{path}"));
    for (name, value) in ME {
        req = req.header(name, value);
    }
    req.send().await.unwrap().status().as_u16()
}

/// `GET /v1/definition` as agent `pm`'s VM: the status and the version.
async fn sync(addr: SocketAddr, after: u64, wait: u64) -> (u16, Option<u64>, String) {
    let url = format!("http://{addr}/v1/definition?after={after}&wait={wait}");
    let res = reqwest::Client::new().get(url).header(SOURCE_VM, "pm").send().await.unwrap();
    let status = res.status().as_u16();
    let text = res.text().await.unwrap();
    let v: Value = if text.is_empty() { Value::Null } else { serde_json::from_str(&text).unwrap() };
    (status, v["version"].as_u64(), v["text"].as_str().unwrap_or("").to_owned())
}

/// `(version, saved_by)` of each of `pm`'s rows, and the actor of each
/// `definition_saved`.
fn saved(fleetd: &crate::Fleetd) -> (Vec<(i64, String)>, Vec<String>) {
    let db = fleetd.fleet().reader().unwrap();
    let mut stmt = db
        .db()
        .prepare("SELECT version, saved_by FROM definition_versions WHERE agent = 'pm' ORDER BY 1")
        .unwrap();
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    let rows = rows.collect::<Result<_, _>>().unwrap();
    let events = db.events(Seq(0), 100).unwrap();
    let actors = events.into_iter().filter(|e| e.kind == "definition_saved").map(|e| e.actor);
    (rows, actors.collect())
}

/// The fake agent's replica, with `events` in it.
fn replica(dir: &std::path::Path, events: Vec<EventKind>) {
    std::fs::create_dir_all(dir.join(replica::DIR)).unwrap();
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
    let mut log = Store::create(&replica::file(dir, "pm"), "pm", clock).unwrap();
    for e in events {
        log.append(NewEvent::new(e)).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_save_is_by_the_operator_and_the_agent_gets_it_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = probe(dir.path()).await;
    let addr = fleetd.agent_addr();
    add_agent(&fleetd, "pm").await;
    let page = send(addr, "/agents/pm/harness", None).await;
    assert_eq!(page.status, 200, "{}", page.body);
    for part in [
        "<form id=\"editor\" method=\"post\" action=\"/agents/pm/definition\">",
        "<input type=\"hidden\" name=\"base\" value=\"1\">",
        "spellcheck=\"false\">\nname = &quot;pm&quot;\nversion = 1\nidentity",
        "formaction=\"/agents/pm/definition/validate\">Validate</button>",
        "<p id=\"def-summary\" class=\"status\">pm has loaded no version yet. The \
         latest is <b>v1</b> (sha256:",
        "Save writes <b>v2</b> to fleet.db",
        "<h2>definition.toml (draft of v1)</h2>",
        "<button type=\"submit\"><b>Save as v2</b></button>",
        "<tr id=\"version-1\"><td class=\"id\">v1<span class=\"gray\"> latest</span></td>",
    ] {
        assert!(page.body.contains(part), "{part}\n{}", page.body);
    }
    assert!(!page.body.contains("Revert to v1"), "the latest has no revert");
    assert!(!page.body.contains("def-others"), "no other agent");

    // The agent waits for the next version; the browser sends CRLF.
    let poll = tokio::spawn(sync(addr, 1, 30));
    tokio::time::sleep(Duration::from_millis(200)).await;
    let started = Instant::now();
    let text = format!("{PM}role = \"r\"\n").replace('\n', "\r\n");
    let form = [("text", text.as_str()), ("comment", "a role"), ("base", "1")];
    let a = send(addr, "/agents/pm/definition", Some(&form)).await;
    assert_eq!((a.status, a.location.as_str()), (303, "/agents/pm/harness"), "{}", a.body);
    let (status, version, synced) = poll.await.unwrap();
    assert_eq!((status, version), (200, Some(2)));
    assert!(started.elapsed() < Duration::from_secs(10), "the save woke the long-poll");
    assert_eq!(synced, stamp(&format!("{PM}role = \"r\"\n"), 2));
    let (rows, actors) = saved(&fleetd);
    assert_eq!(rows, [(1, "operator".into()), (2, "dashboard:op@x.y".into())]);
    assert_eq!(actors, ["operator", "dashboard:op@x.y"]);

    // The agent loads it; the page shows what it runs.
    let loaded = DefinitionLoaded { version: "v2".into(), text: synced };
    let started = AgentdStarted {
        binary: "agentd 0.0.0-rc.1 (old)".into(),
        definition: "v1".into(),
        down_ms: 0,
        in_flight: 0,
        poisoned: 0,
    };
    replica(
        dir.path(),
        vec![EventKind::AgentdStarted(started), EventKind::DefinitionLoaded(loaded)],
    );
    let page = send(addr, "/agents/pm/harness", None).await;
    for part in [
        "<p id=\"def-summary\" class=\"status\">pm runs <b>v2</b>. The latest is <b>v2</b>",
        "by dashboard:op@x.y. Save writes <b>v3</b>",
        "<span class=\"gray\"> latest, running</span></td>",
        "<td class=\"id\" data-head=\"By\">dashboard:op@x.y</td><td class=\"prose\" data-head=\"Comment\">a role</td>",
        "title=\"Revert to v1\">revert</button>",
        "<div id=\"binary-warning\" class=\"box alert\" role=\"alert\">pm runs agentd \
         0.0.0-rc.1 (old), older than",
    ] {
        assert!(page.body.contains(part), "{part}\n{}", page.body);
    }
    assert!(!page.body.contains("def-diff"), "running is the latest: no diff");

    // Another agent, which has loaded none of its versions: amber.
    add_agent(&fleetd, "ops").await;
    let page = send(addr, "/agents/pm/harness", None).await;
    for part in [
        " id=\"def-others\">",
        "<tr id=\"other-ops\" class=\"warn\"><td class=\"id\"><a href=\"/agents/ops/harness\">ops</a>\
         </td><td class=\"st\" data-head=\"Running\"><span class=\"gray\">-</span></td>\
         <td class=\"prose\" data-head=\"Latest\"><span class=\"amb\">v1 (saved ",
        "<a href=\"/definitions\">all 2 agents\u{2026}</a>",
    ] {
        assert!(page.body.contains(part), "{part}\n{}", page.body);
    }
    // One column: the other agents above the editor, which has the width.
    assert!(!page.body.contains("class=\"cols\""), "{}", page.body);
    let (others, editor) = (page.body.find("def-others"), page.body.find("<h2>definition.toml"));
    assert!(others.is_some() && others < editor, "{}", page.body);
    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_versions_show_a_page_of_the_newest_and_page_back() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = probe(dir.path()).await;
    let addr = fleetd.agent_addr();
    add_agent(&fleetd, "pm").await;
    let pm = daffy_core::fleet::AgentName::parse("pm").unwrap();
    for i in 2..=60 {
        let text = format!("{PM}role = \"r{i}\"\n");
        fleetd
            .fleet()
            .write(|db| Ok(definitions::save(db, pm.clone(), &text, "operator", "")))
            .unwrap()
            .unwrap();
    }
    let page = send(addr, "/agents/pm/harness", None).await;
    assert_eq!(page.status, 200, "{}", page.body);
    assert!(page.body.contains("<tr id=\"version-60\">"), "{}", page.body);
    assert!(page.body.contains("<tr id=\"version-11\">"), "{}", page.body);
    assert!(!page.body.contains("<tr id=\"version-10\">"), "{}", page.body);
    assert!(
        page.body.contains(
            "<p class=\"pager\">50 of 60 versions. <a href=\"/agents/pm/harness?before=11\">older</a></p>"
        ),
        "{}",
        page.body
    );
    let older = send(addr, "/agents/pm/harness?before=11", None).await;
    assert_eq!(older.status, 200, "{}", older.body);
    assert!(older.body.contains("<tr id=\"version-10\">"), "{}", older.body);
    assert!(!older.body.contains("<tr id=\"version-11\">"), "{}", older.body);
    assert!(
        older.body.contains(
            "<p class=\"pager\">10 of 60 versions. <a href=\"/agents/pm/harness\">newer</a></p>"
        ),
        "{}",
        older.body
    );
    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_save_on_a_stale_base_gives_409_with_the_diff_and_keeps_the_text() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = probe(dir.path()).await;
    let addr = fleetd.agent_addr();
    add_agent(&fleetd, "pm").await;
    let theirs = format!("{PM}role = \"theirs\"\n");
    let form = [("text", theirs.as_str()), ("base", "1")];
    assert_eq!(send(addr, "/agents/pm/definition", Some(&form)).await.status, 303);

    // An edit of v1, saved after v2.
    let mine = format!("{PM}role = \"<mine>\"\n");
    let form = [("text", mine.as_str()), ("comment", "c&c"), ("base", "1")];
    let a = send(addr, "/agents/pm/definition", Some(&form)).await;
    assert_eq!(a.status, 409, "{}", a.body);
    for part in [
        "<div id=\"refusal\" class=\"box alert\" role=\"alert\"><b class=\"red\">pm was saved \
         as v2 since v1, the version you edited</b> (conflict)<br>merge the changes from v1 to v2 \
         into your text, then save again</div>",
        "<h2>Changes v1 \u{2192} v2</h2>\n<p class=\"small gray\">Fields: role</p>",
        "<div class=\"ln del\">- version = 1</div>\n<div class=\"ln add\">+ version = 2</div>\n",
        "<div class=\"ln add\">+ role = &quot;theirs&quot;</div>",
        "role = &quot;&lt;mine&gt;&quot;\n</textarea>",
        "name=\"comment\" value=\"c&amp;c\"",
        // A save after the merge goes in.
        "<input type=\"hidden\" name=\"base\" value=\"2\">",
    ] {
        assert!(a.body.contains(part), "{part}\n{}", a.body);
    }
    let at = |id: &str| a.body.find(id).unwrap_or_else(|| panic!("{id}\n{}", a.body));
    assert!(at("id=\"agent-menu\"") < at("id=\"refusal\""), "the refusal after the sub-menu");
    assert!(at("id=\"refusal\"") < at("id=\"def-summary\""), "then the note");
    assert_eq!(saved(&fleetd).0.len(), 2, "no row");

    // A text that fails a check: 409, every field, the text and base kept.
    let typo = format!("{PM}[tools]\nenabeld = [\"read\"]\n");
    let form = [("text", typo.as_str()), ("base", "2")];
    let a = send(addr, "/agents/pm/definition", Some(&form)).await;
    assert_eq!(a.status, 409, "{}", a.body);
    assert!(
        a.body.contains("the definition is not valid:</b> (invalid)\n<ul>\n<li>"),
        "{}",
        a.body
    );
    assert!(a.body.contains("tools.enabeld"), "{}", a.body);
    assert!(a.body.contains("enabeld = [&quot;read&quot;]\n</textarea>"), "{}", a.body);
    assert!(a.body.contains("name=\"base\" value=\"2\""), "{}", a.body);
    // No base: never the latest.
    let form = [("text", mine.as_str())];
    assert_eq!(send(addr, "/agents/pm/definition", Some(&form)).await.status, 409);
    // A base that is not a number, or a bare post: the same refusal, not 422 or 415.
    let form = [("text", mine.as_str()), ("base", "x")];
    assert_eq!(send(addr, "/agents/pm/definition", Some(&form)).await.status, 409);
    assert_eq!(bare(addr, "/agents/pm/definition").await, 409);
    assert_eq!(saved(&fleetd).0.len(), 2, "no row");
    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_save_and_a_revert_answer_303_to_the_forms_back() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = probe(dir.path()).await;
    let addr = fleetd.agent_addr();
    add_agent(&fleetd, "pm").await;
    // As every action's 303 (`post::see_other`): the form's `back` when it
    // is a path of this origin, else the page the form is on.
    let next = format!("{PM}role = \"r\"\n");
    let form = [("text", next.as_str()), ("base", "1"), ("back", "/agents/pm/harness?days=7")];
    let a = send(addr, "/agents/pm/definition", Some(&form)).await;
    assert_eq!((a.status, a.location.as_str()), (303, "/agents/pm/harness?days=7"), "{}", a.body);
    let form = [("version", "1"), ("back", "https://evil.example/")];
    let a = send(addr, "/agents/pm/definition/revert", Some(&form)).await;
    assert_eq!((a.status, a.location.as_str()), (303, "/agents/pm/harness"), "{}", a.body);
    fleetd.stop().await;
}

/// A failed write of `fleet.db` is the 500 page, as every action's is: only
/// the save checks and a stale `base` refuse with 409.
#[tokio::test(flavor = "multi_thread")]
async fn a_storage_failure_on_save_or_revert_is_500_not_409() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = probe(dir.path()).await;
    let addr = fleetd.agent_addr();
    add_agent(&fleetd, "pm").await;
    // Save v2 first so reverting to v1 actually attempts an INSERT (reverting
    // to the current version is a no-op that inserts no row).
    let v2 = format!("{PM}role = \"v2\"\n");
    let form = [("text", v2.as_str()), ("base", "1")];
    let a = send(addr, "/agents/pm/definition", Some(&form)).await;
    assert_eq!(a.status, 303, "{}", a.body);
    // The next row's insert fails, as a full disk or a corrupt `fleet.db`'s
    // write does; the reads still work, so the page renders.
    let fleet = fleetd.fleet().clone();
    let sql = |q: &'static str| {
        fleet.write(|db| Ok(db.db().execute_batch(q)?)).unwrap();
    };
    sql("CREATE TRIGGER refuse BEFORE INSERT ON definition_versions
         BEGIN SELECT RAISE(ABORT, 'disk I/O error'); END");
    let next = format!("{PM}role = \"r\"\n");
    let form = [("text", next.as_str()), ("base", "2")];
    let a = send(addr, "/agents/pm/definition", Some(&form)).await;
    assert_eq!(a.status, 500, "{}", a.body);
    assert!(a.body.contains("<h1>Error</h1>"), "{}", a.body);
    assert!(a.body.contains("fleet DB: disk I/O error"), "{}", a.body);
    assert!(!a.body.contains("id=\"refusal\""), "not a refusal: {}", a.body);
    let form = [("version", "1")];
    let a = send(addr, "/agents/pm/definition/revert", Some(&form)).await;
    assert_eq!(a.status, 500, "{}", a.body);
    assert_eq!(saved(&fleetd).0.len(), 2, "no row");
    // The write works again: the same save goes in.
    sql("DROP TRIGGER refuse");
    let form = [("text", next.as_str()), ("base", "2")];
    let a = send(addr, "/agents/pm/definition", Some(&form)).await;
    assert_eq!((a.status, a.location.as_str()), (303, "/agents/pm/harness"), "{}", a.body);
    assert_eq!(saved(&fleetd).0.len(), 3, "the row");
    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn validate_writes_nothing_and_revert_saves_an_old_text() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = probe(dir.path()).await;
    let addr = fleetd.agent_addr();
    add_agent(&fleetd, "pm").await;
    let next = format!("{PM}role = \"r\"\n");
    let ops = PM.replace("\"pm\"", "\"ops\"");
    for (text, says) in [
        (next.as_str(), "<span class=\"grn\" id=\"valid\">Valid. A save adds v2.</span>"),
        (PM, "Valid, and equal to the latest version. A save adds no version."),
        (ops.as_str(), "is not the agent&#39;s name"),
    ] {
        let form = [("text", text), ("comment", "c"), ("base", "1")];
        let a = send(addr, "/agents/pm/definition/validate", Some(&form)).await;
        assert_eq!(a.status, 200, "{}", a.body);
        assert!(a.body.contains(says), "{says}\n{}", a.body);
        assert!(a.body.contains("name=\"comment\" value=\"c\""), "kept");
    }
    assert_eq!(saved(&fleetd).0.len(), 1, "validate adds no row");

    let form = [("text", next.as_str()), ("base", "1")];
    assert_eq!(send(addr, "/agents/pm/definition", Some(&form)).await.status, 303);
    let a = send(addr, "/agents/pm/definition/revert", Some(&[("version", "1")])).await;
    assert_eq!((a.status, a.location.as_str()), (303, "/agents/pm/harness"));
    let (rows, actors) = saved(&fleetd);
    assert_eq!(rows[2], (3, "revert".into()));
    assert_eq!(actors[2], "dashboard:op@x.y");
    assert_eq!(sync(addr, 2, 0).await.2, stamp(PM, 3));
    let a = send(addr, "/agents/pm/definition/revert", Some(&[("version", "9")])).await;
    assert_eq!(a.status, 409, "{}", a.body);
    assert!(a.body.contains("agent pm has no version 9</b> (not_found)"), "{}", a.body);
    let a = send(addr, "/agents/pm/definition/revert", Some(&[("version", "x")])).await;
    assert_eq!(a.status, 409, "not 422: {}", a.body);
    assert_eq!(bare(addr, "/agents/pm/definition/revert").await, 409, "not 415");
    assert_eq!(saved(&fleetd).0.len(), 3);

    // An agent not in `agents`: the 404 page, for every route.
    for (path, form) in [
        ("/agents/qa/harness", None),
        ("/agents/qa/definition", Some(&[("text", PM), ("base", "1")][..])),
        ("/agents/qa/definition/validate", Some(&[("text", PM)][..])),
        ("/agents/qa/definition/revert", Some(&[("version", "1")][..])),
        ("/agents/Not%20One/harness", None),
    ] {
        let a = send(addr, path, form).await;
        assert_eq!(a.status, 404, "{path}: {}", a.body);
        assert!(a.body.contains("<ul id=\"agent-list\">"), "{path}: {}", a.body);
    }
    fleetd.stop().await;
}

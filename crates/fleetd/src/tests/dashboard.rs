//! `fleetd/dashboard.md`, the frame of every page ("Pages", "Theme and
//! layout"), through the real port 8000.

use std::net::SocketAddr;
use std::sync::Arc;

use daffy_core::fleet::Actor;
use daffy_core::fleet::supervision::{acks, alerts};
use daffy_core::log::payloads::{AgentdStarted, InboxItem};
use daffy_core::log::{EventKind, NewEvent, Source, Store};
use daffy_core::{Clock, FakeClock, Timestamp, replica};
use serde_json::json;

use super::{OPERATOR, add_agent, probe};

struct Answer {
    status: u16,
    headers: reqwest::header::HeaderMap,
    body: String,
}

impl Answer {
    fn header(&self, name: &str) -> &str {
        self.headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or("")
    }
}

async fn get(addr: SocketAddr, path: &str, headers: &[(&str, &str)]) -> Answer {
    // A 303 is the answer under test: never follow it.
    let client =
        reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let mut req = client.get(format!("http://{addr}{path}"));
    for (name, value) in headers {
        req = req.header(*name, *value);
    }
    let res = req.send().await.unwrap();
    let (status, headers) = (res.status().as_u16(), res.headers().clone());
    Answer { status, headers, body: res.text().await.unwrap() }
}

const OP: (&str, &str) = ("X-Exedev-Userid", OPERATOR);

fn events(fleetd: &crate::Fleetd) -> i64 {
    let db = fleetd.fleet().reader().unwrap();
    db.db().query_row("SELECT COUNT(*) FROM fleet_events", [], |r| r.get(0)).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn every_person_gets_the_stylesheet_with_both_themes_and_the_narrow_layout() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = probe(dir.path()).await;
    let addr = fleetd.agent_addr();
    let before = events(&fleetd);
    for who in [&[][..], &[("X-Exedev-Userid", "usr-x")], &[OP]] {
        let a = get(addr, "/static/daffy.css", who).await;
        assert_eq!(a.status, 200, "{who:?}: {}", a.body);
        assert_eq!(a.header("content-type"), "text/css; charset=utf-8");
        assert_eq!(a.header("x-content-type-options"), "nosniff");
        for part in ["[data-theme=\"light\"]", "@media (max-width: 699px)", "min-height: 40px"] {
            assert!(a.body.contains(part), "{part}");
        }
        assert!(a.body.contains("Tahoma, Verdana") && a.body.contains("\"Courier New\""));
    }
    // A read of the stylesheet is no refused login.
    assert_eq!(events(&fleetd), before);
    // An agent VM still gets nothing, and no other path opens with it.
    let a = get(addr, "/static/daffy.css", &[("X-Exedev-Source-Vm", "pm")]).await;
    assert_eq!(a.status, 403);
    let a = get(addr, "/static/other.css", &[]).await;
    assert_eq!(a.status, 404, "{}", a.body);
    // The refused page links the stylesheet it may load.
    let a = get(addr, "/", &[]).await;
    assert_eq!(a.status, 401);
    assert!(a.body.contains("<link rel=\"stylesheet\" href=\"/static/daffy.css\">"), "{}", a.body);
    let hd = "<header id=\"top\" class=\"hd\"><span class=\"hd-brand\">";
    assert!(a.body.contains(hd), "{}", a.body);
    assert!(a.body.contains("<b><a href=\"/\">fleet</a></b>"), "{}", a.body);
    assert!(a.body.contains("<span id=\"version\" class=\"ver\""), "{}", a.body);
    assert!(!a.body.contains("<nav"), "{}", a.body);
    fleetd.stop().await;
}

fn item(key: &str) -> NewEvent {
    NewEvent::new(EventKind::InboxReceived(InboxItem {
        source: Source::new("cli"),
        sender: None,
        sent_at: Timestamp(0),
        dedupe_key: key.into(),
        body: key.into(),
        meta: json!({}),
        ambient: false,
    }))
}

#[tokio::test(flavor = "multi_thread")]
async fn every_page_has_the_header_and_the_menu_with_the_inbox_and_alert_counts() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = probe(dir.path()).await;
    let addr = fleetd.agent_addr();
    add_agent(&fleetd, "pm").await;
    add_agent(&fleetd, "ops").await;
    std::fs::create_dir(dir.path().join(replica::DIR)).unwrap();
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
    // pm's replica, pushed from a log of its own as replication makes it.
    let log_dir = tempfile::tempdir().unwrap();
    let mut log = Store::create(&log_dir.path().join("a.db"), "pm", clock.clone()).unwrap();
    for key in ["a", "b"] {
        log.append(item(key)).unwrap();
    }
    let mut r = replica::Replica::create(&replica::file(dir.path(), "pm"), 1, clock).unwrap();
    let all = replica::batch(&log, &replica::After::start(), 1 << 20).unwrap();
    r.accept("pm", &all).unwrap();
    let down =
        fleetd.fleet().write(|db| alerts::raise(db, Some("pm"), "agent_down", "down")).unwrap();
    let me = [OP, ("X-Exedev-Email", "op@x.y")];
    for path in ["/", "/agents/nobody"] {
        let a = get(addr, path, &me).await;
        for part in [
            "<html lang=\"en\" data-theme=\"dark\">",
            "<b><a href=\"/\">fleet</a></b>",
            "<span class=\"wide\">fleet.exe.xyz:8000</span>",
            "<span id=\"live\" class=\"gray\" data-ping-ms=\"15000\">live: off</span>",
            "<span>op@x.y [",
            "<form method=\"post\" action=\"/__exe.dev/logout\">",
            "<span><a href=\"/chat\">Chat</a></span>",
            "Inbox</a><span id=\"inbox-count\" class=\"count\">2</span>",
            "Alerts</a><span id=\"alert-count\" class=\"count\">1</span>",
            "<span><a href=\"/events\">Events</a></span>\
             <span><a href=\"/definitions\">Definitions</a></span>\
             <span><a href=\"/procedures\">Procedures</a></span>\
             <span><a href=\"/tools\">Tools</a></span>\
             <span><a href=\"/releases\">Releases</a></span></nav>",
        ] {
            assert!(a.body.contains(part), "{path}: {part}\n{}", a.body);
        }
        let back = if path == "/" { "/" } else { "/agents/nobody" };
        assert!(a.body.contains(&format!("/theme?set=light&amp;back={back}\">light</a>")));
    }
    let a = get(addr, "/", &[OP, ("Cookie", "x=1; theme=light")]).await;
    assert!(a.body.contains("data-theme=\"light\""), "{}", a.body);
    assert!(a.body.contains("<span>usr-op ["), "{}", a.body);
    let rows = ["<a href=\"/agents/ops\">ops</a>", "<a href=\"/agents/pm\">pm</a>"];
    // The open alerts link to their agents too: look in the agents table.
    let table = &a.body[a.body.find(" id=\"agents\">").unwrap()..];
    let at: Vec<_> = rows.iter().map(|r| table.find(r).unwrap()).collect();
    assert!(at[0] < at[1], "agents by name");
    let acked = fleetd.fleet().write(|db| Ok(acks::ack(db, &[down], &Actor::Operator, "seen")));
    assert_eq!(acked.unwrap().unwrap(), [down]);
    let a = get(addr, "/", &me).await;
    // No open alert: no badge, but the part a live patch fills.
    assert!(a.body.contains("Alerts</a><span id=\"alert-count\"></span>"), "acked: {}", a.body);
    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_theme_link_sets_only_the_cookie_and_goes_back_to_a_local_path_for_every_person() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = probe(dir.path()).await;
    let addr = fleetd.agent_addr();
    let before = events(&fleetd);
    let a = get(addr, "/theme?set=light&back=/agents/pm%3Fbefore%3D9", &[OP]).await;
    assert_eq!(a.status, 303);
    assert_eq!(a.header("location"), "/agents/pm?before=9");
    assert_eq!(a.header("set-cookie"), "theme=light; Path=/; Max-Age=31536000; SameSite=Strict");
    assert_eq!(a.header("cache-control"), "no-store");
    for back in ["//evil.example", "https://evil.example/", "/\\evil.example", "", "x"] {
        let path = format!("/theme?set=dark&back={back}");
        let a = get(addr, &path, &[OP]).await;
        assert_eq!((a.status, a.header("location")), (303, "/"), "{back}");
        assert!(a.header("set-cookie").starts_with("theme=dark;"), "{back}");
    }
    let a = get(addr, "/theme?set=pink", &[OP]).await;
    assert!(a.header("set-cookie").starts_with("theme=dark;"));
    // The cookie is the browser's: fleetd wrote nothing.
    assert_eq!(events(&fleetd), before);
    // Every person may use the theme link (the 401 and 403 pages have it),
    // and it records no refused login; an agent VM may not.
    for who in [&[][..], &[("X-Exedev-Userid", "usr-x")]] {
        let a = get(addr, "/theme?set=light&back=/agents/pm", who).await;
        assert_eq!((a.status, a.header("location")), (303, "/agents/pm"), "{who:?}");
        assert!(a.header("set-cookie").starts_with("theme=light;"), "{who:?}");
    }
    assert_eq!(events(&fleetd), before);
    let a = get(addr, "/theme?set=light", &[("X-Exedev-Source-Vm", "pm")]).await;
    assert_eq!(a.status, 403);
    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unknown_agent_or_page_gives_404_with_the_list_of_agents() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = probe(dir.path()).await;
    let addr = fleetd.agent_addr();
    let a = get(addr, "/agents/pm", &[OP]).await;
    assert_eq!(a.status, 404);
    assert!(a.body.contains("There is no agent pm.") && a.body.contains("<p>No agents.</p>"));
    add_agent(&fleetd, "pm").await;
    add_agent(&fleetd, "ops").await;
    for (path, what) in [
        ("/agents/nobody", "There is no agent nobody."),
        ("/agents/%3Cb%3E/context/files?path=/", "There is no agent %3Cb%3E."),
        ("/no/such/page?x=1", "There is no page /no/such/page."),
    ] {
        let a = get(addr, path, &[OP]).await;
        assert_eq!(a.status, 404, "{path}");
        assert!(a.header("content-type").starts_with("text/html"), "{path}");
        assert!(
            a.body.contains(&format!("<div class=\"box alert\" role=\"alert\">{what}</div>")),
            "{path}\n{}",
            a.body
        );
        assert!(a.body.contains(
            "<ul id=\"agent-list\">\n<li><a href=\"/agents/ops\">ops</a></li>\n\
             <li><a href=\"/agents/pm\">pm</a></li>\n</ul>"
        ));
        assert!(a.body.contains("<nav id=\"menu\" class=\"menu\">"), "{path}");
    }
    // No login: no list, also on a path that is open to every person.
    let a = get(addr, "/static/none.css", &[("X-Exedev-Userid", "usr-x")]).await;
    assert_eq!(a.status, 404);
    assert!(!a.body.contains("pm"), "{}", a.body);
    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn old_urls_answer_301_to_their_page_with_the_query_and_old_streams_204() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = probe(dir.path()).await;
    let addr = fleetd.agent_addr();
    add_agent(&fleetd, "pm").await;
    for (old, new) in [
        ("/agents/pm/inbox", "/agents/pm/trigger"),
        ("/agents/pm/inbox?before=7", "/agents/pm/trigger?before=7"),
        ("/agents/pm/definition", "/agents/pm/harness"),
        ("/agents/pm/files?path=/w/state.md", "/agents/pm/context/files?path=/w/state.md"),
        ("/agents/pm?before=9", "/agents/pm/log?before=9"),
        ("/agents/pm?kind=inbox_received&q=x", "/agents/pm/log?kind=inbox_received&q=x"),
        // The Releases page's alias.
        ("/changelog", "/releases"),
        ("/changelog?x=1", "/releases?x=1"),
    ] {
        let a = get(addr, old, &[OP]).await;
        assert_eq!((a.status, a.header("location")), (301, new), "{old}");
    }
    for old in [
        "/agents/pm/inbox/stream",
        "/agents/pm/definition/stream",
        "/agents/pm/files/stream",
        "/changelog/stream",
    ] {
        assert_eq!(get(addr, old, &[OP]).await.status, 204, "{old}");
    }
    // The menu's pages answer.
    for page in ["", "/context", "/model", "/trigger", "/tools", "/harness", "/log", "/children"] {
        let a = get(addr, &format!("/agents/pm{page}"), &[OP]).await;
        assert_eq!(a.status, 200, "{page}: {}", a.body);
        assert!(a.body.contains("<nav id=\"agent-menu\" class=\"tabs\">"), "{page}: {}", a.body);
    }
    // No login: the 401, not the redirect.
    assert_eq!(get(addr, "/agents/pm/inbox", &[]).await.status, 401);
    fleetd.stop().await;
}

/// `/releases`: the running build, each agent's build, and the changelog
/// built into fleetd, every text of it escaped.
#[tokio::test(flavor = "multi_thread")]
async fn the_releases_page_shows_the_running_build_the_agents_builds_and_the_changelog() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = probe(dir.path()).await;
    let addr = fleetd.agent_addr();
    add_agent(&fleetd, "pm").await;
    add_agent(&fleetd, "ops").await;
    std::fs::create_dir(dir.path().join(replica::DIR)).unwrap();
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
    let log_dir = tempfile::tempdir().unwrap();
    let mut log = Store::create(&log_dir.path().join("pm.db"), "pm", clock.clone()).unwrap();
    log.append(NewEvent::new(EventKind::AgentdStarted(AgentdStarted {
        binary: "agentd 0.0.9 (a1b2c3d4e5f6)".into(),
        definition: "v1".into(),
        down_ms: 0,
        in_flight: 0,
        poisoned: 0,
    })))
    .unwrap();
    let mut r = replica::Replica::create(&replica::file(dir.path(), "pm"), 1, clock).unwrap();
    let all = replica::batch(&log, &replica::After::start(), 1 << 20).unwrap();
    r.accept("pm", &all).unwrap();

    let a = get(addr, "/releases", &[OP]).await;
    assert_eq!(a.status, 200, "{}", a.body);
    let page = &a.body;
    assert!(page.contains("<h1>Releases</h1>"), "{page}");
    // The running build, then the agents' builds: pm's is older, its row amber.
    assert!(page.contains("<dl class=\"kv\" id=\"releases-build\""), "{page}");
    assert!(page.contains(crate::VERSION), "{page}");
    assert!(page.contains("<table class=\"g full stack\" id=\"releases-agents\">"), "{page}");
    assert!(
        page.contains(
            "<tr id=\"build-pm\" class=\"warn\"><td class=\"id\"><a href=\"/agents/pm\">pm</a></td>\
             <td class=\"id\" data-head=\"Build\">agentd 0.0.9 (a1b2c3d4e5f6)</td>\
             <td class=\"st\" data-head=\"Against fleetd\">\
             <span class=\"amb\">older than fleetd</span></td></tr>"
        ),
        "{page}"
    );
    // No replica yet: no build seen.
    assert!(page.contains("<tr id=\"build-ops\">"), "{page}");
    // The changelog, from the repository's `CHANGELOG.md`: a section a
    // release, a list a category.
    assert!(page.contains("<h2 id=\"release-unreleased\">Unreleased</h2>"), "{page}");
    assert!(page.contains("<h2 id=\"release-0.1.0\">0.1.0 <span class=\"gray\">"), "{page}");
    assert!(page.contains("<p><b>Added</b></p>"), "{page}");
    assert!(page.contains("<p><b>Fixed</b></p>"), "{page}");
    // Every text of it is escaped: `<agent>` in an item is no tag.
    assert!(page.contains("&lt;agent&gt;"), "{page}");
    assert!(!page.contains("<agent>"), "{page}");
    // The menu marks the page shown, bold and not a link.
    assert!(page.contains("<span><b aria-current=\"page\">Releases</b></span>"), "{page}");
    fleetd.stop().await;
}

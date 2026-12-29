//! The dashboard's Tools pages (`fleetd/dashboard.md`, "Tools") through
//! port 8000: what they show, and each action by `dashboard:<email>`.

use serde_json::json;

use super::fake::tool;
use super::{World, world};
use crate::tests::OPERATOR;

/// The operator's login, and the dashboard's own Origin for a post.
const ME: [(&str, &str); 3] = [
    ("X-Exedev-Userid", OPERATOR),
    ("X-Exedev-Email", "op@example.com"),
    ("Origin", "https://fleet.exe.xyz:8000"),
];

async fn operator_world() -> World {
    world(|s| s.operators = daffy_core::fleet::auth::Operators::full([OPERATOR])).await
}

fn client() -> reqwest::Client {
    // A 303 is the answer under test: never follow it.
    reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap()
}

impl World {
    async fn page(&self, path: &str) -> (u16, String) {
        let mut req = client().get(format!("{}{path}", self.addr()));
        for (name, value) in ME {
            req = req.header(name, value);
        }
        let res = req.send().await.unwrap();
        (res.status().as_u16(), res.text().await.unwrap())
    }

    /// `(status, Location, body)` of a form post.
    async fn post(&self, path: &str, form: &[(&str, &str)]) -> (u16, String, String) {
        let mut req = client().post(format!("{}{path}", self.addr())).form(form);
        for (name, value) in ME {
            req = req.header(name, value);
        }
        let res = req.send().await.unwrap();
        let at = res.headers().get("location").and_then(|v| v.to_str().ok()).unwrap_or("");
        (res.status().as_u16(), at.to_owned(), res.text().await.unwrap())
    }

    fn actors(&self, kind: &str) -> Vec<String> {
        let db = self.fleetd.fleet().reader().unwrap();
        let mut stmt =
            db.db().prepare("SELECT actor FROM fleet_events WHERE kind = ?1 ORDER BY seq").unwrap();
        stmt.query_map([kind], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_tools_page_shows_the_backends_and_the_catalog_with_who_has_each_tool() {
    let w = operator_world().await;
    w.grant("github.*");
    w.revoke("github.delete_repository", "too broad");
    let (status, page) = w.page("/tools").await;
    assert_eq!(status, 200, "{page}");
    for part in [
        "<span><b aria-current=\"page\">Tools</b></span><span><a href=\"/releases\">Releases</a></span></nav>",
        "<tr id=\"backend-github\"><td class=\"id\">github</td>",
        "https://github-mcp.int.exe.xyz/mcp/</td><td class=\"num\" data-head=\"Tools\">3</td>",
        "action=\"/tools/backends/github/refresh\"",
        "formaction=\"/tools/backends/github/remove\"",
        "<form id=\"add-backend\"",
        "http-proxy integration",
        "<form id=\"search\" class=\"bar\" method=\"get\" action=\"/tools\">",
        "placeholder=\"words of a name or description\"",
        "<h2>Catalog (16 tools)</h2>",
        "<div id=\"catalog\">\n<details class=\"more\" open><summary>fleet (13 tools)</summary>",
        "</details>\n<details class=\"more\" open><summary>github (3 tools)</summary>",
        "<tr id=\"tool-github.get_me\"><td class=\"prose\"><details><summary>github.get_me</summary>\
         <div class=\"prose\">Get the authenticated user.</div><div class=\"json\">",
        "<span class=\"id\">owner</span>: <span class=\"gray\">object, 1 key</span>",
    ] {
        assert!(page.contains(part), "{part}\n{page}");
    }
    let row = |tool: &str| {
        let at = page.find(&format!("<tr id=\"tool-{tool}\"")).unwrap();
        page[at..at + page[at..].find("</tr>").unwrap()].to_owned()
    };
    assert!(row("github.get_me").contains("<a href=\"/agents/pm/tools\">pm</a>"));
    assert!(
        row("github.get_me").contains(
            "</td><td class=\"st\" data-head=\"Mode\"><span class=\"grn\">ro</span></td>"
        ),
        "readOnlyHint"
    );
    assert!(
        row("github.create_issue").contains(
            "</td><td class=\"st\" data-head=\"Mode\"><span class=\"amb\">rw</span></td>"
        ),
        "no readOnlyHint"
    );
    assert!(!row("github.delete_repository").contains("/agents/pm/tools"), "revoked");

    let (_, hits) = w.page("/tools?q=authenticated").await;
    assert!(hits.contains("tool-github.get_me"), "{hits}");
    assert!(!hits.contains("tool-github.create_issue"), "{hits}");
    assert!(hits.contains("name=\"q\" value=\"authenticated\""), "{hits}");
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_grant_from_the_agent_page_is_the_dashboard_s_and_the_agent_sees_it() {
    let mut w = operator_world().await;
    let (status, page) = w.page("/agents/pm/tools").await;
    assert_eq!(status, 200, "{page}");
    for part in [
        "<a href=\"/\">Fleet</a> &gt; </span>pm <span id=\"head-status\"",
        "<span class=\"tab cur\" aria-current=\"page\">Tools</span>",
        "No grants.",
        "<datalist id=\"picks\"><option value=\"fleet.*\">every tool of fleet</option>",
        "<option value=\"github.*\">every tool of github</option>",
        "<option value=\"github.get_me\">Get the authenticated user.</option>",
        "No calls.",
    ] {
        assert!(page.contains(part), "{part}\n{page}");
    }
    let (status, at, body) =
        w.post("/agents/pm/tools/grant", &[("pattern", "github.get_me")]).await;
    assert_eq!((status, at.as_str()), (303, "/agents/pm/tools"), "{body}");
    assert!(w.search("authenticated").await.contains("github.get_me: granted"));
    assert_eq!(w.actors("tool_granted"), ["dashboard:op@example.com"]);

    let ok = w.call(1, "github.get_me", json!({})).await;
    assert_eq!(ok.0, 200, "{}", ok.1);
    let (_, page) = w.page("/agents/pm/tools").await;
    let step = w.step.get();
    for part in [
        "<td class=\"id\">github.get_me</td><td class=\"st\" data-head=\"State\"><span class=\"grn\">\
         granted</span></td><td class=\"id\" data-head=\"By\">dashboard:op@example.com</td>",
        "action=\"/agents/pm/tools/revoke\"",
        &format!(
            "<a href=\"/agents/pm/events/{step}\">{step}</a> #1</td>\
             <td class=\"id\" data-head=\"Tool\">github.get_me"
        ),
        "<summary>Revoke\u{2026}</summary>",
        "<td class=\"id\" data-head=\"Tool\">github.get_me</td><td class=\"st\" data-head=\"Outcome\">ok</td>",
    ] {
        assert!(page.contains(part), "{part}\n{page}");
    }

    let (status, _, body) = w.post("/agents/pm/tools/grant", &[("pattern", "github.nope")]).await;
    assert_eq!(status, 409, "{body}");
    assert!(body.contains("no tool github.nope in the catalog"), "{body}");
    assert!(body.contains("Refresh github there"), "{body}");
    assert!(body.contains("<h2>Grants</h2>"), "the agent's tools page: {body}");
    let (status, _, _) = w.post("/agents/qa/tools/grant", &[("pattern", "github.*")]).await;
    assert_eq!(status, 404);
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_revoke_needs_a_reason_and_something_to_revoke() {
    let w = operator_world().await;
    w.grant("github.*");
    let me = &w;
    let revoke = |reason: &'static str| {
        let form = [("pattern", "github.delete_repository"), ("reason", reason)];
        async move { me.post("/agents/pm/tools/revoke", &form).await }
    };
    let (status, _, body) = revoke("  ").await;
    assert_eq!(status, 409, "{body}");
    assert!(body.contains("a revoke needs a reason</b> (invalid)"), "{body}");
    assert!(w.actors("tool_revoked").is_empty(), "the grant stays");
    let (status, at, body) = revoke("too broad").await;
    assert_eq!((status, at.as_str()), (303, "/agents/pm/tools"), "{body}");
    assert_eq!(w.actors("tool_revoked"), ["dashboard:op@example.com"]);
    let (status, _, body) = revoke("again").await;
    assert_eq!(status, 409, "{body}");
    assert!(body.contains("nothing to revoke"), "{body}");
    let (_, page) = w.page("/agents/pm/tools").await;
    assert!(
        page.contains(
            "<td class=\"id\">github.delete_repository</td><td class=\"st\" data-head=\"State\">\
             <span class=\"red\">revoked</span></td><td class=\"id\" data-head=\"By\">\
             dashboard:op@example.com</td>"
        ),
        "{page}"
    );
    assert!(page.contains("<td class=\"prose\" data-head=\"Reason\">too broad</td>"), "{page}");
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn backends_are_added_refreshed_and_removed_from_the_tools_page() {
    let w = operator_world().await;
    let me = &w;
    let add = |name: &'static str, url: &'static str| async move {
        me.post("/tools/backends", &[("name", name), ("url", url), ("back", "/tools")]).await
    };
    let (status, _, body) = add("example", "https://example.com/mcp").await;
    assert_eq!(status, 409, "{body}");
    assert!(body.contains("is not an exe.dev integration"), "{body}");
    assert!(body.contains("make an http-proxy integration"), "{body}");
    let (status, _, body) = add("github", "https://github-mcp.int.exe.xyz/mcp/").await;
    assert_eq!(status, 409, "{body}");
    assert!(body.contains("Remove it on this page first"), "{body}");

    w.fake.lists(vec![tool("list_projects", "List projects.")]);
    let (status, at, body) = add("gitlab", "https://gitlab-mcp.int.exe.xyz/mcp/").await;
    assert_eq!((status, at.as_str()), (303, "/tools"), "{body}");
    assert_eq!(w.actors("tool_backend_added").last().unwrap(), "dashboard:op@example.com");
    let (_, page) = w.page("/tools").await;
    assert!(page.contains("<tr id=\"tool-gitlab.list_projects\">"), "{page}");

    w.fake.fails_list("connection refused");
    let (status, _, body) = w.post("/tools/backends/gitlab/refresh", &[]).await;
    assert_eq!(status, 409, "{body}");
    assert!(body.contains("backend gitlab: connection refused</b> (backend)"), "{body}");
    let (_, page) = w.page("/tools").await;
    // The error in an alert above the table, the backend's row bad; no
    // Error column to take the URL's room (daffy-eef98d).
    let alert = "<div id=\"backend-error-gitlab\" class=\"box alert\" role=\"alert\">\
                 <b class=\"red\">Refresh of backend gitlab failed:</b> connection refused</div>";
    assert!(page.contains(alert), "{page}");
    assert!(page.contains("<tr id=\"backend-gitlab\" class=\"bad\">"), "{page}");
    assert!(!page.contains(">Error</th>"), "{page}");

    let (status, at, body) = w.post("/tools/backends/gitlab/remove", &[]).await;
    assert_eq!((status, at.as_str()), (303, "/tools"), "{body}");
    assert_eq!(w.actors("tool_backend_removed"), ["dashboard:op@example.com"]);
    let (_, page) = w.page("/tools").await;
    assert!(!page.contains("backend-gitlab"), "{page}");
    assert!(
        page.contains("gitlab.list_projects<span class=\"gray\"> gone</span></summary>"),
        "gone tools stay listed"
    );
    assert!(page.contains("<span class=\"gray\"> gone</span>"), "{page}");
    let (status, _, body) = w.post("/tools/backends/gitlab/refresh", &[]).await;
    assert_eq!(status, 409, "{body}");
    assert!(body.contains("The Tools page lists the backends."), "{body}");
    w.fleetd.stop().await;
}

/// Reads `res`, an open stream, until it has `needle`, within 2 s; what
/// it read.
async fn read_until(res: &mut reqwest::Response, needle: &str) -> String {
    let end = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    let mut read = String::new();
    while !read.contains(needle) {
        let chunk = tokio::time::timeout_at(end, res.chunk()).await;
        let Ok(Ok(Some(chunk))) = chunk else { panic!("no {needle} in time: {read}") };
        read.push_str(std::str::from_utf8(&chunk).unwrap());
    }
    read
}

#[tokio::test(flavor = "multi_thread")]
async fn a_grant_wakes_the_open_tools_pages() {
    let w = operator_world().await;
    let open = |path: &'static str| {
        let req = client().get(format!("{}{path}", w.addr())).header(ME[0].0, ME[0].1);
        async move { req.send().await.unwrap() }
    };
    let mut agent = open("/agents/pm/tools/stream").await;
    let mut tools = open("/tools/stream").await;
    assert_eq!(agent.status(), 200);
    read_until(&mut agent, "\"id\":\"calls\"").await;
    read_until(&mut tools, "\"id\":\"catalog\"").await;
    let (status, _, body) = w.post("/agents/pm/tools/grant", &[("pattern", "github.*")]).await;
    assert_eq!(status, 303, "{body}");
    let patch = read_until(&mut agent, "\"id\":\"grants\"").await;
    assert!(patch.contains("dashboard:op@example.com"), "{patch}");
    let patch = read_until(&mut tools, "\"id\":\"tool-github.get_me\"").await;
    assert!(patch.contains("/agents/pm/tools"), "{patch}");
    w.fleetd.stop().await;
}

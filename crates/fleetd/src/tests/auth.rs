//! `fleetd/auth.md`, "Tests", through the real port 8000.

use std::net::SocketAddr;
use std::sync::Arc;

use daffy_core::fleet::Query;
use daffy_core::fleet::auth::LoginRefused;
use serde_json::Value;

use super::{OPERATOR, TEST_FEATURES, add_agent, options, probe};

const DASH: &str = "https://fleet.exe.xyz:8000";

struct Answer {
    status: u16,
    headers: reqwest::header::HeaderMap,
    body: String,
}

impl Answer {
    fn code(&self) -> String {
        let v: Value = serde_json::from_str(&self.body).unwrap();
        v["code"].as_str().unwrap().to_owned()
    }
}

async fn send(addr: SocketAddr, method: &str, path: &str, headers: &[(&str, &str)]) -> Answer {
    let method = reqwest::Method::from_bytes(method.as_bytes()).unwrap();
    let mut req = reqwest::Client::new().request(method, format!("http://{addr}{path}"));
    for (name, value) in headers {
        req = req.header(*name, *value);
    }
    let res = req.send().await.unwrap();
    let (status, headers) = (res.status().as_u16(), res.headers().clone());
    Answer { status, headers, body: res.text().await.unwrap() }
}

/// `send`, but a 3xx is the answer under test: never follow it.
async fn send_no_redirect(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
) -> Answer {
    let method = reqwest::Method::from_bytes(method.as_bytes()).unwrap();
    let client =
        reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let mut req = client.request(method, format!("http://{addr}{path}"));
    for (name, value) in headers {
        req = req.header(*name, *value);
    }
    let res = req.send().await.unwrap();
    let (status, headers) = (res.status().as_u16(), res.headers().clone());
    Answer { status, headers, body: res.text().await.unwrap() }
}

fn has_dashboard_headers(a: &Answer) {
    let h = |name: &str| a.headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or("");
    assert_eq!(h("cache-control"), "no-store");
    assert_eq!(
        h("content-security-policy"),
        "default-src 'self'; frame-ancestors 'none'; form-action 'self'"
    );
    assert_eq!(h("x-content-type-options"), "nosniff");
    assert_eq!(h("referrer-policy"), "same-origin");
}

const PATHS: [&str; 4] =
    ["/", "/agents/pm", "/agents/pm/stream", "/agents/pm/context/files?path=/home/agent"];

#[tokio::test(flavor = "multi_thread")]
async fn no_login_gets_the_401_page_with_no_agent_name() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = probe(dir.path()).await;
    add_agent(&fleetd, "pm").await;
    for path in PATHS {
        let a = send(fleetd.agent_addr(), "GET", path, &[]).await;
        assert_eq!(a.status, 401, "{path}: {}", a.body);
        assert!(
            a.body.contains("No exe.dev login. Open https://fleet.exe.xyz:8000/"),
            "{}",
            a.body
        );
        assert!(!a.body.contains("pm"), "{path}: {}", a.body);
        // Artboard Login: the theme link, then the refusal in an alert box.
        for part in [
            "[<a id=\"theme\" href=\"/theme?set=light\">light</a>]",
            "<div class=\"login\">\n<fieldset><legend>Sign in required</legend>",
            "<div id=\"refused\" class=\"box alert\" role=\"alert\"><b class=\"red\">Not signed in.</b> No exe.dev login.",
        ] {
            assert!(a.body.contains(part), "{part}\n{}", a.body);
        }
        assert!(a.headers["content-type"].to_str().unwrap().starts_with("text/html"));
        has_dashboard_headers(&a);
    }
    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_user_not_in_the_list_gets_the_403_page_naming_the_id_and_the_option() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = probe(dir.path()).await;
    add_agent(&fleetd, "pm").await;
    let who = [("X-Exedev-Userid", "usr-x"), ("X-Exedev-Email", "<x>@y.z")];
    for path in PATHS {
        let a = send(fleetd.agent_addr(), "GET", path, &who).await;
        assert_eq!(a.status, 403, "{path}: {}", a.body);
        assert!(a.body.contains("exe.dev user usr-x (&lt;x&gt;@y.z) is not a daffy operator"));
        let add = "add &quot;usr-x&quot; to /var/lib/fleetd/operators on the fleet VM";
        assert!(a.body.contains(add), "{}", a.body);
        assert!(a.body.contains("<b class=\"red\">Not an operator.</b> exe.dev user usr-x"));
        assert!(a.body.contains("<a id=\"theme\" href=\"/theme?set=light\">"), "{}", a.body);
        assert!(!a.body.contains("pm"), "{path}: {}", a.body);
        has_dashboard_headers(&a);
    }
    // A POST is refused for the login first, and writes nothing.
    let post = send(fleetd.agent_addr(), "POST", "/probe", &[who[0], ("Origin", DASH)]).await;
    assert_eq!(post.status, 403);
    // `/v1/…` answers a person as check 1 of the model proxy, operator or not.
    for user in ["usr-x", OPERATOR] {
        let a = send(fleetd.agent_addr(), "GET", "/v1/whoami", &[("X-Exedev-Userid", user)]).await;
        assert_eq!((a.status, a.code().as_str()), (401, "no_caller"), "{user}");
        assert!(a.headers.get("content-security-policy").is_none());
    }
    assert_eq!(probe_rows(&fleetd), 0);
    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_operator_reaches_the_dashboard_and_an_agent_vm_never_does() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = probe(dir.path()).await;
    add_agent(&fleetd, "pm").await;
    let addr = fleetd.agent_addr();
    let op = ("X-Exedev-Userid", OPERATOR);
    let a = send(addr, "GET", "/", &[op]).await;
    assert_eq!(a.status, 200, "{}", a.body);
    assert!(a.body.contains(" id=\"agents\">"), "{}", a.body);
    assert!(a.body.contains("<a href=\"/agents/pm\">pm</a>"), "{}", a.body);
    has_dashboard_headers(&a);
    let a = send(addr, "GET", "/no/such/page", &[op]).await;
    assert_eq!(a.status, 404);
    has_dashboard_headers(&a);
    for path in ["/", "/agents/pm"] {
        let a = send(addr, "GET", path, &[("X-Exedev-Source-Vm", "pm"), op]).await;
        assert_eq!((a.status, a.code().as_str()), (403, "agent_not_allowed"), "{path}");
        has_dashboard_headers(&a);
    }
    let a = send(addr, "GET", "/v1/whoami", &[("X-Exedev-Source-Vm", "pm"), op]).await;
    assert_eq!((a.status, a.body.as_str()), (200, "pm"));
    fleetd.stop().await;
}

fn probe_rows(fleetd: &crate::Fleetd) -> i64 {
    fleetd
        .fleet()
        .write(|db| {
            Ok(db.db().query_row(
                "SELECT COUNT(*) FROM probe WHERE at LIKE 'dashboard:%'",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_write_without_the_dashboards_origin_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = probe(dir.path()).await;
    let addr = fleetd.agent_addr();
    let op = ("X-Exedev-Userid", OPERATOR);
    for bad in [
        vec![op],
        vec![op, ("Origin", "https://other.exe.xyz")],
        vec![op, ("Origin", DASH), ("Sec-Fetch-Site", "same-site")],
    ] {
        let a = send(addr, "POST", "/probe", &bad).await;
        assert_eq!((a.status, a.code().as_str()), (403, "cross_site"), "{bad:?}");
        has_dashboard_headers(&a);
    }
    assert_eq!(probe_rows(&fleetd), 0);
    let ok =
        [op, ("X-Exedev-Email", "op@x.y"), ("Origin", DASH), ("Sec-Fetch-Site", "same-origin")];
    let a = send(addr, "POST", "/probe", &ok).await;
    assert_eq!((a.status, a.body.as_str()), (200, "written"));
    let actor: String = fleetd
        .fleet()
        .write(|db| Ok(db.db().query_row("SELECT at FROM probe WHERE n = 1", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(actor, "dashboard:op@x.y");
    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn fifty_refused_requests_of_one_user_leave_one_login_refused_row() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = probe(dir.path()).await;
    let addr = fleetd.agent_addr();
    for _ in 0..50 {
        assert_eq!(
            send(addr, "GET", "/agents/pm", &[("X-Exedev-Userid", "usr-x")]).await.status,
            403
        );
    }
    send(addr, "GET", "/", &[]).await;
    // Neither an agent nor an operator's refused write is a refused login.
    send(addr, "GET", "/", &[("X-Exedev-Source-Vm", "pm")]).await;
    send(addr, "POST", "/probe", &[("X-Exedev-Userid", OPERATOR)]).await;
    let rows: Vec<LoginRefused> = fleetd
        .fleet()
        .write(|db| db.find(&Query { kind: Some("login_refused"), ..Query::default() }))
        .unwrap()
        .iter()
        .map(|e| e.payload().unwrap().unwrap())
        .collect();
    let seen: Vec<_> =
        rows.iter().map(|r| (r.user.as_str(), r.code.as_str(), r.path.as_str())).collect();
    assert_eq!(seen, [("usr-x", "not_operator", "/agents/pm"), ("", "no_login", "/")]);
    fleetd.stop().await;
}

fn kill_on(fleetd: &crate::Fleetd) -> bool {
    fleetd.fleet().write(|db| daffy_core::fleet::supervision::kill_switch(db.db())).unwrap()
}

fn login_refused_rows(fleetd: &crate::Fleetd) -> Vec<LoginRefused> {
    fleetd
        .fleet()
        .write(|db| db.find(&Query { kind: Some("login_refused"), ..Query::default() }))
        .unwrap()
        .iter()
        .map(|e| e.payload().unwrap().unwrap())
        .collect()
}

async fn assert_read_only_refused(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
) {
    let why = "exe.dev user usr-ro is a read-only daffy operator and cannot make changes.";
    let a = send(addr, method, path, headers).await;
    assert_eq!(a.status, 403, "{method} {path} {headers:?}: {}", a.body);
    assert!(a.body.contains(why), "{}", a.body);
    assert!(a.body.contains("<b class=\"red\">Read-only operator.</b>"), "{}", a.body);
    assert!(a.headers["content-type"].to_str().unwrap().starts_with("text/html"));
    assert!(!a.body.contains(" id=\"agents\">"), "no fleet data: {}", a.body);
    has_dashboard_headers(&a);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_read_only_operator_reads_the_dashboard_and_no_write_changes_anything() {
    let dir = tempfile::tempdir().unwrap();
    let mut o = options(dir.path(), &Arc::default(), TEST_FEATURES);
    o.settings.operators = daffy_core::fleet::auth::Operators::full([OPERATOR]);
    o.settings.operators.add("usr-ro ro").unwrap();
    let fleetd = crate::start(o).await.unwrap();
    add_agent(&fleetd, "pm").await;
    let addr = fleetd.agent_addr();
    let ro = ("X-Exedev-Userid", "usr-ro");
    // The usual page, with the site bar's marker and the sign-out form.
    let a = send(addr, "GET", "/", &[ro]).await;
    assert_eq!(a.status, 200, "{}", a.body);
    assert!(a.body.contains("<a href=\"/agents/pm\">pm</a>"), "{}", a.body);
    assert!(a.body.contains("<span>usr-ro (read-only) [<form"), "{}", a.body);
    assert!(a.body.contains("action=\"/__exe.dev/logout\""), "{}", a.body);
    has_dashboard_headers(&a);
    let a = send(addr, "GET", "/agents/pm", &[ro]).await;
    assert_eq!(a.status, 200, "{}", a.body);
    // The Releases page is a `GET` too: a read-only operator reads it whole.
    let a = send(addr, "GET", "/releases", &[ro]).await;
    assert_eq!(a.status, 200, "{}", a.body);
    assert!(a.body.contains("<h1>Releases</h1>"), "{}", a.body);
    assert!(a.body.contains("<span>usr-ro (read-only) [<form"), "{}", a.body);
    assert_eq!(a.body.matches("<form").count(), 1, "only the site bar's sign-out form: {}", a.body);
    // `/theme` is a `GET`: the 303 with its cookie, as for a full operator.
    let t = send_no_redirect(addr, "GET", "/theme?set=light", &[ro]).await;
    assert_eq!(t.status, 303, "{}", t.body);
    assert!(t.headers["set-cookie"].to_str().unwrap().starts_with("theme=light;"));
    // Any other method is the plain 403 `read_only` page, before the origin
    // check runs: with the dashboard's own origin and with none.
    for (method, path) in [("POST", "/fleet/kill"), ("POST", "/agents/pm/pause"), ("DELETE", "/")] {
        assert_read_only_refused(addr, method, path, &[ro]).await;
        assert_read_only_refused(addr, method, path, &[ro, ("Origin", DASH)]).await;
    }
    assert!(!kill_on(&fleetd), "the kill switch stays off");
    assert!(login_refused_rows(&fleetd).is_empty(), "no login_refused row");
    fleetd.stop().await;
}

/// The pages that have an action form for a full operator, and the form's
/// action: `(page, action)`.
const ACTION_PAGES: [(&str, &str); 7] = [
    ("/", "/fleet/kill"),
    ("/alerts", "/alerts/ack"),
    ("/agents/pm", "/agents/pm/pause"),
    ("/agents/pm/harness", "/agents/pm/definition"),
    ("/agents/pm/trigger", "/agents/pm/send"),
    ("/agents/pm/tools", "/agents/pm/tools/grant"),
    ("/tools", "/tools/backends"),
];

/// A read-only operator's pages draw no action form, checkbox or write
/// button, and keep every link, tab and `GET` form (`fleetd/auth.md`,
/// "Writes"; `daffy-ffed93`).
#[tokio::test(flavor = "multi_thread")]
async fn a_read_only_operator_gets_no_action_form_on_any_page() {
    let dir = tempfile::tempdir().unwrap();
    let mut o = options(dir.path(), &Arc::default(), TEST_FEATURES);
    o.settings.operators = daffy_core::fleet::auth::Operators::full([OPERATOR]);
    o.settings.operators.add("usr-ro ro").unwrap();
    let fleetd = crate::start(o).await.unwrap();
    add_agent(&fleetd, "pm").await;
    let addr = fleetd.agent_addr();
    let (ro, op) = (("X-Exedev-Userid", "usr-ro"), ("X-Exedev-Userid", OPERATOR));
    for (page, action) in ACTION_PAGES {
        let a = send(addr, "GET", page, &[op]).await;
        assert_eq!(a.status, 200, "{page}: {}", a.body);
        assert!(a.body.contains(&format!("action=\"{action}\"")), "{page}: {}", a.body);
        let a = send(addr, "GET", page, &[ro]).await;
        assert_eq!(a.status, 200, "{page}: {}", a.body);
        assert!(!a.body.contains(&format!("action=\"{action}\"")), "{page}: {}", a.body);
        // The site bar's sign-out is the one post left (`auth.md`).
        assert_eq!(a.body.matches("method=\"post\"").count(), 1, "{page}: {}", a.body);
        assert!(!a.body.contains("<input type=\"checkbox\""), "{page}: {}", a.body);
    }
    // The pages with no action of their own stay as they are.
    for page in ["/releases", "/definitions", "/events"] {
        let a = send(addr, "GET", page, &[ro]).await;
        assert_eq!(a.status, 200, "{page}: {}", a.body);
        assert_eq!(a.body.matches("method=\"post\"").count(), 1, "{page}: {}", a.body);
    }
    // The `GET` forms stay: the catalog's search.
    let a = send(addr, "GET", "/tools", &[ro]).await;
    let search = "<form id=\"search\" class=\"bar\" method=\"get\" action=\"/tools\">";
    assert!(a.body.contains(search), "{}", a.body);
    // The definition's source is shown, read only, and its Control
    // fieldset is not drawn.
    let a = send(addr, "GET", "/agents/pm/harness", &[ro]).await;
    assert!(a.body.contains("name = &quot;pm&quot;"), "{}", a.body);
    assert!(a.body.contains("readonly"), "{}", a.body);
    assert!(a.body.contains("Read only: there is no save."), "{}", a.body);
    assert!(!a.body.contains("Save as v"), "{}", a.body);
    let a = send(addr, "GET", "/agents/pm", &[ro]).await;
    assert!(!a.body.contains("id=\"controls-pm\""), "{}", a.body);
    // Nothing a read-only operator submits changes anything.
    assert!(!kill_on(&fleetd), "the kill switch stays off");
    fleetd.stop().await;
}

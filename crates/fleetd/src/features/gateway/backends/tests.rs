//! Add, refresh, `tool_backend_down` and the refresh task, with fleetd's
//! real MCP client against the fake MCP server (`fleetd/gateway.md`,
//! "Refresh", "Commands", "Tests").

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::http::StatusCode;
use daffy_core::fleet::gateway::backends::{
    NOT_HTTPS_HINT, NOT_INTEGRATION_HINT, NOT_MCP_HOST_HINT, not_https,
};
use daffy_core::fleet::gateway::catalog::Counts;
use daffy_core::fleet::{Actor, Alert};
use daffy_core::{FakeClock, Seq};
use tempfile::TempDir;

use super::*;
use crate::features::gateway::mcp::tests::server::{Server, tool};
use crate::tests::options;
use crate::{Fleetd, features};

struct World {
    dir: TempDir,
    clock: Arc<FakeClock>,
    fleetd: Fleetd,
    server: Server,
}

/// fleetd that may reach `127.0.0.1`, and the fake server.
async fn world() -> World {
    world_with(|_| {}).await
}

/// [`world`] with `set` applied to the settings.
async fn world_with(set: impl Fn(&mut crate::Settings)) -> World {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::default());
    let mut o = options(dir.path(), &clock, features::FEATURES);
    o.settings.backend_hosts.push("127.0.0.1".into());
    set(&mut o.settings);
    let fleetd = crate::start(o).await.unwrap();
    World { dir, clock, fleetd, server: Server::start().await }
}

impl World {
    fn fleet(&self) -> &Fleet {
        self.fleetd.fleet()
    }

    /// `(kind, actor)` of every gateway row.
    fn events(&self) -> Vec<(String, String)> {
        let all = self.fleet().write(|db| db.events(Seq(0), 1000)).unwrap();
        // The built-in backend's start rows are not this test's.
        let ours = all
            .into_iter()
            .filter(|e| e.kind.starts_with("tool_") && !e.payload.contains("\"fleet\""));
        ours.map(|e| (e.kind, e.actor)).collect()
    }

    fn downs(&self) -> Vec<Alert> {
        let all = self.fleet().write(|db| db.events(Seq(0), 1000)).unwrap();
        let alerts = all.into_iter().filter_map(|e| e.payload::<Alert>().unwrap());
        alerts.filter(|a| a.code == TOOL_BACKEND_DOWN).collect()
    }
}

fn kinds(events: &[(String, String)]) -> Vec<&str> {
    events.iter().map(|(k, _)| k.as_str()).collect()
}

/// Given `backend add` with a bad name, a URL outside
/// `gateway.backend_hosts`, a name in use or a backend that is down, then
/// it fails and keeps nothing; else the backend is added with its catalog.
#[tokio::test(flavor = "multi_thread")]
async fn add_checks_then_keeps_the_backend_with_its_catalog() {
    let w = world().await;
    let f = w.fleet();
    let e = add(f, "Git Hub", &w.server.url, Actor::Operator).await.unwrap_err();
    assert_eq!(e.code, "invalid");
    let e = add(f, "github", "https://example.com/mcp", Actor::Operator).await.unwrap_err();
    assert_eq!(
        (e.code.as_str(), e.error.as_str(), e.hint.as_deref()),
        (
            "invalid",
            "https://example.com/mcp is not an exe.dev integration (https://<name>.int.exe.xyz/...)",
            Some(NOT_INTEGRATION_HINT)
        )
    );
    let counts = add(f, "fake", &w.server.url, Actor::Operator).await.unwrap();
    assert_eq!(counts, Counts { tools: 5, added: 5, gone: 0 });
    let e = add(f, "fake", &w.server.url, Actor::Operator).await.unwrap_err();
    assert_eq!(e.code, "conflict");
    let closed = format!("http://127.0.0.1:{}/mcp/", crate::tests::unused_port());
    let e = add(f, "down", &closed, Actor::Operator).await.unwrap_err();
    assert_eq!(e.code, "backend");
    assert!(e.error.starts_with("backend down: http://127.0.0.1:"), "{}", e.error);
    assert_eq!(url_of(f, "down").await.unwrap(), None);
    let events = w.events();
    assert_eq!(kinds(&events), ["tool_backend_added", "tool_catalog_refreshed"]);
    assert!(events.iter().all(|(_, actor)| actor == "operator"), "{events:?}");
    assert_eq!(w.downs().len(), 0);
    assert!(check_url(f, "https://github-mcp.int.exe.xyz/mcp/", Auth::Integration).is_ok());
}

/// Given a backend whose refresh fails, then `tool_backends.error` is set,
/// the catalog stays, and `tool_backend_down` is raised once per outage.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_refresh_raises_tool_backend_down_once_per_outage() {
    let w = world().await;
    let f = w.fleet();
    add(f, "fake", &w.server.url, Actor::Operator).await.unwrap();
    let e = refresh(f, "nope", Actor::Operator).await.unwrap_err();
    assert_eq!(e.code, "not_found");
    w.server.knobs().fail_all = Some(StatusCode::BAD_GATEWAY);
    for _ in 0..2 {
        let e = refresh(f, "fake", Actor::Operator).await.unwrap_err();
        assert_eq!(e.code, "backend");
    }
    let downs = w.downs();
    assert_eq!(downs.len(), 1, "{downs:?}");
    assert!(downs[0].text.starts_with("backend fake failed its refresh: http://127.0.0.1:"));
    assert!(downs[0].text.ends_with("then run daffy tools refresh fake."), "{}", downs[0].text);
    w.server.knobs().fail_all = None;
    w.server.knobs().tools.truncate(4);
    let counts = refresh(f, "fake", Actor::Operator).await.unwrap();
    assert_eq!(counts, Counts { tools: 4, added: 0, gone: 1 });
    w.clock.advance(Duration::from_mins(11));
    w.server.knobs().fail_all = Some(StatusCode::BAD_GATEWAY);
    refresh(f, "fake", Actor::Operator).await.unwrap_err();
    assert_eq!(w.downs().len(), 2);
}

/// Given each `auth`, then the hint of a `tool_backend_down` alert names
/// the credential it uses: the exe.dev integration, or the GitHub App's
/// key and installation with `daffy github status`.
#[test]
fn a_down_hint_names_the_credential_of_its_auth() {
    let integration = down_hint("fake", Auth::Integration);
    assert!(
        integration.starts_with("Check its integration on the fleet VM (exe.dev integrations)"),
        "{integration}"
    );
    assert!(integration.ends_with("then run daffy tools refresh fake."), "{integration}");
    let app = down_hint("github", Auth::GithubApp);
    for part in ["GitHub App", "App key", "installation", "daffy github status"] {
        assert!(app.contains(part), "{part}: {app}");
    }
    assert!(!app.contains("exe.dev integrations"), "{app}");
    assert!(app.ends_with("then run daffy tools refresh github."), "{app}");
}

/// Given a `github-app` backend whose refresh fails, then its
/// `tool_backend_down` alert names the App's key and installation and
/// `daffy github status`, not an exe.dev integration.
#[tokio::test(flavor = "multi_thread")]
async fn a_github_app_backend_down_names_the_app_s_auth() {
    let w = world_with(app_on_localhost).await;
    let f = w.fleet();
    add(f, "github", &w.server.url, Actor::Operator).await.unwrap();
    let fixed = auth::tests::Fixed::new("ghs_down");
    super::super::use_credential(f, fixed);
    w.server.knobs().bearer = Some("ghs_down".into());
    set(f, "github", &w.server.url, Auth::GithubApp, Actor::Operator).await.unwrap();
    w.server.knobs().fail_all = Some(StatusCode::BAD_GATEWAY);
    refresh(f, "github", Actor::Operator).await.unwrap_err();
    let downs = w.downs();
    assert_eq!(downs.len(), 1, "{downs:?}");
    let text = &downs[0].text;
    for part in ["GitHub App", "App key", "installation", "daffy github status"] {
        assert!(text.contains(part), "{part}: {text}");
    }
    assert!(!text.contains("exe.dev integrations"), "{text}");
    assert!(text.ends_with("then run daffy tools refresh github."), "{text}");
}

/// Given two backends, then `refresh_all` refreshes each in name order and
/// reports each one's result.
#[tokio::test(flavor = "multi_thread")]
async fn refresh_all_reports_each_backend() {
    let w = world().await;
    let f = w.fleet();
    add(f, "zeta", &w.server.url, Actor::Operator).await.unwrap();
    add(f, "alpha", &w.server.url, Actor::Operator).await.unwrap();
    w.server.knobs().tools.push(tool("f"));
    let all = refresh_all(f, &Actor::Dashboard("op@example.com".into())).await.unwrap();
    let fleet = Counts { tools: 13, added: 0, gone: 0 };
    assert_eq!(all[1], ("fleet".to_owned(), Ok(fleet)), "the built-in backend refreshes too");
    let got: Vec<_> =
        all.into_iter().filter(|(n, _)| n != "fleet").map(|(n, c)| (n, c.unwrap())).collect();
    let six = Counts { tools: 6, added: 1, gone: 0 };
    assert_eq!(got, [("alpha".to_owned(), six), ("zeta".to_owned(), six)]);
}

/// Given `gateway.refresh_every`, then a backend is refreshed by fleetd
/// once its last good refresh is that old, and a backend that is down is
/// tried once per `refresh_every`, not at each look.
#[tokio::test(flavor = "multi_thread")]
async fn the_task_refreshes_each_backend_every_refresh_every() {
    let w = world().await;
    let f = w.fleet();
    add(f, "fake", &w.server.url, Actor::Operator).await.unwrap();
    w.server.seen();
    let mut tried = HashMap::new();
    let lists = |w: &World| w.server.methods().iter().filter(|m| *m == "tools/list").count();
    refresh_due(f, &mut tried).await;
    assert_eq!(lists(&w), 0);
    w.clock.advance(Duration::from_hours(24));
    refresh_due(f, &mut tried).await;
    assert_eq!(lists(&w), 3);
    let last = w.events().pop().unwrap();
    assert_eq!(last, ("tool_catalog_refreshed".into(), "fleetd".into()));
    refresh_due(f, &mut tried).await;
    assert_eq!(lists(&w), 0);
    w.server.knobs().fail_all = Some(StatusCode::BAD_GATEWAY);
    w.clock.advance(Duration::from_hours(24));
    refresh_due(f, &mut tried).await;
    assert_eq!(w.server.methods(), ["initialize"]);
    w.clock.advance(Duration::from_hours(1));
    refresh_due(f, &mut tried).await;
    assert_eq!(w.server.methods(), Vec::<String>::new());
    w.clock.advance(Duration::from_hours(24));
    refresh_due(f, &mut tried).await;
    assert_eq!(w.server.methods(), ["initialize"]);
    assert_eq!(w.downs().len(), 1);
}

/// Given a backend whose `tools/list` marks a tool `readOnlyHint`, then
/// the catalog shows it read-only, and a refresh keeps the hint the
/// backend lists now.
#[tokio::test(flavor = "multi_thread")]
async fn the_catalog_keeps_each_tool_s_read_only_hint() {
    let w = world().await;
    let f = w.fleet();
    let hint = |t: &str, ro: bool| {
        let mut v = tool(t);
        v["annotations"] = serde_json::json!({"readOnlyHint": ro});
        v
    };
    w.server.knobs().tools = vec![hint("a", true), hint("b", false), tool("c")];
    add(f, "fake", &w.server.url, Actor::Operator).await.unwrap();
    let modes = |f: &Fleet| {
        let db = f.reader().unwrap();
        let all = daffy_core::fleet::gateway::admin::tools(db.db(), "", None).unwrap();
        let fake = all.into_iter().filter(|t| t.tool.starts_with("fake."));
        fake.map(|t| (t.tool, t.read_only)).collect::<Vec<_>>()
    };
    let want =
        |a, b| vec![("fake.a".to_owned(), a), ("fake.b".into(), b), ("fake.c".into(), false)];
    assert_eq!(modes(f), want(true, false));
    w.server.knobs().tools = vec![hint("a", false), hint("b", true), tool("c")];
    refresh(f, "fake", Actor::Operator).await.unwrap();
    assert_eq!(modes(f), want(false, true));
}

/// A GitHub App on a fleetd whose `github.mcp_hosts` is the fake server's
/// host; its key never loads (no `$CREDENTIALS_DIRECTORY`), so a test
/// plugs in the credential.
fn app_on_localhost(s: &mut crate::Settings) {
    s.github = Some(crate::github_app::Config {
        app_id: 6_003_610,
        api_url: "http://127.0.0.1:9".into(),
        git_url: "http://127.0.0.1:9".into(),
        refresh_before: Duration::from_mins(10),
        gateway_permissions: crate::github_app::perms(&[("metadata", "read")]),
        mcp_hosts: vec!["127.0.0.1".into()],
        credentials: None,
    });
}

/// The files under `dir` whose bytes hold `needle`.
fn holding(dir: &std::path::Path, needle: &[u8]) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(holding(&path, needle));
        } else if std::fs::read(&path).is_ok_and(|b| b.windows(needle.len()).any(|w| w == needle)) {
            found.push(path);
        }
    }
    found
}

/// Given a backend set to `github-app`, then fleetd sends the gateway's
/// token as the bearer on `initialize` and `tools/list`, the backend
/// keeps its name, catalog and grants, a failed mint fails its refresh
/// with `tool_backend_down`, and no file of fleetd's data holds the token.
#[tokio::test(flavor = "multi_thread")]
async fn set_switches_a_backend_to_the_app_s_token_and_keeps_its_catalog() {
    use daffy_core::codemode::grants::Pattern;
    use daffy_core::fleet::gateway::{admin, grants};

    let w = world_with(app_on_localhost).await;
    let f = w.fleet();
    add(f, "github", &w.server.url, Actor::Operator).await.unwrap();
    let p = Pattern::parse("github.*").unwrap();
    f.write(|db| db.transaction(|tx| grants::grant(tx, "pm", &p, &Actor::Operator))).unwrap();
    let fixed = auth::tests::Fixed::new("ghs_secret_42");
    super::super::use_credential(f, fixed.clone());
    w.server.knobs().bearer = Some("ghs_secret_42".into());
    let e = refresh(f, "github", Actor::Operator).await.unwrap_err();
    assert!(e.error.contains("HTTP 401"), "an integration sends no bearer: {}", e.error);
    assert_eq!(fixed.asked(), 0);
    w.server.auths();
    let counts = set(f, "github", &w.server.url, Auth::GithubApp, Actor::Operator).await.unwrap();
    assert_eq!(counts, Counts { tools: 5, added: 0, gone: 0 });
    let counts = refresh(f, "github", Actor::Operator).await.unwrap();
    assert_eq!(counts, Counts { tools: 5, added: 0, gone: 0 });
    let auths = w.server.auths();
    let posts: Vec<_> = auths.iter().filter(|(m, _)| m != "DELETE").collect();
    assert!(posts.iter().any(|(m, _)| m == "initialize"), "{auths:?}");
    assert!(posts.iter().any(|(m, _)| m == "tools/list"), "{auths:?}");
    assert!(posts.iter().all(|(_, a)| a.as_deref() == Some("Bearer ghs_secret_42")), "{auths:?}");
    assert_eq!(fixed.asked(), 2);
    let set_rows: Vec<_> =
        w.events().into_iter().filter(|(k, _)| k == "tool_backend_set").collect();
    assert_eq!(set_rows, [("tool_backend_set".to_owned(), "operator".to_owned())]);
    let db = f.reader().unwrap();
    let mut tools = admin::tools(db.db(), "", None).unwrap();
    tools.retain(|t| t.tool.starts_with("github."));
    assert_eq!(tools.len(), 5);
    assert!(tools.iter().all(|t| t.gone_at.is_none()), "the catalog stays");
    assert_eq!(grants::rows(db.db(), "pm").unwrap().len(), 1, "the grant stays");
    let views = admin::backends(db.db()).unwrap();
    let names: Vec<_> = views.iter().map(|v| (v.name.as_str(), v.auth)).collect();
    assert_eq!(names, [("fleet", Auth::Integration), ("github", Auth::GithubApp)]);
    drop(db);
    w.clock.advance(Duration::from_mins(11));
    fixed.fail();
    let e = refresh(f, "github", Actor::Operator).await.unwrap_err();
    assert_eq!(e.error, format!("backend github: {}", auth::tests::MINT_FAILED_TEXT));
    assert!(w.downs().last().unwrap().text.contains(auth::tests::MINT_FAILED_TEXT));
    assert_eq!(holding(w.dir.path(), b"ghs_secret_42"), Vec::<std::path::PathBuf>::new());
}

/// Given `backend set --auth github-app` with a URL outside
/// `github.mcp_hosts`, or on a fleetd with no App, then it is refused
/// with the hint; an `integration` URL still needs
/// `gateway.backend_hosts`; a failed mint keeps the backend as it was.
#[tokio::test(flavor = "multi_thread")]
async fn a_github_app_url_must_match_mcp_hosts() {
    let w = world_with(app_on_localhost).await;
    let f = w.fleet();
    add(f, "github", &w.server.url, Actor::Operator).await.unwrap();
    let op = || Actor::Operator;
    let url = "https://github-mcp.int.exe.xyz/mcp/";
    let e = set(f, "github", url, Auth::GithubApp, op()).await.unwrap_err();
    assert_eq!(
        (e.code.as_str(), e.error.as_str(), e.hint.as_deref()),
        (
            "invalid",
            "https://github-mcp.int.exe.xyz/mcp/ is not a GitHub App MCP host (github.mcp_hosts: 127.0.0.1)",
            Some(NOT_MCP_HOST_HINT)
        )
    );
    let app = "https://api.githubcopilot.com/mcp/";
    let e = set(f, "github", app, Auth::Integration, op()).await.unwrap_err();
    assert_eq!((e.code.as_str(), e.hint.as_deref()), ("invalid", Some(NOT_INTEGRATION_HINT)));
    let e = set(f, "nope", &w.server.url, Auth::Integration, op()).await.unwrap_err();
    assert_eq!(e.code, "not_found");
    let fixed = auth::tests::Fixed::new("ghs_x");
    fixed.fail();
    super::super::use_credential(f, fixed);
    let e = set(f, "github", &w.server.url, Auth::GithubApp, op()).await.unwrap_err();
    assert_eq!(e.error, format!("backend github: {}", auth::tests::MINT_FAILED_TEXT));
    let kept = endpoint_of(f, "github").await.unwrap();
    assert_eq!(kept, Some((w.server.url.clone(), Auth::Integration)));
    assert!(w.events().iter().all(|(k, _)| k != "tool_backend_set"), "nothing was set");

    let plain = world().await;
    add(plain.fleet(), "fake", &plain.server.url, op()).await.unwrap();
    let e = set(plain.fleet(), "fake", app, Auth::GithubApp, op()).await.unwrap_err();
    assert_eq!((e.code.as_str(), e.hint.as_deref()), ("invalid", Some(NO_APP_HINT)));
}

/// Given `github-app` rows stored with a URL outside `github.mcp_hosts`
/// (a narrowed `mcpHosts`, a rollback) or not `https`, then fleetd sends
/// them nothing and mints no token: each refresh fails with the hint and
/// raises `tool_backend_down`; `backend set` refuses an `http` URL (exit 5).
#[tokio::test(flavor = "multi_thread")]
async fn a_stored_github_app_url_is_checked_again_on_every_request() {
    let w = world_with(|s| s.github = Some(auth::tests::app(&["localhost"]))).await;
    let f = w.fleet();
    let fixed = auth::tests::Fixed::new("ghs_never");
    super::super::use_credential(f, fixed.clone());
    let plain = w.server.url.replace("127.0.0.1", "localhost");
    let e = set(f, "github", &plain, Auth::GithubApp, Actor::Operator).await.unwrap_err();
    assert_eq!(
        (e.code.as_str(), e.error.as_str(), e.hint.as_deref()),
        ("invalid", not_https(&plain).as_str(), Some(NOT_HTTPS_HINT))
    );
    let rows = [
        ("narrowed", w.server.url.as_str(), NOT_MCP_HOST_HINT),
        ("plain", plain.as_str(), NOT_HTTPS_HINT),
    ];
    for (name, url, hint) in rows {
        f.write(|db| {
            db.transaction(|tx| {
                catalog::add_backend(tx, name, url, &Actor::Operator)?;
                catalog::set_backend(tx, name, url, Auth::GithubApp, &Actor::Operator)
            })
        })
        .unwrap();
        let e = refresh(f, name, Actor::Operator).await.unwrap_err();
        assert!(
            e.error.contains(": fleetd sent nothing. ") && e.error.ends_with(hint),
            "{}",
            e.error
        );
        assert!(e.error.contains("daffy.fleet.githubApp.mcpHosts"), "{}", e.error);
    }
    assert_eq!(w.server.auths(), Vec::<(String, Option<String>)>::new(), "no request, no bearer");
    assert_eq!(fixed.asked(), 0, "no mint");
    assert!(!w.downs().is_empty(), "a refused refresh raises tool_backend_down");
}

/// Given a custom `gateway.backend_hosts` without the exe.dev default, then
/// a URL outside it is refused with host-agnostic wording that names
/// `--gateway-backend-hosts`.
#[tokio::test(flavor = "multi_thread")]
async fn a_custom_backend_hosts_refuses_with_host_agnostic_wording() {
    let w = world_with(|s| s.backend_hosts = vec!["mcp.example.com".into()]).await;
    let f = w.fleet();
    let url = "https://github-mcp.int.exe.xyz/mcp/";
    let e = add(f, "github", url, Actor::Operator).await.unwrap_err();
    assert_eq!(e.code, "invalid");
    assert_eq!(
        e.error,
        "https://github-mcp.int.exe.xyz/mcp/ is not an allowed backend host \
         (gateway.backend_hosts: mcp.example.com)"
    );
    let hint = e.hint.as_deref().unwrap();
    assert!(hint.contains("--gateway-backend-hosts"), "{hint}");
    assert!(!hint.contains("exe.dev"), "{hint}");
    assert!(!e.error.contains("exe.dev"), "{}", e.error);
    assert_eq!(url_of(f, "github").await.unwrap(), None, "nothing was added");
    w.fleetd.stop().await;
}

//! The operator's reads and changes (`fleetd/gateway.md`, "Commands"):
//! every name checked, every refusal with its code and what exists.

use super::*;
use crate::fleet::gateway::admin::{self, GatewayError};

const GITLAB: &str = "https://gitlab-mcp.int.exe.xyz/mcp/";

/// [`fx`] with agent `pm` in `agents`.
fn with_pm() -> Fx {
    let fx = fx();
    fx.sql("INSERT INTO agents (name, created_at) VALUES ('pm', 0)");
    fx
}

fn kinds(fx: &Fx) -> Vec<String> {
    fx.events().into_iter().map(|e| e.kind).collect()
}

#[test]
fn backends_show_their_tool_count_and_last_refresh() {
    let mut fx = with_pm();
    let op = Actor::Operator;
    fx.fleet.transaction(|tx| catalog::add_backend(tx, "gitlab", GITLAB, &op)).unwrap();
    let views = admin::backends(fx.fleet.db()).unwrap();
    let rows: Vec<_> = views
        .iter()
        .map(|b| (b.name.as_str(), b.tools, b.added_by.as_str(), b.refreshed_at.is_some()))
        .collect();
    assert_eq!(rows, [("github", 3, "operator", true), ("gitlab", 0, "operator", false)]);
    assert!(views.iter().all(|b| b.error.is_none()));
}

#[test]
fn a_removed_backend_s_tools_are_gone_until_it_is_added_again() {
    let mut fx = with_pm();
    let op = Actor::Operator;
    fx.fleet.transaction(|tx| catalog::add_backend(tx, "gitlab", GITLAB, &op)).unwrap();
    fx.grant("github.*");
    let app = "https://api.githubcopilot.com/mcp/";
    let github_app = backends::Auth::GithubApp;
    fx.fleet.transaction(|tx| catalog::set_backend(tx, "github", app, github_app, &op)).unwrap();
    let before = kinds(&fx).len();
    assert_eq!(admin::remove(&mut fx.fleet, "github", &op).unwrap(), 3);
    assert_eq!(kinds(&fx)[before..], ["tool_backend_removed"]);
    let views = admin::backends(fx.fleet.db()).unwrap();
    assert_eq!(views.iter().map(|b| b.name.as_str()).collect::<Vec<_>>(), ["gitlab"]);
    // Its tools answer gone; the grant stays.
    let gone = answered(fx.claim(1, &call("github.get_me", json!({}))));
    assert_eq!(gone.outcome, CallOutcome::Gone);
    assert_eq!(grants::rows(fx.fleet.db(), "pm").unwrap().len(), 1);
    let again = admin::remove(&mut fx.fleet, "github", &op).unwrap_err();
    assert_eq!(again.code(), "not_found");
    assert_eq!(again.to_string(), "no tool backend github. Backends: gitlab.");
    assert!(catalog::url(fx.fleet.db(), "github").unwrap().is_none());
    let tools = github();
    let removed = fx.fleet.transaction(|tx| catalog::refreshed(tx, "github", &tools, &op));
    assert!(removed.is_err(), "a removed backend is not refreshed");

    fx.fleet.transaction(|tx| catalog::add_backend(tx, "github", GITLAB, &op)).unwrap();
    assert_eq!(catalog::url(fx.fleet.db(), "github").unwrap().as_deref(), Some(GITLAB));
    let back = admin::backends(fx.fleet.db()).unwrap();
    assert_eq!((back[0].tools, back[0].refreshed_at), (0, None));
    assert_eq!(back[0].auth, backends::Auth::Integration, "an add is an integration again");
    assert_eq!(fx.refresh(&github()), Counts { tools: 3, added: 3, gone: 0 });
}

#[test]
fn grants_check_the_agent_the_pattern_and_the_catalog() {
    let mut fx = with_pm();
    let op = Actor::Operator;
    let events = kinds(&fx).len();
    let err = |r: Result<bool, GatewayError>| {
        let e = r.unwrap_err();
        (e.code(), e.to_string())
    };
    assert_eq!(
        err(admin::grant(&mut fx.fleet, "qa", "github.*", &op)),
        ("not_found", "no agent qa. Agents: pm.".into())
    );
    assert_eq!(
        err(admin::grant(&mut fx.fleet, "pm", "github.nope", &op)),
        (
            "not_found",
            "no tool github.nope in the catalog. Tools of github: github.create_issue, \
             github.delete_repository, github.get_me."
                .into()
        )
    );
    assert_eq!(
        err(admin::grant(&mut fx.fleet, "pm", "gitlab.*", &op)),
        ("not_found", "no tool backend gitlab. Backends: github.".into())
    );
    assert_eq!(err(admin::grant(&mut fx.fleet, "pm", "github", &op)).0, "invalid");
    assert_eq!(err(admin::revoke(&mut fx.fleet, "pm", "github.*", &op, " ")).0, "invalid");
    assert_eq!(kinds(&fx).len(), events, "a refusal writes nothing");

    assert!(admin::grant(&mut fx.fleet, "pm", "github.*", &op).unwrap());
    assert!(!admin::grant(&mut fx.fleet, "pm", "github.*", &op).unwrap());
    let revoke = |fx: &mut Fx, p: &str| admin::revoke(&mut fx.fleet, "pm", p, &op, "too broad");
    assert!(revoke(&mut fx, "github.delete_repository").unwrap());
    assert!(!revoke(&mut fx, "github.delete_repository").unwrap());
    let views = admin::grants(fx.fleet.db(), "pm").unwrap();
    let shown: Vec<_> = views
        .iter()
        .map(|g| (g.pattern.as_str(), g.granted_by.as_deref(), g.reason.as_deref()))
        .collect();
    assert_eq!(
        shown,
        [
            ("github.*", Some("operator"), None),
            ("github.delete_repository", None, Some("too broad"))
        ]
    );
    assert_eq!(admin::grants(fx.fleet.db(), "qa").unwrap_err().code(), "not_found");

    // A removed backend: no new grant, but its grants can be revoked.
    admin::remove(&mut fx.fleet, "github", &op).unwrap();
    assert_eq!(err(admin::grant(&mut fx.fleet, "pm", "github.get_me", &op)).0, "not_found");
    assert!(revoke(&mut fx, "github.*").unwrap());
}

#[test]
fn a_child_with_no_definition_shows_and_narrows_the_grants_it_inherits() {
    // daffy-26a4fc: pm/verifier-3 is in no `agents` row.
    let mut fx = with_pm();
    let op = Actor::Operator;
    let child = "pm/verifier-3";
    admin::grant(&mut fx.fleet, "pm", "github.*", &op).unwrap();
    admin::revoke(&mut fx.fleet, "pm", "github.delete_repository", &op, "too broad").unwrap();
    assert!(admin::revoke(&mut fx.fleet, child, "github.create_issue", &op, "blind").unwrap());
    let views = admin::grants(fx.fleet.db(), child).unwrap();
    let shown: Vec<_> = views
        .iter()
        .map(|g| (g.pattern.as_str(), g.revoked_at.is_some(), g.from.as_deref()))
        .collect();
    assert_eq!(
        shown,
        [
            ("github.*", false, Some("pm")),
            ("github.create_issue", true, None),
            ("github.delete_repository", true, Some("pm"))
        ]
    );
    let status = |tool: &str| {
        let views = admin::tools(fx.fleet.db(), tool, Some(child)).unwrap();
        views.into_iter().find(|v| v.tool == tool).unwrap().status.unwrap()
    };
    assert_eq!(status("github.get_me"), "granted");
    assert!(status("github.create_issue").contains("blind"));
    for path in ["qa/verifier", "pm/sub-7"] {
        assert_eq!(admin::grants(fx.fleet.db(), path).unwrap_err().code(), "not_found", "{path}");
    }
}

#[test]
fn the_tool_list_shows_the_catalog_gone_tools_and_an_agent_s_status() {
    let mut fx = with_pm();
    let all = admin::tools(fx.fleet.db(), "", None).unwrap();
    let rows: Vec<_> =
        all.iter().map(|t| (t.tool.as_str(), t.read_only, t.status.is_none())).collect();
    assert_eq!(
        rows,
        [
            ("github.create_issue", false, true),
            ("github.delete_repository", false, true),
            ("github.get_me", true, true)
        ]
    );
    // A refresh keeps the hint the backend lists now.
    let mut listed = github();
    listed[1].read_only = false;
    listed[0].read_only = true;
    fx.refresh(&listed);
    let modes: Vec<_> = admin::tools(fx.fleet.db(), "", None)
        .unwrap()
        .into_iter()
        .map(|t| (t.tool, t.read_only))
        .collect();
    assert_eq!(modes[0], ("github.create_issue".to_owned(), true));
    assert_eq!(modes[2], ("github.get_me".to_owned(), false));
    fx.grant("github.get_me");
    fx.refresh(&github()[..2]);
    let hits = admin::tools(fx.fleet.db(), "repository", Some("pm")).unwrap();
    let hits: Vec<_> =
        hits.iter().map(|t| (t.tool.as_str(), t.gone_at.is_some(), t.status.clone())).collect();
    let not = "not granted. Ask the operator to grant it: daffy tools grant pm";
    assert_eq!(
        hits,
        [
            ("github.delete_repository", true, Some(format!("{not} github.delete_repository"))),
            ("github.create_issue", false, Some(format!("{not} github.create_issue")))
        ]
    );
    let me = admin::tools(fx.fleet.db(), "authenticated", Some("pm")).unwrap();
    assert_eq!((me[0].status.as_deref(), me[0].read_only), (Some("granted"), true));
    assert_eq!(admin::tools(fx.fleet.db(), "", Some("qa")).unwrap_err().code(), "not_found");
}

#[test]
fn calls_are_the_last_rows_of_the_agent_oldest_first() {
    let fx = with_pm();
    for (key, at, state, outcome) in [
        ("pm/1/5/1", 1, "done", "'ok'"),
        ("pm/1/5/2", 2, "done", "'not_granted'"),
        ("pm/1/5/3", 3, "sent", "NULL"),
        ("qa/1/5/1", 4, "done", "'ok'"),
    ] {
        let agent = &key[..2];
        fx.sql(&format!(
            "INSERT INTO gateway_calls (key, agent, step_id, n, tool, args_hash, started_at,
               state, outcome, duration_ms)
             VALUES ('{key}', '{agent}', 5, {at}, 'github.get_me', 'h', {at}, '{state}',
               {outcome}, 7)"
        ));
    }
    let calls = admin::calls(fx.fleet.db(), "pm", 2).unwrap();
    let rows: Vec<_> =
        calls.iter().map(|c| (c.key.as_str(), c.state.as_str(), c.outcome.as_deref())).collect();
    assert_eq!(rows, [("pm/1/5/2", "done", Some("not_granted")), ("pm/1/5/3", "sent", None)]);
    assert_eq!((calls[0].step_id, calls[0].n, calls[0].duration_ms), (5, 2, Some(7)));
    assert_eq!(admin::calls(fx.fleet.db(), "qa", 20).unwrap_err().code(), "not_found");
}

#[test]
fn the_catalog_has_each_tool_s_schema_and_the_agents_granted_it() {
    let mut fx = with_pm();
    fx.sql("INSERT INTO agents (name, created_at) VALUES ('qa', 0)");
    let op = Actor::Operator;
    admin::grant(&mut fx.fleet, "qa", "github.get_me", &op).unwrap();
    fx.grant("github.*");
    fx.revoke("github.delete_repository", "too broad");
    let all = admin::catalog(fx.fleet.db(), "").unwrap();
    let rows: Vec<_> = all.iter().map(|t| (t.view.tool.as_str(), t.granted.clone())).collect();
    assert_eq!(
        rows,
        [
            ("github.create_issue", vec!["pm".to_owned()]),
            ("github.delete_repository", vec![]),
            ("github.get_me", vec!["pm".to_owned(), "qa".to_owned()])
        ]
    );
    assert_eq!(all[0].input_schema["properties"]["title"]["type"], "string");
    assert!(all.iter().all(|t| t.view.status.is_none()));
    let hits = admin::catalog(fx.fleet.db(), "authenticated").unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].view.tool, "github.get_me");
}

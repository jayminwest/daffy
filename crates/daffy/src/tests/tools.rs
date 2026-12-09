//! `daffy tools` against a real fleetd (`fleetd/gateway.md`, "Commands"),
//! started in-process, with a fake MCP backend behind fleetd's seam.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use daffy_core::fleet::gateway::Reply;
use daffy_core::fleet::gateway::catalog::Tool;
use fleetd::feature::BoxFuture;
use fleetd::features::gateway::{Backend, Endpoint, Origin, use_backend};
use serde_json::{Value, json};

use super::def::{Fleet, PM};
use super::{json, path};
use crate::output::exit;

const GITHUB: &str = "https://github-mcp.int.exe.xyz/mcp/";
/// The fake's `tools/list` fails at this backend.
const DOWN: &str = "https://down-mcp.int.exe.xyz/mcp/";

/// Lists two tools (`get_me` read-only), except at [`DOWN`] or once
/// `down` is set; sends nothing.
struct Fake {
    down: Arc<AtomicBool>,
}

impl Backend for Fake {
    fn list(&self, to: Endpoint) -> BoxFuture<Result<Vec<Tool>, String>> {
        let tool = |name: &str, description: &str, read_only| Tool {
            name: name.into(),
            description: description.into(),
            input_schema: json!({"type": "object"}),
            read_only,
        };
        let listed = if to.url == DOWN || self.down.load(Ordering::SeqCst) {
            Err("connect refused".to_owned())
        } else {
            Ok(vec![
                tool("create_issue", "Create a new issue.\nIn a repository.", false),
                tool("get_me", "Get the authenticated user.", true),
            ])
        };
        Box::pin(async move { listed })
    }

    fn call(&self, _: Endpoint, _: String, _: Value, _: Origin) -> BoxFuture<Reply> {
        Box::pin(async { Reply::NotSent("the fake sends nothing".into()) })
    }
}

/// A fleet with agent `pm` and backend `github`, and the switch that
/// takes the fake backend down.
fn with_switch() -> (Fleet, Arc<AtomicBool>) {
    let f = Fleet::start();
    let down = Arc::new(AtomicBool::new(false));
    use_backend(f.fleet(), Arc::new(Fake { down: down.clone() }));
    let r = f.daffy(&["def", "add", "pm", path(&f.file("pm.toml", PM))]);
    assert_eq!(r.code, exit::OK, "{}", r.err);
    let r = f.daffy(&["tools", "backends"]);
    // Only fleetd's built-in backend (`fleetd/fleet-tools.md`).
    assert!(r.out.starts_with("fleet  fleetd:builtin  11 tools  refreshed 20"), "{}", r.out);
    assert_eq!(r.out.lines().count(), 1, "{}", r.out);
    let r = f.daffy(&["tools", "backend", "add", "github", GITHUB]);
    assert_eq!((r.code, r.out.as_str()), (exit::OK, "github: 2 tools\n"), "{}", r.err);
    (f, down)
}

fn with_github() -> Fleet {
    with_switch().0
}

#[test]
fn backend_add_checks_the_name_and_url_and_lists_first() {
    let f = with_github();
    let r = f.daffy(&["tools", "backends"]);
    assert!(r.out.contains(&format!("\ngithub  {GITHUB}  2 tools  refreshed 20")), "{}", r.out);
    let r = f.daffy(&["tools", "backend", "add", "github", GITHUB]);
    assert_eq!(r.code, exit::CONFLICT, "{}", r.err);
    let r = f.daffy(&["tools", "backend", "add", "Git", GITHUB]);
    assert_eq!(r.code, exit::INVALID, "{}", r.err);
    let r = f.daffy(&["tools", "backend", "add", "web", "https://example.com/mcp/"]);
    assert_eq!(r.code, exit::INVALID, "{}", r.err);
    let r = f.daffy(&["tools", "backend", "add", "down", DOWN]);
    assert_eq!(r.code, exit::ERROR, "{}", r.err);
    assert!(r.err.contains("backend down: connect refused"), "{}", r.err);
    let doc = json(&f.daffy(&["--json", "tools", "backends"]));
    assert_eq!(doc["backends"].as_array().map(Vec::len), Some(2), "a failed add keeps nothing");
}

#[test]
fn a_failed_refresh_keeps_the_catalog_and_shows_its_error() {
    let (f, down) = with_switch();
    let r = f.daffy(&["tools", "refresh"]);
    let all = "fleet: 11 tools, 0 new, 0 gone\ngithub: 2 tools, 0 new, 0 gone\n";
    assert_eq!(r.out, all, "{}", r.err);
    down.store(true, Ordering::SeqCst);
    let r = f.daffy(&["tools", "refresh", "github"]);
    assert_eq!(r.code, exit::ERROR, "{}", r.err);
    assert!(r.err.contains("connect refused"), "{}", r.err);
    let doc = json(&f.daffy(&["--json", "tools", "refresh"]));
    let errors: Vec<&Value> =
        doc["backends"].as_array().unwrap().iter().map(|b| &b["error"]).collect();
    assert_eq!(errors, [&Value::Null, &json!("backend github: connect refused")]);
    let r = f.daffy(&["tools", "backends"]);
    assert!(r.out.contains("  2 tools  refreshed 20"), "{}", r.out);
    assert!(r.out.ends_with("  [connect refused]\n"), "{}", r.out);
    let r = f.daffy(&["tools", "refresh", "gitlab"]);
    assert_eq!(r.code, exit::NOT_FOUND, "{}", r.err);
}

#[test]
fn the_catalog_is_listed_and_a_removed_backend_s_tools_are_gone() {
    let f = with_github();
    let r = f.daffy(&["tools", "list"]);
    // The built-in backend's tools come first, by name.
    assert!(r.out.starts_with("fleet.children  ro  "), "{}", r.out);
    assert!(
        r.out.ends_with(
            "github.create_issue  rw  Create a new issue.\ngithub.get_me  ro  Get the authenticated user.\n"
        ),
        "{}",
        r.out
    );
    let doc = json(&f.daffy(&["--json", "tools", "list"]));
    let github = |t: &&Value| t["tool"].as_str().is_some_and(|n| n.starts_with("github."));
    let modes: Vec<&Value> =
        doc["tools"].as_array().unwrap().iter().filter(github).map(|t| &t["read_only"]).collect();
    assert_eq!(modes, [&json!(false), &json!(true)]);
    let r = f.daffy(&["tools", "list", "authenticated", "user", "--agent", "pm"]);
    assert_eq!(
        r.out,
        "github.get_me  not granted. Ask the operator to grant it: daffy tools grant pm github.get_me  ro  Get the authenticated user.\n"
    );

    let r = f.daffy(&["tools", "backend", "rm", "github"]);
    assert_eq!((r.code, r.out.as_str(), r.err.as_str()), (exit::OK, "", ""));
    let doc = json(&f.daffy(&["--json", "tools", "backends"]));
    assert_eq!(doc["backends"].as_array().map(Vec::len), Some(1), "fleet stays");
    assert_eq!(doc["backends"][0]["name"], "fleet");
    let r = f.daffy(&["tools", "list", "issue"]);
    assert!(
        r.out.starts_with("github.create_issue  rw  Create a new issue.  [gone 20"),
        "{}",
        r.out
    );
    let r = f.daffy(&["tools", "backend", "rm", "github"]);
    assert_eq!(r.code, exit::NOT_FOUND, "{}", r.err);
    assert!(r.err.contains("no tool backend github. Backends: fleet."), "{}", r.err);
    let doc = json(&f.daffy(&["--json", "fleet", "log"]));
    let kinds: Vec<&str> =
        doc["events"].as_array().unwrap().iter().filter_map(|e| e["kind"].as_str()).collect();
    assert!(kinds.contains(&"tool_backend_added") && kinds.contains(&"tool_backend_removed"));
    let r = f.daffy(&["tools", "backend", "add", "github", GITHUB]);
    assert_eq!((r.code, r.out.as_str()), (exit::OK, "github: 2 tools\n"), "{}", r.err);
    assert!(
        !f.daffy(&["tools", "list"]).out.contains("[gone"),
        "adding it again brings its tools back"
    );
}

/// The built-in backend (`fleetd/fleet-tools.md`, "Backend row and
/// catalog"): `rm`, `add` and `set` of `fleet` exit 4.
#[test]
fn the_built_in_backend_cannot_be_removed_added_or_set() {
    let f = with_github();
    let r = f.daffy(&["tools", "backend", "rm", "fleet"]);
    assert_eq!(r.code, exit::CONFLICT, "{}", r.err);
    assert!(r.err.contains("fleet is built in: it cannot be removed"), "{}", r.err);
    assert!(r.err.contains("daffy tools revoke <agent> 'fleet.*'"), "{}", r.err);
    let r = f.daffy(&["tools", "backend", "add", "fleet", GITHUB]);
    assert_eq!(r.code, exit::CONFLICT, "{}", r.err);
    assert!(r.err.contains("fleet is fleetd's built-in backend"), "{}", r.err);
    let r =
        f.daffy(&["tools", "backend", "set", "fleet", "--auth", "integration", "--url", GITHUB]);
    assert_eq!(r.code, exit::CONFLICT, "{}", r.err);
    let r = f.daffy(&["tools", "backends"]);
    assert!(r.out.starts_with("fleet  fleetd:builtin  11 tools"), "{}", r.out);
}

#[test]
fn grants_check_the_agent_and_the_pattern() {
    let f = with_github();
    let r = f.daffy(&["tools", "grant", "pm", "github.*"]);
    assert_eq!((r.code, r.out.as_str(), r.err.as_str()), (exit::OK, "", ""));
    let r = f.daffy(&["tools", "grant", "pm", "github.*"]);
    assert_eq!((r.code, r.err.as_str()), (exit::OK, "pm has github.* already\n"));
    let r = f.daffy(&["tools", "grant", "qa", "github.*"]);
    assert_eq!(r.code, exit::NOT_FOUND, "{}", r.err);
    assert!(r.err.contains("no agent qa. Agents: pm."), "{}", r.err);
    let r = f.daffy(&["tools", "grant", "pm", "github.nope"]);
    assert_eq!(r.code, exit::NOT_FOUND, "{}", r.err);
    assert!(r.err.contains("Tools of github: github.create_issue, github.get_me."), "{}", r.err);
    assert_eq!(f.daffy(&["tools", "grant", "pm", "github"]).code, exit::INVALID);
    assert_eq!(f.daffy(&["tools", "grants", "qa"]).code, exit::NOT_FOUND);
}

#[test]
fn a_revoke_needs_a_reason_and_shows_in_grants_and_the_list() {
    let f = with_github();
    assert_eq!(f.daffy(&["tools", "grant", "pm", "github.*"]).code, exit::OK);
    assert_eq!(f.daffy(&["tools", "revoke", "pm", "github.get_me"]).code, exit::USAGE);
    let r = f.daffy(&["tools", "revoke", "pm", "github.get_me", "--reason", "reads PII"]);
    assert_eq!((r.code, r.err.as_str()), (exit::OK, ""));
    let r = f.daffy(&["tools", "revoke", "pm", "github.get_me", "--reason", "again"]);
    assert_eq!(r.err, "pm has no grant of github.get_me to revoke\n");
    let r = f.daffy(&["tools", "grants", "pm"]);
    let lines: Vec<&str> = r.out.lines().collect();
    assert_eq!(lines.len(), 2, "{}", r.out);
    assert!(lines[0].starts_with("github.*  granted 20") && lines[0].ends_with(" by operator"));
    assert!(lines[1].starts_with("github.get_me  revoked 20"), "{}", lines[1]);
    assert!(lines[1].ends_with(" by operator: reads PII"), "{}", lines[1]);
    let doc = json(&f.daffy(&["--json", "tools", "grants", "pm"]));
    assert_eq!(
        (doc["command"].as_str(), doc["agent"].as_str()),
        (Some("tools grants"), Some("pm"))
    );
    assert_eq!(doc["grants"][1]["reason"], "reads PII");
    let r = f.daffy(&["tools", "list", "--agent", "pm"]);
    assert!(r.out.contains("github.get_me  revoked at 20"), "{}", r.out);

    assert_eq!(f.daffy(&["tools", "calls", "pm"]).out, "no tool calls.\n");
    let doc = json(&f.daffy(&["--json", "tools", "calls", "pm", "--limit", "5"]));
    assert_eq!(doc["calls"], json!([]));
    assert_eq!(f.daffy(&["tools", "calls", "qa"]).code, exit::NOT_FOUND);
}

#[test]
fn backend_set_moves_a_backend_and_keeps_its_catalog_and_grants() {
    let f = with_github();
    assert_eq!(f.daffy(&["tools", "grant", "pm", "github.*"]).code, exit::OK);
    let set = |auth: &str, url: &str| {
        f.daffy(&["tools", "backend", "set", "github", "--auth", auth, "--url", url])
    };
    let other = "https://github-ro.int.exe.xyz/mcp/";
    let r = set("integration", other);
    assert_eq!((r.code, r.out.as_str()), (exit::OK, "github: 2 tools\n"), "{}", r.err);
    let doc = json(&f.daffy(&["--json", "tools", "backends"]));
    let b = &doc["backends"][1];
    assert_eq!((b["url"].as_str(), b["auth"].as_str()), (Some(other), Some("integration")));
    let r = f.daffy(&["tools", "grants", "pm"]);
    assert!(r.out.starts_with("github.*  granted"), "{}", r.out);
    assert!(!f.daffy(&["tools", "list"]).out.contains("[gone"), "the catalog stays");
    // This fleetd has no GitHub App: github-app is refused with its hint.
    let r = set("github-app", "https://api.githubcopilot.com/mcp/");
    assert_eq!(r.code, exit::INVALID, "{}", r.err);
    assert!(r.err.contains("fleetd has no GitHub App"), "{}", r.err);
    assert_eq!(set("integration", "https://example.com/mcp/").code, exit::INVALID);
    assert_eq!(set("pat", other).code, exit::USAGE);
    let r = set("integration", DOWN);
    assert_eq!(r.code, exit::ERROR, "{}", r.err);
    assert!(r.err.contains("backend github: connect refused"), "{}", r.err);
    let doc = json(&f.daffy(&["--json", "tools", "backends"]));
    assert_eq!(doc["backends"][1]["url"].as_str(), Some(other), "a failed set keeps the backend");
    let r =
        f.daffy(&["tools", "backend", "set", "gitlab", "--auth", "integration", "--url", other]);
    assert_eq!(r.code, exit::NOT_FOUND, "{}", r.err);
    let doc = json(&f.daffy(&["--json", "fleet", "log"]));
    let sets = doc["events"].as_array().unwrap().iter().filter(|e| e["kind"] == "tool_backend_set");
    assert_eq!(sets.count(), 1);
}

/// A procedure's grants are `proc:<name>`'s (`fleetd/procedures.md`,
/// "Model proxy and gateway"): the hint of `not_granted` names this command.
#[test]
fn a_procedure_is_granted_tools_as_proc_name() {
    let f = with_github();
    let text = "export const meta = { name: \"nightly\" };\nexport default async function (input) { return 1; }\n";
    let r = f.daffy(&["proc", "add", "nightly", path(&f.file("nightly.js", text))]);
    assert_eq!(r.code, exit::OK, "{}", r.err);
    let r = f.daffy(&["tools", "grant", "proc:nightly", "github.create_issue"]);
    assert_eq!((r.code, r.err.as_str()), (exit::OK, ""));
    let r = f.daffy(&["tools", "grants", "proc:nightly"]);
    assert!(r.out.starts_with("github.create_issue  granted 20"), "{}{}", r.out, r.err);
    let r = f.daffy(&["tools", "list", "--agent", "proc:nightly"]);
    assert_eq!(r.code, exit::OK, "{}", r.err);
    let r = f.daffy(&["tools", "revoke", "proc:nightly", "github.create_issue", "--reason", "r"]);
    assert_eq!((r.code, r.err.as_str()), (exit::OK, ""));
    let r = f.daffy(&["tools", "grant", "proc:weekly", "github.*"]);
    assert_eq!(r.code, exit::NOT_FOUND, "{}", r.err);
    assert!(r.err.contains("no procedure weekly. Procedures: nightly."), "{}", r.err);
    assert!(r.err.contains("daffy proc add weekly <file>"), "{}", r.err);
}

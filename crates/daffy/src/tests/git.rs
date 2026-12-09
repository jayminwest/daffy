//! `daffy git` against a real fleetd (`fleetd/github-app.md`, "Commands"),
//! started in-process with no GitHub App, so a grant asks GitHub nothing.

use super::def::{Fleet, PM};
use super::{json, path};
use crate::output::exit;

fn with_pm() -> Fleet {
    let f = Fleet::start();
    let r = f.daffy(&["def", "add", "pm", path(&f.file("pm.toml", PM))]);
    assert_eq!(r.code, exit::OK, "{}", r.err);
    f
}

#[test]
fn a_grant_is_listed_and_a_revoke_shows_its_reason() {
    let f = with_pm();
    let r = f.daffy(&["git", "grants"]);
    assert!(r.out.starts_with("no git grants."), "{}", r.out);
    let r = f.daffy(&["git", "grant", "pm", "O/R", "--readonly"]);
    assert_eq!((r.code, r.out.as_str()), (exit::OK, ""), "{}", r.err);
    let r = f.daffy(&["git", "grant", "pm", "o/r", "--readonly"]);
    assert_eq!(r.code, exit::OK, "{}", r.err);
    assert!(r.err.contains("pm has read on o/r already"), "{}", r.err);
    let r = f.daffy(&["git", "grant", "pm", "o/r"]);
    assert_eq!((r.code, r.err.as_str()), (exit::OK, ""), "a new access");
    let r = f.daffy(&["git", "grants", "pm"]);
    assert!(r.out.starts_with("pm  o/r  write  granted 20"), "{}", r.out);
    assert!(r.out.trim_end().ends_with("by operator"), "{}", r.out);
    let r = f.daffy(&["git", "revoke", "pm", "o/r", "--reason", "done"]);
    assert_eq!(r.code, exit::OK, "{}", r.err);
    let r = f.daffy(&["git", "revoke", "pm", "o/r", "--reason", "again"]);
    assert!(r.err.contains("pm has no git grant of o/r to revoke"), "{}", r.err);
    let r = f.daffy(&["--json", "git", "grants"]);
    let v = json(&r);
    assert_eq!(v["grants"][0]["revoked"]["reason"], "done", "{v}");
    let r = f.daffy(&["git", "grants"]);
    assert!(r.out.contains("revoked 20") && r.out.contains("by operator: done"), "{}", r.out);
}

#[test]
fn a_bad_agent_or_repo_or_no_reason_is_refused() {
    let f = with_pm();
    let r = f.daffy(&["git", "grant", "qa", "o/r"]);
    assert_eq!(r.code, exit::NOT_FOUND, "{}", r.err);
    assert!(r.err.contains("no agent qa"), "{}", r.err);
    let r = f.daffy(&["git", "grant", "pm", "https://github.com/o/r"]);
    assert_eq!(r.code, exit::INVALID, "{}", r.err);
    let r = f.daffy(&["git", "revoke", "pm", "o/r"]);
    assert_eq!(r.code, exit::USAGE, "--reason is required: {}", r.err);
}

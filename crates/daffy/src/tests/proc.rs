//! `daffy proc` against a real fleetd (`fleetd/procedures.md`,
//! "Commands" and "Tests").

use daffy_core::procedure::runs::{self, NewRun};

use super::def::Fleet;
use super::{json, path};
use crate::output::exit;

fn text(extra: &str) -> String {
    format!(
        "export const meta = {{ name: \"nightly\", {extra} }};\n\
         export default async function (input) {{ return 1; }}\n"
    )
}

#[test]
fn add_push_log_diff_revert_and_show() {
    let f = Fleet::start();
    let v1 = f.file("v1.js", &text(""));
    let r = f.daffy(&["proc", "add", "nightly", path(&v1)]);
    assert_eq!(r.code, exit::OK, "{}", r.err);
    assert!(r.out.starts_with("v1 (sha256:") && r.out.trim_end().len() == 24, "{}", r.out);
    let r = f.daffy(&["proc", "push", "nightly", path(&v1)]);
    assert!(r.err.starts_with("no change: the text equals v1"), "{}", r.err);
    let v2 = f.file("v2.js", &text("limits: { timeout: \"2h\" }"));
    let r = f.daffy(&["proc", "push", "nightly", path(&v2), "-m", "longer"]);
    assert!(r.out.starts_with("v2 (sha256:"), "{}{}", r.out, r.err);
    let r = f.daffy(&["proc", "log", "nightly"]);
    assert_eq!(
        r.out,
        "v1  2026-01-01 00:00 +00:00  operator\nv2  2026-01-01 00:00 +00:00  operator  longer\n"
    );
    let r = f.daffy(&["proc", "diff", "nightly", "1", "2"]);
    assert!(r.out.starts_with("meta: limits.timeout\n"), "{}", r.out);
    assert!(r.out.contains("\n+ export const meta = { name: \"nightly\", limits"), "{}", r.out);
    let r = f.daffy(&["proc", "revert", "nightly", "1"]);
    assert!(r.out.starts_with("v3 (sha256:"), "{}", r.out);
    let r = f.daffy(&["proc", "show", "nightly"]);
    assert_eq!(r.out, text(""));
    let doc = json(&f.daffy(&["--json", "proc", "show", "nightly", "--version", "2"]));
    assert_eq!((doc["command"].as_str(), doc["version"].as_u64()), (Some("proc show"), Some(2)));
    assert_eq!(doc["meta"]["limits"]["timeout"], "2h");
    let doc = json(&f.daffy(&["--json", "proc", "log", "nightly"]));
    assert_eq!(
        (doc["latest"].as_u64(), doc["versions"][2]["saved_by"].as_str()),
        (Some(3), Some("revert"))
    );
}

#[test]
fn a_bad_save_exits_5_a_missing_name_3_and_a_second_add_4() {
    let f = Fleet::start();
    let bad = f.file("bad.js", &text("limits: { paralel: 2 }"));
    let r = f.daffy(&["proc", "add", "nightly", path(&bad)]);
    assert_eq!((r.code, r.out.as_str()), (exit::INVALID, ""));
    assert!(r.err.contains("limits.paralel"), "{}", r.err);
    let other = f.file("other.js", &text(""));
    let r = f.daffy(&["proc", "add", "weekly", path(&other)]);
    assert_eq!(r.code, exit::INVALID, "meta name differs: {}", r.err);
    assert_eq!(f.daffy(&["proc", "push", "nightly", path(&other)]).code, exit::NOT_FOUND);
    assert_eq!(f.daffy(&["proc", "add", "nightly", path(&other)]).code, exit::OK);
    assert_eq!(f.daffy(&["proc", "add", "nightly", path(&other)]).code, exit::CONFLICT);
    assert_eq!(f.daffy(&["proc", "show", "nightly", "--version", "9"]).code, exit::NOT_FOUND);
    let r = f.daffy(&["proc", "add", "x", "/no/such.js"]);
    assert!(r.err.contains("give the path of the procedure"), "{}", r.err);
    assert_eq!(f.daffy(&["proc", "status", "4"]).code, exit::NOT_FOUND);
}

#[test]
fn ls_enable_disable_and_rm() {
    let f = Fleet::start();
    assert_eq!(
        f.daffy(&["proc", "ls"]).out,
        "no procedures. Add one with daffy proc add <name> <file>.\n"
    );
    let file = f.file("n.js", &text("trigger: { url: true }"));
    f.daffy(&["proc", "add", "nightly", path(&file)]);
    assert_eq!(f.daffy(&["proc", "ls"]).out, "nightly  v1  enabled  url  -\n");
    let r = f.daffy(&["proc", "disable", "nightly"]);
    assert_eq!((r.code, r.out.as_str()), (exit::OK, ""));
    let doc = json(&f.daffy(&["--json", "proc", "disable", "nightly"]));
    assert_eq!((doc["enabled"].as_bool(), doc["changed"].as_bool()), (Some(false), Some(false)));
    assert_eq!(f.daffy(&["proc", "ls"]).out, "nightly  v1  disabled  url  -\n");
    assert_eq!(f.daffy(&["proc", "enable", "nightly"]).code, exit::OK);
    let r = f.daffy(&["proc", "rm", "nightly"]);
    assert_eq!((r.code, r.out.as_str()), (exit::OK, ""));
    assert_eq!(json(&f.daffy(&["--json", "proc", "ls"]))["procedures"], serde_json::json!([]));
    let r = f.daffy(&["proc", "push", "nightly", path(&file)]);
    assert_eq!(r.code, exit::NOT_FOUND);
    assert!(r.err.contains("is deleted"), "{}", r.err);
    // The versions stay; add brings it back.
    assert_eq!(f.daffy(&["proc", "log", "nightly"]).out.lines().count(), 1);
    let r = f.daffy(&["proc", "add", "nightly", path(&file)]);
    assert!(r.err.starts_with("no change: the text equals v1"), "{}", r.err);
    assert_eq!(f.daffy(&["proc", "ls"]).out, "nightly  v1  enabled  url  -\n");
}

#[test]
fn ls_and_show_give_the_next_scheduled_fire_while_enabled() {
    let f = Fleet::start();
    let file = f.file("n.js", &text("trigger: { schedule: [{ cron: \"0 3 * * *\" }] }"));
    f.daffy(&["proc", "add", "nightly", path(&file)]);
    let next = "nightly  v1  enabled  schedule  -  next 2026-01-01 03:00 +00:00\n";
    assert_eq!(f.daffy(&["proc", "ls"]).out, next);
    let doc = json(&f.daffy(&["--json", "proc", "show", "nightly"]));
    assert_eq!(doc["next_fire"].as_i64(), Some(1_767_236_400_000));
    f.daffy(&["proc", "disable", "nightly"]);
    assert_eq!(f.daffy(&["proc", "ls"]).out, "nightly  v1  disabled  schedule  -\n");
    let doc = json(&f.daffy(&["--json", "proc", "show", "nightly"]));
    assert!(doc["next_fire"].is_null(), "{doc}");
}

#[test]
fn runs_and_status_print_a_run_and_its_journal() {
    let f = Fleet::start();
    f.daffy(&["proc", "add", "nightly", path(&f.file("n.js", &text("")))]);
    assert_eq!(f.daffy(&["proc", "runs"]).out, "no runs.\n");
    let run = NewRun {
        procedure: "nightly".into(),
        version: 1,
        trigger: "manual".into(),
        actor: "operator".into(),
        input: serde_json::json!({"args": {}}),
        seed: [0; 32],
        depth: 0,
        fork_of: None,
    };
    f.fleet().write(|db| db.transaction(|tx| Ok(runs::insert(tx, &run).unwrap()))).unwrap();
    let r = f.daffy(&["proc", "runs", "nightly"]);
    assert_eq!(r.out, "1  nightly v1  manual  queued  2026-01-01 00:00 +00:00  -  $0.00\n");
    let r = f.daffy(&["proc", "status", "1"]);
    assert!(
        r.out.starts_with(
            "run: 1\nprocedure: nightly v1\ntrigger: manual (operator)\nstatus: queued\n"
        ),
        "{}",
        r.out
    );
    let doc = json(&f.daffy(&["--json", "proc", "status", "1"]));
    assert_eq!(
        (doc["run"]["status"].as_str(), doc["journal"].clone()),
        (Some("queued"), serde_json::json!([]))
    );
    let r = f.daffy(&["proc", "rm", "nightly"]);
    assert_eq!(r.code, exit::CONFLICT, "{}", r.err);
}

#[test]
fn token_add_prints_the_token_once_ls_names_it_by_prefix_and_rm_revokes_it() {
    let f = Fleet::start();
    f.daffy(&["proc", "add", "nightly", path(&f.file("n.js", &text("trigger: { url: true }")))]);
    assert_eq!(
        f.daffy(&["proc", "token", "ls", "nightly"]).out,
        "no tokens. Add one with daffy proc token add nightly.\n"
    );
    let r = f.daffy(&["proc", "token", "add", "nightly"]);
    assert_eq!(r.code, exit::OK, "{}", r.err);
    let token = r.out.trim_end().to_owned();
    assert!(token.starts_with("dfp_") && token.len() == 47, "{token}");
    let ls = f.daffy(&["proc", "token", "ls", "nightly"]).out;
    assert_eq!(ls, format!("{}  2026-01-01 00:00 +00:00  operator\n", &token[..8]));
    let r = f.daffy(&["proc", "token", "rm", "nightly", &token[..8]]);
    assert_eq!((r.code, r.out.as_str()), (exit::OK, ""));
    assert!(f.daffy(&["proc", "token", "ls", "nightly"]).out.contains("  revoked 2026"));
    assert_eq!(f.daffy(&["proc", "token", "rm", "nightly", &token[..8]]).code, exit::NOT_FOUND);
    assert_eq!(f.daffy(&["proc", "token", "add", "weekly"]).code, exit::NOT_FOUND);
    let doc = json(&f.daffy(&["--json", "proc", "token", "add", "nightly"]));
    assert_eq!(doc["command"], "proc token add");
    assert!(doc["token"].as_str().is_some_and(|t| t.starts_with("dfp_")), "{doc}");
}

#[test]
fn cap_sets_prints_and_clears_the_operators_caps() {
    let f = Fleet::start();
    assert_eq!(f.daffy(&["proc", "cap", "nightly"]).code, exit::NOT_FOUND);
    f.daffy(&["proc", "add", "nightly", path(&f.file("n.js", &text("")))]);
    assert_eq!(f.daffy(&["proc", "cap", "nightly"]).out, "daily_cost: none\nmodels: any\n");
    let r = f.daffy(&["proc", "cap", "nightly", "--daily", "2.50", "--models", "m1, m2"]);
    assert_eq!((r.code, r.out.as_str()), (exit::OK, ""), "{}", r.err);
    assert_eq!(f.daffy(&["proc", "cap", "nightly"]).out, "daily_cost: $2.50\nmodels: m1, m2\n");
    let doc = json(&f.daffy(&["--json", "proc", "cap", "nightly", "--models", "any"]));
    assert_eq!(
        (doc["procedure"].as_str(), doc["daily_cost"].as_str(), doc["models"].is_null()),
        (Some("nightly"), Some("2.50"), true)
    );
    let r = f.daffy(&["proc", "cap", "nightly", "--daily", "2.505"]);
    assert_eq!(r.code, exit::INVALID, "{}", r.err);
    assert_eq!(f.daffy(&["proc", "cap", "nightly", "--daily", "off"]).code, exit::OK);
    assert_eq!(f.daffy(&["proc", "cap", "nightly"]).out, "daily_cost: none\nmodels: any\n");
    let sets: i64 = f
        .fleet()
        .reader()
        .unwrap()
        .db()
        .query_row("SELECT COUNT(*) FROM fleet_events WHERE kind = 'proc_cap_set'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(sets, 3, "a read appends nothing");
}

use std::path::Path;
use std::sync::Arc;

use daffy_core::Seq;
use daffy_core::procedure::runs::{self, NewRun};
use serde_json::{Value, json};

use super::options;
use super::socket::ask;
use crate::features;

fn text(extra: &str) -> String {
    format!(
        "export const meta = {{ name: \"nightly\", {extra} }};\n\
         export default async function (input) {{ return 1; }}\n"
    )
}

async fn fleetd(dir: &Path) -> crate::Fleetd {
    crate::start(options(dir, &Arc::default(), features::FEATURES)).await.unwrap()
}

async fn op(fleetd: &crate::Fleetd, request: Value) -> Value {
    ask(fleetd.socket(), &[&request.to_string()]).await.remove(0)
}

#[tokio::test(flavor = "multi_thread")]
async fn the_socket_ops_save_show_log_diff_revert_and_rm() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = fleetd(dir.path()).await;
    let v1 = text("");
    let added = op(&fleetd, json!({"op": "proc_add", "name": "nightly", "text": v1})).await;
    assert_eq!((added["version"].as_u64(), added["added"].as_bool()), (Some(1), Some(true)));
    assert!(added["label"].as_str().unwrap().starts_with("v1 (sha256:"), "{added}");
    assert_eq!(added["saved_by"], "operator");
    let again = op(&fleetd, json!({"op": "proc_add", "name": "nightly", "text": v1})).await;
    assert_eq!(again["code"], "conflict");
    let same = op(&fleetd, json!({"op": "proc_push", "name": "nightly", "text": v1})).await;
    assert_eq!((same["version"].as_u64(), same["added"].as_bool()), (Some(1), Some(false)));
    let v2 = text("limits: { timeout: \"2h\" }");
    let push = json!({"op": "proc_push", "name": "nightly", "text": v2, "comment": "longer"});
    assert_eq!(op(&fleetd, push).await["version"], 2);
    let typo = text("limits: { paralel: 2 }");
    let bad = op(&fleetd, json!({"op": "proc_push", "name": "nightly", "text": typo})).await;
    assert_eq!(bad["code"], "invalid");
    assert!(bad["error"].as_str().unwrap().contains("limits.paralel"), "{bad}");

    let shown = op(&fleetd, json!({"op": "proc_show", "name": "nightly", "version": 1})).await;
    assert_eq!(
        (shown["text"].as_str(), shown["meta"]["name"].as_str()),
        (Some(&*v1), Some("nightly"))
    );
    let log = op(&fleetd, json!({"op": "proc_log", "name": "nightly"})).await;
    assert_eq!(
        (log["latest"].as_u64(), log["versions"][1]["comment"].as_str()),
        (Some(2), Some("longer"))
    );
    let diff = op(&fleetd, json!({"op": "proc_diff", "name": "nightly", "a": 1, "b": 2})).await;
    assert_eq!(diff["fields"], json!(["limits.timeout"]));
    assert!(diff["diff"].as_str().unwrap().contains("+ export const meta"), "{diff}");
    let back = op(&fleetd, json!({"op": "proc_revert", "name": "nightly", "version": 1})).await;
    assert_eq!((back["version"].as_u64(), back["saved_by"].as_str()), (Some(3), Some("revert")));

    let off = op(&fleetd, json!({"op": "proc_disable", "name": "nightly"})).await;
    assert_eq!(off, json!({"procedure": "nightly", "enabled": false, "changed": true}));
    let ls = op(&fleetd, json!({"op": "proc_ls"})).await;
    assert_eq!(ls["procedures"][0]["enabled"], false);
    assert_eq!(ls["procedures"][0]["version"]["version"], 3);
    let rm = op(&fleetd, json!({"op": "proc_rm", "name": "nightly"})).await;
    assert_eq!(rm, json!({"procedure": "nightly"}));
    assert_eq!(op(&fleetd, json!({"op": "proc_ls"})).await["procedures"], json!([]));
    let gone = op(&fleetd, json!({"op": "proc_push", "name": "nightly", "text": v2})).await;
    assert_eq!(gone["code"], "not_found");
    assert!(gone["hint"].as_str().unwrap().contains("daffy proc add nightly"), "{gone}");
    let missing = op(&fleetd, json!({"op": "proc_show", "name": "ghost"})).await;
    assert_eq!(missing["code"], "not_found");

    let kinds: Vec<String> = fleetd
        .fleet()
        .reader()
        .unwrap()
        .events(Seq(0), 100)
        .unwrap()
        .into_iter()
        .map(|e| e.kind)
        .filter(|k| k.starts_with("procedure_"))
        .collect();
    assert_eq!(
        kinds,
        [
            "procedure_saved",
            "procedure_saved",
            "procedure_saved",
            "procedure_disabled",
            "procedure_deleted"
        ]
    );
    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn runs_and_status_read_the_journal_tables_and_rm_waits_for_a_run() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = fleetd(dir.path()).await;
    op(&fleetd, json!({"op": "proc_add", "name": "nightly", "text": text("")})).await;
    let run = NewRun {
        procedure: "nightly".into(),
        version: 1,
        trigger: "manual".into(),
        actor: "operator".into(),
        input: json!({"args": {"x": 1}}),
        seed: [3; 32],
        depth: 0,
        fork_of: None,
    };
    let id = fleetd
        .fleet()
        .write(|db| db.transaction(|tx| Ok(runs::insert(tx, &run).unwrap())))
        .unwrap();
    let listed = op(&fleetd, json!({"op": "proc_runs", "name": "nightly"})).await;
    assert_eq!(listed["runs"][0]["run"], id.0);
    assert_eq!(listed["runs"][0]["status"], "queued");
    let none = op(&fleetd, json!({"op": "proc_runs", "status": "failed"})).await;
    assert_eq!(none["runs"], json!([]));
    let status = op(&fleetd, json!({"op": "proc_status", "run": id.0})).await;
    assert_eq!(
        (status["run"]["input"]["args"]["x"].as_u64(), status["journal"].clone()),
        (Some(1), json!([]))
    );
    let nothing = op(&fleetd, json!({"op": "proc_status", "run": 99})).await;
    assert_eq!(nothing["code"], "not_found");
    let busy = op(&fleetd, json!({"op": "proc_rm", "name": "nightly"})).await;
    assert_eq!(busy["code"], "conflict");
    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_save_checks_the_fleets_proc_options_not_the_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let mut o = options(dir.path(), &Arc::default(), features::FEATURES);
    o.settings.proc.max_timeout = std::time::Duration::from_hours(1);
    o.settings.proc.max_file = 200;
    let fleetd = crate::start(o).await.unwrap();
    let long = text("limits: { timeout: \"2h\" }");
    let e = op(&fleetd, json!({"op": "proc_add", "name": "nightly", "text": long})).await;
    assert_eq!(e["code"], "invalid");
    assert!(e["error"].as_str().unwrap().contains("maxTimeout"), "{e}");
    let big = format!("// {}\n{}", "x".repeat(200), text(""));
    let e = op(&fleetd, json!({"op": "proc_add", "name": "nightly", "text": big})).await;
    assert!(e["error"].as_str().unwrap().contains("at most 200 bytes"), "{e}");
    let ok = op(&fleetd, json!({"op": "proc_add", "name": "nightly", "text": text("")})).await;
    assert_eq!(ok["version"], 1, "{ok}");
    fleetd.stop().await;
}

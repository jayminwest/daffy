//! The project's procedures (`procedures/*.js`, `spec/core/procedure.md`)
//! and the procedures of the live tests (`xtask/src/live/procs/*.js`): each
//! parses with `procedure::parse`, is named as its file, and compiles with
//! `check_script`, as `daffy proc add` checks a text before fleetd saves it.

use std::path::{Path, PathBuf};

use daffy_core::procedure::{self, FleetTrigger, Procedure, Target};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Every `.js` file of `dir` (from the repo root), by name.
fn files(dir: &str) -> Result<Vec<(String, String)>, String> {
    let dir = root().join(dir);
    let entries = std::fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut out = Vec::new();
    for entry in entries {
        let path = entry.map_err(|e| e.to_string())?.path();
        let Some(stem) = path.file_stem().filter(|_| path.extension().is_some_and(|x| x == "js"))
        else {
            continue;
        };
        let text =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        out.push((stem.to_string_lossy().into_owned(), text));
    }
    out.sort();
    Ok(out)
}

/// The parsed file, checked as a save checks it: meta, then the script.
fn checked(file: &str, text: &str) -> Result<Procedure, String> {
    let p = procedure::parse(text).map_err(|errors| {
        let lines: Vec<String> = errors.iter().map(ToString::to_string).collect();
        format!("{file}:\n{}", lines.join("\n"))
    })?;
    procedure::check_script(text).map_err(|e| format!("{file}: {e}"))?;
    Ok(p)
}

fn project(name: &str) -> Result<Procedure, String> {
    let path = root().join(format!("procedures/{name}.js"));
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    checked(name, &text)
}

#[test]
fn each_project_procedure_parses_compiles_and_is_named_as_its_file() {
    let all = files("procedures").unwrap();
    let names: Vec<&str> = all.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        names,
        ["alert-triage", "ci-failure", "daffy-feedback", "nightly-review"],
        "M10 done-when 8"
    );
    for (name, text) in &all {
        let p = checked(&format!("procedures/{name}.js"), text).unwrap();
        assert_eq!(&p.meta.name, name, "procedures/{name}.js: meta.name");
        assert!(!p.meta.description.is_empty(), "procedures/{name}.js has no description");
        assert_eq!(
            p.meta.notify.failed,
            [Target::Operator],
            "procedures/{name}.js: a failure reaches the operator"
        );
    }
}

#[test]
fn the_ci_failure_diagnosis_starts_from_its_trigger_url() {
    let p = project("ci-failure").unwrap();
    assert!(p.meta.trigger.url, "ci.yml's curl posts to the trigger URL");
    assert!(p.meta.trigger.schedule.is_empty() && p.meta.trigger.fleet.is_empty());
}

#[test]
fn the_alert_triage_starts_from_fleet_alerts_but_never_its_own_failure() {
    let p = project("alert-triage").unwrap();
    let fleet = &p.meta.trigger.fleet;
    assert!(fleet.iter().all(|t| t.kind == "alert" && t.code.is_some()), "{fleet:?}");
    let own = |t: &FleetTrigger| t.code.as_deref() == Some("proc_failed") || t.kind == "run_ended";
    assert!(!fleet.iter().any(own), "a failed triage would trigger the next one");
    assert!(fleet.iter().any(|t| t.code.as_deref() == Some("agent_down")));
}

#[test]
fn the_nightly_review_runs_on_a_schedule() {
    let p = project("nightly-review").unwrap();
    assert_eq!(p.meta.trigger.schedule.len(), 1);
}

#[test]
fn each_live_test_procedure_parses_and_compiles_and_notifies_no_one() {
    let all = files("xtask/src/live/procs").unwrap();
    assert!(all.len() >= 5, "{} live test procedures", all.len());
    for (name, text) in &all {
        let p = checked(&format!("xtask/src/live/procs/{name}.js"), text).unwrap();
        // The test replaces the name with its own: the placeholder must be the one it looks for.
        assert_eq!(p.meta.name, "vmlive-test", "xtask/src/live/procs/{name}.js");
        assert!(p.meta.notify.failed.is_empty(), "a live test run pushes nothing to the operator");
    }
}

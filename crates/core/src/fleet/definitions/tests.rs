use std::sync::Arc;

use super::*;
use crate::fleet::{Actor, AgentName, BASE, DB, FleetDb};
use crate::{Clock, FakeClock, Seq};

/// A valid definition of agent `pm`, as an operator writes it.
const PM: &str =
    "name = \"pm\"\nidentity = \"you plan\"\nmodel = \"m\"\nprovider.upstream = \"x\"\n";

fn pm() -> AgentName {
    AgentName::parse("pm").unwrap()
}

fn db(dir: &std::path::Path) -> FleetDb {
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
    let mut db = FleetDb::open(&dir.join(DB), clock).unwrap();
    db.migrate(&[BASE, SCHEMA]).unwrap();
    db
}

fn rows(db: &FleetDb) -> i64 {
    db.db().query_row("SELECT COUNT(*) FROM definition_versions", [], |r| r.get(0)).unwrap()
}

fn fields(e: &DefError) -> Vec<String> {
    match e {
        DefError::Invalid { errors } => errors.iter().map(|e| e.field.clone()).collect(),
        other => panic!("not invalid: {other}"),
    }
}

#[test]
fn the_schema_only_adds() {
    assert_eq!(SCHEMA.non_additive(), None);
}

#[test]
fn stamp_replaces_the_version_line_and_changes_no_other_byte() {
    let text = "# pm\nname = \"pm\"\nversion = 99 # old\nmodel = \"m\"\n[tools]\nversion = 1\n";
    assert_eq!(
        stamp(text, 3),
        "# pm\nname = \"pm\"\nversion = 3\nmodel = \"m\"\n[tools]\nversion = 1\n"
    );
    // CRLF keeps its line ends.
    assert_eq!(stamp("name = \"a\"\r\nversion = 1\r\n", 2), "name = \"a\"\r\nversion = 2\r\n");
}

#[test]
fn stamp_adds_a_version_after_name_or_at_the_start() {
    assert_eq!(
        stamp("a = 1\nname = \"pm\"\nb = 2\n", 1),
        "a = 1\nname = \"pm\"\nversion = 1\nb = 2\n"
    );
    assert_eq!(stamp("name = \"pm\"", 2), "name = \"pm\"\nversion = 2");
    assert_eq!(stamp("model = \"m\"\n", 5), "version = 5\nmodel = \"m\"\n");
}

#[test]
fn stamp_skips_lines_inside_multi_line_strings() {
    let text = "identity = \"\"\"\nversion = 7\nname = \"x\"\n\"\"\"\nname = \"pm\"\n";
    assert_eq!(
        stamp(text, 2),
        "identity = \"\"\"\nversion = 7\nname = \"x\"\n\"\"\"\nname = \"pm\"\nversion = 2\n"
    );
    let literal = "identity = '''a\nversion = 7'''\nname = \"pm\"\n";
    assert_eq!(stamp(literal, 1), "identity = '''a\nversion = 7'''\nname = \"pm\"\nversion = 1\n");
}

#[test]
fn check_names_the_agent_hook_paths_and_base_url() {
    assert!(check("pm", PM).is_ok());
    let bad = format!(
        "{PM}provider.base_url = \"https://openrouter.ai/api/v1\"\n\
         [[hooks.pre_step]]\nname = \"h\"\ncmd = [\"/opt/h\", \"-x\", \"/etc/conf\", \"/nix/store/abc-y/z\"]\n"
    );
    let e = check("ops", &bad).unwrap_err();
    let lines: Vec<String> = e.iter().map(ToString::to_string).collect();
    assert_eq!(lines.len(), 4, "{lines:#?}");
    assert!(
        lines[0].starts_with("name = \"pm\": is not the agent's name. Valid: \"ops\""),
        "{lines:#?}"
    );
    assert!(
        lines[1].starts_with("hooks.pre_step[0].cmd = \"/opt/h\": is not a path in /nix/store")
    );
    assert!(lines[2].starts_with("hooks.pre_step[0].cmd = \"/etc/conf\""));
    assert!(lines[3].starts_with("provider.base_url = \"https://openrouter.ai/api/v1\""));
    let proxied = format!("{PM}provider.base_url = \"{PROXY_URL}\"\n");
    assert!(check("pm", &proxied).is_ok());
}

#[test]
fn check_refuses_a_js_plugin_that_does_not_compile_and_names_its_line() {
    let ok =
        format!("{PM}[[hooks.pre_step]]\nname = \"h\"\njs = 'return {{ verdict: \"allow\" }};'\n");
    assert!(check("pm", &ok).is_ok());
    let bad =
        format!("{PM}[[hooks.pre_step]]\nname = \"h\"\njs = '''\nconst a = 1;\nreturn {{;'''\n");
    let e = check("pm", &bad).unwrap_err();
    let lines: Vec<String> = e.iter().map(ToString::to_string).collect();
    assert_eq!(lines.len(), 1, "{lines:#?}");
    assert!(lines[0].starts_with("hooks.pre_step[0].js: the JS does not compile: SyntaxError"));
    assert!(lines[0].contains("at line 2:"), "{lines:#?}");
}

#[test]
fn add_then_save_numbers_each_version_and_stamps_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = db(dir.path());
    let first = add(&mut db, pm(), PM, "operator", "").unwrap();
    assert!(first.added);
    assert_eq!(first.version.meta.version, 1);
    assert_eq!(first.version.text, stamp(PM, 1));
    let next = format!("{PM}version = 99\nrole = \"r\"\n");
    let saved = save(&mut db, pm(), &next, "operator", "a role").unwrap();
    assert_eq!(saved.version.meta.version, 2);
    assert_eq!(saved.version.text, stamp(&next, 2));
    assert_eq!(saved.version.meta.sha256, crate::Hash::of(saved.version.text.as_bytes()));
    assert!(saved.version.text.contains("version = 2\n"));
    assert_eq!(latest(db.db(), pm()).unwrap(), saved.version);
    assert_eq!(get(db.db(), pm(), 1).unwrap(), first.version);
    let log: Vec<u64> = list(db.db(), pm()).unwrap().iter().map(|m| m.version).collect();
    assert_eq!(log, [1, 2]);
    let label = saved.version.meta.label();
    assert_eq!(label, definition::version(&saved.version.text));
    let events = db.events(Seq(0), 10).unwrap();
    let saved: Vec<_> =
        events.iter().filter_map(|e| e.payload::<DefinitionSaved>().unwrap()).collect();
    assert_eq!(saved.iter().map(|s| s.version).collect::<Vec<_>>(), [1, 2]);
    assert_eq!(events[0].agent.as_deref(), Some("pm"));
}

#[test]
fn the_same_text_again_adds_no_row() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = db(dir.path());
    add(&mut db, pm(), PM, "operator", "").unwrap();
    let again = save(&mut db, pm(), PM, "operator", "again").unwrap();
    assert!(!again.added);
    assert_eq!(again.version.meta.version, 1);
    // The stored text, with its stamp, is the same text too.
    let stored = again.version.text.clone();
    assert!(!save(&mut db, pm(), &stored, "operator", "").unwrap().added);
    assert_eq!(rows(&db), 1);
}

#[test]
fn a_save_that_fails_a_check_adds_no_row_and_names_every_field() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = db(dir.path());
    add(&mut db, pm(), PM, "operator", "").unwrap();
    let typo = format!("{PM}[tools]\nenabeld = [\"read\"]\n");
    let e = save(&mut db, pm(), &typo, "operator", "").unwrap_err();
    assert_eq!(e.code(), "invalid");
    assert_eq!(fields(&e), ["tools.enabeld"]);
    assert!(e.to_string().contains("tools.enabled"), "{e}");
    let quoted = format!("{PM}[x]\n");
    assert_eq!(fields(&save(&mut db, pm(), &quoted, "operator", "").unwrap_err()), ["x"]);
    let hidden = "name = \"pm\"\nidentity = \"i\"\nmodel = \"m\"\nprovider = { upstream = \"x\" }\n\"version\" = 3\n";
    let e = save(&mut db, pm(), hidden, "operator", "").unwrap_err();
    assert_eq!(e.code(), "invalid", "{e}");
    assert_eq!(rows(&db), 1);
    assert_eq!(db.events(Seq(0), 10).unwrap().len(), 1);
}

#[test]
fn add_refuses_an_agent_that_exists_and_save_one_that_does_not() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = db(dir.path());
    let ops = AgentName::parse("ops").unwrap();
    let e = save(&mut db, &ops, PM, "operator", "").unwrap_err();
    assert_eq!((e.code(), e.to_string().as_str()), ("not_found", "no agent ops"));
    assert!(e.hint().unwrap().contains("daffy def add ops"));
    assert!(!is_agent(db.db(), &pm()).unwrap());
    add(&mut db, pm(), PM, "operator", "").unwrap();
    assert!(is_agent(db.db(), &pm()).unwrap());
    let e = add(&mut db, pm(), PM, "operator", "").unwrap_err();
    assert_eq!(e.code(), "conflict");
    assert!(e.hint().unwrap().contains("daffy def push pm"));
    // A failed add leaves no agent behind.
    let e = add(&mut db, &ops, PM, "operator", "").unwrap_err();
    assert_eq!(fields(&e), ["name"]);
    assert!(!is_agent(db.db(), &ops).unwrap());
    let e = get(db.db(), pm(), 9).unwrap_err();
    assert_eq!((e.code(), e.to_string().as_str()), ("not_found", "agent pm has no version 9"));
    assert!(e.hint().unwrap().contains("daffy def log pm"));
    assert_eq!(list(db.db(), &ops).unwrap_err().code(), "not_found");
}

#[test]
fn add_refuses_a_run_s_name_run_n_and_takes_a_name_that_only_starts_so() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = db(dir.path());
    let text = |name: &str| PM.replacen("name = \"pm\"", &format!("name = \"{name}\""), 1);
    for name in ["run-7", "run-0", "run-01"] {
        let agent = AgentName::parse(name).unwrap();
        let e = add(&mut db, &agent, &text(name), "operator", "").unwrap_err();
        assert_eq!((e.code(), fields(&e)), ("invalid", vec!["name".to_owned()]), "{name}");
        assert!(e.to_string().contains("is reserved: run-<n> is the path of procedure run"), "{e}");
        assert!(!is_agent(db.db(), &agent).unwrap());
    }
    for name in ["run-x", "runner", "run-7a", "my-run-7"] {
        let agent = AgentName::parse(name).unwrap();
        add(&mut db, &agent, &text(name), "operator", "").unwrap();
    }
}

#[test]
fn revert_saves_an_old_text_as_a_new_version() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = db(dir.path());
    add(&mut db, pm(), PM, "operator", "").unwrap();
    for role in ["a", "b", "c", "d"] {
        save(&mut db, pm(), &format!("{PM}role = \"{role}\"\n"), "operator", "").unwrap();
    }
    let two = get(db.db(), pm(), 2).unwrap();
    let six = revert(&mut db, pm(), 2, "back").unwrap();
    assert_eq!(six.version.meta.version, 6);
    assert_eq!(six.version.meta.saved_by, REVERT);
    assert_eq!(six.version.text, stamp(&two.text, 6));
    assert_eq!(revert(&mut db, pm(), 9, "").unwrap_err().code(), "not_found");
}

fn actors(db: &FleetDb) -> Vec<String> {
    let events = db.events(Seq(0), 100).unwrap();
    events.iter().filter(|e| e.kind == "definition_saved").map(|e| e.actor.clone()).collect()
}

#[test]
fn a_save_on_a_stale_base_is_refused_with_no_row() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = db(dir.path());
    add(&mut db, pm(), PM, "operator", "").unwrap();
    let me = Actor::Dashboard("op@x.y".into());
    let two = save_on(&mut db, pm(), 1, &format!("{PM}role = \"a\"\n"), &me, "role").unwrap();
    assert_eq!((two.version.meta.version, two.added), (2, true));
    assert_eq!(two.version.meta.saved_by, "dashboard:op@x.y");
    // An edit of v1 after v2 was saved, even one equal to v2.
    for text in [format!("{PM}role = \"b\"\n"), two.version.text.clone()] {
        let e = save_on(&mut db, pm(), 1, &text, &me, "").unwrap_err();
        assert!(matches!(e, DefError::Stale { base: 1, latest: 2, .. }), "{e}");
        assert_eq!(e.code(), "conflict");
        assert_eq!(e.to_string(), "pm was saved as v2 since v1, the version you edited");
        assert!(e.hint().unwrap().contains("changes from v1 to v2"));
    }
    assert_eq!(rows(&db), 2);
    let typo = format!("{PM}[tools]\nenabeld = [\"read\"]\n");
    assert_eq!(fields(&save_on(&mut db, pm(), 2, &typo, &me, "").unwrap_err()), ["tools.enabeld"]);
    assert!(!save_on(&mut db, pm(), 2, &two.version.text, &me, "").unwrap().added);
    let ops = AgentName::parse("ops").unwrap();
    assert_eq!(save_on(&mut db, &ops, 1, PM, &me, "").unwrap_err().code(), "not_found");
    assert_eq!(actors(&db), ["operator", "dashboard:op@x.y"]);
}

#[test]
fn a_revert_by_the_dashboard_is_saved_by_revert_with_the_dashboard_as_actor() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = db(dir.path());
    add(&mut db, pm(), PM, "operator", "").unwrap();
    save(&mut db, pm(), &format!("{PM}role = \"a\"\n"), "operator", "").unwrap();
    let me = Actor::Dashboard("op@x.y".into());
    let three = revert_by(&mut db, pm(), 1, &me, "back").unwrap();
    assert_eq!((three.version.meta.version, three.version.meta.saved_by.as_str()), (3, REVERT));
    assert_eq!(three.version.text, stamp(PM, 3));
    assert_eq!(actors(&db), ["operator", "operator", "dashboard:op@x.y"]);
}

#[test]
fn validate_runs_the_save_checks_and_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = db(dir.path());
    add(&mut db, pm(), PM, "operator", "").unwrap();
    let before = db.events(Seq(0), 100).unwrap().len();
    assert_eq!(validate(db.db(), pm(), &format!("{PM}role = \"a\"\n")).unwrap(), Some(2));
    assert_eq!(validate(db.db(), pm(), PM).unwrap(), None);
    let typo = format!("{PM}[tools]\nenabeld = [\"read\"]\n");
    assert_eq!(fields(&validate(db.db(), pm(), &typo).unwrap_err()), ["tools.enabeld"]);
    let hidden = "name = \"pm\"\nidentity = \"i\"\nmodel = \"m\"\n\
                  provider = { upstream = \"x\" }\n\"version\" = 3\n";
    assert_eq!(validate(db.db(), pm(), hidden).unwrap_err().code(), "invalid");
    let ops = AgentName::parse("ops").unwrap();
    assert_eq!(validate(db.db(), &ops, PM).unwrap_err().code(), "not_found");
    assert_eq!((rows(&db), db.events(Seq(0), 100).unwrap().len()), (1, before));
}

#[test]
fn newer_gives_the_latest_only_when_it_is_past_after() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = db(dir.path());
    add(&mut db, pm(), PM, "operator", "").unwrap();
    save(&mut db, pm(), &format!("{PM}role = \"r\"\n"), "operator", "").unwrap();
    assert_eq!(newer(db.db(), pm(), 0).unwrap().unwrap().meta.version, 2);
    assert_eq!(newer(db.db(), pm(), 1).unwrap().unwrap().meta.version, 2);
    assert_eq!(newer(db.db(), pm(), 2).unwrap(), None);
    assert_eq!(newer(db.db(), pm(), 7).unwrap(), None);
    let ops = AgentName::parse("ops").unwrap();
    assert_eq!(newer(db.db(), &ops, 0).unwrap_err().code(), "not_found");
}

#[test]
fn the_diff_names_fields_and_lines() {
    let old = stamp(&format!("{PM}role = \"a\"\n"), 1);
    let new = stamp(&format!("{PM}role = \"b\"\nmax_tokens = 100\n"), 2);
    assert_eq!(changed_fields(&old, &new), ["max_tokens", "role"]);
    assert_eq!(changed_fields("not toml =", &new), Vec::<String>::new());
    let diff = line_diff(&old, &new);
    assert!(diff.contains("- version = 1\n+ version = 2\n"), "{diff}");
    assert!(diff.contains("- role = \"a\"\n+ role = \"b\"\n+ max_tokens = 100\n"), "{diff}");
    assert_eq!(line_diff(&old, &old), "");
    let long_a = (0..20).fold(String::new(), |s, i| s + &format!("l{i}\n"));
    let long_b = long_a.replace("l1\n", "x\n").replace("l18\n", "y\n");
    let diff = line_diff(&long_a, &long_b);
    assert_eq!(diff.matches("@@").count(), 1, "{diff}");
    assert!(!diff.contains("l10"), "{diff}");
}

#[test]
fn an_agent_on_an_older_binary_gets_a_warning() {
    assert_eq!(semver("agentd 0.1.0 (a1b2c3d4e5f6)"), Some((0, 1, 0, true)));
    assert_eq!(semver("fleetd 1.12.3-rc.1+b5"), Some((1, 12, 3, false)));
    assert!(older_binary("pm", "agentd 0.2.0-rc.1", "fleetd 0.2.0").is_some());
    assert_eq!(older_binary("pm", "agentd 0.2.0-rc.2", "fleetd 0.2.0-rc.1"), None);
    assert_eq!(semver("agentd unknown"), None);
    assert_eq!(semver("agentd 1.2"), None);
    let warn = older_binary("pm", "agentd 0.1.9 (abc)", "fleetd 0.2.0").unwrap();
    assert!(warn.starts_with("pm runs agentd 0.1.9 (abc), older than fleetd 0.2.0"), "{warn}");
    assert!(warn.contains("daffy-deploy"), "{warn}");
    for running in ["agentd 0.2.0 (abc)", "agentd 0.10.0 (abc)", "agentd ? (abc)"] {
        assert_eq!(older_binary("pm", running, "fleetd 0.2.0"), None, "{running}");
    }
}

//! `daffy-pm`'s live tests: its definition against the repo's file, a DM
//! that gets a `## Work` row and a report in its turn, and 7 nights of its
//! own nightly check.

use serde_json::{Value, json};

use super::super::nightly::{self, Night};
use super::super::pm;
use super::super::{Status, parse, run, selected};
use super::{Fake, Output, ctx, env, ok, opts};

const STAMPED: &str = "name = \"daffy-pm\"\nversion = 4\nrole = \"pm\"\nidentity = \"\"\"\nversion = 9 is a line of the identity\n\"\"\"\noperator.address = \"chat:dm/daffy-pm\"\n\n[limits]\ndaily_cost = \"20\"\n";
const FILE: &str = "name = \"daffy-pm\"\nrole = \"pm\"\nidentity = \"\"\"\nversion = 9 is a line of the identity\n\"\"\"\noperator.address = \"chat:dm/daffy-pm\"\n\n[limits]\ndaily_cost = \"20\"\n";

#[test]
fn unversioned_drops_only_the_top_level_version_line() {
    assert_eq!(pm::unversioned(STAMPED), FILE);
    assert_eq!(pm::unversioned(FILE), FILE);
    assert_eq!(pm::difference(&pm::unversioned(STAMPED), FILE), None);
    let changed = FILE.replace("role = \"pm\"", "role = \"boss\"");
    assert_eq!(
        pm::difference(FILE, &changed),
        Some((2, "role = \"pm\"".into(), "role = \"boss\"".into()))
    );
    assert_eq!(pm::difference("a\n", "a\nb\n"), Some((2, "(end)".into(), "b".into())));
}

#[test]
fn operator_address_reads_a_dotted_key_or_a_table() {
    assert_eq!(pm::operator_address(FILE).as_deref(), Some("chat:dm/daffy-pm"));
    let table = "name = \"x\"\n[operator]\naddress = \"chat:dm/x\"\n";
    assert_eq!(pm::operator_address(table).as_deref(), Some("chat:dm/x"));
    let hidden = "identity = '''\noperator.address = \"cli\"\n'''\n";
    assert_eq!(pm::operator_address(hidden), None);
    assert_eq!(pm::operator_address("operator.address = \"\"\n"), None);
}

const STATE: &str = "# daffy-pm\n\n## Work\n| id | what | from | status | updated | link |\n|----|------|------|--------|---------|------|\n| w1 | notes | operator | open | 2026-11-02 | |\n\n## Notes\n| w9 | not a work row |\n";

#[test]
fn work_ids_reads_the_work_table_only() {
    let ids: Vec<String> = pm::work_ids(STATE).into_iter().collect();
    assert_eq!(ids, ["w1"]);
    let more = STATE.replace(
        "\n\n## Notes",
        "\n| w2 | sign-off | operator | open | 2026-11-03 | |\n\n## Notes",
    );
    assert_eq!(pm::work_ids(&more).len(), 2);
}

fn ev(seq: u64, kind: &str, step: Option<u64>, payload: Value) -> Value {
    let mut e = json!({"seq": seq, "ts": 0, "kind": kind, "source": "agentd", "step_id": step});
    e["payload"] = payload;
    e
}

fn model(seq: u64, step: u64, tool_use: bool) -> Value {
    let block = if tool_use { json!({"type": "tool_use"}) } else { json!({"type": "text"}) };
    ev(
        seq,
        "step_completed",
        Some(step),
        json!({"outcome": "ok", "output": {"type": "model", "content": [block]}}),
    )
}

/// The turn of item `item`: delivered, a model step that calls `send` to
/// `to` (or no tool), then a model step that ends it.
fn turn(item: u64, to: Option<&str>) -> Vec<Value> {
    let s = item + 1;
    let mut out = vec![
        ev(s, "inbox_delivered", None, json!({"items": [item]})),
        ev(s + 1, "step_started", Some(s + 1), json!({"kind": {"type": "model"}})),
        model(s + 2, s + 1, to.is_some()),
    ];
    if let Some(to) = to {
        out.extend([
            ev(s + 3, "step_started", Some(s + 3), json!({"kind": {"type": "tool", "name": "send"}, "input": {"to": to, "text": "w2 added"}})),
            ev(s + 4, "step_completed", Some(s + 3), json!({"outcome": "ok", "output": {"type": "tool"}})),
            ev(s + 5, "step_started", Some(s + 5), json!({"kind": {"type": "model"}})),
            model(s + 6, s + 5, false),
        ]);
    }
    out
}

fn events(v: Vec<Value>) -> Vec<parse::Event> {
    parse::events(&json!({ "events": Value::Array(v) }))
}

fn log(v: Vec<Value>) -> Output {
    env(json!({ "events": Value::Array(v) }))
}

fn state(seq: u64, hash: &str, text: Option<&str>) -> Value {
    ev(seq, "state_changed", None, json!({"hash": hash, "text": text, "cause": "step"}))
}

/// An item from the agent's web-chat DM, from the operator (`operator`) or
/// another sender.
fn dm(seq: u64, sender_kind: &str) -> Value {
    ev(
        seq,
        "inbox_received",
        None,
        json!({"source": "chat:dm/pm", "body": "track: notes",
               "meta": {"sender_kind": sender_kind, "sender": sender_kind, "addressed": "dm"}}),
    )
}

fn more() -> String {
    STATE
        .replace("\n\n## Notes", "\n| w2 | sign-off | operator | open | 2026-11-03 | |\n\n## Notes")
}

#[test]
fn assigned_wants_a_new_row_and_a_report_in_the_items_turn() {
    let more = more();
    let seen =
        events(vec![state(3, "h1", Some(STATE)), dm(10, "operator"), state(15, "h2", Some(&more))]);
    let steps = events(turn(10, Some("operator")));
    let got = pm::assigned(&seen, &steps, 10, OPERATOR).unwrap();
    assert_eq!(got, "w2 added to ## Work and an ok send to operator in one turn (seqs 11-17)");
    // A row added after the turn ended is not in it.
    let late = events(vec![state(3, "h1", Some(STATE)), state(40, "h2", Some(&more))]);
    assert!(
        pm::assigned(&late, &steps, 10, OPERATOR).unwrap_err().starts_with("no ## Work row added")
    );
    let mute = events(turn(10, None));
    assert_eq!(
        pm::assigned(&seen, &mute, 10, OPERATOR).unwrap_err(),
        "no ## Work row added in its turn (seqs 11-13)"
    );
    let quiet = events(vec![state(3, "h1", Some(STATE)), state(12, "h2", Some(&more))]);
    assert_eq!(
        pm::assigned(&quiet, &mute, 10, OPERATOR).unwrap_err(),
        "no send to operator in its turn"
    );
    assert!(pm::assigned(&seen, &steps, 99, OPERATOR).unwrap_err().contains("not seen it"));
    // A version that returns to an earlier hash has no text of its own.
    let back = events(vec![
        state(3, "h1", Some(STATE)),
        state(5, "h2", Some(&more)),
        state(7, "h1", None),
    ]);
    assert_eq!(pm::work_ids(&pm::state_before(&back, 8)).len(), 1);
}

const OPERATOR: &[&str] = &["operator"];
const DEF: &str = "name = \"daffy-pm\"\noperator.address = \"chat:dm/pm\"\n";

#[test]
fn a_report_reaches_operator_by_name_address_or_the_items_own_dm() {
    let more = more();
    let seen = events(vec![
        state(3, "h1", Some(STATE)),
        dm(10, "operator"),
        state(15, "h2", Some(&more)),
    ]);
    let to = pm::operator_addresses(DEF, &seen[1]);
    assert_eq!(to, ["operator", "chat:dm/pm"]);
    let to: Vec<&str> = to.iter().map(String::as_str).collect();
    for sent in ["operator", "chat:dm/pm"] {
        assert!(pm::assigned(&seen, &events(turn(10, Some(sent))), 10, &to).is_ok(), "{sent}");
    }
    // A room, a thread or another conversation is not the operator.
    for sent in ["chat:daffy", "chat:daffy/1.2", "chat:dm/other"] {
        let f = pm::assigned(&seen, &events(turn(10, Some(sent))), 10, &to).unwrap_err();
        assert_eq!(f, "no send to operator in its turn", "{sent}");
    }
    // Only the operator's own DM item lends its source.
    let other = events(vec![dm(10, "agent")]);
    assert_eq!(pm::operator_addresses(DEF, &other[0]), ["operator", "chat:dm/pm"]);
    let mut room = dm(10, "operator");
    room["payload"]["source"] = json!("chat:daffy/1.2");
    assert_eq!(pm::operator_addresses(DEF, &events(vec![room])[0]).len(), 2);
    let mut ambient = dm(10, "operator");
    ambient["payload"]["source"] = json!("chat:dm/other");
    ambient["payload"]["meta"]["addressed"] = json!("ambient");
    assert_eq!(pm::operator_addresses(DEF, &events(vec![ambient])[0]).len(), 2);
}

fn pm_def() -> Output {
    env(json!({"version": 4, "sha256": "sha256:aa", "text": STAMPED}))
}

#[test]
fn assign_checks_the_operators_dm_items_latest_first() {
    let more = more();
    let fake = Fake::default()
        .on("fleet", "def show pm", &[pm_def()])
        .on(
            "pm",
            "--kinds inbox_received,state_changed",
            &[log(vec![
                state(3, "h1", Some(STATE)),
                dm(8, "agent"),
                dm(10, "operator"),
                state(15, "h2", Some(&more)),
                dm(30, "operator"),
            ])],
        )
        .on("pm", "--since 9 --kinds inbox_delivered", &[log(turn(10, Some("operator")))])
        .on("pm", "true", &[ok("")]);
    let o = opts();
    let got = pm::assign(&ctx(&fake, &o)).unwrap();
    assert_eq!(
        got,
        "pm: item 10 from the operator's DM (chat:dm/pm): w2 added to ## Work and an ok send to operator in one turn (seqs 11-17)"
    );
    // A reply in the operator's DM, where it asked, reports to operator.
    let in_dm = Fake::default()
        .on("fleet", "def show pm", &[pm_def()])
        .on(
            "pm",
            "--kinds inbox_received,state_changed",
            &[log(vec![
                state(3, "h1", Some(STATE)),
                dm(10, "operator"),
                state(15, "h2", Some(&more)),
            ])],
        )
        .on("pm", "--kinds inbox_delivered", &[log(turn(10, Some("chat:dm/pm")))])
        .on("pm", "true", &[ok("")]);
    assert!(pm::assign(&ctx(&in_dm, &o)).unwrap().starts_with("pm: item 10 "));
    let none = Fake::default()
        .on("fleet", "def show pm", &[pm_def()])
        .on("pm", "--kinds inbox_received", &[log(vec![dm(8, "agent")])])
        .on("pm", "true", &[ok("")]);
    let f = pm::assign(&ctx(&none, &o)).unwrap_err();
    assert_eq!(f.detail, "pm has no item from the operator's DM");
    let fail = Fake::default()
        .on("fleet", "def show pm", &[pm_def()])
        .on("pm", "--kinds inbox_received", &[log(vec![dm(10, "operator")])])
        .on("pm", "--kinds inbox_delivered", &[log(turn(10, None))])
        .on("pm", "true", &[ok("")]);
    let f = pm::assign(&ctx(&fail, &o)).unwrap_err();
    assert!(f.detail.contains("item 10: no ## Work row added"), "{}", f.detail);
}

fn up_fake(file: Output) -> Fake {
    Fake::default()
        .on("pm", "is-active agentd", &[ok("active\n")])
        .on("pm", "agentd --version", &[ok("agentd 0.1.0 (abcdefabcdef)\n")])
        .on("pm", "daffy --json status", &[env(json!({"agent": "pm"}))])
        .on("fleet", "def show pm", &[pm_def()])
        .on("local", "git cat-file -e 'abcdefabcdef^{commit}'", &[ok("")])
        .on("local", "git show abcdefabcdef:agents/pm.toml", &[file])
        .on("pm", "true", &[ok("")])
}

#[test]
fn pm_up_compares_fleetds_text_with_the_file_at_the_deployed_commit() {
    let o = opts();
    let fake = up_fake(ok(FILE));
    assert_eq!(
        pm::up(&ctx(&fake, &o)).unwrap(),
        "pm runs agentd abcdefabcdef; fleetd's v4 equals agents/pm.toml at abcdefabcdef but for version"
    );
    let fake = up_fake(ok(&FILE.replace("\"20\"", "\"50\"")));
    let f = pm::up(&ctx(&fake, &o)).unwrap_err();
    assert_eq!(
        f.detail,
        "fleetd's v4 of pm differs from agents/pm.toml at abcdefabcdef at line 9: fleetd 'daily_cost = \"20\"', repo 'daily_cost = \"50\"'"
    );
    assert!(f.hint.unwrap().contains("daffy def push pm"));
    let gone = Output {
        code: Some(128),
        stdout: String::new(),
        stderr: "fatal: path 'agents/pm.toml' does not exist in 'abcdefabcdef'\n".into(),
    };
    let f = pm::up(&ctx(&up_fake(gone), &o)).unwrap_err();
    assert!(
        f.detail.starts_with("agents/pm.toml is not in abcdefabcdef: fatal: path"),
        "{}",
        f.detail
    );
    assert!(f.hint.unwrap().contains("(D6)"));
    let unknown = Fake::default().on(
        "local",
        "git cat-file",
        &[Output { code: Some(1), ..Output::default() }],
    );
    let unknown = up_fake_with(unknown);
    let f = pm::up(&ctx(&unknown, &o)).unwrap_err();
    assert_eq!(f.detail, "this checkout has no commit abcdefabcdef, which pm runs");
}

fn up_fake_with(first: Fake) -> Fake {
    first
        .on("pm", "is-active agentd", &[ok("active\n")])
        .on("pm", "agentd --version", &[ok("agentd 0.1.0 (abcdefabcdef)\n")])
        .on("pm", "daffy --json status", &[env(json!({"agent": "pm"}))])
        .on("fleet", "def show pm", &[pm_def()])
        .on("pm", "true", &[ok("")])
}

#[test]
fn the_pm_tests_skip_until_daffy_pm_answers_ssh() {
    let down = Output {
        code: Some(255),
        stdout: String::new(),
        stderr: "ssh: Could not resolve hostname\n".into(),
    };
    let fake = Fake::default().on("fleet", "true", &[ok("")]).on("pm", "", &[down]);
    let mut o = opts();
    o.write = true;
    o.only =
        ["pm-up", "pm-assign", "pm-nightly", "pm-quiz-plant", "pm-quiz"].map(String::from).to_vec();
    let c = ctx(&fake, &o);
    let tests = selected(&o);
    // Preflight does not ask for daffy-pm.
    super::super::preflight(&c, &tests).unwrap();
    assert!(fake.calls.borrow().iter().all(|(host, _)| host == "fleet.exe.xyz"));
    let out = run(&c, &tests, &std::time::Instant::now);
    assert!(out.iter().all(|o| o.status == Status::Skip), "{out:?}");
    assert_eq!(out[0].detail, "cannot reach pm.exe.xyz over ssh: ssh: Could not resolve hostname");
    assert!(out[0].hint.as_deref().unwrap().contains("--pm"));
    let refused =
        Fake::default().on("pm", "true", &[Output { code: Some(1), ..Output::default() }]);
    let f = pm::reach(&ctx(&refused, &o)).unwrap_err();
    assert!(f.skip && f.detail.starts_with("pm: `true` exited Some(1)"), "{f:?}");
}

const DAY: i64 = 86_400_000;
const T0: i64 = 1_800_000_000_000;

/// A `timer` item of timer 5 at `seq`, due `night` days after T0, `late` ms late.
fn item(seq: u64, night: i64, late: i64) -> Value {
    let fire_at = T0 + night * DAY;
    json!({"seq": seq, "ts": fire_at + late, "kind": "inbox_received", "source": "agentd",
           "payload": {"source": "timer", "body": "nightly check", "meta": {"timer": 5, "fire_at": fire_at}}})
}

fn timer_set(seq: u64, step: Option<u64>, source: &str, repeat: &str) -> Value {
    json!({"seq": seq, "ts": T0, "kind": "timer_set", "source": source, "step_id": step,
           "payload": {"fire_at": T0, "repeat": repeat, "reason": "nightly check"}})
}

/// `n` nights of timer 5, set by step 4, each 2 min late and reported.
fn nightly_log(n: i64) -> (Vec<Value>, Vec<Value>) {
    let mut timers = vec![timer_set(5, Some(4), "agentd", "1d")];
    let mut steps = vec![ev(
        4,
        "step_started",
        Some(4),
        json!({"kind": {"type": "tool", "name": "set_timer"}}),
    )];
    for night in 0..n {
        let seq = 100 + 100 * u64::try_from(night).unwrap();
        timers.push(item(seq, night, 120_000));
        steps.extend(turn(seq, Some("operator")));
    }
    (timers, steps)
}

fn nightly_fake(timers: Vec<Value>, steps: Vec<Value>, now: i64) -> Fake {
    Fake::default()
        .on("pm", "date +%s", &[ok(&format!("{}\n", now / 1000))])
        .on("pm", "--kinds inbox_received,timer_set", &[log(timers)])
        .on("pm", "--kinds inbox_delivered", &[log(steps)])
        .on("pm", "true", &[ok("")])
}

#[test]
fn pm_nightly_passes_on_seven_nights_of_its_own_timer() {
    let o = opts();
    let (timers, steps) = nightly_log(7);
    let fake = nightly_fake(timers, steps, T0 + 7 * DAY);
    assert_eq!(
        nightly::nightly(&ctx(&fake, &o)).unwrap(),
        "pm: timer 5 (set_timer step 4, repeat 1d, reason 'nightly check'): 7 nights in a row, items 100-700, each at most 2 min late with an ok send to operator; no operator timer event"
    );
}

#[test]
fn pm_nightly_skips_a_streak_still_growing_and_fails_a_dead_one() {
    let o = opts();
    let (timers, steps) = nightly_log(3);
    let f = nightly::nightly(&ctx(
        &nightly_fake(timers.clone(), steps.clone(), T0 + 2 * DAY + 3_600_000),
        &o,
    ))
    .unwrap_err();
    assert!(f.skip, "{f:?}");
    assert!(f.detail.starts_with("pm: night 3 of 7 in a row (timer 5"), "{}", f.detail);
    let f = nightly::nightly(&ctx(&nightly_fake(timers, steps, T0 + 4 * DAY), &o)).unwrap_err();
    assert!(!f.skip);
    assert_eq!(f.detail, "pm: the last run is 3 night(s), not 7");
}

#[test]
fn pm_nightly_fails_an_operator_timer_or_a_timer_it_did_not_set() {
    let o = opts();
    let (mut timers, steps) = nightly_log(7);
    timers.push(json!({"seq": 150, "ts": T0, "kind": "timer_cancelled", "source": "operator", "payload": {"timer": 9, "reason": "x"}}));
    let f = nightly::nightly(&ctx(&nightly_fake(timers, steps, T0 + 7 * DAY), &o)).unwrap_err();
    assert_eq!(f.detail, "pm: the operator changed its timers: timer_cancelled 150 by operator");
    let (mut timers, steps) = nightly_log(7);
    timers[0] = timer_set(5, None, "agentd", "1d");
    let f = nightly::nightly(&ctx(&nightly_fake(timers, steps, T0 + 7 * DAY), &o)).unwrap_err();
    assert_eq!(f.detail, "pm: timer 5's timer_set belongs to no step of the agent");
    let (mut timers, steps) = nightly_log(7);
    timers[0] = timer_set(5, Some(4), "agentd", "12h");
    let f = nightly::nightly(&ctx(&nightly_fake(timers, steps, T0 + 7 * DAY), &o)).unwrap_err();
    assert_eq!(f.detail, "pm: timer 5 repeats 12h, not 1d");
    let none = nightly_fake(vec![timer_set(5, Some(4), "agentd", "1d")], vec![], T0);
    assert_eq!(nightly::nightly(&ctx(&none, &o)).unwrap_err().detail, "pm has no timer item");
}

fn night(seq: u64, timer: u64, day: i64, late: i64, sent: bool) -> Night {
    Night { seq, timer, fire_at: T0 + day * DAY, late, sent }
}

#[test]
fn runs_break_on_a_late_unreported_or_skipped_night() {
    let nights = [
        night(1, 5, 0, 0, true),
        night(2, 5, 1, nightly::LATE_MS + 60_000, true),
        night(3, 5, 2, 0, true),
        night(4, 5, 3, 0, false),
        night(5, 5, 4, 0, true),
        night(6, 5, 6, 0, true),
        night(7, 8, 7, 0, true),
        night(8, 8, 8, 0, true),
    ];
    let (runs, broke) = nightly::runs(&nights);
    let seqs: Vec<Vec<u64>> = runs.iter().map(|r| r.iter().map(|n| n.seq).collect()).collect();
    assert_eq!(seqs, [vec![1], vec![3], vec![5], vec![6], vec![7, 8]]);
    assert_eq!(
        broke.as_deref(),
        Some("item 7 (timer 8) fired 1440 min after item 6 (timer 5), not on the next night")
    );
    let (_, broke) = nightly::runs(&nights[..2]);
    assert_eq!(broke.as_deref(), Some("item 2 came 16 min late"));
    let (_, broke) = nightly::runs(&nights[..4]);
    assert_eq!(broke.as_deref(), Some("item 4 has no ok send to operator in its turn"));
    // A DST change makes a 23 or 25 h night.
    let dst = [
        night(1, 5, 0, 0, true),
        Night { fire_at: T0 + DAY + 3_600_000, ..night(2, 5, 0, 0, true) },
    ];
    assert_eq!(nightly::runs(&dst).0.len(), 1);
}

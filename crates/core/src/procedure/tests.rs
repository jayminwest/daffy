//! `procedure::parse` on fixtures and on headers that are not literals.
//! No JS runtime is linked into these tests: nothing here can run a script.

use std::time::Duration;

use super::*;
use crate::fleet::AgentName;

const NIGHTLY: &str = include_str!("testdata/nightly-review.js");
const EVERY: &str = include_str!("testdata/every-field.js");

/// A file whose meta is `body`, with a script after it.
fn file(body: &str) -> String {
    format!("export const meta = {body};\nexport default async function (input) {{ return 1; }}\n")
}

fn errors(text: &str) -> Vec<MetaError> {
    parse(text).expect_err("parses")
}

fn one(text: &str) -> String {
    let e = errors(text);
    assert_eq!(e.len(), 1, "{e:?}");
    e[0].to_string()
}

fn agent(n: &str) -> AgentName {
    AgentName::parse(n).unwrap()
}

#[test]
fn the_spec_example_parses_with_its_defaults() {
    let p = parse(NIGHTLY).unwrap();
    let m = &p.meta;
    assert_eq!(m.name, "nightly-review");
    assert_eq!(
        m.trigger.schedule,
        vec![Schedule {
            cron: "0 3 * * *".into(),
            tz: "America/Los_Angeles".into(),
            catch_up: false,
        }]
    );
    assert_eq!(m.limits.timeout, Duration::from_secs(3600));
    assert!((m.limits.cost - 2.0).abs() < f64::EPSILON);
    assert_eq!((m.limits.parallel, m.limits.max_calls, m.limits.max_passes), (4, 200, 3));
    assert_eq!(m.vm.size, "default");
    assert_eq!(m.notify.succeeded, vec![Target::Agent(agent("daffy-pm"))]);
    assert_eq!(m.notify.cancelled, vec![]);
    assert!(NIGHTLY[p.script..].trim_start().starts_with("export default async function"));
}

#[test]
fn every_literal_form_and_every_field() {
    let p = parse(EVERY).unwrap();
    let m = &p.meta;
    assert_eq!(m.name, "ci-failure");
    assert_eq!(m.description, "Diagnose a CI failure \u{2014} one line.");
    assert!(m.trigger.url);
    assert_eq!(m.trigger.agents, vec![agent("pm"), agent("lead-2")]);
    assert!(m.trigger.schedule[0].catch_up);
    assert_eq!(m.trigger.fleet[0].code.as_deref(), Some("agent_down"));
    assert_eq!(m.trigger.fleet[1].procedure.as_deref(), Some("nightly-review"));
    assert_eq!(m.trigger.slack[0].pattern.as_deref(), Some("deploy (failed|broke)"));
    assert_eq!(m.limits.timeout, Duration::from_mins(90));
    assert_eq!((m.limits.parallel, m.limits.queue_max, m.limits.concurrency), (16, 0, 2));
    assert_eq!(m.on_lost, OnLost::Restart);
    assert_eq!(m.notify.failed, vec![Target::Operator, Target::Agent(agent("pm"))]);
    // No semicolon: the script starts just past the literal's close.
    assert!(EVERY[p.script..].starts_with(" // no semicolon"));
    assert_eq!(p.pos("vm.size").line, 19);
}

#[test]
fn a_minimal_meta_gets_every_default() {
    let m = parse(&file("{ name: \"a\" }")).unwrap().meta;
    assert_eq!(m.description, "");
    assert_eq!(m.trigger, Trigger::default());
    assert_eq!(m.limits, Limits::default());
    assert_eq!(m.on_lost, OnLost::Resume);
    assert_eq!(
        m.notify,
        Notify { succeeded: vec![], failed: vec![Target::Operator], cancelled: vec![] }
    );
}

#[test]
fn the_meta_json_reads_back_equal() {
    let m = parse(EVERY).unwrap().meta;
    let json = serde_json::to_string(&m).unwrap();
    assert!(json.contains("\"timeout\":\"1h30m\""), "{json}");
    assert!(json.contains("\"match\":\"deploy"), "{json}");
    assert_eq!(serde_json::from_str::<Meta>(&json).unwrap(), m);
}

#[test]
fn an_expression_is_refused_with_its_line_and_column_and_nothing_runs() {
    let cases = [
        (
            "{\n  name: N,\n}",
            "meta: 2:9: an identifier is not a value. meta must be a literal: no expressions, variables or template strings.",
        ),
        ("{ name: \u{60}a\u{60} }", "meta: 1:29: a template string is not a value."),
        ("{ name: f() }", "meta: 1:29: an identifier is not a value."),
        ("{ name: \"a\", limits: { parallel: 1 + 1 } }", "meta: 1:56: an operator is not allowed."),
        ("{ name: \"a\" + \"b\" }", "meta: 1:33: an operator is not allowed."),
        ("{ name: \"a\", x: undefined }", "meta: 1:37: an identifier is not a value."),
        ("{ name: \"a\", ...base }", "meta: 1:34: a spread is not allowed."),
        ("{ [k]: 1 }", "meta: 1:23: a computed key is not allowed."),
        ("{ name: () => 1 }", "meta: 1:29: an expression in parentheses is not a value."),
        ("{ name: function () {} }", "meta: 1:29: a function is not a value."),
        ("{ name }", "meta: 1:23: a shorthand property is not a value."),
        ("{ name: \"a\" }.x", "meta: 1:34: a member access is not a value."),
        ("{ name: \"a\", x: -y }", "meta: 1:37: an operator is not allowed."),
    ];
    for (body, want) in cases {
        let got = one(&file(body));
        assert!(got.starts_with(want.trim_end_matches('.')), "{body}\n got: {got}\nwant: {want}");
        assert!(got.contains("meta must be a literal"), "{got}");
    }
}

#[test]
fn other_bad_literals_name_the_place() {
    let cases = [
        ("{ name: \"a\", name: \"b\" }", "meta: 1:34: the key \"name\" is given twice."),
        ("{ name: \"a\nb\" }", "meta: 1:29: the string is not closed on its line."),
        ("{ name: \"a\\x41\" }", "meta: 1:31: \\x is not a JSON escape"),
        ("{ n: 01 }", "meta: 1:26: a number is in JSON form"),
        ("{ n: .5 }", "meta: 1:26: a number is in JSON form"),
        ("{ n: 0x10 }", "meta: 1:26: a number is in JSON form"),
        ("{ n: 1, , }", "meta: 1:29: expected a key"),
        ("[1,,2]", "meta: 1:24: an empty array element is not allowed."),
        ("{ name: \"a\" /* open", "meta: 1:33: a /* comment is not closed."),
        ("{ name: \"a\"", "meta: 1:32: meta ends before its }."),
    ];
    for (body, want) in cases {
        let text = format!("export const meta = {body}");
        let got = one(&text);
        assert!(got.starts_with(want.trim_end_matches('.')), "{body}\n got: {got}\nwant: {want}");
    }
}

#[test]
fn the_header_must_come_first() {
    for text in [
        "",
        "// only a comment\n",
        "const x = 1;\nexport const meta = { name: \"a\" };",
        "export let meta = { name: \"a\" };",
        "export const meta == { name: \"a\" };",
        "export default function () {}",
    ] {
        let got = one(text);
        assert!(got.contains("a procedure starts with \u{60}export const meta"), "{text:?}: {got}");
    }
    assert!(one("\n\nconst x = 1;").starts_with("meta: 3:1:"));
}

#[test]
fn an_unknown_key_names_the_close_field_and_the_valid_keys() {
    let got = one(&file("{ name: \"a\", limits: { paralel: 2 } }"));
    assert_eq!(
        got,
        "meta.limits.paralel: 1:44: is not a key of meta; did you mean limits.parallel? Valid: \
         timeout, cost, parallel, max_calls, concurrency, queue_max, max_passes."
    );
    let got = one(&file("{ name: \"a\", timeout: \"1h\" }"));
    assert!(got.contains("did you mean limits.timeout?"), "{got}");
    let got = one(&file(
        "{ name: \"a\", trigger: { schedule: [{ cron: \"* * * * *\", tzz: \"UTC\" }] } }",
    ));
    assert!(got.starts_with("meta.trigger.schedule[0].tzz:"), "{got}");
    assert!(got.contains("did you mean trigger.schedule[0].tz?"), "{got}");
}

#[test]
fn every_bad_field_is_one_error() {
    let body = "{
      name: \"Bad Name\",
      description: \"two\\nlines\",
      trigger: {
        schedule: [{ cron: \"0 25 * * *\", tz: \"Mars/Olympus\" }, { tz: \"UTC\" }],
        agents: [\"PM\"],
        url: \"yes\",
        fleet: [{ kind: \"agent_exploded\" }],
        slack: [{ agent: \"pm\", channel: \"general\" }],
      },
      limits: { timeout: \"soon\", cost: 0, parallel: 17, max_calls: 0, concurrency: 1.5, queue_max: 101, max_passes: -1 },
      vm: { size: \"\" },
      on_lost: \"retry\",
      notify: { failed: [\"ops\"], lost: [] },
    }";
    let fields: Vec<String> = errors(&file(body)).into_iter().map(|e| e.field).collect();
    assert_eq!(
        fields,
        [
            "name",
            "description",
            "trigger.url",
            "trigger.agents[0]",
            "trigger.schedule[0].cron",
            "trigger.schedule[0].tz",
            "trigger.schedule[1].cron",
            "trigger.fleet[0].kind",
            "trigger.slack[0].channel",
            "limits.timeout",
            "limits.cost",
            "limits.parallel",
            "limits.max_calls",
            "limits.concurrency",
            "limits.queue_max",
            "limits.max_passes",
            "vm.size",
            "on_lost",
            "notify.lost",
            "notify.failed[0]",
        ]
    );
}

#[test]
fn name_is_required_and_a_fleet_trigger_on_its_own_run_ended_is_a_loop() {
    let got = one(&file("{ description: \"x\" }"));
    assert!(got.starts_with("meta.name: 1:21: is required."), "{got}");
    let got = one(&file(
        "{ name: \"a\", trigger: { fleet: [{ kind: \"run_ended\", procedure: \"a\" }] } }",
    ));
    assert!(
        got.starts_with(
            "meta.trigger.fleet[0].procedure: 1:85: names this procedure's own run_ended"
        ),
        "{got}"
    );
}

#[test]
fn a_procedure_error_points_at_its_field() {
    let p = parse(NIGHTLY).unwrap();
    let e = p.error("limits.timeout", "is over 30m", Some("at most 30m".into()));
    assert_eq!(e.to_string(), "meta.limits.timeout: 6:22: is over 30m. Valid: at most 30m.");
    assert_eq!(p.pos("vm.size"), literal::Pos { line: 1, col: 1 });
}

#[test]
fn deep_nesting_is_an_error_not_a_stack_overflow() {
    let body = format!("{{ name: \"a\", x: {}1{} }}", "[".repeat(100), "]".repeat(100));
    assert!(one(&file(&body)).contains("nests deeper than 64"));
}

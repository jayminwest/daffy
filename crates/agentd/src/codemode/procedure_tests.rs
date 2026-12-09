//! A procedure in the sandbox against a fake runner ([`Runner`]): the
//! calls it makes, steps, the run clock, order and the run's end.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use daffy_core::procedure::journal::CallKind;
use serde_json::{Value, json};

use super::super::protocol::{
    Done, FromChild, Log, ProcAnswer, ProcIn, ProcStart, Start, StepDone,
};
use super::super::{Wire, run};
use super::RUNTIME;

const STARTED: i64 = 1_793_000_000_000;

fn start(source: &str, input: Value) -> Start {
    Start {
        script: String::new(),
        plugin: None,
        procedure: Some(ProcStart { source: source.into(), input }),
        seed: 7,
        now_ms: STARTED,
        memory_max: 64 << 20,
        timeout_ms: 10_000,
    }
}

type Acts = Box<dyn FnMut(CallKind, &str, &Value) -> Act>;

/// What the runner does with a call: answer it, or run its step first.
#[derive(Clone)]
enum Act {
    Answer(&'static str, Value),
    Run,
}

/// The runner: each call gets `act`; a step that runs is answered with its
/// own end. Answers go out in order, or newest first with `reverse`.
struct Runner {
    sent: Rc<RefCell<Vec<FromChild>>>,
    act: Acts,
    queue: VecDeque<ProcIn>,
    reverse: bool,
    /// The clock each answer gives: 1000 ms past the start per answer.
    answered: i64,
}

impl Runner {
    fn new(act: impl FnMut(CallKind, &str, &Value) -> Act + 'static) -> Self {
        Self {
            sent: Rc::default(),
            act: Box::new(act),
            queue: VecDeque::new(),
            reverse: false,
            answered: 0,
        }
    }

    /// Steps run; agent and execute calls answer `<name>:<args>`.
    fn fresh() -> Self {
        Self::new(|kind, name, args| match kind {
            CallKind::Step => Act::Run,
            _ => Act::Answer("ok", json!(format!("{name}:{args}"))),
        })
    }

    fn answer(&mut self, n: u32, outcome: &str, value: Value) -> ProcIn {
        self.answered += 1;
        let ended_at = STARTED + 1000 * self.answered;
        ProcIn::Answer(ProcAnswer { n, outcome: outcome.into(), value, ended_at })
    }
}

impl Wire for Runner {
    fn send(&mut self, line: &FromChild) -> Result<(), String> {
        self.sent.borrow_mut().push(line.clone());
        match line {
            FromChild::Call(c) => {
                let kind = c.kind.ok_or("a call with no kind")?;
                let next = match (self.act)(kind, &c.tool, &c.args) {
                    Act::Run => ProcIn::RunStep(c.n),
                    Act::Answer(outcome, value) => self.answer(c.n, outcome, value),
                };
                if self.reverse { self.queue.push_front(next) } else { self.queue.push_back(next) }
            }
            FromChild::StepDone(StepDone { n, outcome, value }) => {
                let a = self.answer(*n, outcome, value.clone());
                self.queue.push_front(a);
            }
            _ => {}
        }
        Ok(())
    }

    fn receive(&mut self) -> Result<super::super::protocol::Answer, String> {
        Err("a codemode answer".into())
    }

    fn receive_proc(&mut self) -> Result<ProcIn, String> {
        self.queue.pop_front().ok_or_else(|| "no answer".into())
    }
}

/// Runs `source` against `runner`: its end and every line sent.
fn go(source: &str, runner: Runner) -> (Done, Vec<FromChild>) {
    let sent = Rc::clone(&runner.sent);
    let done = run(
        &start(source, json!({"trigger": {"kind": "manual"}, "args": {"x": 2}})),
        Box::new(runner),
    )
    .unwrap();
    let lines = sent.borrow().clone();
    (done, lines)
}

fn logs(lines: &[FromChild]) -> Vec<String> {
    lines
        .iter()
        .filter_map(|l| {
            if let FromChild::Log(Log { line, .. }) = l { Some(line.clone()) } else { None }
        })
        .collect()
}

fn calls(lines: &[FromChild]) -> Vec<(u32, CallKind, String)> {
    lines
        .iter()
        .filter_map(|l| {
            if let FromChild::Call(c) = l { Some((c.n, c.kind?, c.tool.clone())) } else { None }
        })
        .collect()
}

const THREE: &str = r#"export const meta = { name: "three" };
export default async function (input) {
  const a = await agent({ prompt: "review", label: "review" });
  const s = await step("double", () => input.args.x * 2);
  const e = await execute("github.get_me", { s });
  return { a, s, e };
}
"#;

#[test]
fn a_script_of_three_calls_runs_its_step_and_returns_its_result() {
    let (done, lines) = go(THREE, Runner::fresh());
    assert_eq!(
        calls(&lines),
        [
            (1, CallKind::Agent, "review".into()),
            (2, CallKind::Step, "double".into()),
            (3, CallKind::Execute, "github.get_me".into())
        ]
    );
    let Some(FromChild::Call(agent)) = lines.first() else { panic!("{lines:?}") };
    assert_eq!(agent.args, json!({"prompt": "review", "label": "review"}));
    assert!(lines.contains(&FromChild::StepDone(StepDone {
        n: 2,
        outcome: "ok".into(),
        value: json!(4)
    })));
    let a = json!(r#"review:{"label":"review","prompt":"review"}"#);
    assert_eq!(
        done,
        Done { value: Some(json!({"a": a, "s": 4, "e": "github.get_me:{\"s\":4}"})), error: None }
    );
    assert_eq!(lines.last(), Some(&FromChild::Done(done)));
}

#[test]
fn a_replay_answers_a_step_from_the_journal_and_runs_no_fn() {
    let runner = Runner::new(|kind, _, _| match kind {
        CallKind::Step => Act::Answer("ok", json!(40)),
        _ => Act::Answer("ok", json!(1)),
    });
    let source = THREE.replace("input.args.x * 2", "{ throw new Error('ran') }");
    let (done, lines) = go(&source, runner);
    assert!(!lines.iter().any(|l| matches!(l, FromChild::StepDone(_))), "{lines:?}");
    assert_eq!(done.value, Some(json!({"a": 1, "s": 40, "e": 1})));
}

const CLOCK: &str = r#"export const meta = { name: "clock" };
export default async function () {
  console.log(Date.now(), new Date().toISOString(), Math.random());
  await step("a", () => 1);
  console.log(Date.now(), Math.random(), Date());
  await execute("x.y", {});
  console.log(Date.now());
}
"#;

#[test]
fn the_clock_moves_only_with_answers_and_random_is_seeded() {
    let (done, lines) = go(CLOCK, Runner::fresh());
    assert_eq!(done.error, None);
    let out = logs(&lines);
    assert!(out[0].starts_with(&format!("{STARTED} 2026-")), "{out:?}");
    assert!(out[1].starts_with(&format!("{} ", STARTED + 1000)), "{out:?}");
    assert!(out[1].ends_with("GMT+0000"), "{out:?}");
    assert_eq!(out[2], (STARTED + 2000).to_string());
    let (_, again) = go(CLOCK, Runner::fresh());
    assert_eq!(logs(&again), out, "the same answers give the same values");
}

#[test]
fn answers_reach_the_script_in_call_order() {
    let source = r#"export const meta = { name: "all" };
export default async function () {
  const seen = [];
  await Promise.all([1, 2, 3].map((i) => agent({ prompt: "p" + i }).then((r) => seen.push(r))));
  return seen;
}
"#;
    let mut runner = Runner::new(|_, _, args| Act::Answer("ok", args["prompt"].clone()));
    runner.reverse = true;
    let (done, _) = go(source, runner);
    assert_eq!(done.value, Some(json!(["p1", "p2", "p3"])));
}

#[test]
fn a_call_inside_a_step_rejects_nested_call_and_is_not_made() {
    let source = r#"export const meta = { name: "nested" };
export default async function () {
  return await step("outer", async () => {
    try { await agent({ prompt: "no" }); } catch (e) { return e.name + " " + e.code; }
  });
}
"#;
    let (done, lines) = go(source, Runner::fresh());
    assert_eq!(done.value, Some(json!("ProcError nested_call")));
    assert_eq!(calls(&lines).len(), 1, "only the step: {lines:?}");
}

#[test]
fn a_step_that_throws_or_returns_no_json_is_an_error_the_script_can_catch() {
    let source = r#"export const meta = { name: "bad" };
export default async function () {
  const out = [];
  for (const fn of [() => { throw new Error("boom"); }, () => () => 1, () => new Promise(() => {})]) {
    try { await step("s", fn); } catch (e) { out.push(e.code + ": " + e.message.split(" at line")[0] + " n" + e.n); }
  }
  return out;
}
"#;
    let (done, _) = go(source, Runner::fresh());
    assert_eq!(
        done.value,
        Some(json!([
            "step_error: Error: boom n1",
            "bad_value: the step value is not JSON: return a value, not undefined or a function n2",
            "step_error: the step awaits a promise that nothing settles n3",
        ]))
    );
}

fn error(source: &str) -> String {
    go(source, Runner::fresh()).0.error.unwrap_or_default()
}

#[test]
fn a_bad_file_or_a_failing_script_ends_with_its_class() {
    let meta = "export const meta = { name: \"x\" };\n";
    let e = error(&format!("{meta}export default async function ( {{"));
    assert!(e.starts_with("script_invalid: SyntaxError"), "{e}");
    let e = error(&format!("{meta}export const other = 1;\n"));
    assert!(e.starts_with("script_invalid: the file has no default export"), "{e}");
    let e = error(&format!("{meta}import x from \"fs\";\nexport default async function () {{}}\n"));
    assert!(!e.is_empty(), "no modules: {e}");
    let e = error(&format!(
        "{meta}export default async function () {{\n  throw new Error(\"no\");\n}}\n"
    ));
    assert!(e.starts_with("script_error: Error: no at line 3"), "{e}");
    let e = error(&format!("{meta}export default async function () {{ return 1n; }}\n"));
    assert!(e.starts_with("bad_result: "), "{e}");
    let e = error(&format!(
        "{meta}export default async function () {{ await execute(\"a.b\", {{}}); }}\n"
    ));
    assert_eq!(e, "", "undefined is null: {e}");
    let mut failing =
        Runner::new(|_, _, _| Act::Answer("call_failed", json!("paused: turn_steps")));
    failing.reverse = false;
    let (done, _) = go(
        &format!(
            "{meta}export default async function () {{ return await agent({{ prompt: \"p\" }}); }}\n"
        ),
        failing,
    );
    assert!(done.error.unwrap().starts_with("script_error: ProcError: paused: turn_steps"));
}

#[test]
fn the_runtime_names_the_sandbox_it_runs_on() {
    assert!(RUNTIME.starts_with(super::super::RUNTIME), "{RUNTIME}");
}

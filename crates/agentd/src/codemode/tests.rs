//! The sandbox against a fake agentd ([`Fake`]), and the child's JSON lines
//! over in-memory pipes. The binary over real pipes is `tests/codemode.rs`.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::io::Cursor;
use std::rc::Rc;

use daffy_core::codemode::{CallOutcome, gateway};
use serde_json::{Value, json};

use super::protocol::{self, Answer, Call, Done, FromChild, Log, Start, Stream, ToChild};
use super::{RUNTIME, Wire, run, serve};

const NOW_MS: i64 = 1_793_000_000_123;

fn start(script: &str) -> Start {
    Start {
        script: script.into(),
        plugin: None,
        procedure: None,
        seed: 7,
        now_ms: NOW_MS,
        memory_max: 64 << 20,
        timeout_ms: 10_000,
    }
}

type Answers = Box<dyn FnMut(&Call) -> gateway::Answer>;

/// agentd: answers each call when it is sent; [`Fake::reverse`] hands
/// the newest answer out first.
struct Fake {
    sent: Rc<RefCell<Vec<FromChild>>>,
    answer: Answers,
    queue: Vec<Answer>,
    reverse: bool,
    /// Sends after this many lines fail.
    breaks_after: Option<usize>,
}

impl Fake {
    fn new(answer: impl FnMut(&Call) -> gateway::Answer + 'static) -> Self {
        Self {
            sent: Rc::default(),
            answer: Box::new(answer),
            queue: Vec::new(),
            reverse: false,
            breaks_after: None,
        }
    }

    /// Every call gets `ok` and `<tool>:<args>`.
    fn echo() -> Self {
        Self::new(|c| gateway::Answer::ok(json!(format!("{}:{}", c.tool, c.args))))
    }
}

impl Wire for Fake {
    fn send(&mut self, line: &FromChild) -> Result<(), String> {
        let mut sent = self.sent.borrow_mut();
        if self.breaks_after.is_some_and(|n| sent.len() >= n) {
            return Err("broken pipe".into());
        }
        sent.push(line.clone());
        if let FromChild::Call(call) = line {
            self.queue.push(Answer::new(call.n, (self.answer)(call)));
        }
        Ok(())
    }

    fn receive(&mut self) -> Result<Answer, String> {
        if self.queue.is_empty() {
            return Err("no answer".into());
        }
        Ok(if self.reverse {
            self.queue.remove(self.queue.len() - 1)
        } else {
            self.queue.remove(0)
        })
    }
}

/// Runs `start` against `fake`: the end and every line sent.
fn go(start: &Start, fake: Fake) -> (Result<Done, String>, Vec<FromChild>) {
    let sent = Rc::clone(&fake.sent);
    let done = run(start, Box::new(fake));
    let lines = sent.borrow().clone();
    (done, lines)
}

/// The console lines, `err:` before each `console.error`.
fn output(lines: &[FromChild]) -> Vec<String> {
    lines
        .iter()
        .filter_map(|l| match l {
            FromChild::Log(Log { stream: Stream::Out, line }) => Some(line.clone()),
            FromChild::Log(Log { stream: Stream::Err, line }) => Some(format!("err:{line}")),
            _ => None,
        })
        .collect()
}

fn calls(lines: &[FromChild]) -> Vec<(u32, String)> {
    lines
        .iter()
        .filter_map(|l| match l {
            FromChild::Call(c) => Some((c.n, c.tool.clone())),
            _ => None,
        })
        .collect()
}

/// The end of `script` with echoed calls, and its console lines.
fn script(script: &str) -> (Done, Vec<String>) {
    let (done, lines) = go(&start(script), Fake::echo());
    let done = done.unwrap();
    assert_eq!(lines.last(), Some(&FromChild::Done(done.clone())), "done is the last line");
    (done, output(&lines))
}

fn error(text: &str) -> Done {
    Done::error(text)
}

#[test]
fn the_script_s_console_lines_and_return_value_are_its_output() {
    let (done, out) = script(
        "console.log('a', 1, {x: [true]}, null); console.error(new TypeError('bad'));\nreturn {ok: 1};",
    );
    assert_eq!(out, ["a 1 {\"x\":[true]} null", "err:TypeError: bad"]);
    assert_eq!(done, Done { value: Some(json!({"ok": 1})), error: None });
    assert_eq!(script("return null").0, Done { value: Some(Value::Null), error: None });
    assert_eq!(script("const x = 1;").0, Done::default());
    assert_eq!(script("return () => 1").0, Done::default(), "no JSON: undefined");
    assert_eq!(
        script("return 1n").0,
        error("the return value is not JSON: TypeError: BigInt are forbidden in JSON.stringify")
    );
}

#[test]
fn an_uncaught_exception_is_the_error() {
    assert_eq!(script("throw new Error('boom')").0, error("Error: boom"));
    assert_eq!(script("await null; throw 'plain'").0, error("plain"));
    assert_eq!(script("throw {code: 1}").0, error("{\"code\":1}"));
    assert_eq!(
        script("await new Promise(() => {})").0,
        error("the script awaits a promise that nothing settles")
    );
    let (done, _) = script("return 1 +");
    assert!(done.error.unwrap().starts_with("SyntaxError: "));
}

#[test]
fn execute_numbers_its_calls_and_gives_each_result() {
    let fake = Fake::new(|c| match c.tool.as_str() {
        "github.get_me" => gateway::Answer::ok(json!({"login": "me"})),
        "github.text" => gateway::Answer::ok(json!("plain text")),
        _ => gateway::Answer {
            outcome: CallOutcome::Revoked,
            value: json!("tool x was revoked at t by op: why"),
        },
    });
    let code = "const me = await execute('github.get_me', {a: [1]});
        const t = await execute('github.text');
        try { await execute('github.gone', {}); } catch (e) {
            console.log(e instanceof ToolError, e instanceof Error, e.name, e.code, e.message);
        }
        return [me.login, t];";
    let (done, lines) = go(&start(code), fake);
    assert_eq!(done.unwrap().value, Some(json!(["me", "plain text"])));
    assert_eq!(output(&lines), ["true true ToolError revoked tool x was revoked at t by op: why"]);
    let sent: Vec<Call> = lines
        .iter()
        .filter_map(|l| if let FromChild::Call(c) = l { Some(c.clone()) } else { None })
        .collect();
    assert_eq!(
        sent[0],
        Call { n: 1, kind: None, tool: "github.get_me".into(), args: json!({"a": [1]}) }
    );
    assert_eq!(sent[1].args, json!({}), "no args: {{}}");
    assert_eq!(
        calls(&lines),
        [(1, "github.get_me".into()), (2, "github.text".into()), (3, "github.gone".into())]
    );
}

#[test]
fn execute_refuses_a_tool_that_is_not_a_string_and_args_that_are_not_json() {
    let (done, out) = script(
        "for (const f of [() => execute(1), () => execute('a.b', {n: 1n}), () => execute('a.b', () => 1)]) {
            try { f(); } catch (e) { console.log(e.name); }
        }",
    );
    assert_eq!(done, Done::default());
    assert_eq!(out, ["TypeError", "TypeError", "TypeError"]);
}

#[test]
fn answers_reach_the_script_in_call_order_whatever_order_they_arrive_in() {
    let code = "const ps = ['a.x', 'a.y', 'a.z'].map((t, i) => execute(t, {i}).then((v) => { console.log(v); return v; }));
        const all = await Promise.all(ps);
        console.log('all', all.length);
        return all;";
    let (forward, lines) = go(&start(code), Fake::echo());
    let mut fake = Fake::echo();
    fake.reverse = true;
    let (reversed, reversed_lines) = go(&start(code), fake);
    assert_eq!(output(&lines), ["a.x:{\"i\":0}", "a.y:{\"i\":1}", "a.z:{\"i\":2}", "all 3"]);
    assert_eq!(forward, reversed);
    assert_eq!(lines, reversed_lines, "the same lines in the same order");
}

#[test]
fn a_call_the_script_does_not_await_is_answered_before_done() {
    let (done, lines) =
        go(&start("execute('a.b').then((v) => console.log('late', v)); return 1;"), Fake::echo());
    assert_eq!(done.unwrap().value, Some(json!(1)));
    assert_eq!(output(&lines), ["late a.b:{}"]);
}

/// Every call fails with a `tool_error` of `boom`.
fn boom(_: &Call) -> gateway::Answer {
    gateway::Answer { outcome: CallOutcome::ToolError, value: json!("boom") }
}

/// The error of `execute('a.b')` as call 1, nothing taking the rejection.
const LOST: &str = "unhandled rejection: execute(\"a.b\") (call 1): ToolError: boom";

/// Two calls, each rejected with nothing taking the rejection.
const LOST_TWO: &str = "unhandled rejections: execute(\"a.b\") (call 1): ToolError: boom; \
                        execute(\"c.d\") (call 2): ToolError: boom";

#[test]
fn a_rejection_nothing_takes_is_the_script_s_error() {
    let (done, lines) = go(&start("execute('a.b', {k: 1}); return 'ok';"), Fake::new(boom));
    assert_eq!(done.unwrap(), error(LOST), "the body returned, the call failed");
    assert_eq!(calls(&lines), [(1, "a.b".into())], "the call ran");
    let (done, _) = go(&start("execute('a.b'); execute('c.d');"), Fake::new(boom));
    assert_eq!(done.unwrap(), error(LOST_TWO));
    let (done, _) = go(&start("execute('a.b'); await execute('c.d');"), Fake::new(boom));
    assert_eq!(done.unwrap(), error("ToolError: boom"), "a body that failed keeps its error");
}

#[test]
fn a_rejection_the_script_takes_is_not_reported() {
    let taken = "try { await execute('a.b'); } catch (e) { console.log(e.code); } return 1;";
    let caught = "await execute('a.b').catch((e) => console.log(e.code)); return 1;";
    let all = "await Promise.all([execute('a.b').catch((e) => console.log(e.code))]); return 1;";
    let late = "const p = execute('a.b'); await execute('c.d').catch(() => {});
        try { await p; } catch (e) { console.log('late', e.code); } return 1;";
    let cases = [
        (taken, "tool_error"),
        (caught, "tool_error"),
        (all, "tool_error"),
        (late, "late tool_error"),
    ];
    for (code, logged) in cases {
        let (done, lines) = go(&start(code), Fake::new(boom));
        assert_eq!(done.unwrap(), Done { value: Some(json!(1)), error: None }, "{code}");
        assert_eq!(output(&lines), [logged], "{code}");
    }
}

#[test]
fn an_awaited_call_that_succeeds_is_unchanged() {
    let code = "const r = await execute('a.b', {x: 1}); console.log(r); return r;";
    let (done, lines) = go(&start(code), Fake::echo());
    assert_eq!(done.unwrap(), Done { value: Some(json!("a.b:{\"x\":1}")), error: None });
    assert_eq!(output(&lines), ["a.b:{\"x\":1}"]);
}

#[test]
fn date_is_frozen_and_math_random_follows_the_seed() {
    let code = "const a = [Date.now(), new Date().getTime(), Date(), new Date(0).getTime()];
        const b = [new Date() instanceof Date, Date.name, Date.UTC(2026, 0, 1), Date.parse('2026-01-01T00:00:00Z')];
        await execute('a.b');
        return [a, b, Date.now(), Math.random(), Math.random()];";
    let one = script(code).0.value.unwrap();
    assert_eq!(one[0][0], json!(NOW_MS));
    assert_eq!(one[0][1], json!(NOW_MS));
    assert_eq!(one[0][3], json!(0));
    assert_eq!(one[1], json!([true, "Date", 1_767_225_600_000_i64, 1_767_225_600_000_i64]));
    assert_eq!(one[2], json!(NOW_MS), "the clock does not move");
    let (r1, r2) = (one[3].as_f64().unwrap(), one[4].as_f64().unwrap());
    assert!((0.0..1.0).contains(&r1) && (0.0..1.0).contains(&r2));
    assert_ne!(one[3], one[4]);
    assert_eq!(script(code).0.value.unwrap(), one, "a rerun sees the same values");
    let mut other = start(code);
    other.seed = 8;
    let (done, _) = go(&other, Fake::echo());
    assert_ne!(done.unwrap().value.unwrap()[3], one[3]);
}

#[test]
fn date_text_is_the_utc_form_whatever_the_host_timezone_is() {
    // `NOW_MS` is 2026-10-26T07:33:20.123Z. The text comes from the UTC
    // getters, so the parent's TZ (UTC or not) cannot change it: it is the
    // UTC form, whatever timezone the host and the test run in.
    let (done, _) = script("return [Date(), Date().toString(), typeof Date()]");
    let value = done.value.unwrap();
    assert_eq!(value[0], json!("Mon Oct 26 2026 07:33:20 GMT+0000"), "UTC, not the host's TZ");
    assert_eq!(value[1], value[0], "a string, so its toString is itself");
    assert_eq!(value[2], json!("string"));
    let mut epoch = start("return Date()");
    epoch.now_ms = 0;
    let text = go(&epoch, Fake::echo()).0.unwrap().value;
    assert_eq!(text, Some(json!("Thu Jan 01 1970 00:00:00 GMT+0000")));
}

#[test]
fn execute_works_when_the_script_replaces_promise() {
    let code = "const RealPromise = Promise;
        globalThis.Promise = function Hijacked() { throw new Error('hijacked'); };
        const p = execute('a.b', {n: 1});
        const real = p instanceof RealPromise;
        delete globalThis.Promise;
        return [real, await p, await execute('a.c')];";
    let (done, lines) = go(&start(code), Fake::echo());
    assert_eq!(
        done.unwrap().value,
        Some(json!([true, "a.b:{\"n\":1}", "a.c:{}"])),
        "execute keeps the promise it captured, and still works"
    );
    assert_eq!(calls(&lines), [(1, "a.b".into()), (2, "a.c".into())]);
}

/// Every global a script sees: ECMAScript's (and `QuickJS`'s deterministic
/// extras) and the three.
const GLOBALS: &str = "AggregateError Array ArrayBuffer AsyncDisposableStack BigInt
    BigInt64Array BigUint64Array Boolean DOMException DataView Date DisposableStack Error EvalError
    Float16Array Float32Array Float64Array Function Infinity Int16Array Int32Array Int8Array
    InternalError Iterator JSON Map Math NaN Number Object Promise Proxy RangeError ReferenceError
    Reflect RegExp Set String SuppressedError Symbol SyntaxError TypeError
    URIError Uint16Array Uint32Array Uint8Array Uint8ClampedArray WeakMap WeakSet atob btoa
    decodeURI decodeURIComponent encodeURI encodeURIComponent escape eval globalThis isFinite
    isNaN parseFloat parseInt queueMicrotask undefined unescape
    execute ToolError console";

#[test]
fn the_script_has_no_globals_but_ecmascript_s_and_the_three() {
    let names = script("return Object.getOwnPropertyNames(globalThis)").0.value.unwrap();
    let names: BTreeSet<&str> =
        names.as_array().unwrap().iter().filter_map(Value::as_str).collect();
    for name in ["execute", "ToolError", "console", "Date", "Math", "JSON", "Promise", "Array"] {
        assert!(names.contains(name), "{name}");
    }
    let host = [
        "fetch",
        "require",
        "process",
        "setTimeout",
        "setInterval",
        "queueMicrotask",
        "print",
        "performance",
        "navigator",
        "WeakRef",
        "FinalizationRegistry",
        "std",
        "os",
        "host",
        "XMLHttpRequest",
        "WebSocket",
        "Deno",
        "Bun",
        "scriptArgs",
        "gc",
    ];
    let extra: Vec<&str> = host.into_iter().filter(|n| names.contains(n)).collect();
    // queueMicrotask is ECMAScript-free but deterministic: allowed if present.
    assert!(extra.iter().all(|n| *n == "queueMicrotask"), "{extra:?}");
    let known: BTreeSet<&str> = GLOBALS.split_whitespace().collect();
    assert_eq!(
        names, known,
        "a new global: check it is deterministic, then list it and bump RUNTIME"
    );
}

#[test]
fn the_script_reaches_no_module_or_host_function() {
    let (done, _) = script("await fetch('http://example.com')");
    assert!(done.error.as_deref().unwrap().starts_with("ReferenceError: "), "{done:?}");
    let (done, _) = script("require('fs')");
    assert!(done.error.as_deref().unwrap().starts_with("ReferenceError: "), "{done:?}");
    let (done, _) = script("import fs from 'fs';");
    assert!(done.error.as_deref().unwrap().starts_with("SyntaxError: "), "{done:?}");
    let (done, lines) = go(&start("await import('fs')"), Fake::echo());
    assert!(done.unwrap().error.is_some());
    assert_eq!(calls(&lines), []);
}

#[test]
fn a_script_that_loops_is_stopped_at_its_timeout() {
    let mut s = start("console.log('before'); while (true) {}");
    s.timeout_ms = 300;
    let began = std::time::Instant::now();
    let (done, lines) = go(&s, Fake::echo());
    assert_eq!(done.unwrap(), error("timed out after 300ms"));
    assert!(began.elapsed() < std::time::Duration::from_secs(5));
    assert_eq!(output(&lines), ["before"]);
    s.script = "await execute('a.b'); for (;;) { try { while (true) {} } catch (e) {} }".into();
    assert_eq!(
        go(&s, Fake::echo()).0.unwrap(),
        error("timed out after 300ms"),
        "after a call; not catchable"
    );
}

#[test]
fn a_script_that_uses_too_much_memory_is_stopped() {
    let mut s = start("const a = []; while (true) { a.push(new Array(100000).fill(a.length)); }");
    s.memory_max = 16 << 20;
    assert_eq!(go(&s, Fake::echo()).0.unwrap(), error("script used more than 16MB"));
    s.script = "const a = [], s = 'x'.repeat(1 << 20);
        for (;;) { try { a.push(s + a.length); } catch (e) { console.log('caught'); throw e; } }"
        .into();
    assert_eq!(go(&s, Fake::echo()).0.unwrap(), error("script used more than 16MB"));
    s.script =
        "try { const a = []; for (;;) { a.push(new Array(100000)); } } catch (e) {} return 1;"
            .into();
    assert_eq!(
        go(&s, Fake::echo()).0.unwrap(),
        error("script used more than 16MB"),
        "caught: still stopped"
    );
    s.script = "function f() { return f() + 1; } f();".into();
    let done = go(&s, Fake::echo()).0.unwrap();
    assert_eq!(done, error("RangeError: Maximum call stack size exceeded"));
}

#[test]
fn a_broken_pipe_stops_the_script_and_fails_the_runtime() {
    let mut fake = Fake::echo();
    fake.breaks_after = Some(2);
    let began = std::time::Instant::now();
    let (done, lines) = go(&start("while (true) { console.log('x'); }"), fake);
    assert_eq!(done, Err("broken pipe".into()));
    assert_eq!(lines.len(), 2);
    assert!(began.elapsed() < std::time::Duration::from_secs(5), "not at the timeout");
}

#[test]
fn an_answer_to_a_call_not_in_flight_fails_the_runtime() {
    let wrong = WrongN(Fake::echo());
    let done = run(&start("await execute('a.b')"), Box::new(wrong));
    assert_eq!(done, Err("an answer to call 9 that is not in flight".into()));
}

/// Answers every call as call 9.
struct WrongN(Fake);

impl Wire for WrongN {
    fn send(&mut self, line: &FromChild) -> Result<(), String> {
        self.0.send(line)
    }
    fn receive(&mut self) -> Result<Answer, String> {
        self.0.receive().map(|a| Answer { n: 9, ..a })
    }
}

/// A writer the test can read after the child is done with it.
#[derive(Clone, Default)]
struct Shared(Rc<RefCell<Vec<u8>>>);

impl std::io::Write for Shared {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn lines_in(input: &[ToChild]) -> Vec<u8> {
    let mut out = Vec::new();
    for line in input {
        protocol::write_line(&mut out, line).unwrap();
    }
    out
}

fn serve_lines(input: Vec<u8>) -> (Result<(), String>, String) {
    let out = Shared::default();
    let r = serve(Box::new(Cursor::new(input)), Box::new(out.clone()));
    let text = String::from_utf8(out.0.borrow().clone()).unwrap();
    (r, text)
}

#[test]
fn the_child_speaks_json_lines() {
    let input = lines_in(&[
        ToChild::Start(start(
            "const r = await execute('a.b', {k: 'v'}); console.log(r); return r;",
        )),
        ToChild::Result(Answer { n: 1, outcome: CallOutcome::Ok, value: json!({"v": 2}) }),
    ]);
    let (r, text) = serve_lines(input);
    assert_eq!(r, Ok(()));
    assert_eq!(
        text,
        concat!(
            "{\"call\":{\"n\":1,\"tool\":\"a.b\",\"args\":{\"k\":\"v\"}}}\n",
            "{\"log\":{\"stream\":\"out\",\"line\":\"{\\\"v\\\":2}\"}}\n",
            "{\"done\":{\"return\":{\"v\":2}}}\n",
        )
    );
    let start_line = String::from_utf8(lines_in(&[ToChild::Start(start("x"))])).unwrap();
    assert!(
        start_line.starts_with("{\"start\":{\"script\":\"x\",\"seed\":7,\"now_ms\":"),
        "{start_line}"
    );
    let done: FromChild = serde_json::from_str("{\"done\":{\"return\":null}}").unwrap();
    assert_eq!(done, FromChild::Done(Done { value: Some(Value::Null), error: None }));
    let done: FromChild = serde_json::from_str("{\"done\":{}}").unwrap();
    assert_eq!(done, FromChild::Done(Done::default()));
}

#[test]
fn the_child_fails_on_a_bad_line_or_an_early_end() {
    let answer = ToChild::Result(Answer { n: 1, outcome: CallOutcome::Ok, value: json!(1) });
    let call = start("await execute('a.b')");
    let cases: [(Vec<u8>, &str); 5] = [
        (Vec::new(), "no start line"),
        (lines_in(std::slice::from_ref(&answer)), "the first line is not a start line"),
        (
            lines_in(&[ToChild::Start(call.clone())]),
            "the input ended before every call was answered",
        ),
        (
            lines_in(&[ToChild::Start(call.clone()), ToChild::Start(call.clone())]),
            "a second start line",
        ),
        (b"{\"start\":{}}\n".to_vec(), "bad line: missing field `seed` at line 1 column 11"),
    ];
    for (input, want) in cases {
        assert_eq!(serve_lines(input).0, Err(want.into()));
    }
}

#[test]
fn the_seed_is_a_function_of_the_key() {
    assert_eq!(protocol::seed("pm/1/42"), protocol::seed("pm/1/42"));
    assert_ne!(protocol::seed("pm/1/42"), protocol::seed("pm/1/43"));
}

#[test]
fn the_runtime_names_the_locked_rquickjs() {
    let lock = include_str!("../../../../Cargo.lock");
    let key = "name = \"rquickjs\"\nversion = \"";
    let at = lock.find(key).unwrap() + key.len();
    let version = &lock[at..at + lock[at..].find('"').unwrap()];
    assert!(RUNTIME.starts_with(&format!("rquickjs-{version}/sandbox-")), "{RUNTIME} vs {version}");
}

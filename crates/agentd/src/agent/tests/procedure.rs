//! `agentd proc` end to end (`core/procedure.md`, Tests): the runner
//! against a fake fleetd that keeps the journal with the core's `decide`,
//! agent calls run in this process on their own logs with a scripted
//! model, and the script's child on a thread.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use daffy_core::Timestamp;
use daffy_core::children::Outcome as ChildOutcome;
use daffy_core::codemode::gateway;
use daffy_core::procedure::journal::{Call, Decision, Done, Entry, decide};
use daffy_core::procedure::wire::{
    CallDone, Decided, Ended, LogLine, Report, RunEnd, RunError, RunInfo, RunLimits,
};
use daffy_core::procedure::{Opts, call_definition};
use daffy_core::provider::Provider;
use serde_json::{Value, json};
use tempfile::TempDir;

use super::{Harness, done, faux};
use crate::codemode::Launch;
use crate::proc::call::{AgentCall, Calls, create, read_result};
use crate::proc::{Failure, Fleet, Passed, pass};
use crate::startup::DB;

const STARTED: i64 = 1_793_000_000_000;

/// The base agent every call starts from (fleetd's latest text).
const BASE: &str = "name = \"pm\"\nidentity = \"you review\"\nmodel = \"m\"\n\
                    provider.upstream = \"x\"\ntools.enabled = [\"read\", \"send\"]\n";

const THREE: &str = r#"export const meta = { name: "three" };
export default async function (input) {
  console.log("start", Date.now());
  const review = await agent({ prompt: "review the PRs", label: "review" });
  const n = await step("double", () => { console.log("step ran"); return input.args.x * 2; });
  const e = await execute("github.get_me", { n });
  console.log("end", Date.now());
  return { text: review.text, steps: review.steps, log: review.log, n, e };
}
"#;

#[derive(Default)]
struct State {
    pass: u32,
    journal: Vec<Entry>,
    now: i64,
    logs: Vec<LogLine>,
    end: Option<RunEnd>,
    /// Each execute's gateway key and tool.
    executes: Vec<(String, String)>,
    decisions: Vec<(u32, String)>,
    /// The next execute is cut: the pass is killed once the gateway has it.
    kill_at_execute: bool,
    /// Heartbeats answer `run_ended` once a call is in the journal.
    end_at_beat: bool,
}

/// fleetd: the journal of run 1, epoch 1.
struct FakeFleet {
    script: String,
    state: Mutex<State>,
}

impl FakeFleet {
    fn new(script: &str) -> Arc<Self> {
        let state = State { now: STARTED, ..State::default() };
        Arc::new(Self { script: script.into(), state: Mutex::new(state) })
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }
}

impl Fleet for FakeFleet {
    fn run(&self) -> Result<RunInfo, Failure> {
        let mut s = self.state();
        s.pass += 1;
        Ok(RunInfo {
            run: 1,
            pass: s.pass,
            epoch: 1,
            procedure: "three".into(),
            version: 1,
            script: self.script.clone(),
            input: json!({"trigger": {"kind": "manual"}, "args": {"x": 21}}),
            seed: "00ff".into(),
            started_at: Timestamp(STARTED),
            limits: RunLimits { parallel: 4, timeout_ms: 10_000 },
            heartbeat_ms: 50,
        })
    }

    fn heartbeat(&self, _: &str) -> Result<(), Failure> {
        let s = self.state();
        if s.end_at_beat && !s.journal.is_empty() {
            return Err(Failure::Stop("run_ended".into()));
        }
        Ok(())
    }

    fn report(&self, n: u32, r: &Report) -> Result<Decided, Failure> {
        let mut s = self.state();
        let call = Call {
            n,
            kind: r.kind,
            name: r.name.clone(),
            args: r.args.clone(),
            args_hash: r.args_hash.clone(),
        };
        let decision = decide(s.journal.get(n as usize - 1), &call, 200);
        s.decisions.push((n, decision.code().to_owned()));
        let at = Timestamp(s.now);
        let mut decided = Decided {
            decision: decision.code().into(),
            done: None,
            tries: None,
            definition: None,
            prompt: None,
        };
        match decision {
            Decision::Run => {
                let pass = s.pass;
                s.journal.push(Entry::started(&call, pass, at));
            }
            Decision::RunAgain { tries } => s.journal[n as usize - 1].tries = tries,
            Decision::Answer(done) => decided.done = Some(done),
            Decision::Resend => {}
            Decision::TooMany(_) | Decision::Diverged(_) => {
                return Err(Failure::Refused(decision.code().into()));
            }
        }
        if decided.runs() && r.kind == daffy_core::procedure::journal::CallKind::Agent {
            let tries = s.journal[n as usize - 1].tries;
            let opts = Opts::from_json(&r.args).map_err(Failure::Refused)?;
            match call_definition(Some(BASE), &opts, &format!("run-1/c{n}-{tries}")) {
                Ok((text, _)) => {
                    decided.tries = Some(tries);
                    decided.definition = Some(text);
                    decided.prompt = Some(opts.prompt);
                }
                Err(e) => {
                    let message = daffy_core::definition::render(&e).trim().to_owned();
                    let outcome = daffy_core::procedure::journal::Outcome::Error {
                        code: "bad_args".into(),
                        message,
                    };
                    let done = Done { outcome, result: None, ended_at: at };
                    s.journal[n as usize - 1].done = Some(done.clone());
                    decided = Decided { decision: "answer".into(), done: Some(done), ..decided };
                }
            }
        }
        Ok(decided)
    }

    fn done(&self, n: u32, d: &CallDone) -> Result<Ended, Failure> {
        let mut s = self.state();
        s.now += 1000;
        let ended_at = Timestamp(s.now);
        let entry = &mut s.journal[n as usize - 1];
        assert!(entry.done.is_none(), "a Done entry never changes");
        entry.done = Some(Done { outcome: d.outcome.clone(), result: d.result.clone(), ended_at });
        Ok(Ended { ended_at })
    }

    fn logs(&self, lines: &[LogLine]) -> Result<(), Failure> {
        self.state().logs.extend_from_slice(lines);
        Ok(())
    }

    fn end(&self, end: &RunEnd) -> Result<(), Failure> {
        self.state().end = Some(end.clone());
        Ok(())
    }

    fn execute(&self, run: u64, n: u32, call: &gateway::Call) -> Result<gateway::Answer, Failure> {
        let mut s = self.state();
        s.executes.push((format!("run-{run}/1/0/{n}"), call.tool.clone()));
        if std::mem::take(&mut s.kill_at_execute) {
            return Err(Failure::Stop("stale_pass".into()));
        }
        Ok(gateway::Answer::ok(json!({"login": "me", "args": call.args})))
    }
}

/// Agent calls in this process, each on its own log with a model that
/// answers `done`.
struct InProcess {
    root: TempDir,
    runs: AtomicUsize,
    /// Calls that crash (no result) before any runs.
    crashes: AtomicUsize,
    /// Calls run until the pass stops them.
    hang: AtomicBool,
    stopped: AtomicBool,
}

impl InProcess {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            root: tempfile::tempdir().unwrap(),
            runs: AtomicUsize::new(0),
            crashes: AtomicUsize::new(0),
            hang: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
        })
    }

    fn dir(&self, call: &AgentCall) -> PathBuf {
        call.dir(self.root.path())
    }
}

impl Calls for InProcess {
    fn run(&self, call: &AgentCall) -> Result<ChildOutcome, String> {
        if self.crashes.load(Ordering::SeqCst) > 0 {
            self.crashes.fetch_sub(1, Ordering::SeqCst);
            return Err("signal: 9 (SIGKILL)".into());
        }
        self.runs.fetch_add(1, Ordering::SeqCst);
        if self.hang.load(Ordering::SeqCst) {
            while !self.stopped() {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            return Err("signal: 9 (SIGKILL)".into());
        }
        let dir = self.dir(call);
        call.write(&dir).unwrap();
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let h = Harness::bare();
            let prepared =
                create(&dir, None, &h.clock(), &h.env()).unwrap_or_else(|e| panic!("{e:?}"));
            let provider: Arc<dyn Provider> = faux(vec![done()]);
            let mut agent = h
                .try_start_with(&provider, |o| {
                    o.data.clone_from(&dir);
                    o.subsession = Some(prepared.clone());
                })
                .unwrap_or_else(|e| panic!("{e:?}"));
            agent.run().await.unwrap();
        });
        read_result(&dir)
    }

    fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
    }

    fn stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }
}

fn go(fleet: &Arc<FakeFleet>, calls: &Arc<InProcess>) -> Passed {
    let f: Arc<dyn Fleet> = fleet.clone();
    let c: Arc<dyn Calls> = calls.clone();
    pass(&f, &c, &Launch::Thread).unwrap()
}

fn expected() -> Value {
    json!({
        "text": "done", "steps": 1, "log": "run-1/c1-1", "n": 42,
        "e": {"login": "me", "args": {"n": 42}},
    })
}

fn lines(fleet: &FakeFleet) -> Vec<String> {
    fleet.state().logs.iter().map(|l| format!("p{} {} {}", l.pass, l.after, l.line)).collect()
}

#[test]
fn a_run_of_three_calls_ends_with_the_script_result_and_a_log_per_agent_call() {
    let (fleet, calls) = (FakeFleet::new(THREE), InProcess::new());
    let out = go(&fleet, &calls);
    assert_eq!(out, Passed::Ended(RunEnd::Ok { ok: true, result: expected() }));
    let s = fleet.state();
    assert!(s.journal.iter().all(|e| e.done.is_some()), "{:?}", s.journal);
    assert_eq!(s.executes, [("run-1/1/0/3".to_owned(), "github.get_me".to_owned())]);
    drop(s);
    let call = AgentCall {
        run: 1,
        epoch: 1,
        n: 1,
        tries: 1,
        definition: String::new(),
        prompt: String::new(),
    };
    let store = daffy_core::log::Store::open(
        &calls.dir(&call).join(DB),
        Arc::new(daffy_core::FakeClock::default()),
    )
    .unwrap();
    let agent = store.agent().unwrap();
    assert_eq!((agent.name.as_str(), agent.parent.as_deref()), ("run-1/c1-1", Some("run-1")));
    assert_eq!(
        lines(&fleet),
        [
            format!("p1 0 start {STARTED}"),
            "p1 1 step ran".into(),
            format!("p1 3 end {}", STARTED + 3000)
        ]
    );
}

#[test]
fn a_pass_killed_after_an_execute_went_out_resumes_from_the_journal() {
    let (fleet, calls) = (FakeFleet::new(THREE), InProcess::new());
    fleet.state().kill_at_execute = true;
    assert_eq!(go(&fleet, &calls), Passed::Stopped("stale_pass".into()));
    assert!(fleet.state().journal[2].done.is_none(), "call 3 is Started");
    let out = go(&fleet, &calls);
    assert_eq!(
        out,
        Passed::Ended(RunEnd::Ok { ok: true, result: expected() }),
        "as a run with no kill"
    );
    assert_eq!(calls.runs.load(Ordering::SeqCst), 1, "no agent loop runs for a Done call");
    let s = fleet.state();
    let pass2: Vec<_> = s.decisions[3..].iter().map(|(n, d)| format!("{n} {d}")).collect();
    assert_eq!(pass2, ["1 answer", "2 answer", "3 resend"]);
    assert_eq!(s.executes[0], s.executes[1], "the same key twice");
    drop(s);
    let pass2: Vec<_> = lines(&fleet).into_iter().filter(|l| l.starts_with("p2")).collect();
    assert_eq!(
        pass2,
        [format!("p2 3 end {}", STARTED + 3000)],
        "no step fn ran, the replay sent nothing"
    );
}

#[test]
fn a_bad_call_definition_is_an_error_the_script_can_catch() {
    let script = r#"export const meta = { name: "bad" };
export default async function () {
  try {
    await agent({ prompt: "p", harness: { hooks: { pre_step: [{ name: "g", cmd: ["/bin/true"] }] } } });
  } catch (e) { return e.code + ": " + e.message; }
}
"#;
    let (fleet, calls) = (FakeFleet::new(script), InProcess::new());
    let out = go(&fleet, &calls);
    let text =
        "bad_args: hooks.pre_step \"g\": a procedure call runs JS hooks only. Give js, not cmd.";
    assert_eq!(out, Passed::Ended(RunEnd::Ok { ok: true, result: json!(text) }));
    assert_eq!(calls.runs.load(Ordering::SeqCst), 0);
}

#[test]
fn an_agent_call_that_crashes_twice_fails_with_its_logs() {
    let script = r#"export const meta = { name: "crash" };
export default async function () { return await agent({ prompt: "p" }); }
"#;
    let (fleet, calls) = (FakeFleet::new(script), InProcess::new());
    calls.crashes.store(2, Ordering::SeqCst);
    let Passed::Ended(RunEnd::Error { error: RunError { code, message } }) = go(&fleet, &calls)
    else {
        panic!("the run fails");
    };
    assert_eq!(code, "script_error");
    assert!(
        message.contains(
            "call 1 crashed twice: signal: 9 (SIGKILL). Its logs: run-1/c1-1, run-1/c1-2."
        ),
        "{message}"
    );
    let decisions: Vec<_> = fleet.state().decisions.iter().map(|(_, d)| d.clone()).collect();
    assert_eq!(decisions, ["run", "run_again"]);
    assert_eq!(fleet.state().journal[0].tries, 2);
}

#[test]
fn a_crash_once_runs_the_call_again_on_a_new_log() {
    let script = r#"export const meta = { name: "crash" };
export default async function () { return (await agent({ prompt: "p" })).log; }
"#;
    let (fleet, calls) = (FakeFleet::new(script), InProcess::new());
    calls.crashes.store(1, Ordering::SeqCst);
    assert_eq!(
        go(&fleet, &calls),
        Passed::Ended(RunEnd::Ok { ok: true, result: json!("run-1/c1-2") })
    );
}

#[test]
fn a_child_that_ends_with_no_done_line_loses_the_pass() {
    let (fleet, calls) = (FakeFleet::new(THREE), InProcess::new());
    let f: Arc<dyn Fleet> = fleet.clone();
    let c: Arc<dyn Calls> = calls.clone();
    let launch = Launch::Process {
        user: daffy_core::tools::ToolUser::Agentd,
        program: "/usr/bin/false".into(),
    };
    let out = pass(&f, &c, &launch).unwrap();
    assert!(matches!(&out, Passed::Ended(RunEnd::Lost { .. })), "{out:?}");
    assert_eq!(
        fleet.state().end,
        Some(match out {
            Passed::Ended(e) => e,
            Passed::Stopped(_) => unreachable!(),
        })
    );
}

#[test]
fn a_pass_that_fleetd_stops_ends_its_running_calls_and_reports_nothing_more() {
    let script = r#"export const meta = { name: "long" };
export default async function () { return await agent({ prompt: "p" }); }
"#;
    let (fleet, calls) = (FakeFleet::new(script), InProcess::new());
    fleet.state().end_at_beat = true;
    calls.hang.store(true, Ordering::SeqCst);
    assert_eq!(go(&fleet, &calls), Passed::Stopped("run_ended".into()));
    assert!(calls.stopped(), "the runner stopped its calls");
    // The killed call's thread sees the stop and reports no rerun.
    std::thread::sleep(std::time::Duration::from_millis(100));
    let decisions: Vec<_> = fleet.state().decisions.iter().map(|(_, d)| d.clone()).collect();
    assert_eq!(decisions, ["run"]);
    assert!(fleet.state().journal[0].done.is_none(), "the call is Started");
}

#[test]
fn a_run_that_ends_stops_the_calls_it_never_awaited() {
    let script = r#"export const meta = { name: "early" };
export default async function () { agent({ prompt: "p" }).catch(() => {}); return 1; }
"#;
    let (fleet, calls) = (FakeFleet::new(script), InProcess::new());
    calls.hang.store(true, Ordering::SeqCst);
    assert_eq!(go(&fleet, &calls), Passed::Ended(RunEnd::Ok { ok: true, result: json!(1) }));
    assert!(calls.stopped());
}

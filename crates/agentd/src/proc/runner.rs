//! The runner loop of one pass (`core/procedure.md`, "The runner"): the
//! child with the script, each call reported to fleetd and acted on per its
//! decision, each outcome reported before the child gets the answer, the
//! console lines, the heartbeat, and the run's end. It keeps no state of
//! its own: the journal in fleetd is the run's state.

use std::collections::{BTreeSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

use daffy_core::children::{End, Outcome as ChildOutcome};
use daffy_core::codemode::gateway;
use daffy_core::failpoint;
use daffy_core::procedure::journal::{CallKind, Outcome, call_hash};
use daffy_core::procedure::wire::{
    CallDone, Decided, LogLine, Report, RunEnd, RunError, RunInfo, cut_line, random_seed,
};
use serde_json::Value;

use super::call::{AgentCall, Calls, agent_result};
use super::fleet::{Failure, Fleet};
use crate::codemode::protocol::{
    Call, Done, FromChild, ProcAnswer, ProcStart, RunStep, Start, StepDone, Stream, ToChild,
};
use crate::codemode::{Child, Heard, Launch, PROC_RUNTIME};

/// The script's memory limit (`tools.codemode.memory_max`'s default).
const MEMORY_MAX: u64 = 256 << 20;

/// How a pass ended, as the runner saw it.
#[derive(Debug, Clone, PartialEq)]
pub enum Passed {
    /// The run's end, reported.
    Ended(RunEnd),
    /// fleetd said stop (`stale_pass`, `run_ended`) or failed the run.
    Stopped(String),
}

/// What reaches the loop.
enum Event {
    Child(Heard),
    /// An agent or execute call's end, or fleetd's stop.
    Finished(u32, Result<CallDone, String>),
    /// The heartbeat was told to stop.
    Stop(String),
}

/// One pass on `fleet`, with agent calls run by `calls` and the child
/// that `launch` starts.
///
/// # Errors
///
/// fleetd stopped the pass before it began, as text.
pub fn pass(
    fleet: &Arc<dyn Fleet>,
    calls: &Arc<dyn Calls>,
    launch: &Launch,
) -> Result<Passed, String> {
    let info = match fleet.run() {
        Ok(info) => info,
        Err(Failure::Stop(code) | Failure::Refused(code) | Failure::Unavailable(code)) => {
            return Ok(Passed::Stopped(code));
        }
    };
    let (tx, rx) = mpsc::channel();
    let child = Child::start(launch, tx.clone(), Event::Child)
        .map_err(|e| format!("cannot start the script's child: {e}"))?;
    let beating = Arc::new(AtomicBool::new(true));
    heartbeat(fleet, &info, &tx, &beating);
    let mut run = Pass {
        fleet: Arc::clone(fleet),
        calls: Arc::clone(calls),
        info,
        child,
        tx,
        queue: VecDeque::new(),
        in_flight: BTreeSet::new(),
        answered: 0,
        replaying: true,
        held: Vec::new(),
    };
    run.child.send(&ToChild::Start(run.start()));
    let out = run.drive(&rx);
    beating.store(false, Ordering::SeqCst);
    run.child.kill();
    // Calls still running (stopped by fleetd, or never awaited) end too.
    run.calls.stop();
    Ok(out)
}

/// Heartbeats every `heartbeat_ms` until `beating` is false; a stop
/// answer reaches the loop.
fn heartbeat(
    fleet: &Arc<dyn Fleet>,
    info: &RunInfo,
    tx: &Sender<Event>,
    beating: &Arc<AtomicBool>,
) {
    let (fleet, tx, beating) = (Arc::clone(fleet), tx.clone(), Arc::clone(beating));
    let every = Duration::from_millis(info.heartbeat_ms.max(10));
    std::thread::spawn(move || {
        while beating.load(Ordering::SeqCst) {
            if let Err(Failure::Stop(code) | Failure::Unavailable(code)) =
                fleet.heartbeat(PROC_RUNTIME)
            {
                let _ = tx.send(Event::Stop(code));
                return;
            }
            std::thread::sleep(every);
        }
    });
}

/// A call that waits for a slot of `limits.parallel`.
enum Effect {
    /// The call, and its report: a crash reports it again.
    Agent(AgentCall, Report),
    Execute(gateway::Call),
}

struct Pass {
    fleet: Arc<dyn Fleet>,
    calls: Arc<dyn Calls>,
    info: RunInfo,
    child: Child,
    tx: Sender<Event>,
    queue: VecDeque<(u32, Effect)>,
    in_flight: BTreeSet<u32>,
    /// Answers sent to the child: a console line's `after`.
    answered: u32,
    /// Every call so far was answered from the journal.
    replaying: bool,
    /// Console lines since the last answer while replaying: an earlier pass
    /// sent them if it reported the next call.
    held: Vec<LogLine>,
}

impl Pass {
    fn start(&self) -> Start {
        Start {
            script: String::new(),
            plugin: None,
            procedure: Some(ProcStart {
                source: self.info.script.clone(),
                input: self.info.input.clone(),
            }),
            seed: random_seed(&self.info.seed),
            now_ms: self.info.started_at.0,
            memory_max: MEMORY_MAX,
            timeout_ms: self.info.limits.timeout_ms,
        }
    }

    fn drive(&mut self, rx: &Receiver<Event>) -> Passed {
        loop {
            let event = match rx.recv_timeout(Duration::from_secs(1)) {
                Ok(e) => e,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    return Passed::Stopped("the loop lost its events".into());
                }
            };
            let step = match event {
                Event::Child(Heard::Line(line)) => self.on_line(line),
                Event::Child(Heard::End(error)) => {
                    let text = error.unwrap_or_else(|| match self.child.stderr() {
                        e if e.is_empty() => "the script's child ended with no done line".into(),
                        e => format!("the script's child ended with no done line: {e}"),
                    });
                    self.end(RunEnd::Lost { lost: text })
                }
                Event::Finished(n, Ok(done)) => {
                    self.in_flight.remove(&n);
                    self.pump();
                    self.answer(n, done)
                }
                Event::Finished(_, Err(code)) | Event::Stop(code) => Err(Passed::Stopped(code)),
            };
            if let Err(out) = step {
                return out;
            }
        }
    }

    fn on_line(&mut self, line: FromChild) -> Result<(), Passed> {
        match line {
            FromChild::Call(call) => self.on_call(call),
            FromChild::StepDone(StepDone { n, outcome, value }) => {
                let done = if outcome == "ok" {
                    CallDone { outcome: Outcome::Ok, result: Some(value) }
                } else {
                    let message = value.as_str().map_or_else(|| value.to_string(), str::to_owned);
                    CallDone { outcome: Outcome::Error { code: outcome, message }, result: None }
                };
                self.answer(n, done)
            }
            FromChild::Log(log) => {
                let stream = if log.stream == Stream::Err { "err" } else { "out" };
                let line = LogLine {
                    pass: self.info.pass,
                    after: self.answered,
                    stream: stream.into(),
                    line: cut_line(&log.line).to_owned(),
                };
                if self.replaying {
                    self.held.push(line);
                    return Ok(());
                }
                self.fleet.logs(&[line]).map_err(stopped)
            }
            FromChild::Done(done) => {
                self.flush()?;
                self.end(ended(done))
            }
        }
    }

    /// Reports call `n` and acts on the decision.
    fn on_call(&mut self, call: Call) -> Result<(), Passed> {
        let Some(kind) = call.kind else {
            return self.end(RunEnd::Lost { lost: "the child sent a call with no kind".into() });
        };
        let report = Report {
            kind,
            args_hash: call_hash(kind, &call.tool, &call.args),
            name: call.tool.clone(),
            args: call.args.clone(),
        };
        failpoint::hit(failpoint::BEFORE_REPORT);
        let decided = self.fleet.report(call.n, &report).map_err(stopped)?;
        failpoint::hit(failpoint::AFTER_REPORT);
        if let Some(done) = decided.done.clone().filter(|_| decided.decision == "answer") {
            let value = match &done.outcome {
                Outcome::Ok => done.result.clone().unwrap_or(Value::Null),
                Outcome::Error { message, .. } => Value::String(message.clone()),
            };
            if self.replaying {
                self.held.clear();
            }
            self.send(call.n, &done.outcome, value, done.ended_at.0);
            return Ok(());
        }
        // Lines before a call an earlier pass reported went out with it.
        if decided.decision != "run" {
            self.held.clear();
        }
        self.flush()?;
        match kind {
            CallKind::Step => self.child.send(&ToChild::RunStep(RunStep { n: call.n })),
            CallKind::Execute => {
                let body = gateway::Call { tool: call.tool, args: call.args };
                self.queue.push_back((call.n, Effect::Execute(body)));
            }
            CallKind::Agent => {
                let agent = agent_call(self.info.run, self.info.epoch, call.n, &decided);
                self.queue.push_back((call.n, Effect::Agent(agent, report)));
            }
        }
        self.pump();
        Ok(())
    }

    /// Ends the replay: the held lines are new.
    fn flush(&mut self) -> Result<(), Passed> {
        self.replaying = false;
        let held = std::mem::take(&mut self.held);
        if held.is_empty() {
            return Ok(());
        }
        self.fleet.logs(&held).map_err(stopped)
    }

    /// Starts waiting calls while `limits.parallel` has room, in `n` order.
    fn pump(&mut self) {
        let parallel = usize::try_from(self.info.limits.parallel.max(1)).unwrap_or(1);
        while self.in_flight.len() < parallel {
            let Some((n, effect)) = self.queue.pop_front() else { return };
            self.in_flight.insert(n);
            let (fleet, calls, tx, run) =
                (Arc::clone(&self.fleet), Arc::clone(&self.calls), self.tx.clone(), self.info.run);
            std::thread::spawn(move || {
                let done = match effect {
                    Effect::Execute(body) => execute(fleet.as_ref(), run, n, &body),
                    Effect::Agent(call, report) => {
                        agent(fleet.as_ref(), calls.as_ref(), call, &report)
                    }
                };
                let _ = tx.send(Event::Finished(n, done));
            });
        }
    }

    /// Reports call `n`'s end, then answers the child.
    fn answer(&mut self, n: u32, done: CallDone) -> Result<(), Passed> {
        failpoint::hit(failpoint::BEFORE_DONE);
        let ended = self.fleet.done(n, &done).map_err(stopped)?;
        failpoint::hit(failpoint::AFTER_DONE);
        let value = match &done.outcome {
            Outcome::Ok => done.result.unwrap_or(Value::Null),
            Outcome::Error { message, .. } => Value::String(message.clone()),
        };
        self.send(n, &done.outcome, value, ended.ended_at.0);
        Ok(())
    }

    fn send(&mut self, n: u32, outcome: &Outcome, value: Value, ended_at: i64) {
        let outcome = match outcome {
            Outcome::Ok => "ok".to_owned(),
            Outcome::Error { code, .. } => code.clone(),
        };
        self.answered += 1;
        self.child.send(&ToChild::Answer(ProcAnswer { n, outcome, value, ended_at }));
    }

    /// Reports the run's end; the pass is over either way.
    fn end(&mut self, end: RunEnd) -> Result<(), Passed> {
        self.child.kill();
        match self.fleet.end(&end) {
            Ok(()) => Err(Passed::Ended(end)),
            Err(f) => Err(stopped(f)),
        }
    }
}

fn stopped(f: Failure) -> Passed {
    match f {
        Failure::Stop(code) | Failure::Refused(code) | Failure::Unavailable(code) => {
            Passed::Stopped(code)
        }
    }
}

/// The run's end from the child's `done` line: its result, or its error
/// by the class the sandbox gave it (`procedure.js`).
fn ended(done: Done) -> RunEnd {
    match (done.value, done.error) {
        (_, Some(error)) => {
            let (code, message) = ["script_invalid", "bad_result", "script_error"]
                .into_iter()
                .find_map(|c| error.strip_prefix(&format!("{c}: ")).map(|m| (c, m.to_owned())))
                .unwrap_or(("script_error", error));
            RunEnd::Error { error: RunError { code: code.into(), message } }
        }
        (value, None) => RunEnd::Ok { ok: true, result: value.unwrap_or(Value::Null) },
    }
}

/// A script's `execute`: the gateway's answer as the call's end; `Err`
/// when fleetd stops the pass.
fn execute(fleet: &dyn Fleet, run: u64, n: u32, body: &gateway::Call) -> Result<CallDone, String> {
    Ok(match fleet.execute(run, n, body) {
        Ok(a) if a.outcome == daffy_core::codemode::CallOutcome::Ok => {
            CallDone { outcome: Outcome::Ok, result: Some(a.value) }
        }
        Ok(a) => {
            let message = a.value.as_str().map_or_else(|| a.value.to_string(), str::to_owned);
            CallDone {
                outcome: Outcome::Error { code: a.outcome.as_str().into(), message },
                result: None,
            }
        }
        Err(Failure::Stop(code) | Failure::Unavailable(code)) => return Err(code),
        Err(Failure::Refused(text)) => CallDone {
            outcome: Outcome::Error { code: "refused".into(), message: text },
            result: None,
        },
    })
}

/// An agent call to its end. A crash runs it again once, with a new log
/// (fleetd's `RunAgain`); a second is `call_failed`.
fn agent(
    fleet: &dyn Fleet,
    calls: &dyn Calls,
    mut call: AgentCall,
    report: &Report,
) -> Result<CallDone, String> {
    let mut logs = Vec::new();
    loop {
        logs.push(call.path());
        match calls.run(&call) {
            Ok(outcome) => return Ok(agent_done(&call, &outcome)),
            // Killed at the pass's end: no crash, and nothing to report.
            Err(exit) if calls.stopped() => return Err(exit),
            Err(exit) if logs.len() >= 2 => {
                let message = format!(
                    "call {} crashed twice: {exit}. Its logs: {}.",
                    call.n,
                    logs.join(", ")
                );
                return Ok(failed("call_failed", message));
            }
            Err(_) => {}
        }
        // The same call reported again: a `Started` agent, so `RunAgain`.
        match fleet.report(call.n, report) {
            Ok(decided) if decided.runs() => {
                call = agent_call(call.run, call.epoch, call.n, &decided);
            }
            Ok(decided) => {
                return Ok(failed(
                    "call_failed",
                    format!("fleetd answered {} to a rerun", decided.decision),
                ));
            }
            Err(Failure::Stop(code) | Failure::Unavailable(code)) => return Err(code),
            Err(Failure::Refused(text)) => return Ok(failed("call_failed", text)),
        }
    }
}

fn agent_call(run: u64, epoch: u32, n: u32, decided: &Decided) -> AgentCall {
    AgentCall {
        run,
        epoch,
        n,
        tries: decided.tries.unwrap_or(1),
        definition: decided.definition.clone().unwrap_or_default(),
        prompt: decided.prompt.clone().unwrap_or_default(),
    }
}

fn agent_done(call: &AgentCall, outcome: &ChildOutcome) -> CallDone {
    match &outcome.end {
        End::Done { result, .. } => CallDone {
            outcome: Outcome::Ok,
            result: Some(agent_result(result, outcome, &call.path())),
        },
        End::Failed { reason, .. } | End::Ended { reason, .. } => {
            failed("call_failed", reason.clone())
        }
        End::Lost { .. } => failed("call_failed", format!("call {} was lost", call.n)),
    }
}

fn failed(code: &str, message: String) -> CallDone {
    CallDone { outcome: Outcome::Error { code: code.into(), message }, result: None }
}

//! One `codemode` step from agentd's side (`core/codemode.md`,
//! "Functions"): the journal, the child, each call's journal events and its
//! send, the parallel limit, the timeout, and the output.
//!
//! A call's `gateway_call_started` commits before it is sent, and its
//! `gateway_call_completed` before the child gets the answer. A rerun
//! replays the script against the journal ([`Journal::decide`]): a logged
//! answer goes back with no request, a call in flight at a crash is sent
//! again with the same key. Calls in flight when the script stops still get
//! their answers logged, and a call that never got one is closed with
//! `unknown`, so every started call is completed when the step completes
//! (invariant 5).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use daffy_core::codemode::gateway::{self, Answer};
use daffy_core::codemode::{CallError, CallOutcome, Diverged, Journal, Replay, args_hash};
use daffy_core::log::payloads::GatewayCallStarted;
use daffy_core::log::{EventKind, NewEvent, StepLink, Store};
use daffy_core::step::{IdemKey, text};
use daffy_core::tools::{Ended, Output, StepCtx, ToolError};
use daffy_core::units::format_duration;
use daffy_core::{Seq, failpoint};

use super::RUNTIME;
use super::child::{Child, Heard, Launch};
use super::gateway::{Gateway, Reply};
use super::protocol::{self, Call, Done, FromChild, Start, ToChild};

/// The most console text a script keeps; later lines are counted, not
/// kept. The step caps what the model sees far below it.
const MAX_KEPT: usize = 16 << 20;

/// `tools.codemode.*` and `limits.fleetd_wait`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Settings {
    pub timeout: Duration,
    pub memory_max: u64,
    pub max_calls: u32,
    pub parallel: u32,
    /// An outage this long raises `fleetd_unreachable`.
    pub alert_after: Duration,
}

/// What one script runs on.
pub(super) struct Script<'a> {
    pub store: &'a Arc<Mutex<Store>>,
    pub gateway: Option<&'a Gateway>,
    pub launch: &'a Launch,
    pub settings: &'a Settings,
}

impl Script<'_> {
    /// Runs `script` as step `ctx.step_id`, attempt `ctx.attempt`.
    ///
    /// # Errors
    ///
    /// How the step ends when the script did not return.
    pub fn run(&self, script: &str, ctx: &StepCtx<'_>) -> Result<Output, Ended> {
        let (journal, start) = self.prepare(script, ctx.step_id)?;
        let (tx, rx) = mpsc::channel();
        let child = Child::start(self.launch, tx.clone(), Event::Child)
            .map_err(|e| failed(format!("script runtime failed: cannot start the child: {e}")))?;
        let mut run = Run {
            script: self,
            step_id: ctx.step_id,
            attempt: ctx.attempt,
            journal,
            child,
            tx,
            rx,
            console: Console::default(),
            queue: VecDeque::new(),
            in_flight: BTreeSet::new(),
            waiting: BTreeSet::new(),
            done: None,
            ended: false,
            stop: None,
            refused: BTreeMap::new(),
        };
        run.child.send(&ToChild::Start(start));
        run.drive();
        run.end()
    }

    /// Steps 1 and 2: the journal, its runtime, and the start line.
    fn prepare(&self, script: &str, step_id: Seq) -> Result<(Journal, Start), Ended> {
        let read = || -> Result<_, String> {
            let store = self.store.lock().map_err(|_| "the store lock is poisoned".to_owned())?;
            let journal = Journal::read(store.db(), step_id).map_err(|e| e.to_string())?;
            let agent = store.agent().map_err(|e| e.to_string())?;
            let first = store.read(step_id..=step_id).map_err(|e| e.to_string())?;
            Ok((journal, agent, first.first().map(|e| e.ts)))
        };
        let (journal, agent, first) =
            read().map_err(|e| failed(format!("cannot read the step's journal: {e}")))?;
        if let Err(changed) = journal.check_runtime(RUNTIME) {
            self.close(&journal)?;
            return Err(Ended::Interrupted(changed.to_string()));
        }
        let key = IdemKey::step(agent.name, agent.epoch, step_id);
        let s = self.settings;
        let start = Start {
            script: script.to_owned(),
            plugin: None,
            procedure: None,
            seed: protocol::seed(&key.to_string()),
            now_ms: first.map_or(0, |ts| ts.0),
            memory_max: s.memory_max,
            timeout_ms: u64::try_from(s.timeout.as_millis()).unwrap_or(u64::MAX),
        };
        Ok((journal, start))
    }

    /// Closes the journal's open calls, `unknown`, in one transaction: a
    /// step that sends none of them completes with each answered
    /// (invariant 5).
    fn close(&self, journal: &Journal) -> Result<(), Ended> {
        let mut store =
            self.store.lock().map_err(|_| failed("the store lock is poisoned".into()))?;
        store
            .transaction(|tx| {
                for call in journal.close() {
                    let step = StepLink::Of(call.step_id);
                    tx.append(NewEvent::new(EventKind::GatewayCallCompleted(call)).step(step))?;
                }
                Ok(())
            })
            .map_err(|e| failed(format!("cannot write the log: {e}")))
    }
}

fn failed(text: String) -> Ended {
    Ended::Failed(ToolError(text))
}

/// What reaches the driver.
#[derive(Debug)]
enum Event {
    Child(Heard),
    /// fleetd's reply to call `n`, `ms` after the first try.
    Answered {
        n: u32,
        reply: Reply<Answer>,
        ms: u64,
    },
    /// Call `n` waits for an unreachable fleetd (`true`), or no longer.
    Waiting {
        n: u32,
        waiting: bool,
    },
}

/// Why the script stopped before its own end.
#[derive(Debug)]
enum Stop {
    /// `tools.codemode.timeout` of wall time passed.
    TimedOut,
    Diverged(Diverged),
    /// fleetd refused a call: its reason.
    Refused(String),
    /// fleetd rejected call `n`: the text.
    Rejected(u32, String),
    /// A call, and agentd has no `--fleetd`.
    NoGateway,
    /// The child or the log failed.
    Failed(String),
}

struct Run<'a> {
    script: &'a Script<'a>,
    step_id: Seq,
    attempt: u32,
    journal: Journal,
    child: Child,
    tx: Sender<Event>,
    rx: Receiver<Event>,
    console: Console,
    /// Calls to send, once fewer than `parallel` are in flight.
    queue: VecDeque<Call>,
    in_flight: BTreeSet<u32>,
    /// Calls in flight that wait for an unreachable fleetd: the timeout
    /// stands still while any does.
    waiting: BTreeSet<u32>,
    done: Option<Done>,
    /// The child's stdout ended.
    ended: bool,
    stop: Option<Stop>,
    /// Calls that fleetd refused or rejected: they did not run.
    refused: BTreeMap<u32, String>,
}

impl Run<'_> {
    /// Until the child ended and no call is in flight.
    fn drive(&mut self) {
        let mut left = self.script.settings.timeout;
        let (mut last, mut paused) = (Instant::now(), false);
        while !(self.ended && self.in_flight.is_empty()) {
            // The time since the last event counts unless a call waited.
            let now = Instant::now();
            if !paused {
                left = left.saturating_sub(now - last);
            }
            (last, paused) = (now, !self.waiting.is_empty());
            let timing = self.stop.is_none() && !self.ended && !paused;
            if timing && left.is_zero() {
                self.halt(Stop::TimedOut);
                continue;
            }
            let event = if timing {
                match self.rx.recv_timeout(left) {
                    Ok(e) => e,
                    Err(RecvTimeoutError::Timeout) => continue,
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            } else {
                match self.rx.recv() {
                    Ok(e) => e,
                    Err(_) => return,
                }
            };
            self.on(event);
        }
    }

    fn on(&mut self, event: Event) {
        match event {
            Event::Child(Heard::Line(FromChild::Call(call))) if self.stop.is_none() => {
                self.on_call(call);
            }
            Event::Child(Heard::Line(FromChild::Call(_) | FromChild::StepDone(_))) => {}
            Event::Child(Heard::Line(FromChild::Log(log))) => self.console.push(log.line),
            Event::Child(Heard::Line(FromChild::Done(done))) => self.done = Some(done),
            Event::Child(Heard::End(error)) => {
                self.ended = true;
                if self.done.is_none() && self.stop.is_none() {
                    self.child.kill();
                    let error = error.unwrap_or_else(|| match self.child.stderr() {
                        e if e.is_empty() => "the child ended with no done line".into(),
                        e => e,
                    });
                    self.stop = Some(Stop::Failed(error));
                }
            }
            Event::Answered { n, reply, ms } => {
                self.in_flight.remove(&n);
                self.waiting.remove(&n);
                self.on_reply(n, reply, ms);
                self.pump();
            }
            Event::Waiting { n, waiting } => {
                if waiting && self.in_flight.contains(&n) {
                    self.waiting.insert(n);
                } else {
                    self.waiting.remove(&n);
                }
            }
        }
    }

    /// Step 3 for one `call` line.
    fn on_call(&mut self, call: Call) {
        let max = self.script.settings.max_calls;
        if call.n > max {
            let error = CallError::ToolError {
                text: format!("the script made more than {max} calls. Split the work."),
            };
            return self.answer(call.n, Answer::failed(&error));
        }
        let decided = match self.journal.decide(call.n, &call.tool, &args_hash(&call.args)) {
            Replay::Logged(done) => Ok(Answer::from(done)),
            Replay::Diverged(d) => Err(Some(d)),
            Replay::Resend(_) | Replay::New => Err(None),
        };
        match decided {
            Ok(answer) => self.answer(call.n, answer),
            Err(Some(d)) => self.halt(Stop::Diverged(d)),
            Err(None) if self.script.gateway.is_none() => self.halt(Stop::NoGateway),
            Err(None) => {
                self.queue.push_back(call);
                self.pump();
            }
        }
    }

    /// Sends queued calls while fewer than `parallel` are in flight. A new
    /// call's `gateway_call_started` commits first (invariant 1).
    fn pump(&mut self) {
        let width = usize::try_from(self.script.settings.parallel.max(1)).unwrap_or(1);
        while self.stop.is_none() && self.in_flight.len() < width {
            let Some(call) = self.queue.pop_front() else { return };
            let Some(gateway) = self.script.gateway else { return };
            let logged = if self.journal.get(call.n).is_none() {
                let started = GatewayCallStarted {
                    step_id: self.step_id,
                    attempt: self.attempt,
                    n: call.n,
                    tool: call.tool.clone(),
                    args_hash: args_hash(&call.args),
                    args: call.args.clone(),
                    runtime: RUNTIME.to_owned(),
                };
                self.log(&EventKind::GatewayCallStarted(started))
            } else {
                self.last_seq()
            };
            let logged = match logged {
                Ok(seq) => seq,
                Err(e) => return self.halt(Stop::Failed(e)),
            };
            failpoint::hit(failpoint::BEFORE_CALL);
            self.in_flight.insert(call.n);
            self.send(gateway.clone(), call, logged);
        }
    }

    /// Sends `call` on the runtime once fleetd has the log up to `logged`;
    /// its reply comes back as an event.
    fn send(&self, gateway: Gateway, call: Call, logged: Seq) {
        let (tx, n) = (self.tx.clone(), call.n);
        let key = (self.step_id, self.attempt, n, logged);
        let alert_after = self.script.settings.alert_after;
        let body = gateway::Call { tool: call.tool, args: call.args };
        let runtime = gateway.runtime().clone();
        runtime.spawn(async move {
            let started = Instant::now();
            let told = tx.clone();
            let waiting = move |waiting| {
                let _ = told.send(Event::Waiting { n, waiting });
            };
            let reply = gateway.call(key, &body, alert_after, &waiting).await;
            let ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            let _ = tx.send(Event::Answered { n, reply, ms });
        });
    }

    /// fleetd's reply to call `n`: an answer is logged, then goes to the
    /// child; a refusal or a rejection stops the script.
    fn on_reply(&mut self, n: u32, reply: Reply<Answer>, ms: u64) {
        match reply {
            Reply::Ok(answer) => {
                failpoint::hit(failpoint::AFTER_CALL);
                let completed = answer.clone().completed(self.step_id, n, ms);
                if let Err(e) = self.log(&EventKind::GatewayCallCompleted(completed)) {
                    return self.halt(Stop::Failed(e));
                }
                if self.stop.is_none() {
                    self.answer(n, answer);
                }
            }
            Reply::Refused(reason) => {
                self.refused.insert(n, format!("fleetd refused the call: {reason}"));
                self.halt(Stop::Refused(reason));
            }
            Reply::Rejected(text) => {
                self.refused.insert(n, text.clone());
                self.halt(Stop::Rejected(n, text));
            }
        }
    }

    fn answer(&mut self, n: u32, answer: Answer) {
        self.child.send(&ToChild::Result(protocol::Answer::new(n, answer)));
    }

    /// Stops the script: the first reason stays. Calls in flight still
    /// get their answers logged; queued calls are not sent.
    fn halt(&mut self, stop: Stop) {
        if self.stop.is_none() {
            self.stop = Some(stop);
        }
        self.queue.clear();
        self.child.kill();
    }

    /// Appends `kind` to the step and commits it, then adds it to the
    /// journal: its seq.
    fn log(&mut self, kind: &EventKind) -> Result<Seq, String> {
        let event = NewEvent::new(kind.clone()).step(StepLink::Of(self.step_id));
        let mut store =
            self.script.store.lock().map_err(|_| "the store lock is poisoned".to_owned())?;
        let seq = store.append(event).map_err(|e| format!("cannot write the log: {e}"))?;
        self.journal.apply(kind).map_err(|e| e.to_string())?;
        Ok(seq)
    }

    /// The log's last seq: a call logged by an earlier attempt is below it.
    fn last_seq(&self) -> Result<Seq, String> {
        let store =
            self.script.store.lock().map_err(|_| "the store lock is poisoned".to_owned())?;
        store.last_seq().map_err(|e| format!("cannot read the log: {e}"))
    }

    /// Step 4: closes every call with no answer, then the output.
    fn end(mut self) -> Result<Output, Ended> {
        let ran = self.ran();
        for mut call in self.journal.close() {
            if let Some(text) = self.refused.get(&call.n) {
                call.result = text.clone().into();
            }
            self.log(&EventKind::GatewayCallCompleted(call)).map_err(failed)?;
        }
        let timeout = format!("timed out after {}", format_duration(self.script.settings.timeout));
        let timed_out = format!("{timeout}. Calls that ran: {ran}");
        match (self.stop, self.done) {
            (Some(Stop::TimedOut), _) => Err(failed(self.console.with_error(&timed_out))),
            (Some(Stop::Diverged(d)), _) => Err(failed(d.to_string())),
            (Some(Stop::Refused(reason)), _) => {
                let text = format!(
                    "{}. Calls that ran: {ran}.",
                    text::blocked_by_fleetd(&reason).trim_end_matches('.')
                );
                Err(Ended::Refused { text, reason })
            }
            (Some(Stop::Rejected(n, text)), _) => {
                Err(failed(format!("gateway call {n} failed: {text}. Calls that ran: {ran}.")))
            }
            (Some(Stop::NoGateway), _) => Err(failed(
                "execute needs fleetd's gateway, and agentd runs with no --fleetd \
                 (daffy.fleetdUrl on a VM). Run the script on the agent's VM."
                    .into(),
            )),
            (Some(Stop::Failed(e)), _) => Err(failed(format!("script runtime failed: {e}"))),
            (None, Some(Done { error: Some(e), .. })) if e == timeout => {
                Err(failed(self.console.with_error(&timed_out)))
            }
            (None, Some(Done { error: Some(e), .. })) => Err(failed(self.console.with_error(&e))),
            (None, Some(Done { value, error: None })) => {
                Ok(Output::text(self.console.with_return(value.as_ref())))
            }
            (None, None) => Err(failed("script runtime failed: no done line".into())),
        }
    }

    /// The calls as the step's texts list them, but those fleetd refused.
    fn ran(&self) -> String {
        let calls: Vec<String> = self
            .journal
            .entries()
            .filter(|e| !self.refused.contains_key(&e.started.n))
            .map(|e| {
                let outcome = e.completed.as_ref().map_or(CallOutcome::Unknown, |c| c.outcome);
                format!("{} {} {outcome}", e.started.n, e.started.tool)
            })
            .collect();
        if calls.is_empty() { "none".into() } else { calls.join(", ") }
    }
}

/// The script's console lines, kept up to [`MAX_KEPT`] bytes.
#[derive(Default)]
struct Console {
    lines: Vec<String>,
    bytes: usize,
    dropped: u64,
}

impl Console {
    fn push(&mut self, line: String) {
        if self.bytes + line.len() > MAX_KEPT {
            self.dropped += 1;
            return;
        }
        self.bytes += line.len() + 1;
        self.lines.push(line);
    }

    fn text(&self, last: Option<String>) -> String {
        let mut out = self.lines.clone();
        if self.dropped > 0 {
            out.push(format!(
                "... {} more console lines not kept: the output passed {} MB",
                self.dropped,
                MAX_KEPT >> 20
            ));
        }
        out.extend(last);
        out.join("\n")
    }

    /// The lines, then `return: <json>` for a value.
    fn with_return(&self, value: Option<&serde_json::Value>) -> String {
        self.text(value.map(|v| format!("return: {v}")))
    }

    /// The lines, then `error: <text>`.
    fn with_error(&self, error: &str) -> String {
        self.text(Some(format!("error: {error}")))
    }
}

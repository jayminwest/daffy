//! The `QuickJS` sandbox (`core/codemode.md`, "Script environment"): runs one
//! script against a [`Wire`] to agentd and decides when each answer reaches
//! it. The script runs as an async function body in a context whose only
//! additions are `execute`, `ToolError` and `console` (`prelude.js`).
//!
//! Determinism: `Date` is frozen at `now_ms` (its text in UTC),
//! `Math.random` is a PRNG from `seed`, and the answer to call `n` settles
//! its promise only after calls `1..n-1` settled, each followed by every
//! job it enabled. What the script does is thus a function of the script
//! and the answers, never of when the answers arrive.
//!
//! Limits: the runtime's memory limit, and an interrupt when the script has
//! run JavaScript for `timeout_ms` (waits for answers do not count).

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use daffy_core::units::format_duration;
use rquickjs::{Coerced, Context, Ctx, Function, Object, Persistent, Runtime};
use serde_json::Value;

use super::memory::Limited;
use daffy_core::procedure::journal::CallKind;

use super::protocol::{Answer, Call, Done, FromChild, Log, ProcIn, Start, Stream};

/// The script runtime and its version, for `gateway_call_started.runtime`.
/// A replay with another runtime does not run (`core/codemode.md`,
/// "Replay"). Bump `sandbox-<n>` with any change to `prelude.js` or to this
/// file's order of answers; the rquickjs version follows `Cargo.lock`.
pub const RUNTIME: &str = "rquickjs-0.15.0/sandbox-3";

const PRELUDE: &str = include_str!("prelude.js");
/// What a plug-in runs after the prelude (`core/harness.md`, "Sandbox").
const PLUGIN: &str = include_str!("plugin.js");

/// The child's side of the pipe to agentd.
pub trait Wire {
    /// Sends one line.
    ///
    /// # Errors
    ///
    /// The pipe's error, as text.
    fn send(&mut self, line: &FromChild) -> Result<(), String>;

    /// The next answer.
    ///
    /// # Errors
    ///
    /// The pipe's error, its end, or a line that is not an answer.
    fn receive(&mut self) -> Result<Answer, String>;

    /// The next line to a procedure (`core/procedure.md`, "The runner").
    ///
    /// # Errors
    ///
    /// As [`Wire::receive`]; a wire that carries no procedure.
    fn receive_proc(&mut self) -> Result<ProcIn, String> {
        Err("this wire carries no procedure".into())
    }
}

/// Runs `start.script` to its end and sends the `done` line.
///
/// # Errors
///
/// The runtime failed (it could not start, or the wire broke): the child
/// exits non-zero and agentd ends the step `script runtime failed`.
pub fn run(start: &Start, wire: Box<dyn Wire>) -> Result<Done, String> {
    let shared = Rc::new(Shared {
        wire: RefCell::new(wire),
        calls: Cell::new(0),
        finished: RefCell::new(None),
        broken: RefCell::new(None),
        rng: Cell::new(start.seed),
    });
    let done = match &start.procedure {
        Some(procedure) => {
            let prelude = Start { script: super::procedure::NEVER.into(), ..start.clone() };
            super::procedure::drive(Sandbox::new(&prelude, &shared)?, procedure, start.now_ms)?
        }
        None => Sandbox::new(start, &shared)?.run()?,
    };
    shared.wire.borrow_mut().send(&FromChild::Done(done.clone()))?;
    Ok(done)
}

/// What the driver and the host functions share.
pub(super) struct Shared {
    pub(super) wire: RefCell<Box<dyn Wire>>,
    /// Calls made: the last `n`.
    pub(super) calls: Cell<u32>,
    /// The script's end, once its body settled.
    pub(super) finished: RefCell<Option<Done>>,
    /// The wire's error: the interrupt handler stops the script.
    broken: RefCell<Option<String>>,
    rng: Cell<u64>,
}

impl Shared {
    pub(super) fn send(&self, line: &FromChild) {
        if self.broken.borrow().is_some() {
            return;
        }
        if let Err(e) = self.wire.borrow_mut().send(line) {
            *self.broken.borrow_mut() = Some(e);
        }
    }

    fn call(&self, kind: Option<CallKind>, tool: String, args: &str) -> u32 {
        let n = self.calls.get() + 1;
        self.calls.set(n);
        let args = serde_json::from_str(args).unwrap_or(Value::Null);
        self.send(&FromChild::Call(Call { n, kind, tool, args }));
        n
    }

    pub(super) fn finish(&self, ok: bool, text: Option<String>) {
        let mut finished = self.finished.borrow_mut();
        if finished.is_some() {
            return;
        }
        *finished = Some(match (ok, text) {
            (true, None) => Done::default(),
            (true, Some(json)) => match serde_json::from_str(&json) {
                Ok(value) => Done { value: Some(value), error: None },
                Err(e) => Done::error(format!("the return value is not JSON: {e}")),
            },
            (false, text) => Done::error(text.unwrap_or_default()),
        });
    }

    /// splitmix64: the next number in `[0, 1)`.
    #[expect(clippy::cast_precision_loss, reason = "53 bits fit an f64 exactly")]
    fn random(&self) -> f64 {
        let mut z = self.rng.get().wrapping_add(0x9E37_79B9_7F4A_7C15);
        self.rng.set(z);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        (z >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// The script's limits: the time it has run JavaScript, and memory.
struct Budget {
    limit: Duration,
    spent: Cell<Duration>,
    since: Cell<Option<Instant>>,
    fired: Cell<bool>,
    /// The allocator refused an allocation past `memory_max`.
    memory_hit: Rc<Cell<bool>>,
}

impl Budget {
    /// A limit stopped the script.
    fn stopped(&self) -> bool {
        self.fired.get() || self.memory_hit.get()
    }

    /// Runs `f` as JavaScript time.
    fn run<T>(&self, f: impl FnOnce() -> T) -> T {
        let start = Instant::now();
        self.since.set(Some(start));
        let out = f();
        self.since.set(None);
        self.spent.set(self.spent.get() + start.elapsed());
        out
    }

    /// The interrupt handler's test: memory ran out, or JavaScript runs and
    /// the time is up.
    fn over(&self) -> bool {
        if self.memory_hit.get() {
            return true;
        }
        let over = self.since.get().is_some_and(|t| self.spent.get() + t.elapsed() > self.limit);
        if over {
            self.fired.set(true);
        }
        over
    }
}

pub(super) struct Sandbox {
    pub(super) shared: Rc<Shared>,
    budget: Rc<Budget>,
    memory_max: u64,
    // Drop order: the saved functions before their context, which holds the runtime.
    settle: Option<Persistent<Function<'static>>>,
    /// The prelude's `end`: the calls whose rejection nothing took.
    end: Option<Persistent<Function<'static>>>,
    ctx: Context,
}

impl Sandbox {
    fn new(start: &Start, shared: &Rc<Shared>) -> Result<Self, String> {
        let budget = Rc::new(Budget {
            limit: Duration::from_millis(start.timeout_ms),
            spent: Cell::new(Duration::ZERO),
            since: Cell::new(None),
            fired: Cell::new(false),
            memory_hit: Rc::default(),
        });
        let failed = |e: rquickjs::Error| format!("cannot start QuickJS: {e}");
        let memory = Limited::new(start.memory_max, Rc::clone(&budget.memory_hit));
        let rt = Runtime::new_with_alloc(memory).map_err(failed)?;
        let ctx = Context::full(&rt).map_err(failed)?;
        let (b, s) = (Rc::clone(&budget), Rc::clone(shared));
        rt.set_interrupt_handler(Some(Box::new(move || {
            b.over() || s.broken.try_borrow().is_ok_and(|e| e.is_some())
        })));
        let shared = Rc::clone(shared);
        let mut sandbox =
            Self { shared, budget, memory_max: start.memory_max, settle: None, end: None, ctx };
        let hooks = sandbox.slice(|ctx, shared| {
            let prelude: Function = ctx.eval(PRELUDE)?;
            let api: Object =
                prelude.call((host(ctx, shared)?, start.script.as_str(), start.now_ms))?;
            let settle: Function = api.get("settle")?;
            let end: Function = api.get("end")?;
            Ok((Persistent::save(ctx, settle), Persistent::save(ctx, end)))
        })?;
        if let Some((settle, end)) = hooks {
            sandbox.settle = Some(settle);
            sandbox.end = Some(end);
        }
        if let Some(plugin) = &start.plugin {
            // It finishes first, before the job of the prelude's empty script.
            let input = plugin.input.to_string();
            sandbox.slice(|ctx, shared| {
                let run: Function = ctx.eval(PLUGIN)?;
                run.call::<_, ()>((host(ctx, shared)?, plugin.source.as_str(), input.as_str()))
            })?;
        }
        Ok(sandbox)
    }

    /// A limit stopped the script.
    pub(super) fn stopped(&self) -> bool {
        self.budget.stopped()
    }

    /// Answers in call order until the script ends.
    fn run(mut self) -> Result<Done, String> {
        let mut early: BTreeMap<u32, Answer> = BTreeMap::new();
        let mut settled = 0;
        loop {
            self.drain();
            let made = self.shared.calls.get();
            if self.settle.is_none() || self.budget.stopped() || settled == made {
                let done = self.ended()?;
                return Ok(self.unhandled(done));
            }
            let n = settled + 1;
            let answer = loop {
                if let Some(a) = early.remove(&n) {
                    break a;
                }
                let a = self.shared.wire.borrow_mut().receive()?;
                if a.n < n || a.n > made || early.contains_key(&a.n) {
                    return Err(format!("an answer to call {} that is not in flight", a.n));
                }
                early.insert(a.n, a);
            };
            settled = n;
            let json = answer.value.to_string();
            let Some(settle) = self.settle.take() else { return self.ended() };
            self.settle = self.slice(|ctx, _| {
                settle.clone().restore(ctx)?.call::<_, ()>((
                    n,
                    answer.outcome.as_str(),
                    json.as_str(),
                ))?;
                Ok(settle)
            })?;
        }
    }

    /// `done`, unless the script returned while an `execute` it made failed
    /// and nothing took the rejection: then the script fails, naming each
    /// one (`core/codemode.md`, "Output"). The prelude is asked once the
    /// body settled and every call is answered, so a handler the script
    /// attached in between has run.
    fn unhandled(&mut self, done: Done) -> Done {
        if done.error.is_some() || self.budget.stopped() {
            return done;
        }
        let Some(end) = self.end.clone() else { return done };
        let text = self.slice(|ctx, _| end.restore(ctx)?.call::<_, String>(()));
        match text {
            Ok(Some(text)) if !text.is_empty() => Done::error(text),
            _ => done,
        }
    }

    /// Runs every pending job. An exception ends the script.
    pub(super) fn drain(&mut self) {
        let pending = self.budget.run(|| {
            self.ctx.with(|ctx| {
                ctx.drain_jobs().map_err(|e| match e.into_value(&ctx) {
                    Ok(v) => text(&v),
                    Err(e) => format!("an exception that has no text: {e}"),
                })
            })
        });
        if let Err(text) = pending {
            self.settle = None;
            self.shared.finish(false, Some(text));
        }
    }

    /// Runs `f` in the context as JavaScript time. An exception ends the
    /// script: `None`, and the end is set.
    pub(super) fn slice<T>(
        &mut self,
        f: impl FnOnce(&Ctx<'_>, &Rc<Shared>) -> rquickjs::Result<T>,
    ) -> Result<Option<T>, String> {
        let shared = Rc::clone(&self.shared);
        let out = self.budget.run(|| {
            self.ctx.with(|ctx| match f(&ctx, &shared) {
                Ok(v) => Ok(v),
                Err(rquickjs::Error::Exception) => Err(describe(&ctx)),
                Err(e) => Err(e.to_string()),
            })
        });
        if let Some(e) = self.shared.broken.borrow().clone() {
            return Err(e);
        }
        match out {
            Ok(v) => Ok(Some(v)),
            Err(text) => {
                self.shared.finish(false, Some(text));
                Ok(None)
            }
        }
    }

    /// The script's end: the wire's error, the timeout, or its body's end
    /// (an error when nothing is left that could settle the body).
    pub(super) fn ended(&self) -> Result<Done, String> {
        if let Some(e) = self.shared.broken.borrow().clone() {
            return Err(e);
        }
        if self.budget.memory_hit.get() {
            return Ok(Done::error(format!("script used more than {}", size(self.memory_max))));
        }
        if self.budget.fired.get() {
            let t = format_duration(self.budget.limit);
            return Ok(Done::error(format!("timed out after {t}")));
        }
        Ok(self
            .shared
            .finished
            .borrow()
            .clone()
            .unwrap_or_else(|| Done::error("the script awaits a promise that nothing settles")))
    }
}

/// The host functions the prelude closes over.
pub(super) fn host<'js>(ctx: &Ctx<'js>, shared: &Rc<Shared>) -> rquickjs::Result<Object<'js>> {
    let host = Object::new(ctx.clone())?;
    let s = Rc::clone(shared);
    host.set(
        "call",
        Function::new(ctx.clone(), move |tool: String, args: String| s.call(None, tool, &args))?,
    )?;
    let s = Rc::clone(shared);
    let proc_call = move |kind: String, name: String, args: String| {
        s.call(kind.parse::<CallKind>().ok(), name, &args)
    };
    host.set("proc_call", Function::new(ctx.clone(), proc_call)?)?;
    let s = Rc::clone(shared);
    let log = move |err: bool, line: String| {
        let stream = if err { Stream::Err } else { Stream::Out };
        s.send(&FromChild::Log(Log { stream, line }));
    };
    host.set("log", Function::new(ctx.clone(), log)?)?;
    let s = Rc::clone(shared);
    host.set("random", Function::new(ctx.clone(), move || s.random())?)?;
    let s = Rc::clone(shared);
    let finish = move |ok: bool, text: Option<String>| s.finish(ok, text);
    host.set("finish", Function::new(ctx.clone(), finish)?)?;
    Ok(host)
}

/// The pending exception as text: an Error as `Name: message`.
pub(super) fn describe(ctx: &Ctx<'_>) -> String {
    text(&ctx.catch())
}

/// The text of a thrown value.
fn text(e: &rquickjs::Value<'_>) -> String {
    e.get::<Coerced<String>>()
        .map_or_else(|e| format!("an exception that has no text: {e}"), |s| s.0)
}

/// `memory_max` as the definition writes it: `256MB`.
fn size(bytes: u64) -> String {
    for (unit, factor) in [("GB", 1u64 << 30), ("MB", 1 << 20), ("KB", 1 << 10)] {
        if bytes >= factor && bytes.is_multiple_of(factor) {
            return format!("{}{unit}", bytes / factor);
        }
    }
    format!("{bytes} bytes")
}

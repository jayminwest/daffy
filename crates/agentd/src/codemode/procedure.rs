//! A procedure in the sandbox (`core/procedure.md`, "Script environment",
//! "The runner"), the child's side: the file as an ES module, its default
//! export called with `input`, and `agent`, `step` and `execute` as
//! calls on the wire (`procedure.js`).
//!
//! Answers settle in call order, as a codemode script's. A step's `fn`
//! runs when the runner says so (its entry is `Started`) and when its
//! turn comes, after calls `1..n-1` settled and every job they enabled
//! ran: nothing else runs while it does, so it sees the same state on every
//! pass. Its end goes back as a `step_done` line; its answer follows.

use std::collections::BTreeMap;

use rquickjs::{Function, Module, Object, Persistent};
use serde_json::Value;

use super::protocol::{Done, FromChild, ProcIn, ProcStart, StepDone};
use super::sandbox::{Sandbox, describe, host};

/// The procedure runtime: the sandbox's, and this file's with
/// `procedure.js`. Bump `procedure-<n>` with any change to either.
pub const RUNTIME: &str = "rquickjs-0.14.0/sandbox-2/procedure-1";

const PROCEDURE: &str = include_str!("procedure.js");

/// The prelude's script in a procedure: it never settles, so only the
/// module's default export ends the run.
pub(super) const NEVER: &str = "await new Promise(function () {});";

/// The module's name in errors.
const NAME: &str = "procedure.js";

/// Runs the procedure `p` in `sb` (whose prelude ran) to its end.
///
/// # Errors
///
/// The wire broke, or a line came that is not in flight.
pub(super) fn drive(mut sb: Sandbox, p: &ProcStart, started_at: i64) -> Result<Done, String> {
    let input = p.input.to_string();
    let api = sb.slice(|ctx, shared| {
        let f: Function = ctx.eval(PROCEDURE)?;
        let api: Object = f.call((host(ctx, shared)?, input.as_str(), started_at))?;
        Ok(Persistent::save(ctx, api))
    })?;
    let Some(api) = api else { return sb.ended() };
    let source = p.source.clone();
    let a = api.clone();
    sb.slice(|ctx, shared| {
        let module = match Module::declare(ctx.clone(), NAME, source) {
            Ok(m) => m,
            Err(rquickjs::Error::Exception) => {
                shared.finish(false, Some(format!("script_invalid: {}", describe(ctx))));
                return Ok(());
            }
            Err(e) => {
                shared.finish(false, Some(format!("script_invalid: {e}")));
                return Ok(());
            }
        };
        let (module, evaluated) = module.eval()?;
        let start: Function = a.restore(ctx)?.get("start")?;
        start.call::<_, ()>((evaluated, module.namespace()?))
    })?;
    let mut early: BTreeMap<u32, ProcIn> = BTreeMap::new();
    let mut settled = 0;
    loop {
        sb.drain();
        let made = sb.shared.calls.get();
        if sb.shared.finished.borrow().is_some() || sb.stopped() || settled == made {
            return sb.ended();
        }
        let n = settled + 1;
        let line = loop {
            if let Some(line) = early.remove(&n) {
                break line;
            }
            let line = sb.shared.wire.borrow_mut().receive_proc()?;
            let k = line.n();
            if k < n || k > made || early.contains_key(&k) {
                return Err(format!("an answer to call {k} that is not in flight"));
            }
            early.insert(k, line);
        };
        match line {
            ProcIn::RunStep(_) => run_step(&mut sb, &api, n)?,
            ProcIn::Answer(a) => {
                settled = n;
                let json = a.value.to_string();
                sb.slice(|ctx, _| {
                    let settle: Function = api.clone().restore(ctx)?.get("settle")?;
                    settle.call::<_, ()>((n, a.outcome.as_str(), json.as_str(), a.ended_at))
                })?;
            }
        }
    }
}

/// Step `n`'s `fn`, every job it enables, then its `step_done` line.
fn run_step(sb: &mut Sandbox, api: &Persistent<Object<'static>>, n: u32) -> Result<(), String> {
    sb.slice(|ctx, _| {
        let run: Function = api.clone().restore(ctx)?.get("runStep")?;
        run.call::<_, ()>((n,))
    })?;
    sb.drain();
    let end = sb.slice(|ctx, _| {
        let end: Function = api.clone().restore(ctx)?.get("stepEnd")?;
        end.call::<_, Vec<String>>((n,))
    })?;
    let Some([outcome, text]) = end.and_then(|e| <[String; 2]>::try_from(e).ok()) else {
        return Ok(());
    };
    let value = if outcome == "ok" {
        serde_json::from_str(&text).unwrap_or(Value::Null)
    } else {
        Value::String(text)
    };
    sb.shared.send(&FromChild::StepDone(StepDone { n, outcome, value }));
    Ok(())
}

#[cfg(test)]
#[path = "procedure_tests.rs"]
mod tests;

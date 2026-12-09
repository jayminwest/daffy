//! The live procedure tests whose run stops and goes on: `proc-resume`
//! (`--destructive`: its run VM's runner is stopped mid-run, M10 done-when
//! 3) and `proc-budget` (its `limits.cost` stops it, then a push and a
//! resume end it, M10 done-when 7). Shared steps are in [`super::procs`].

use serde_json::{Value, json};

use super::procs::{
    BUDGET, RESUME, ROUNDS, SPIN, ended_status, name, queue, save, status, succeeded, text,
    wait_end, wait_for, with_proc, word,
};
use super::{Check, Ctx, Fail};

/// The VM of run `id`'s live pass once call 1 is done and call 2 (the
/// spin step) has started.
fn spinning(c: &Ctx, id: u64) -> Result<String, Fail> {
    let found = wait_for(c, ROUNDS, || {
        let s = status(c, id)?;
        if ended_status(&s["run"]["status"]) {
            return Err(Fail::new(format!("run {id} ended before the test stopped its VM"))
                .hint("raise SPIN in xtask/src/live/procs/resume.js and procs.rs"));
        }
        let journal = s["journal"].as_array().cloned().unwrap_or_default();
        let spin = journal.iter().any(|e| e["n"] == 2 && e["state"] == "started");
        let live =
            s["passes"].as_array().and_then(|p| p.last()).filter(|p| p["ended_at"].is_null());
        let vm = live.and_then(|p| p["vm"].as_str()).map(str::to_owned);
        Ok(vm.filter(|_| spin))
    })?;
    found.ok_or_else(|| Fail::new(format!("run {id} did not reach its spin step")))
}

pub fn resume(c: &Ctx) -> Check {
    let name = name(c, "resume");
    with_proc(c, &name, &text(c, RESUME, &name), || {
        let id = queue(c, &name, "{}")?;
        let vm = spinning(c, id)?;
        let out = c.on(&vm, "sudo -n systemctl stop daffy-proc.service")?;
        if !out.ok() {
            return Err(Fail::new(format!(
                "stopping daffy-proc.service on {vm} failed: {}",
                out.error_line()
            ))
            .hint(format!("run {id} goes on; daffy proc cancel {id} on the fleet VM")));
        }
        let s = wait_end(c, id)?;
        let result = succeeded(&s)?;
        let w = word(c);
        let want = json!({"first": w, "spun": SPIN, "last": format!("{w}-done")});
        if *result != want {
            return Err(Fail::new(format!("run {id} gave {result}, an unkilled run gives {want}")));
        }
        let passes = s["passes"].as_array().cloned().unwrap_or_default();
        let ends: Vec<&str> = passes.iter().map(|p| p["end"].as_str().unwrap_or("-")).collect();
        if passes.len() < 2 || ends[0] != "lost" {
            return Err(Fail::new(format!("run {id}'s passes ended {ends:?}, not lost then done")));
        }
        if s["journal"][0]["pass"] != 1 {
            return Err(Fail::new(format!("run {id}'s call 1 ran again: {}", s["journal"][0])));
        }
        Ok(format!(
            "run {id}: daffy-proc.service stopped on {vm} in call 2; passes {ends:?}; call 1 replayed from the journal; the result of an unkilled run"
        ))
    })
}

fn usd(run: &Value) -> f64 {
    #[expect(clippy::cast_precision_loss, reason = "a display of micro-USD")]
    let micros = run["cost_micros"].as_u64().unwrap_or(0) as f64;
    micros / 1e6
}

pub fn budget(c: &Ctx) -> Check {
    let name = name(c, "budget");
    let first = text(c, BUDGET, &name);
    with_proc(c, &name, &first, || {
        let id = queue(c, &name, "{}")?;
        let s = wait_end(c, id)?;
        let run = &s["run"];
        if run["status"] != "failed" || run["error_code"] != "budget" {
            return Err(Fail::new(format!(
                "run {id} ended {} {}, not failed budget (limits.cost 0.0001)",
                run["status"], run["error_code"]
            )));
        }
        let spent = usd(run);
        save(c, "push", &name, &first.replace("cost: 0.0001", "cost: 0.5"))?;
        c.daffy(c.fleet(), &format!("proc resume {id}"))?;
        let s = wait_end(c, id)?;
        succeeded(&s)?;
        if s["journal"][0]["pass"] != 1 {
            return Err(Fail::new(format!(
                "run {id}'s call 1 ran again after the resume: {}",
                s["journal"][0]
            )));
        }
        Ok(format!(
            "run {id} failed budget at ${spent:.4} over limits.cost $0.0001; after a push to $0.5 and daffy proc resume it succeeded, call 1 from the journal"
        ))
    })
}

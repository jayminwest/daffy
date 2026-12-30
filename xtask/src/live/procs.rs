//! The live procedure tests (`spec/fleetd/procedures.md`, "Tests"; M10
//! done-when 2, 3, 5 and 7). Each but `proc-sweep` saves a throwaway
//! procedure from `procs/*.js` under a name of its own on the fleet VM,
//! runs it on a real run VM that fleetd makes and removes, and deletes it
//! again, after a failure too. `proc-sweep` reads only.

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::Value;

use super::parse::{self, clip, curl_status};
use super::read::{EXE_API, curl};
use super::remote::{Target, host, quote};
use super::{Check, Ctx, Fail};

pub const RUN: &str = include_str!("procs/run.js");
pub const URL: &str = include_str!("procs/url.js");
pub const FORK: &str = include_str!("procs/fork.js");
pub const RESUME: &str = include_str!("procs/resume.js");
pub const BUDGET: &str = include_str!("procs/budget.js");

const EVERY: Duration = Duration::from_secs(5);
/// How many `--wait`s a run may take: a VM boot (up to bootTimeout,
/// 5 min), the run, and for a lost pass lostAfter (60 s) and a second boot.
pub const ROUNDS: u32 = 3;
const ENDED: [&str; 3] = ["succeeded", "failed", "cancelled"];
/// The spin step's count in `procs/resume.js`: its value.
pub const SPIN: u64 = 3_000_000_000;

/// The name a test saves its procedure under: the run's nonce and `tag`.
pub fn name(c: &Ctx, tag: &str) -> String {
    format!("{}-{tag}", c.nonce.to_ascii_lowercase())
}

/// The word a test's procedure carries: the run's nonce.
pub fn word(c: &Ctx) -> String {
    c.nonce.to_ascii_lowercase()
}

/// `fixture` as the test saves it: its name, agent-1 and the run's word.
pub fn text(c: &Ctx, fixture: &str, name: &str) -> String {
    fixture
        .replace("\"vmlive-test\"", &format!("\"{name}\""))
        .replace("\"daffy-agent-1\"", &format!("\"{}\"", c.agents()[0]))
        .replace("vmlive-word", &word(c))
}

/// `daffy proc <verb> <name> <file>` with `text` as the file (`add` or `push`).
pub fn save(c: &Ctx, verb: &str, name: &str, text: &str) -> Result<Value, Fail> {
    let fleet = c.fleet();
    let script = format!(
        "f=$(mktemp) && printf '%s' {} > \"$f\" && daffy --json proc {verb} {} \"$f\"; rc=$?; rm -f \"$f\"; exit $rc",
        quote(text),
        quote(name)
    );
    let out = c.on(fleet, &script)?;
    parse::envelope(&out.stdout).map_err(|e| {
        Fail::new(format!("{fleet}: daffy proc {verb} {name}: {} ({})", e.error, e.code)).hint(
            "procedures need daffy.fleet.proc.enable on the fleet VM (spec/fleetd/procedures.md, \"Config\")",
        )
    })
}

/// Saves `text` as procedure `name`, runs `f`, then cancels the runs it
/// left and deletes the procedure, also after a failure in `f`.
pub fn with_proc<T>(
    c: &Ctx,
    name: &str,
    text: &str,
    f: impl FnOnce() -> Result<T, Fail>,
) -> Result<T, Fail> {
    save(c, "add", name, text)?;
    let result = f();
    let cleanup =
        cancel_live(c, name).and_then(|()| c.daffy(c.fleet(), &format!("proc rm {}", quote(name))));
    let v = result?;
    cleanup?;
    Ok(v)
}

/// Cancels each run of `name` that has not ended.
fn cancel_live(c: &Ctx, name: &str) -> Result<(), Fail> {
    let runs = c.daffy(c.fleet(), &format!("proc runs {} --limit 50", quote(name)))?;
    let live =
        runs["runs"].as_array().into_iter().flatten().filter(|r| !ended_status(&r["status"]));
    for r in live {
        let id = r["run"].as_u64().unwrap_or(0);
        c.daffy(c.fleet(), &format!("proc cancel {id} --reason vm-live"))?;
    }
    Ok(())
}

pub fn ended_status(status: &Value) -> bool {
    ENDED.contains(&status.as_str().unwrap_or(""))
}

/// Queues a run of `name` with `args` (JSON); its number.
pub fn queue(c: &Ctx, name: &str, args: &str) -> Result<u64, Fail> {
    let v = c.daffy(c.fleet(), &format!("proc run {} --args {}", quote(name), quote(args)))?;
    v["run"].as_u64().ok_or_else(|| {
        Fail::new(format!("daffy proc run {name} gave no run: {}", clip(&v.to_string(), 200)))
    })
}

/// `daffy proc status <run>`: `{run, passes, journal}`.
pub fn status(c: &Ctx, run: u64) -> Result<Value, Fail> {
    c.daffy(c.fleet(), &format!("proc status {run}"))
}

/// Calls `f` every [`EVERY`] for up to `rounds` × `--wait`.
pub fn wait_for<T>(
    c: &Ctx,
    rounds: u32,
    mut f: impl FnMut() -> Result<Option<T>, Fail>,
) -> Result<Option<T>, Fail> {
    for _ in 0..rounds {
        if let Some(v) = c.poll(EVERY, &mut f)? {
            return Ok(Some(v));
        }
    }
    Ok(None)
}

/// Waits for run `run` to end; its status.
pub fn wait_end(c: &Ctx, run: u64) -> Result<Value, Fail> {
    let s = wait_for(c, ROUNDS, || {
        let s = status(c, run)?;
        Ok(ended_status(&s["run"]["status"]).then_some(s))
    })?;
    s.ok_or_else(|| {
        Fail::new(format!(
            "run {run} has not ended within {}s",
            u64::from(ROUNDS) * c.opts.wait.as_secs()
        ))
        .hint(format!(
            "daffy proc status {run} on the fleet VM; a run VM may take bootTimeout (5m) to boot"
        ))
    })
}

fn field<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("-")
}

/// The result of a run that succeeded, else why not.
pub fn succeeded(s: &Value) -> Result<&Value, Fail> {
    let run = &s["run"];
    if run["status"] == "succeeded" {
        return Ok(&run["result"]);
    }
    Err(Fail::new(format!(
        "run {} ended {}: {}: {}",
        run["run"],
        field(run, "status"),
        field(run, "error_code"),
        field(run, "error")
    ))
    .hint(format!("daffy proc logs {} on the fleet VM", run["run"])))
}

/// The journal's calls, each `<n> <kind> <name> <state> <outcome>`.
pub fn calls(s: &Value) -> Vec<String> {
    let journal = s["journal"].as_array().into_iter().flatten();
    journal
        .map(|e| {
            format!(
                "{} {} {} {} {}",
                e["n"],
                field(e, "kind"),
                field(e, "name"),
                field(e, "state"),
                field(e, "outcome")
            )
        })
        .collect()
}

/// The run VMs (`<fleet>-r<run>-pass<pass>`) among `vms`, with run and pass.
pub fn run_vms(fleet: &str, vms: &BTreeMap<String, String>) -> Vec<(String, u64, u32)> {
    vms.keys()
        .filter_map(|vm| {
            let (run, pass) = vm.strip_prefix(fleet)?.strip_prefix("-r")?.split_once("-pass")?;
            Some((vm.clone(), run.parse().ok()?, pass.parse().ok()?))
        })
        .collect()
}

/// `ls --json` through daffy-exe-api on the fleet VM: each VM's state.
fn ls(c: &Ctx) -> Result<BTreeMap<String, String>, Fail> {
    let script = curl("-X POST -H 'content-type: text/plain' --data-binary 'ls --json'", EXE_API);
    let out = c.on(c.fleet(), &script)?;
    let (body, code) = curl_status(&out.stdout);
    if code != 200 {
        return Err(Fail::new(format!("daffy-exe-api answered {code}: {}", clip(body, 200))));
    }
    Ok(parse::ls_shape(body).map_err(Fail::new)?.vms)
}

/// Whether `vm` is the VM of a pass of run status `s` that has not ended.
pub fn live_pass(s: &Value, vm: &str) -> bool {
    let passes = s["passes"].as_array().into_iter().flatten();
    passes.into_iter().any(|p| p["vm"] == vm && p["ended_at"].is_null())
}

/// The run VMs `ls` lists, and those with no live pass, with why.
fn orphans(c: &Ctx) -> Result<(usize, Vec<String>), Fail> {
    let vms = run_vms(c.fleet(), &ls(c)?);
    let mut bad = Vec::new();
    for (vm, run, _) in &vms {
        let out = c.on(c.fleet(), &format!("daffy --json proc status {run}"))?;
        match parse::envelope(&out.stdout) {
            Ok(s) if live_pass(&s, vm) => {}
            Ok(s) => bad.push(format!("{vm} (run {run} {})", field(&s["run"], "status"))),
            Err(e) => bad.push(format!("{vm} ({}: {})", e.code, e.error)),
        }
    }
    Ok((vms.len(), bad))
}

pub fn sweep(c: &Ctx) -> Check {
    let (n, bad) = orphans(c)?;
    if bad.is_empty() {
        return Ok(format!("{n} run VM(s) in ls, each the VM of a live pass"));
    }
    Err(Fail::new(format!("run VMs with no live pass: {}", bad.join(", "))).hint(
        "fleetd's sweep removes them each daffy.fleet.proc.sweepEvery (5m) and raises proc_vm_orphan; see daffy fleet alerts",
    ))
}

/// Waits until `ls` lists no VM of run `run`.
fn vms_gone(c: &Ctx, run: u64) -> Result<(), Fail> {
    let gone = wait_for(c, 1, || {
        let left = run_vms(c.fleet(), &ls(c)?).into_iter().filter(|v| v.1 == run).count();
        Ok((left == 0).then_some(()))
    })?;
    gone.ok_or_else(|| {
        Fail::new(format!("a VM of run {run} is still in ls after {}s", c.opts.wait.as_secs()))
            .hint("the end of a pass removes its VM; the sweep (5m) removes one left behind")
    })
}

pub fn run(c: &Ctx) -> Check {
    let name = name(c, "run");
    with_proc(c, &name, &text(c, RUN, &name), || {
        let id = queue(c, &name, "{}")?;
        let s = wait_end(c, id)?;
        let result = succeeded(&s)?;
        let reply = result["text"].as_str().unwrap_or("");
        if !reply.contains(&word(c)) {
            return Err(Fail::new(format!(
                "run {id}'s agent call answered '{}', not the word {}",
                clip(reply, 80),
                word(c)
            )));
        }
        let journal = calls(&s);
        let done = journal.iter().filter(|l| l.ends_with(" done ok")).count();
        if journal.len() != 2 || done != 2 {
            return Err(Fail::new(format!(
                "run {id}'s journal is not 2 calls done ok: {}",
                journal.join("; ")
            )));
        }
        let vm = s["passes"][0]["vm"].as_str().unwrap_or("-").to_owned();
        vms_gone(c, id)?;
        Ok(format!(
            "run {id} on {vm}: succeeded, journal {}; {vm} is gone from ls",
            journal.join("; ")
        ))
    })
}

pub fn url(c: &Ctx) -> Check {
    let (fleet, name) = (c.fleet(), name(c, "url"));
    with_proc(c, &name, &text(c, URL, &name), || {
        let token = c.daffy(fleet, &format!("proc token add {}", quote(&name)))?;
        let token = token["token"].as_str().unwrap_or("").to_owned();
        let url = format!("https://{}:8001/proc/{name}", host(fleet));
        let body = format!("{{\"word\":\"{}\"}}", word(c));
        let post = |bearer: &str| {
            let auth = quote(&format!("Authorization: Bearer {bearer}"));
            let args = format!(
                "-X POST -H {auth} -H 'Content-Type: application/json' --data-binary {}",
                quote(&body)
            );
            c.run(&Target::Local, &curl(&args, &url))
        };
        let bad = post(&format!("dfp_{}", "A".repeat(43)))?;
        let (answer, code) = curl_status(&bad.stdout);
        if code != 401 {
            return Err(Fail::new(format!(
                "a bad token got {code}, not 401: {}",
                clip(answer, 120)
            )));
        }
        let good = post(&token)?;
        let (answer, code) = curl_status(&good.stdout);
        let id = serde_json::from_str::<Value>(answer).ok().and_then(|v| v["run"].as_u64());
        let Some(id) = id.filter(|_| code == 202) else {
            return Err(Fail::new(format!(
                "the token got {code}, not 202 {{run}}: {}",
                clip(answer, 120)
            ))
            .hint(
                "Q9: port 8001 must be public on the fleet VM (fleetd/procedures.md, \"Trigger URL\")",
            ));
        };
        let s = wait_end(c, id)?;
        let result = succeeded(&s)?;
        if result["kind"] != "url" || result["body"] != body.as_str() {
            return Err(Fail::new(format!("run {id}'s input was not the POST: {result}")));
        }
        Ok(format!(
            "{url}: a bad token got 401; the token got 202 and run {id}, whose input.body is the POST's"
        ))
    })
}

pub fn fork(c: &Ctx) -> Check {
    let name = name(c, "fork");
    with_proc(c, &name, &text(c, FORK, &name), || {
        let parent = queue(c, &name, "{}")?;
        let first = wait_end(c, parent)?;
        let want = succeeded(&first)?.clone();
        let f = c.daffy(c.fleet(), &format!("proc fork {parent} --at 2"))?;
        let id = f["run"]
            .as_u64()
            .ok_or_else(|| Fail::new(format!("daffy proc fork gave no run: {f}")))?;
        let s = wait_end(c, id)?;
        let got = succeeded(&s)?;
        if *got != want {
            return Err(Fail::new(format!(
                "fork {id} gave {got}, its parent {parent} gave {want}"
            )));
        }
        let (run, journal) = (&s["run"], s["journal"].as_array().cloned().unwrap_or_default());
        if run["parent_run"] != parent || run["fork_at"] != 2 {
            return Err(Fail::new(format!(
                "fork {id}: parent_run {}, fork_at {}",
                run["parent_run"], run["fork_at"]
            )));
        }
        let copied: Vec<bool> = journal.iter().map(|e| !e["copied_from"].is_null()).collect();
        if copied != [true, false, false] {
            return Err(Fail::new(format!(
                "fork {id}: calls copied from {parent}: {copied:?}, not [true, false, false]"
            )));
        }
        Ok(format!(
            "fork {id} of run {parent} at call 2: call 1 copied, calls 2-3 run, the same result"
        ))
    })
}

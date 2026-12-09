//! `child-cascade` (`--destructive`; M7 done-when 7, `agentd/vm.md`): a
//! pause of daffy-pm freezes its subsession's unit and a resume thaws it;
//! a hold in fleetd pauses daffy-pm, freezes the unit and refuses the
//! child's model calls, and a release undoes it.
//!
//! The child is a fresh subsession (a fork may act on the parent's
//! request instead of its task, daffy-825f) whose one `bash` step counts
//! in `/home/agent/<nonce>.count` once a second until `<nonce>.stop`
//! exists: a frozen unit stops counting, a thawed one counts on. The test
//! always resumes, releases and stops what it started, also after a
//! failure, then removes both files.

use std::time::Duration;

use super::children::{self, Started, ask, clean, result, spawn, status};
use super::destructive::wait_paused;
use super::parse::{clip, curl_status};
use super::read::as_agentd;
use super::remote::quote;
use super::{Check, Ctx, Fail};

const EVERY: Duration = Duration::from_secs(3);
/// The tool user's home on daffy-pm (`tools.workdir`).
const HOME: &str = "/home/agent";
/// How long a frozen child must not count.
const STILL: Duration = Duration::from_secs(4);

/// The `bash` command of the child: it counts in `<file>.count` until
/// `<file>.stop` exists.
pub fn counter(file: &str) -> String {
    format!(
        "i=0; while [ ! -e {file}.stop ]; do i=$((i+1)); echo $i > {file}.count; sleep 1; done; \
         echo {file} done"
    )
}

/// What the test changed and must undo.
#[derive(Default)]
struct Undo {
    paused: bool,
    held: bool,
}

/// The child's count, or `None` before its first.
fn count(c: &Ctx, pm: &str, file: &str) -> Result<Option<u64>, Fail> {
    let out = c.on(pm, &format!("sudo -n cat {} 2>/dev/null", quote(&format!("{file}.count"))))?;
    Ok(out.stdout.trim().parse().ok())
}

/// Waits until the child counts: two reads that differ.
fn counting(c: &Ctx, pm: &str, file: &str, when: &str) -> Result<(), Fail> {
    let on = c.poll(EVERY, || {
        let a = count(c, pm, file)?;
        (c.pause)(Duration::from_secs(2));
        let b = count(c, pm, file)?;
        Ok((a.is_some() && b > a).then_some(()))
    })?;
    on.ok_or_else(|| {
        Fail::new(format!(
            "the child does not count in {file}.count {when} within {}s",
            c.opts.wait.as_secs()
        ))
        .hint(format!("ssh {pm}.exe.xyz daffy log: did the child's bash step start?"))
    })
}

/// Checks that the child does not count for [`STILL`].
fn still(c: &Ctx, pm: &str, file: &str, when: &str) -> Result<(), Fail> {
    let a = count(c, pm, file)?;
    (c.pause)(STILL);
    let b = count(c, pm, file)?;
    if a == b {
        Ok(())
    } else {
        Err(Fail::new(format!("the child counts on {when}: {a:?} then {b:?}")))
    }
}

/// Waits until the unit's `FreezerState` is `want`.
fn freezer(c: &Ctx, pm: &str, s: &Started, want: &str) -> Result<(), Fail> {
    let script = format!("systemctl show -p FreezerState --value {}", quote(&s.unit));
    let mut last = String::new();
    let got = c.poll(EVERY, || {
        c.on(pm, &script)?.stdout.trim().clone_into(&mut last);
        Ok((last == want).then_some(()))
    })?;
    got.ok_or_else(|| {
        Fail::new(format!(
            "{}'s FreezerState is {last}, not {want}, after {}s",
            s.unit,
            c.opts.wait.as_secs()
        ))
    })
}

/// Checks that fleetd refuses a model call that names `path` with 403
/// `agent_stopped`.
fn refused(c: &Ctx, pm: &str, path: &str) -> Result<(), Fail> {
    let header = quote(&format!("x-daffy-agent: {path}"));
    let args = format!("-X POST -H 'x-daffy-step: 1' -H {header} --data-binary '{{}}'");
    let out = c.on(pm, &as_agentd(&args, "/messages"))?;
    let (body, code) = curl_status(&out.stdout);
    if code == 403 && body.contains("agent_stopped") {
        return Ok(());
    }
    Err(Fail::new(format!(
        "a model call as {path} of the held {pm} got {code}, not 403 agent_stopped: {}",
        clip(body, 200)
    )))
}

pub fn cascade(c: &Ctx) -> Check {
    let pm = children::parent(c)?;
    let fleet = c.fleet();
    if c.daffy(fleet, "fleet status")?["kill_switch"] == true {
        return Err(Fail::skip("the kill switch is on"));
    }
    let view = c.daffy(fleet, &format!("fleet status {}", quote(pm)))?;
    if view["status"] == "stopped" || !view["held"].is_null() {
        return Err(Fail::skip(format!("{pm} is already {}", view["status"]))
            .hint(format!("daffy fleet start/release {pm} on the fleet VM, then run again")));
    }
    let file = format!("{HOME}/{}", c.nonce);
    let task = format!(
        "run this bash command once, with timeout 600, and nothing else: `{}`. When it exits, \
         end your turn with the word {}-done.",
        counter(&file),
        c.nonce
    );
    let (since, spawned) = spawn(c, pm, &ask(&c.nonce, "fresh", &task))?;
    let mut undo = Undo::default();
    let got = steps(c, pm, since, &spawned[0], &file, &mut undo);
    // Always undone, also after a failure above.
    let reason = quote(&format!("vm-live {}", c.nonce));
    let resumed = if undo.paused { c.daffy(pm, "resume").map(drop) } else { Ok(()) };
    let released = if undo.held {
        c.daffy(fleet, &format!("fleet release {} --reason {reason}", quote(pm))).map(drop)
    } else {
        Ok(())
    };
    clean(c, pm, since, &spawned);
    let files = quote(&format!("{file}.count")) + " " + &quote(&format!("{file}.stop"));
    let _ = c.on(pm, &format!("sudo -n rm -f {files}"));
    let detail = got?;
    resumed?;
    released?;
    Ok(detail)
}

fn steps(c: &Ctx, pm: &str, since: u64, s: &Started, file: &str, undo: &mut Undo) -> Check {
    let (fleet, path) = (c.fleet(), s.path(pm));
    let reason = quote(&format!("vm-live {}", c.nonce));
    counting(c, pm, file, "after its start")?;

    c.daffy(pm, &format!("pause vm-live {}", c.nonce))?;
    undo.paused = true;
    freezer(c, pm, s, "frozen")?;
    still(c, pm, file, "while its parent is paused")?;
    c.daffy(pm, "resume")?;
    undo.paused = false;
    freezer(c, pm, s, "running")?;
    counting(c, pm, file, "after the resume")?;

    c.daffy(fleet, &format!("fleet hold {} --reason {reason}", quote(pm)))?;
    undo.held = true;
    wait_paused(c, pm, "paused by fleetd", |by| by == Some("fleetd"))?;
    freezer(c, pm, s, "frozen")?;
    still(c, pm, file, "while its parent is held")?;
    refused(c, pm, pm)?;
    refused(c, pm, &path)?;
    c.daffy(fleet, &format!("fleet release {} --reason {reason}", quote(pm)))?;
    undo.held = false;
    wait_paused(c, pm, "resumed", |by| by.is_none())?;
    freezer(c, pm, s, "running")?;
    counting(c, pm, file, "after the release")?;

    let stop = c.on(pm, &format!("sudo -n -u agent touch {}", quote(&format!("{file}.stop"))))?;
    if !stop.ok() {
        return Err(Fail::new(format!("cannot touch {file}.stop: {}", stop.error_line())));
    }
    let item = result(c, pm, since, s)?;
    if status(&item) != "done" {
        return Err(Fail::new(format!("{path} ended {}, not done", status(&item))));
    }
    Ok(format!(
        "{path} ({}): pause froze it and resume thawed it; hold paused {pm} by fleetd, froze it \
         and refused {pm}'s and {path}'s model calls 403 agent_stopped; release thawed it; it \
         ended done",
        s.unit
    ))
}

//! The live tests that change the fleet (`--destructive`): the kill
//! switch (turned off again), the dashboard's Kill agent of agent-2
//! (started again), a restore of agent-2 from its replica, and a deploy
//! plus reboot of agent-2.

use std::time::Duration;

use super::dashboard::{dash, post};
use super::parse::{self, clip, curl_status};
use super::read::as_agentd;
use super::remote::quote;
use super::{Check, Ctx, Fail};

const EVERY: Duration = Duration::from_secs(3);

/// Who paused `agent` (`operator`, `fleetd`, `agentd`), or `None`.
pub fn paused_by(c: &Ctx, agent: &str) -> Result<Option<String>, Fail> {
    let s = c.daffy(agent, "status")?;
    Ok(s["paused"]["by"].as_str().map(str::to_owned))
}

/// Waits until `want(paused_by)` holds for `agent`.
pub fn wait_paused(
    c: &Ctx,
    agent: &str,
    what: &str,
    want: fn(Option<&str>) -> bool,
) -> Result<(), Fail> {
    c.poll(EVERY, || Ok(want(paused_by(c, agent)?.as_deref()).then_some(())))?.ok_or_else(|| {
        Fail::new(format!("{agent} is not {what} within {}s", c.opts.wait.as_secs()))
    })
}

pub fn kill_switch(c: &Ctx) -> Check {
    let fleet = c.fleet();
    let status = c.daffy(fleet, "fleet status")?;
    if status["kill_switch"] == true {
        return Err(Fail::skip("the kill switch is already on; vm-live does not turn it off")
            .hint("daffy fleet unkill on the fleet VM, then run again"));
    }
    for agent in c.agents() {
        if let Some(by) = paused_by(c, agent)? {
            return Err(Fail::skip(format!("{agent} is already paused by {by}")));
        }
    }
    c.daffy(fleet, "fleet kill --reason vm-live")?;
    let paused = c
        .agents()
        .into_iter()
        .try_for_each(|a| wait_paused(c, a, "paused by fleetd", |by| by == Some("fleetd")));
    // Always off again, also after a failure above.
    let unkill = c.daffy(fleet, "fleet unkill --reason vm-live");
    paused?;
    unkill?;
    for agent in c.agents() {
        wait_paused(c, agent, "resumed", |by| by.is_none())?;
    }
    Ok("kill: both agents paused by fleetd; unkill: both resumed".into())
}

pub fn restore(c: &Ctx) -> Check {
    let (fleet, agent) = (c.fleet(), c.agents()[1]);
    let before = c.daffy(agent, "status")?["last"].as_u64().unwrap_or(0);
    let r = c.daffy(fleet, &format!("restore {}", quote(agent)))?;
    let (epoch, kept) =
        (r["epoch"].as_u64().unwrap_or(0), r["replicated_seq"].as_u64().unwrap_or(0));
    let out = c.on(agent, "sudo -n daffy-restore")?;
    if !out.ok() {
        return Err(Fail::new(format!("daffy-restore on {agent} failed: {}", out.error_line()))
            .hint(format!(
                "fleetd is at epoch {epoch}; run sudo daffy-restore on {agent} by hand"
            )));
    }
    let started = c.poll(EVERY, || {
        let log = c.on(
            agent,
            &format!("daffy --json log --since {kept} --kinds agentd_started,inbox_received"),
        )?;
        Ok(parse::envelope(&log.stdout).ok().map(|v| parse::events(&v)))
    })?;
    let events = started
        .ok_or_else(|| Fail::new(format!("agentd on {agent} did not answer after the restore")))?;
    if !events.iter().any(|e| e.kind == "agentd_started") {
        return Err(Fail::new(format!("{agent}'s log has no agentd_started after seq {kept}")));
    }
    let system = events
        .iter()
        .any(|e| e.kind == "inbox_received" && parse::item_source(e).0.starts_with("system"));
    if !system {
        return Err(Fail::new(format!("{agent} has no system item for the restore")));
    }
    let view = c.daffy(fleet, &format!("fleet status {}", quote(agent)))?;
    if !view["rejected"].is_null() {
        return Err(Fail::new(format!("fleetd rejects {agent}'s stream: {}", view["rejected"])));
    }
    Ok(format!(
        "epoch {epoch}; replica held seq 1-{kept} of {before}; agentd started on it with a system item; fleetd accepts the stream"
    ))
}

pub fn deploy(c: &Ctx) -> Check {
    let agent = c.agents()[1];
    let sha = c.opts.deploy.as_deref().ok_or_else(|| {
        Fail::skip("no build to deploy").hint("--deploy <sha12>: a build-<sha12> release")
    })?;
    let out = c.on(agent, &format!("sudo -n daffy-deploy {sha}"))?;
    if !out.ok() {
        return Err(Fail::new(format!(
            "daffy-deploy {sha} on {agent} failed: {}",
            out.error_line()
        )));
    }
    // ssh drops as the VM goes down: no exit code to check.
    let _ = c.on(agent, "sudo -n systemctl reboot");
    (c.pause)(Duration::from_secs(10));
    let version = c
        .poll(Duration::from_secs(5), || {
            Ok(match c.on(agent, "systemctl is-active agentd && agentd --version") {
                Ok(o) if o.ok() => Some(o.stdout),
                _ => None,
            })
        })?
        .ok_or_else(|| {
            Fail::new(format!(
                "{agent} did not come back with agentd active within {}s",
                c.opts.wait.as_secs()
            ))
        })?;
    let commit = parse::version_commit(version.lines().last().unwrap_or("")).unwrap_or("unknown");
    if !commit.starts_with(sha) {
        return Err(Fail::new(format!("after the reboot {agent} runs {commit}, not {sha}"))
            .hint("the boot did not use the new profile generation (R7)"));
    }
    Ok(format!("{agent} rebooted into build {sha}; agentd active"))
}

pub fn stop(c: &Ctx) -> Check {
    let d = dash(c)?;
    let (fleet, agent) = (c.fleet(), c.agents()[1]);
    let view = c.daffy(fleet, &format!("fleet status {}", quote(agent)))?;
    if view["status"] == "stopped" || !view["held"].is_null() {
        return Err(Fail::skip(format!("{agent} is already {}", view["status"]))
            .hint(format!("daffy fleet start/release {agent} on the fleet VM, then run again")));
    }
    let last = |c: &Ctx| -> Result<u64, Fail> {
        let a = c.daffy(fleet, "fleet alerts --since 1h")?;
        Ok(a["alerts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|a| a["seq"].as_u64())
            .max()
            .unwrap_or(0))
    };
    let before = last(c)?;
    let path = |op: &str| format!("/agents/{agent}/{op}");
    post(c, &d, &path("stop"), &[("reason", &format!("vm-live {}", c.nonce))])?;
    let stopped = stopped(c, agent, before);
    // Always started again, also after a failure above.
    let started = post(c, &d, &path("start"), &[("reason", &format!("vm-live {}", c.nonce))]);
    let detail = stopped?;
    started?;
    let back = c.poll(Duration::from_secs(3), || {
        let active = c.on(agent, "systemctl is-active agentd")?.stdout.trim() == "active";
        let v = c.daffy(fleet, &format!("fleet status {}", quote(agent)))?;
        Ok((active && v["status"] != "stopped" && v["held"].is_null()).then_some(()))
    })?;
    back.ok_or_else(|| {
        Fail::new(format!("after Start agent, {agent}'s agentd is not active and released"))
    })?;
    Ok(format!("{detail}; Start agent: agentd active, hold gone"))
}

/// After Kill agent: `stopped`, agentd inactive, model calls refused, no
/// `agent_down` after alert `before`.
fn stopped(c: &Ctx, agent: &str, before: u64) -> Check {
    let fleet = c.fleet();
    let gone = c.poll(Duration::from_secs(3), || {
        let v = c.daffy(fleet, &format!("fleet status {}", quote(agent)))?;
        let state = c.on(agent, "systemctl is-active agentd")?.stdout.trim().to_owned();
        Ok((v["status"] == "stopped" && state == "inactive").then_some(()))
    })?;
    gone.ok_or_else(|| {
        Fail::new(format!(
            "{agent} is not stopped with agentd inactive within {}s",
            c.opts.wait.as_secs()
        ))
    })?;
    let call =
        c.on(agent, &as_agentd("-X POST -H 'x-daffy-step: 1' --data-binary '{}'", "/messages"))?;
    let (body, code) = curl_status(&call.stdout);
    if code != 403 || !body.contains("agent_stopped") {
        return Err(Fail::new(format!(
            "a model call of the stopped {agent} got {code}, not 403 agent_stopped: {}",
            clip(body, 200)
        )));
    }
    let alerts = c.daffy(fleet, "fleet alerts --since 1h")?;
    let down = alerts["alerts"].as_array().into_iter().flatten().any(|a| {
        a["agent"] == agent && a["code"] == "agent_down" && a["seq"].as_u64() > Some(before)
    });
    if down {
        return Err(Fail::new(format!("fleetd raised agent_down for the stopped {agent}")));
    }
    Ok(format!(
        "Kill agent: {agent} stopped, agentd inactive, model call 403 agent_stopped, no agent_down"
    ))
}

//! The read-only live tests: they change nothing on a VM.

use serde_json::Value;

use super::parse::{self, clip, curl_status};
use super::remote::{Output, Target, quote};
use super::{Check, Ctx, Fail};

/// The peer integration agents reach fleetd through (`daffy.fleetdUrl`).
pub const FLEETD: &str = "https://fleetd.int.exe.xyz/v1";
const LLM_MODELS: &str = "https://llm.int.exe.xyz/v1/models";
pub const EXE_API: &str = "https://daffy-exe-api.int.exe.xyz/exec";

/// Credentials that must not be on an agent VM: Slack bot, app and config
/// tokens (`xoxb-`, `xoxp-`, `xoxe-`, `xapp-`), an `OpenRouter` key, a GitHub
/// token. Each has a bracket, so the pattern (in sudo's journal line) does
/// not match itself.
pub const SECRET: &str = "xox[bpe]-|xap[p]-|sk-or-v[1]-|gh[p]_[A-Za-z0-9]{30}|github_pa[t]_";

/// `curl` with a timeout that prints the body, then the status on its own line.
pub fn curl(args: &str, url: &str) -> String {
    format!("curl -sS --max-time 40 -w '\\n%{{http_code}}' {args} {}", quote(url))
}

pub fn fleet_up(c: &Ctx) -> Check {
    let fleet = c.fleet();
    let state = c.on(fleet, "systemctl is-active fleetd")?;
    if state.stdout.trim() != "active" {
        return Err(Fail::new(format!("fleetd is {} on {fleet}", state.stdout.trim()))
            .hint("on the fleet VM: journalctl -u fleetd -n 50"));
    }
    let status = c.daffy(fleet, "fleet status")?;
    let mut seen = Vec::new();
    for agent in c.agents() {
        let view = parse::fleet_agent(&status, agent).ok_or_else(|| {
            Fail::new(format!("fleetd has no agent {agent}"))
                .hint(format!("on the fleet VM: daffy def add {agent} <definition.toml>"))
        })?;
        seen.push(format!("{agent} {}", view["status"].as_str().unwrap_or("?")));
    }
    let kill = if status["kill_switch"] == true { "on" } else { "off" };
    Ok(format!("fleetd active; kill switch {kill}; {}", seen.join(", ")))
}

pub fn agent_boot(c: &Ctx) -> Check {
    let mut seen = Vec::new();
    for agent in c.agents() {
        let state = c.on(agent, "systemctl is-active agentd")?;
        if state.stdout.trim() != "active" {
            return Err(Fail::new(format!("agentd is {} on {agent}", state.stdout.trim()))
                .hint(format!("ssh {agent}.exe.xyz journalctl -u agentd -n 50")));
        }
        let version = c.on(agent, "agentd --version")?;
        let commit = parse::version_commit(&version.stdout).unwrap_or("unknown");
        if let Some(want) = &c.opts.commit
            && !commit.starts_with(want.as_str())
        {
            return Err(Fail::new(format!("{agent} runs {commit}, not {want}"))
                .hint(format!("ssh {agent}.exe.xyz sudo daffy-deploy {want}")));
        }
        let status = c.daffy(agent, "status")?;
        if status["agent"] != agent {
            return Err(Fail::new(format!("{agent}'s agentd says it is {}", status["agent"]))
                .hint("the definition's name must be the VM's name"));
        }
        seen.push(format!("{agent} {commit}"));
    }
    if let Some(sha) = &c.opts.commit {
        release(c, sha)?;
        seen.push(format!("release build-{sha} has both closures"));
    }
    Ok(seen.join("; "))
}

/// The assets of `build-<sha>` include both roles' closures (`agentd/vm.md`, "Builds").
fn release(c: &Ctx, sha: &str) -> Result<(), Fail> {
    let out = c.run(
        &Target::Local,
        &format!("gh release view build-{sha} --json assets --jq '.assets[].name'"),
    )?;
    if !out.ok() {
        return Err(Fail::new(format!("no release build-{sha}: {}", out.error_line()))
            .hint("CI publishes it on main (.github/workflows/ci.yml)"));
    }
    let names = parse::lines(&out.stdout);
    for role in ["agent", "fleet"] {
        for ext in ["path", "cache.tar.zst"] {
            let want = format!("daffy-{role}-{sha}.{ext}");
            if !names.contains(&want) {
                return Err(Fail::new(format!("build-{sha} has no {want}")));
            }
        }
    }
    Ok(())
}

pub fn no_secrets(c: &Ctx) -> Check {
    let inner = format!(
        "find / \\( -path /proc -o -path /sys -o -path /nix/store \\) -prune -o -type f -size -256M -print0 2>/dev/null \
         | xargs -0 -r grep -alE \"{SECRET}\" 2>/dev/null; \
         for e in /proc/[0-9]*/environ; do tr \"\\0\" \"\\n\" < \"$e\" 2>/dev/null | grep -qE \"{SECRET}\" && echo \"env $e\"; done; exit 0"
    );
    let script = format!("sudo -n sh -c {}", quote(&inner));
    let mut seen = Vec::new();
    for agent in c.agents() {
        let out = c.on(agent, &script)?;
        if !out.ok() {
            return Err(Fail::new(format!("{agent}: the scan did not run: {}", out.error_line()))
                .hint("the operator needs passwordless sudo (wheel)"));
        }
        let hits = parse::lines(&out.stdout);
        if !hits.is_empty() {
            return Err(Fail::new(format!(
                "{agent}: {} place(s) hold a credential: {}",
                hits.len(),
                hits.join(", ")
            ))
            .hint("remove it, rotate the credential, and find what wrote it"));
        }
        seen.push(format!("{agent} clean"));
    }
    Ok(format!("{} (files outside /proc, /sys, /nix/store; every process env)", seen.join(", ")))
}

pub fn llm_direct(c: &Ctx) -> Check {
    let mut seen = Vec::new();
    for agent in c.agents() {
        for user in ["agent", "daffy"] {
            let script = format!(
                "sudo -n -u {user} curl -sS --max-time 10 -o /dev/null -w '%{{http_code}}' {LLM_MODELS}"
            );
            let out = c.on(agent, &script)?;
            seen.push(format!("{agent}/{user} {}", refused(&out).map_err(Fail::new)?));
        }
    }
    Ok(seen.join(", "))
}

/// How a direct call failed, or why it counts as reaching the integration.
///
/// # Errors
///
/// sudo did not run curl, or the call got a 2xx answer.
pub fn refused(out: &super::remote::Output) -> Result<String, String> {
    if out.stderr.trim_start().starts_with("sudo:") {
        return Err(format!("sudo did not run curl: {}", out.error_line()));
    }
    let code: u16 = out.stdout.trim().parse().unwrap_or(0);
    if out.ok() && (200..300).contains(&code) {
        return Err(format!(
            "reached {LLM_MODELS} (HTTP {code}): the nftables output rule or the llm attachment is wrong"
        ));
    }
    Ok(if out.ok() {
        format!("HTTP {code}")
    } else {
        format!("refused (curl {})", out.code.unwrap_or(-1))
    })
}

/// The wrapper's file capability, then a program run through it as
/// agentd's user, as agentd runs a `bash` step.
pub const TOOL_EXEC: &str = "getcap /run/wrappers/bin/daffy-tool-exec; \
    echo \"user $(cat /etc/daffy/tool-user)\"; \
    sudo -n -u daffy /run/wrappers/bin/daffy-tool-exec /bin/sh -c 'echo \"uid $(id -u)\"; cat /proc/self/status'";

pub fn tool_exec_caps(c: &Ctx) -> Check {
    let mut seen = Vec::new();
    for agent in c.agents() {
        let out = c.on(agent, TOOL_EXEC)?;
        if out.stderr.trim_start().starts_with("sudo:") {
            return Err(Fail::new(format!("{agent}: sudo did not run it: {}", out.error_line()))
                .hint("the operator needs passwordless sudo (wheel)"));
        }
        let t = parse::tool_exec(&out.stdout).map_err(|e| {
            let why = out.error_line();
            let f = Fail::new(format!("{agent}: {e}{}", if why.is_empty() { String::new() } else { format!(" ({why})") }));
            f.hint(format!("ssh {agent}.exe.xyz getcap /run/wrappers/bin/daffy-tool-exec; agentd/vm.md, \"How a tool runs as agent\""))
        })?;
        seen.push(format!("{agent} {} -> uid {}, no caps, NoNewPrivs 1", t.caps, t.uid));
    }
    Ok(seen.join("; "))
}

/// The `sha256` of `agent`'s latest definition in fleetd.
fn latest_sha(c: &Ctx, agent: &str) -> Result<String, Fail> {
    let v = c.daffy(c.fleet(), &format!("def show {}", quote(agent)))?;
    v["sha256"]
        .as_str()
        .map(bare)
        .ok_or_else(|| Fail::new(format!("def show {agent} has no sha256")))
}

fn bare(sha: &str) -> String {
    sha.trim_start_matches("sha256:").to_owned()
}

/// `GET <FLEETD><path>` with `args` as uid `daffy`, agentd's user: the
/// nftables output rule lets only root and agentd reach an integration
/// host, so the operator's own curl never gets there.
pub fn as_agentd(args: &str, path: &str) -> String {
    format!("sudo -n -u daffy {}", curl(args, &format!("{FLEETD}{path}")))
}

/// The body and status of a call [`as_agentd`] made on `vm`.
pub(super) fn agentd_call<'a>(
    vm: &str,
    what: &str,
    out: &'a Output,
) -> Result<(&'a str, u16), Fail> {
    if out.stderr.trim_start().starts_with("sudo:") {
        return Err(Fail::new(format!("{vm}: sudo did not run curl: {}", out.error_line()))
            .hint("the operator needs passwordless sudo (wheel)"));
    }
    let (body, code) = curl_status(&out.stdout);
    if code == 0 {
        return Err(Fail::new(format!("{vm}: {what}: no answer: {}", out.error_line()))
            .hint("attach the fleetd peer integration to the agent VMs (tag daffy-agent)"));
    }
    Ok((body, code))
}

pub fn peer_header(c: &Ctx) -> Check {
    let [a, b] = c.agents();
    let (sha_a, sha_b) = (latest_sha(c, a)?, latest_sha(c, b)?);
    let mut seen = Vec::new();
    for (vm, own, other, other_sha) in [(a, &sha_a, b, &sha_b), (b, &sha_b, a, &sha_a)] {
        let script = as_agentd(
            &format!("-H {}", quote(&format!("X-Exedev-Source-Vm: {other}"))),
            "/definition?after=0&wait=0",
        );
        let out = c.on(vm, &script)?;
        let (body, code) = agentd_call(vm, "GET /v1/definition", &out)?;
        let got: Value = serde_json::from_str(body).unwrap_or_default();
        let sha = got["sha256"].as_str().map(bare).unwrap_or_default();
        if code != 200 {
            return Err(Fail::new(format!(
                "{vm}: GET /v1/definition answered {code}: {}",
                clip(body, 200)
            ))
            .hint("attach the fleetd peer integration to the agent VMs (tag daffy-agent)"));
        }
        if &sha == other_sha {
            return Err(Fail::new(format!(
                "{vm} claimed {other} and got {other}'s definition: the edge passed a forged X-Exedev-Source-Vm"
            )));
        }
        if &sha != own {
            return Err(Fail::new(format!("{vm} got sha256 {sha}, not its own {own}")));
        }
        seen.push(format!("{vm} claimed {other}, got its own v{}", got["version"]));
    }
    Ok(seen.join("; "))
}

pub fn inbound_peer_header(c: &Ctx) -> Check {
    let [claimed, vm] = c.agents();
    let script = as_agentd(
        &format!("-H {}", quote(&format!("X-Exedev-Source-Vm: {claimed}"))),
        "/inbound?wait=0",
    );
    let out = c.on(vm, &script)?;
    let (body, code) = agentd_call(vm, "GET /v1/inbound", &out)?;
    match code {
        204 => Ok(format!("{vm} claimed {claimed}: 204, an empty queue")),
        200 => {
            let batch: Value = serde_json::from_str(body).unwrap_or_default();
            let items = batch["items"].as_array().map_or(0, Vec::len);
            Err(Fail::new(format!(
                "{vm} claimed {claimed} and got 200 with {items} item(s), not 204"
            ))
            .hint(format!(
                "if {vm} has rows waiting (daffy slack status: queue), run again once its agentd acked them; else the edge passed a forged X-Exedev-Source-Vm"
            )))
        }
        _ => Err(Fail::new(format!("{vm}: GET /v1/inbound answered {code}: {}", clip(body, 200)))),
    }
}

pub fn public_port(c: &Ctx) -> Check {
    let base = format!("https://{}.exe.xyz", c.fleet());
    let forged = format!("-H {}", quote(&format!("X-Exedev-Source-Vm: {}", c.agents()[0])));
    let v1 = c.run(&Target::Local, &curl(&forged, &format!("{base}/v1/definition")))?;
    let (body, code) = curl_status(&v1.stdout);
    if code != 404 {
        return Err(Fail::new(format!(
            "{base}/v1/definition answered {code}, not 404: {}",
            clip(body, 200)
        ))
        .hint("port 8001 must serve only /slack/*; check `share port` names 8001"));
    }
    let oauth = c.run(&Target::Local, &curl("-o /dev/null", &format!("{base}/slack/oauth")))?;
    let (_, code) = curl_status(&oauth.stdout);
    if code == 404 || code == 0 {
        return Err(Fail::new(format!("{base}/slack/oauth answered {code}: the public port does not reach fleetd, so the 404 proves nothing"))
            .hint(format!("ssh exe.dev share port {} 8001; ssh exe.dev share set-public {}", c.fleet(), c.fleet())));
    }
    Ok(format!("/v1/definition 404 with a forged header; /slack/oauth {code} (fleetd answers)"))
}

pub fn web_proxy_header(c: &Ctx) -> Check {
    let url = format!("https://{}.exe.xyz:8000/v1/definition?after=0&wait=0", c.fleet());
    let forged = format!("-H {}", quote(&format!("X-Exedev-Source-Vm: {}", c.agents()[0])));
    let out = c.run(&Target::Local, &curl(&forged, &url))?;
    let (body, code) = curl_status(&out.stdout);
    let fleetd = serde_json::from_str::<Value>(body).is_ok_and(|v| v.get("error").is_some());
    match (code, fleetd) {
        (401, true) => Ok(
            "port 8000 through the web proxy: 401 from fleetd; the forged header did not reach it"
                .into(),
        ),
        (200..=299, _) => {
            Err(Fail::new(format!("{url} answered {code} to a forged header: {}", clip(body, 200))))
        }
        (_, true) => {
            Err(Fail::new(format!("fleetd answered {code}, not 401: {}", clip(body, 200))))
        }
        _ => Err(Fail::skip(format!(
            "the edge answered {code} before fleetd (a login): it did not forward the request"
        ))
        .hint("run from a session with access to the fleet VM's port 8000")),
    }
}

pub fn exe_api_ls(c: &Ctx) -> Check {
    let fleet = c.fleet();
    let script = curl("-X POST -H 'content-type: text/plain' --data-binary 'ls --json'", EXE_API);
    let out = c.on(fleet, &script)?;
    let (body, code) = curl_status(&out.stdout);
    if code != 200 {
        return Err(Fail::new(format!("daffy-exe-api answered {code}: {}", clip(body, 200)))
            .hint("attach daffy-exe-api to the fleet VM (tag daffy-fleet) with cmds ls, ssh, integrations add"));
    }
    let shape = parse::ls_shape(body).map_err(|e| {
        Fail::new(e).hint("fleetd's reader is vms() in crates/core/src/fleet/supervision/status.rs")
    })?;
    let mut seen = Vec::new();
    for vm in [fleet, c.agents()[0], c.agents()[1]] {
        let state =
            shape.vms.get(vm).ok_or_else(|| Fail::new(format!("ls --json does not list {vm}")))?;
        seen.push(format!("{vm} {state}"));
    }
    let status = c.daffy(fleet, "fleet status")?;
    for agent in c.agents() {
        let vm = parse::fleet_agent(&status, agent).map(|v| &v["vm"]);
        if !vm.is_some_and(Value::is_string) {
            return Err(Fail::new(format!("fleetd has no VM state for {agent} (ls --json lists it)"))
                .hint("wait one supervision.vm_poll (60s); if it stays null, fleetd's vms() does not read this shape"));
        }
    }
    let key = shape.key.as_deref().unwrap_or("(top level)");
    Ok(format!(
        "list under {key}, fields {}/{}; {}; fleetd reads both agents' state",
        shape.name_field,
        shape.status_field,
        seen.join(", ")
    ))
}

/// The commands fleetd's watch sends for a silent agent
/// (`crates/fleetd/src/features/supervision/watch.rs`), with `{a}` for the agent.
const PROBES: [&str; 2] = [
    "ssh {a} /run/current-system/sw/bin/systemctl show agentd -p ActiveState,SubState,Result,NRestarts,ExecMainStatus",
    "ssh {a} /run/current-system/sw/bin/journalctl -u agentd -n 20 -o cat",
];

pub fn exe_api_probe(c: &Ctx) -> Check {
    let fleet = c.fleet();
    let mut seen = Vec::new();
    for agent in c.agents() {
        for probe in PROBES {
            let cmd = probe.replace("{a}", agent);
            let args = format!(
                "-X POST -H 'content-type: text/plain' -H 'accept: application/x-ndjson' --data-binary {}",
                quote(&cmd)
            );
            let out = c.on(fleet, &curl(&args, EXE_API))?;
            let (body, code) = curl_status(&out.stdout);
            if code != 200 {
                return Err(Fail::new(format!("daffy-exe-api answered {code}: {}", clip(body, 200)))
                    .hint("attach daffy-exe-api to the fleet VM (tag daffy-fleet) with cmds ls, ssh, integrations add"));
            }
            let e = parse::exec_ndjson(body).map_err(|e| {
                Fail::new(format!("{cmd}: {e}"))
                    .hint("fleetd's reader is lines() in crates/fleetd/src/exe_api.rs")
            })?;
            if e.exit_code != 0 {
                return Err(Fail::new(format!(
                    "{cmd} exited {}: {}",
                    e.exit_code,
                    clip(e.stderr.trim(), 200)
                ))
                .hint("127 is a binary not on exe.dev's exec PATH: name it by absolute path (daffy-368d)"));
            }
            if probe.contains("systemctl") {
                let state = e.stdout.lines().find_map(|l| l.strip_prefix("ActiveState="));
                let state = state.ok_or_else(|| {
                    Fail::new(format!(
                        "systemctl show has no ActiveState: {}",
                        clip(&e.stdout, 200)
                    ))
                })?;
                seen.push(format!("{agent} {state}"));
            }
        }
    }
    Ok(format!("systemctl show and journalctl exit 0 through daffy-exe-api; {}", seen.join(", ")))
}

pub fn slack_apps(c: &Ctx) -> Check {
    let status = c.daffy(c.fleet(), "slack status")?;
    let bots = parse::bots(&status);
    let mut seen = Vec::new();
    for agent in c.agents() {
        let bot = bots.get(agent).ok_or_else(|| {
            Fail::new(format!("{agent} has no Slack bot"))
                .hint(format!("on the fleet VM: daffy slack add {agent}, then click the link"))
        })?;
        seen.push(format!("{agent} bot {bot}"));
    }
    Ok(seen.join(", "))
}

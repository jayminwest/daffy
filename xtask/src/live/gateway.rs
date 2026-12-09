//! The live tests of the tool gateway (`fleetd/gateway.md`, "Tests";
//! `core/codemode.md`): the `github` backend behind the `github-mcp`
//! integration, the http-proxy's idle limit against
//! `gateway.call_timeout`, and agent-1's `search_tools` and `codemode`
//! steps with a real model. The calls that need a model step are
//! `--write`: a model call costs money, even when the tool only reads.

use std::time::Duration;

use serde_json::Value;

use super::dashboard::ARGV;
use super::parse::{self, Event, clip};
use super::remote::{Target, quote};
use super::{Check, Ctx, Fail};

/// The GitHub backend in fleetd: the prefix of its tools.
pub const BACKEND: &str = "github";
/// The read-only tool the tests call.
pub const GET_ME: &str = "github.get_me";
const ADD_HINT: &str =
    "on the fleet VM: daffy tools backend add github https://github-mcp.int.exe.xyz/mcp/";
const EVERY: Duration = Duration::from_secs(3);
const KINDS: &str = "step_started,step_completed,gateway_call_started,gateway_call_completed";
/// fleetd's `--gateway-call-timeout` when its argv has none.
const CALL_TIMEOUT: Duration = Duration::from_secs(120);
/// The idle gap the spike saw pass (`fleetd/gateway.md`, "Path"); the test
/// holds a request for longer.
const SEEN: Duration = Duration::from_secs(60);
/// How far under `gateway.call_timeout` the idle test's answer comes.
const MARGIN: Duration = Duration::from_secs(10);

/// `daffy tools refresh github` lists the GitHub tools, and agent-1 may
/// call `github.get_me`.
pub fn refresh(c: &Ctx) -> Check {
    // One backend's failed refresh is an error (`backend`), not a row.
    let data = c.daffy(c.fleet(), &format!("tools refresh {BACKEND}")).map_err(|f| {
        if f.detail.ends_with("(not_found)") {
            f.hint(ADD_HINT)
        } else if f.detail.ends_with("(backend)") {
            f.hint("check the github-mcp integration (ssh exe.dev integrations list): its PAT, and that it is attached to tag:daffy-fleet")
        } else {
            f
        }
    })?;
    let b = data["backends"]
        .as_array()
        .and_then(|l| l.iter().find(|b| b["name"] == BACKEND))
        .ok_or_else(|| Fail::new(format!("the refresh has no backend {BACKEND}")))?;
    let tools = b["tools"].as_u64().unwrap_or(0);
    if tools == 0 {
        return Err(Fail::new(format!("backend {BACKEND} lists no tools")));
    }
    let agent = c.agents()[0];
    granted(c, agent, GET_ME)?;
    Ok(format!(
        "{BACKEND}: {tools} tools ({} new, {} gone); {GET_ME} granted to {agent}",
        b["added"], b["gone"]
    ))
}

/// Fails unless `tool` is in the catalog and granted to `agent`.
fn granted(c: &Ctx, agent: &str, tool: &str) -> Result<(), Fail> {
    let data = c.daffy(c.fleet(), &format!("tools list --agent {}", quote(agent)))?;
    let entry = data["tools"].as_array().and_then(|l| l.iter().find(|t| t["tool"] == tool));
    let Some(entry) = entry else {
        return Err(Fail::new(format!("{tool} is not in fleetd's catalog"))
            .hint(format!("on the fleet VM: daffy tools refresh {BACKEND}")));
    };
    match entry["status"].as_str() {
        Some("granted") => Ok(()),
        status => Err(Fail::new(format!("{tool} for {agent}: {}", status.unwrap_or("no status")))
            .hint(format!("on the fleet VM: daffy tools grant {agent} {tool}"))),
    }
}

/// The `--gateway-call-timeout` in fleetd's argv (one argument per line),
/// else its default.
///
/// # Errors
///
/// A value that is not a duration.
pub fn call_timeout(argv: &str) -> Result<Duration, String> {
    let words: Vec<&str> = argv.lines().map(str::trim).collect();
    let flag = "--gateway-call-timeout";
    for (i, a) in words.iter().enumerate() {
        let value = match a.strip_prefix(flag) {
            Some("") => words.get(i + 1).copied(),
            Some(v) => v.strip_prefix('='),
            None => None,
        };
        if let Some(v) = value {
            return duration(v).ok_or_else(|| format!("{flag} {v} is not a duration"));
        }
    }
    Ok(CALL_TIMEOUT)
}

/// fleetd's duration form (`core::units`): `90s`, `2m`, `1h30m`.
pub fn duration(text: &str) -> Option<Duration> {
    const UNITS: [(&str, u64); 5] =
        [("ms", 1), ("s", 1000), ("m", 60_000), ("h", 3_600_000), ("d", 86_400_000)];
    let mut rest = text.trim();
    if rest.is_empty() {
        return None;
    }
    let mut total: u64 = 0;
    while !rest.is_empty() {
        let digits = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
        let n: u64 = rest[..digits].parse().ok()?;
        rest = &rest[digits..];
        let (unit, ms) = UNITS.into_iter().find(|(u, _)| rest.starts_with(u))?;
        total = total.checked_add(n.checked_mul(ms)?)?;
        rest = &rest[unit.len()..];
    }
    Some(Duration::from_millis(total))
}

/// The gap the idle test holds a request for: just under fleetd's
/// `gateway.call_timeout`, and always over the 60 s the spike saw.
pub fn idle_gap(timeout: Duration) -> Duration {
    timeout.saturating_sub(MARGIN).max(SEEN + Duration::from_secs(1))
}

/// A request through an http-proxy integration, from the fleet VM, that
/// its upstream answers only after the gap: the proxy must not cut it
/// before fleetd's `gateway.call_timeout` would.
pub fn idle(c: &Ctx) -> Check {
    let template = c.opts.slow_url.as_deref().ok_or_else(|| {
        Fail::skip("no slow upstream").hint(
            "make an http-proxy integration (--no-auth) to an upstream that answers {secs} seconds after the request, attach it to tag:daffy-fleet, and pass --slow-url 'https://<name>.int.exe.xyz/...{secs}...' or DAFFY_LIVE_SLOW_URL",
        )
    })?;
    let fleet = c.fleet();
    let timeout = call_timeout(&c.on(fleet, ARGV)?.stdout).map_err(Fail::new)?;
    let gap = idle_gap(timeout);
    let url = template.replace("{secs}", &gap.as_secs().to_string());
    let script = format!(
        "curl -sS -o /dev/null --max-time {} -w '%{{http_code}} %{{time_total}}' {}",
        gap.as_secs() + 60,
        quote(&url)
    );
    let out = c.on(fleet, &script)?;
    let (code, secs) = timed(&out.stdout);
    if code == 0 || code >= 500 {
        return Err(Fail::new(format!(
            "{url} answered {code} after {secs:.1}s, not after {}s (curl: {})",
            gap.as_secs(),
            clip(out.error_line(), 200)
        ))
        .hint(format!(
            "the http-proxy cuts an idle request before gateway.call_timeout ({}s): set daffy.fleet.gatewayCallTimeout under {secs:.0}s",
            timeout.as_secs()
        )));
    }
    if secs < gap.as_secs_f64() {
        return Err(Fail::new(format!(
            "{url} answered {code} after {secs:.1}s: the upstream did not hold it {}s",
            gap.as_secs()
        ))
        .hint("--slow-url must name an upstream that answers {secs} seconds after the request"));
    }
    Ok(format!(
        "an idle request of {}s through the http-proxy got {code} after {secs:.1}s; gateway.call_timeout is {}s",
        gap.as_secs(),
        timeout.as_secs()
    ))
}

/// `curl -w '%{http_code} %{time_total}'`: the status (0 for none) and the seconds.
pub fn timed(stdout: &str) -> (u16, f64) {
    let mut it = stdout.split_whitespace();
    let code = it.next().and_then(|c| c.parse().ok()).unwrap_or(0);
    let secs =
        it.next().and_then(|s| s.parse().ok()).filter(|s: &f64| s.is_finite()).unwrap_or(0.0);
    (code, secs)
}

/// The script agent-1 runs: one read-only call.
pub const GET_ME_SCRIPT: &str = "return await execute(\"github.get_me\", {});";

/// The tools a codemode test needs in the agent's prefix.
const CODEMODE_TOOLS: [&str; 2] = ["search_tools", "codemode"];

/// agent-1, told by the operator, runs `search_tools` and then a codemode
/// script that calls `github.get_me`: the call answers `ok` with the
/// login, and fleetd's record of its key is `done`.
pub fn get_me(c: &Ctx) -> Check {
    let agent = c.agents()[0];
    granted(c, agent, GET_ME)?;
    prefixed(c, agent)?;
    let since = last(c, agent)?;
    let text = format!(
        "{}: a test of your tools. First call search_tools with the query \"get_me\". Then call codemode with exactly this script: {GET_ME_SCRIPT} Then reply to the operator with one word.",
        c.nonce
    );
    c.on(agent, &format!("daffy send {}", quote(&text)))?;
    let call = wait_call(c, agent, since, |s| s.payload["tool"] == GET_ME)?;
    if call.outcome != "ok" || !call.result.contains("login") {
        return Err(Fail::new(format!(
            "{GET_ME} answered {}: {}",
            call.outcome,
            clip(&call.result, 300)
        ))
        .hint("on the fleet VM: daffy tools calls; check the github-mcp integration's PAT"));
    }
    let search = tool_step(&log(c, agent, since)?, "search_tools");
    if search.as_deref() != Some("ok") {
        return Err(Fail::new(format!(
            "{agent}'s search_tools step: {}",
            search.unwrap_or_else(|| "none".into())
        ))
        .hint(format!("ssh {agent}.exe.xyz daffy log --since {since}")));
    }
    recorded(c, agent, &call)?;
    Ok(format!(
        "{agent}: search_tools ok; codemode call {}/{} {GET_ME} ok ({}); fleetd's record is done",
        call.step_id,
        call.n,
        clip(&call.result, 80)
    ))
}

/// The names in the tools array of the prefix at `head`
/// (`core/context.md`, "Prefix source"): that of the last
/// `compaction_completed` in `events` whose `new_head` is `head`.
pub fn prefix_tools(events: &[Event], head: u64) -> Option<Vec<String>> {
    let set = events.iter().rev().find(|e| {
        e.kind == "compaction_completed" && e.payload["new_head"].as_u64() == Some(head)
    })?;
    let tools: Value = serde_json::from_str(set.payload["prefix"]["tools"].as_str()?).ok()?;
    Some(tools.as_array()?.iter().filter_map(|t| Some(t["name"].as_str()?.to_owned())).collect())
}

/// The agent's prefix has [`CODEMODE_TOOLS`]. A tool a deploy adds
/// reaches an agent only at its next compaction, so before one the model
/// cannot call it; the test fails here, before a model call.
fn prefixed(c: &Ctx, agent: &str) -> Result<(), Fail> {
    let s = c.daffy(agent, "status")?;
    let head = s["head"]
        .as_u64()
        .ok_or_else(|| Fail::new(format!("{agent}: daffy status has no head")))?;
    let set = c.daffy(agent, &format!("log --since {head} --kinds compaction_completed"))?;
    let names = prefix_tools(&parse::events(&set), head).ok_or_else(|| {
        Fail::new(format!("{agent}: no compaction_completed with the tools of head {head}"))
    })?;
    let missing: Vec<&str> =
        CODEMODE_TOOLS.into_iter().filter(|t| !names.iter().any(|n| n == t)).collect();
    if missing.is_empty() {
        return Ok(());
    }
    Err(Fail::new(format!(
        "{agent}'s prefix (head {head}) has no {}: a new tool reaches an agent only at its next compaction",
        missing.join(", ")
    ))
    .hint(format!(
        "ssh {agent}.exe.xyz daffy compact 'tools of the deploy', wait until daffy status shows a new head, then run again (if fleetd's definition of {agent} enables them)"
    )))
}

/// A gateway call in an agent's log: its `gateway_call_started` and
/// `gateway_call_completed`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    pub step_id: u64,
    pub n: u64,
    pub tool: String,
    pub outcome: String,
    pub result: String,
}

/// The completed calls in `events` whose `gateway_call_started` passes
/// `pick`, in log order.
pub fn calls(events: &[Event], pick: impl Fn(&Event) -> bool) -> Vec<Call> {
    let key = |e: &Event| (e.payload["step_id"].as_u64(), e.payload["n"].as_u64());
    events
        .iter()
        .filter(|e| e.kind == "gateway_call_started" && pick(e))
        .filter_map(|s| {
            let done =
                events.iter().find(|e| e.kind == "gateway_call_completed" && key(e) == key(s))?;
            let result = match &done.payload["result"] {
                Value::String(t) => t.clone(),
                v => v.to_string(),
            };
            Some(Call {
                step_id: s.payload["step_id"].as_u64()?,
                n: s.payload["n"].as_u64()?,
                tool: s.payload["tool"].as_str()?.to_owned(),
                outcome: done.payload["outcome"].as_str().unwrap_or("").to_owned(),
                result,
            })
        })
        .collect()
}

/// The outcome of the first tool step named `tool`, once it completed.
pub fn tool_step(events: &[Event], tool: &str) -> Option<String> {
    let started = events.iter().find(|e| {
        e.kind == "step_started"
            && e.payload["kind"]["type"] == "tool"
            && e.payload["kind"]["name"] == tool
    })?;
    let id = started.step_id.unwrap_or(started.seq);
    events
        .iter()
        .find(|e| e.kind == "step_completed" && e.step_id == Some(id))
        .map(|e| e.payload["outcome"].as_str().unwrap_or("").to_owned())
}

fn last(c: &Ctx, agent: &str) -> Result<u64, Fail> {
    let s = c.daffy(agent, "status")?;
    s["last"].as_u64().ok_or_else(|| Fail::new(format!("{agent}: daffy status has no last seq")))
}

fn log(c: &Ctx, agent: &str, since: u64) -> Result<Vec<Event>, Fail> {
    Ok(parse::events(&c.daffy(agent, &format!("log --since {since} --kinds {KINDS}"))?))
}

/// Waits for the first completed call after `since` that `pick` takes.
fn wait_call(
    c: &Ctx,
    agent: &str,
    since: u64,
    pick: impl Fn(&Event) -> bool,
) -> Result<Call, Fail> {
    c.poll(EVERY, || Ok(calls(&log(c, agent, since)?, &pick).into_iter().next()))?.ok_or_else(
        || {
            Fail::new(format!(
                "{agent}: no completed gateway call within {}s",
                c.opts.wait.as_secs()
            ))
            .hint(format!("ssh {agent}.exe.xyz daffy log --since {since}"))
        },
    )
}

/// fleetd's record of `call` (`daffy tools calls`) is `done` with the
/// same outcome.
fn recorded(c: &Ctx, agent: &str, call: &Call) -> Result<(), Fail> {
    let data = c.daffy(c.fleet(), &format!("tools calls {} --limit 100", quote(agent)))?;
    let row = data["calls"].as_array().and_then(|l| {
        l.iter().find(|r| {
            r["step_id"].as_u64() == Some(call.step_id) && r["n"].as_u64() == Some(call.n)
        })
    });
    match row {
        Some(r)
            if r["state"] == "done"
                && r["outcome"] == call.outcome.as_str()
                && r["tool"] == call.tool.as_str() =>
        {
            Ok(())
        }
        Some(r) => Err(Fail::new(format!("fleetd's record of {}/{} is {r}", call.step_id, call.n))),
        None => Err(Fail::new(format!(
            "fleetd has no record of {agent}'s call {}/{}",
            call.step_id, call.n
        ))),
    }
}

/// agent-1 creates one GitHub issue in `--github-repo` with a codemode
/// script it writes from `search_tools`: the call answers `ok` once,
/// the issue exists once, and the test closes it with `gh`.
pub fn write_call(c: &Ctx) -> Check {
    let repo = c.opts.github_repo.as_deref().ok_or_else(|| {
        Fail::skip("no GitHub repository for the issue").hint(
            "--github-repo <owner/repo> or DAFFY_LIVE_GITHUB_REPO: a repository the github-mcp PAT may write, with github.* granted to agent-1",
        )
    })?;
    let agent = c.agents()[0];
    let since = last(c, agent)?;
    let text = format!(
        "{n}: a test of a tool call that writes. Use search_tools to find the GitHub tool that creates an issue. Then call codemode with a script that creates one issue in {repo} with the title \"{n}\" and the body \"daffy vm-live: a gateway call that writes; the test closes it.\" Call it once. Then reply to the operator with one word.",
        n = c.nonce
    );
    c.on(agent, &format!("daffy send {}", quote(&text)))?;
    let ours = |s: &Event| s.payload["args"].to_string().contains(&c.nonce);
    let call = wait_call(c, agent, since, ours)?;
    if call.outcome != "ok" {
        let hint = if call.outcome == "not_granted" {
            format!("on the fleet VM: daffy tools grant {agent} {}", call.tool)
        } else {
            "check the github-mcp PAT's write access to the repository".into()
        };
        return Err(Fail::new(format!(
            "{} answered {}: {}",
            call.tool,
            call.outcome,
            clip(&call.result, 300)
        ))
        .hint(hint));
    }
    recorded(c, agent, &call)?;
    let sent = calls(&log(c, agent, since)?, ours);
    let issues =
        c.poll(EVERY, || Ok(Some(issues(c, repo, &c.nonce)?).filter(|l| !l.is_empty())))?;
    let issues = issues.unwrap_or_default();
    let closed = close(c, repo, &issues);
    if sent.len() != 1 || issues.len() != 1 {
        return Err(Fail::new(format!(
            "{} call(s) with the title, {} issue(s) titled {} in {repo}{closed}",
            sent.len(),
            issues.len(),
            c.nonce
        )));
    }
    Ok(format!(
        "{agent}: {} {}/{} ok, once; issue #{} in {repo}{closed}",
        call.tool, call.step_id, call.n, issues[0]
    ))
}

/// How many of `repo`'s newest issues [`issues`] reads: the agent's
/// issue is one of the last few made.
const NEWEST: u32 = 100;

/// The numbers of the issues in `repo` titled `title` (any state), from
/// the newest [`NEWEST`] by the REST list, which shows an issue as soon
/// as it is made. Not `gh issue list --search`: GitHub's search index
/// lags a new issue by up to a minute.
fn issues(c: &Ctx, repo: &str, title: &str) -> Result<Vec<u64>, Fail> {
    let path =
        format!("repos/{repo}/issues?state=all&sort=created&direction=desc&per_page={NEWEST}");
    let out = c.run(&Target::Local, &format!("gh api {}", quote(&path)))?;
    if !out.ok() {
        return Err(Fail::new(format!("gh api {path}: {}", out.error_line()))
            .hint("gh auth status: gh must read the repository"));
    }
    let v: Value = serde_json::from_str(out.stdout.trim())
        .map_err(|e| Fail::new(format!("gh api {path} is not JSON ({e})")))?;
    // The list holds pull requests too; they have a `pull_request` key.
    Ok(v.as_array()
        .into_iter()
        .flatten()
        .filter(|i| i["title"] == title && i.get("pull_request").is_none())
        .filter_map(|i| i["number"].as_u64())
        .collect())
}

/// Closes `issues` with `gh`; says so, or why not, after the run's text.
fn close(c: &Ctx, repo: &str, issues: &[u64]) -> String {
    let mut failed = Vec::new();
    for n in issues {
        let script = format!(
            "gh issue close {n} --repo {} --comment 'closed by cargo xtask vm-live'",
            quote(repo)
        );
        match c.run(&Target::Local, &script) {
            Ok(out) if out.ok() => {}
            Ok(out) => failed.push(format!("#{n}: {}", out.error_line())),
            Err(f) => failed.push(format!("#{n}: {}", f.detail)),
        }
    }
    match (issues.is_empty(), failed.is_empty()) {
        (true, _) => String::new(),
        (false, true) => "; closed".into(),
        (false, false) => format!("; close by hand: {}", failed.join(", ")),
    }
}

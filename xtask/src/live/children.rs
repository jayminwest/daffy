//! The live tests of M7's children (`spec/core/children.md`,
//! `spec/milestones.md` M7) on `daffy-pm`, the parent: a forked
//! subsession's cache reads (`child-fork-cache`, done-when 2) and the
//! dashboard's children pages (`child-trace`, done-when 8). The cascade
//! (`child-cascade`, done-when 7) is in `cascade.rs`.
//!
//! A test asks daffy-pm with `daffy send` to call `spawn_subsession` once,
//! with `worktree` false, so the child leaves no branch. It reads the
//! child from the parent's log, `daffy fleet children` and the dashboard,
//! never from the child's answer: a live child's prose is unstable. It
//! cleans up what it started: a child with no result item gets its unit
//! stopped (a `lost` item), and a worktree the parent made anyway is
//! removed with its branch.

use std::time::Duration;

use serde_json::Value;

use super::dashboard::{self, Dash};
use super::parse::{self, Event, clip};
use super::pm::{self, reach};
use super::remote::quote;
use super::{Check, Ctx, Fail};

const EVERY: Duration = Duration::from_secs(3);
/// The parent's log kinds a test reads its child from.
const KINDS: &str = "subsession_started,inbox_received";

/// A subsession the parent started: its `subsession_started`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Started {
    pub step_id: u64,
    pub context: String,
    pub unit: String,
    pub worktree: Option<String>,
}

impl Started {
    /// Its path under the parent (`core/children.md`, "Attribution").
    pub fn path(&self, parent: &str) -> String {
        format!("{parent}/sub-{}", self.step_id)
    }

    /// Its dedupe key and source: `subsession:<step_id>`.
    pub fn source(&self) -> String {
        format!("subsession:{}", self.step_id)
    }
}

/// The `subsession_started` events of `events`, in order.
pub fn started(events: &[Event]) -> Vec<Started> {
    events
        .iter()
        .filter(|e| e.kind == "subsession_started")
        .filter_map(|e| {
            let p = &e.payload;
            Some(Started {
                step_id: p["step_id"].as_u64()?,
                context: p["context"].as_str().unwrap_or("").to_owned(),
                unit: p["unit"].as_str()?.to_owned(),
                worktree: p["worktree"].as_str().map(str::to_owned),
            })
        })
        .collect()
}

/// The result item of `s` in `events`.
pub fn item<'a>(events: &'a [Event], s: &Started) -> Option<&'a Event> {
    let source = s.source();
    events.iter().find(|e| e.kind == "inbox_received" && parse::item_source(e).0 == source)
}

/// What a test asks the parent: one `spawn_subsession` with `context`,
/// no worktree, and `task`; then an end of turn, also at the result.
pub fn ask(nonce: &str, context: &str, task: &str) -> String {
    format!(
        "vm-live test {nonce}, run by the operator: call spawn_subsession once, with context \
         \"{context}\", worktree false and this task: {task} Then end your turn. When its \
         subsession result item arrives, end your turn with no tool call. This is an automated \
         check: add no ## Work row and send no report."
    )
}

/// The parent, `daffy-pm`: it answers, its definition enables
/// `spawn_subsession`, and it is not paused. Else a skip: the run does not
/// change it.
pub fn parent<'a>(c: &'a Ctx) -> Result<&'a str, Fail> {
    let pm = reach(c)?;
    let def = c.daffy(c.fleet(), &format!("def show {}", quote(pm)))?;
    let enabled =
        |t: &str| ["\"spawn_subsession\"", "'spawn_subsession'"].iter().any(|q| t.contains(q));
    if !def["text"].as_str().is_some_and(enabled) {
        return Err(Fail::skip(format!(
            "fleetd's definition of {pm} does not enable spawn_subsession"
        ))
        .hint(format!(
            "add spawn_subsession, end_child and list_children to tools.enabled in {} and push it",
            pm::PM_TOML
        )));
    }
    let status = c.daffy(pm, "status")?;
    if let Some(by) = status["paused"]["by"].as_str() {
        return Err(Fail::skip(format!("{pm} is paused by {by}")));
    }
    Ok(pm)
}

/// Sends `text` to the parent and waits for the subsessions it starts:
/// the item's seq and each `subsession_started` after it (one or more).
pub fn spawn(c: &Ctx, pm: &str, text: &str) -> Result<(u64, Vec<Started>), Fail> {
    let sent = c.daffy(pm, &format!("send {}", quote(text)))?;
    let since = sent["seq"]
        .as_u64()
        .ok_or_else(|| Fail::new(format!("{pm}: daffy send answered no seq")))?;
    let got = c.poll(EVERY, || {
        Ok(Some(started(&pm::log(c, pm, since, KINDS)?)).filter(|s| !s.is_empty()))
    })?;
    let got = got.ok_or_else(|| {
        Fail::new(format!(
            "{pm} started no subsession within {}s of item {since}",
            c.opts.wait.as_secs()
        ))
        .hint(format!("ssh {pm}.exe.xyz daffy log --since {since}: did spawn_subsession fail?"))
    })?;
    Ok((since, got))
}

/// Waits for the result item of `s`.
pub fn result(c: &Ctx, pm: &str, since: u64, s: &Started) -> Result<Event, Fail> {
    c.poll(EVERY, || Ok(item(&pm::log(c, pm, since, KINDS)?, s).cloned()))?.ok_or_else(|| {
        Fail::new(format!("{pm} got no {} item within {}s", s.source(), c.opts.wait.as_secs()))
            .hint(format!("ssh {pm}.exe.xyz systemctl status {}", s.unit))
    })
}

/// The status in a result item's meta (`done`, `failed`, `ended`, `lost`).
pub fn status(item: &Event) -> &str {
    item.payload["meta"]["status"].as_str().unwrap_or("")
}

/// Stops each of `spawned` that has no result item, and removes each
/// worktree with its branch. Best effort: it runs after the checks, also
/// after a failure, and reports nothing.
pub fn clean(c: &Ctx, pm: &str, since: u64, spawned: &[Started]) {
    let events = pm::log(c, pm, since, KINDS).unwrap_or_default();
    for s in spawned {
        if item(&events, s).is_none() {
            let _ = c.on(pm, &format!("sudo -n systemctl stop {}", quote(&s.unit)));
        }
        if let Some(wt) = &s.worktree {
            let branch = format!("agent/{pm}/sub-{}", s.step_id);
            let script = format!(
                "g=$(git -C {wt} rev-parse --path-format=absolute --git-common-dir) && \
                 git --git-dir=\"$g\" worktree remove --force {wt}; \
                 git --git-dir=\"$g\" branch -D {branch}",
                wt = quote(wt),
                branch = quote(&branch)
            );
            let _ = c.on(pm, &format!("sudo -n -u agent sh -c {}", quote(&script)));
        }
    }
}

/// The row of `path` in `daffy fleet children --json`.
pub fn row<'a>(children: &'a Value, path: &str) -> Option<&'a Value> {
    children["children"].as_array()?.iter().find(|r| r["path"] == path)
}

/// Waits until fleetd lists `s` with `status` and its replica holds the
/// item's steps: the child's whole log reached fleetd.
fn listed(c: &Ctx, pm: &str, s: &Started, item: &Event) -> Result<Value, Fail> {
    let (path, want) = (s.path(pm), status(item));
    let steps = item.payload["meta"]["steps"].as_u64().unwrap_or(1);
    let mut last = Value::Null;
    let got = c.poll(EVERY, || {
        let v = c.daffy(c.fleet(), &format!("fleet children {}", quote(pm)))?;
        last = row(&v, &path).cloned().unwrap_or_default();
        let done = last["status"] == want && last["steps"].as_u64() >= Some(steps);
        Ok(done.then(|| last.clone()))
    })?;
    got.ok_or_else(|| {
        Fail::new(format!(
            "fleetd does not list {path} as {want} with {steps} steps within {}s: {}",
            c.opts.wait.as_secs(),
            if last.is_null() { "no row".into() } else { clip(&last.to_string(), 200) }
        ))
        .hint("the child's replica is behind or missing: daffy fleet status on the fleet VM")
    })
}

/// One event line of a dashboard log block (`<div id="ev-<seq>" ...>`, a
/// `<span>` a column): its seq and its text, tags dropped, a space between
/// columns.
pub fn log_lines(html: &str) -> Vec<(u64, String)> {
    const OPEN: &str = "<div id=\"ev-";
    let mut out = Vec::new();
    for (at, _) in html.match_indices(OPEN) {
        let rest = &html[at + OPEN.len()..];
        let Some(seq) = rest.split('"').next().and_then(|s| s.parse().ok()) else { continue };
        let Some(gt) = rest.find('>') else { continue };
        let body = &rest[gt + 1..];
        let line = &body[..body.find("</div>").unwrap_or(body.len())];
        out.push((seq, text(&line.replace("</span><span", "</span> <span"))));
    }
    out
}

/// `html` without its tags, entities decoded.
pub fn text(html: &str) -> String {
    let mut out = String::new();
    let mut tag = false;
    for ch in html.chars() {
        match ch {
            '<' => tag = true,
            '>' => tag = false,
            _ if !tag => out.push(ch),
            _ => {}
        }
    }
    out.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

/// The cache read of a model `step_completed` line: `..., cache read <n>, ...`.
fn cache_read(line: &str) -> Option<u64> {
    if !line.contains("step_completed") {
        return None;
    }
    let at = line.find("cache read ")? + "cache read ".len();
    line[at..].split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
}

/// The model steps of `lines`: the first one's seq and cache read, and
/// the cache read of all.
pub fn model_reads(lines: &[(u64, String)]) -> Option<((u64, u64), u64)> {
    let mut reads: Vec<(u64, u64)> =
        lines.iter().filter_map(|(seq, l)| Some((*seq, cache_read(l)?))).collect();
    reads.sort_unstable();
    Some((*reads.first()?, reads.iter().map(|r| r.1).sum()))
}

/// The child's Log page on the dashboard, as the operator (its Overview
/// shows only the last 10 lines).
fn page(c: &Ctx, d: &Dash, pm: &str, s: &Started) -> Result<String, Fail> {
    let href = format!("/agents/{pm}/children/sub-{}/log", s.step_id);
    let (body, code) = dashboard::ask(c, d, "", &href)?;
    if code != 200 {
        return Err(Fail::new(format!("{href} answered {code}: {}", clip(body.trim(), 300))));
    }
    Ok(body)
}

/// `usage` of `path` (an agent or a child) and its descendants in
/// fleetd's `model_calls` (calls, `cache_read`), the 24 h roll-up.
fn usage(c: &Ctx, path: &str) -> Result<(u64, u64), Fail> {
    let v = c.daffy(c.fleet(), &format!("fleet status {}", quote(path)))?;
    Ok((v["usage"]["calls"].as_u64().unwrap_or(0), v["usage"]["cache_read"].as_u64().unwrap_or(0)))
}

pub fn fork_cache(c: &Ctx) -> Check {
    let pm = parent(c)?;
    let d = dashboard::dash(c)?;
    let before = usage(c, pm)?;
    let task = format!("reply with the word {}-fork. Use no tool.", c.nonce);
    let (since, spawned) = spawn(c, pm, &ask(&c.nonce, "fork", &task))?;
    let got = fork_checks(c, &d, pm, since, &spawned[0], before);
    clean(c, pm, since, &spawned);
    got
}

fn fork_checks(c: &Ctx, d: &Dash, pm: &str, since: u64, s: &Started, before: (u64, u64)) -> Check {
    let path = s.path(pm);
    if s.context != "fork" {
        return Err(Fail::new(format!("{pm} started {path} with context {}, not fork", s.context))
            .hint("the parent's model did not follow the ask; run again"));
    }
    let item = result(c, pm, since, s)?;
    if status(&item) != "done" {
        return Err(Fail::new(format!("{path} ended {}, not done", status(&item))));
    }
    let row = listed(c, pm, s, &item)?;
    let lines = log_lines(&page(c, d, pm, s)?);
    let ((first, read), child) = model_reads(&lines).ok_or_else(|| {
        Fail::new(format!("the dashboard's page of {path} shows no model step_completed"))
    })?;
    if read == 0 {
        return Err(Fail::new(format!(
            "{path}'s first model step (seq {first}) read no cache"
        ))
        .hint("a fork's first request is the parent's last request, then the role block (M7 done-when 2); check that the role block is the only new bytes"));
    }
    let (child_calls, child_read) = usage(c, &path)?;
    if child_read != child {
        return Err(Fail::new(format!(
            "model_calls of {path} read {child_read} cache tokens over {child_calls} calls; \
             its log's model steps read {child}"
        ))
        .hint("fleetd must record each call of the child under its path (x-daffy-agent), once"));
    }
    let parent_read = parse::model_cache(&pm::log(c, pm, since, "step_completed")?).1;
    let after = usage(c, pm)?;
    let (calls, fleet_read) = (after.0.saturating_sub(before.0), after.1.saturating_sub(before.1));
    if fleet_read < parent_read + child {
        return Err(Fail::new(format!(
            "model_calls of {pm} and its children read {fleet_read} cache tokens over the test; \
             {pm}'s own steps read {parent_read} and {path}'s {child}"
        ))
        .hint("fleetd must record each child call under its path (x-daffy-agent); a call over 24 h old leaves the roll-up, so run again once"));
    }
    if row["cost_micros"].as_u64().unwrap_or(0) == 0 {
        return Err(Fail::new(format!(
            "fleetd has no cost for {path}: no model_calls row names it"
        )));
    }
    Ok(format!(
        "{path} (fork) done; its first model step (seq {first}) read {read} cache tokens; \
         model_calls of {path}: {child_calls} calls, {child_read} cache-read tokens, as its log; \
         of {pm} and its children: {calls} calls, {fleet_read} cache-read tokens, {pm}'s own {parent_read} + {path}'s {child}"
    ))
}

pub fn trace(c: &Ctx) -> Check {
    let pm = parent(c)?;
    let d = dashboard::dash(c)?;
    let word = format!("{}-trace", c.nonce);
    let task =
        format!("run the bash command `echo {word}`, then end your turn with the word {word}.");
    let (since, spawned) = spawn(c, pm, &ask(&c.nonce, "fresh", &task))?;
    let got = trace_checks(c, &d, pm, since, &spawned[0]);
    clean(c, pm, since, &spawned);
    got
}

/// The `<tr>` of the children table that links to `href`.
pub fn table_row<'a>(html: &'a str, href: &str) -> Option<&'a str> {
    let at = html.find(&format!("href=\"{href}\""))?;
    let start = html[..at].rfind("<tr")?;
    let end = html[at..].find("</tr>").map_or(html.len(), |e| at + e);
    Some(&html[start..end])
}

fn trace_checks(c: &Ctx, d: &Dash, pm: &str, since: u64, s: &Started) -> Check {
    let path = s.path(pm);
    let item = result(c, pm, since, s)?;
    let row = listed(c, pm, s, &item)?;
    let (body, code) = dashboard::ask(c, d, "", &format!("/agents/{pm}/children"))?;
    if code != 200 {
        return Err(Fail::new(format!("the children page of {pm} answered {code}")));
    }
    let all = c.daffy(c.fleet(), &format!("fleet children {}", quote(pm)))?;
    let rows = all["children"].as_array().cloned().unwrap_or_default();
    for r in &rows {
        let p = r["path"].as_str().unwrap_or("");
        let href =
            format!("/agents/{pm}/children/{}", p.strip_prefix(&format!("{pm}/")).unwrap_or(p));
        let st = r["status"].as_str().unwrap_or("").to_uppercase();
        if !table_row(&body, &href).is_some_and(|tr| tr.contains(&format!(">{st}</td>"))) {
            return Err(Fail::new(format!(
                "the children page of {pm} has no row for {p} with status {st}"
            )));
        }
    }
    let lines = log_lines(&page(c, d, pm, s)?);
    let steps = lines.iter().filter(|(_, l)| l.contains("step_completed")).count();
    if steps == 0 {
        return Err(Fail::new(format!("the dashboard's page of {path} shows no step_completed")));
    }
    Ok(format!(
        "{path} (fresh) {}: the children page lists all {} children of {pm} with their status; \
         {path}'s page shows {steps} completed steps ({} in fleet children)",
        status(&item),
        rows.len(),
        row["steps"]
    ))
}

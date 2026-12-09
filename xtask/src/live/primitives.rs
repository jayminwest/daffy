//! The live tests of M9's primitive pages (`fleetd/dashboard.md`,
//! "Primitive pages (M9)" and "Tests"): daffy-pm's Overview and five pages
//! (`dashboard-primitives`) and the seven pages of one of its children
//! (`child-primitives`), each against its replica (M9 done-when 8).
//!
//! Both only read. The child is one fleetd already lists (`child-trace`
//! leaves an ended subsession); with none the test skips. A fact that
//! moves while the test reads (a step, a push of the replica) makes it
//! read again, up to `--wait`; only a mismatch that stays fails.

use std::time::Duration;

use serde_json::Value;

use super::children::{log_lines, text};
use super::dashboard::{self, Dash, writing_forms};
use super::parse::clip;
use super::pm::reach;
use super::remote::quote;
use super::{Check, Ctx, Fail};

const EVERY: Duration = Duration::from_secs(2);

/// An agent's pages under `/agents/<a>`: the Overview, then the five.
pub const PAGES: [&str; 6] = ["", "/context", "/model", "/trigger", "/tools", "/harness"];

/// What a replica says that its pages must show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Facts {
    pub agent_seq: u64,
    /// The version of its last `definition_loaded`, and fleetd's latest.
    pub running: u64,
    pub latest: Option<u64>,
    /// The running definition's `model`.
    pub model: String,
    /// Inbox items `pending` or `deferred`.
    pub pending: u64,
}

/// The top-level `model` of a definition's TOML text.
pub fn model_of(toml: &str) -> Option<String> {
    toml.lines().take_while(|l| !l.trim_start().starts_with('[')).find_map(|l| {
        let rest = l.trim().strip_prefix("model")?.trim_start().strip_prefix('=')?;
        let rest = rest.trim_start().strip_prefix('"')?;
        Some(rest[..rest.find('"')?].to_owned())
    })
}

/// The Overview's Definition cell: `v<running>`, and `(v<latest> saved)`
/// after it when a later version waits.
pub fn def_label(running: u64, latest: Option<u64>) -> String {
    match latest {
        Some(l) if l > running => format!("v{running} (v{l} saved)"),
        _ => format!("v{running}"),
    }
}

/// The part of `html` from the tag with `id` to the end of its table or
/// key-value list (`ui::kv`, `<dl>`), whichever ends first.
pub fn section<'a>(html: &'a str, id: &str) -> &'a str {
    let Some(at) = html.find(&format!("id=\"{id}\"")) else { return "" };
    let rest = &html[at..];
    let end = ["</table>", "</dl>"].iter().filter_map(|e| rest.find(e)).min();
    &rest[..end.unwrap_or(rest.len())]
}

/// The value of `label` in the key-value list with `id`: the first
/// `<dd>` after `<dt>label</dt>`, tags dropped. `None` when the list has
/// no such row.
pub fn value(html: &str, id: &str, label: &str) -> Option<String> {
    let list = section(html, id);
    let dt = format!("<dt>{label}</dt>");
    let rest = &list[list.find(&dt)? + dt.len()..];
    let rest = rest.strip_prefix("<dd")?;
    let body = &rest[rest.find('>')? + 1..];
    Some(text(&body[..body.find("</dd>")?]))
}

/// What of `f` the agent's pages (`pages[i]` the body of [`PAGES`]`[i]`)
/// do not show, one line each; empty when they agree.
pub fn agent_misses(f: &Facts, pages: &[String]) -> Vec<String> {
    let [overview, _, model, trigger, _, harness] = pages else {
        return vec![format!("{} pages, not {}", pages.len(), PAGES.len())];
    };
    let label = def_label(f.running, f.latest);
    let pending = value(trigger, "inbox-summary", "Pending").unwrap_or_default();
    let replication = value(harness, "harness-runtime", "Replication").unwrap_or_default();
    let checks = [
        (overview.as_str(), format!(">{} (replicated ", f.agent_seq), "Overview: Seq"),
        (overview, format!(">{label}<"), "Overview: Definition"),
        (overview, format!(">{} item", f.pending), "Overview: Trigger's Pending"),
        (&pending, format!("{} item", f.pending), "Trigger: Pending"),
        (&replication, format!("agent_seq {}, replicated ", f.agent_seq), "Harness: Replication"),
    ];
    let mut out: Vec<String> = checks
        .into_iter()
        .filter(|(page, needle, _)| !page.contains(needle.as_str()))
        .map(|(_, needle, what)| format!("{what} lacks '{needle}'"))
        .collect();
    if !value(model, "model-running", "Model").is_some_and(|m| m.contains(&f.model)) {
        out.push(format!("Model: Running lacks {}", f.model));
    }
    out
}

/// A page of the dashboard as the operator; anything but 200 fails.
fn page(c: &Ctx, d: &Dash, path: &str) -> Result<String, Fail> {
    let (body, code) = dashboard::ask(c, d, "", path)?;
    if code != 200 {
        return Err(Fail::new(format!("{path} answered {code}: {}", clip(body.trim(), 300))));
    }
    Ok(body)
}

/// `pm`'s facts once its replica holds its whole log: lag 0, and the
/// agent's last seq is fleetd's `agent_seq`. `None` while it does not.
fn facts(c: &Ctx, pm: &str) -> Result<Option<Facts>, Fail> {
    let v = c.daffy(c.fleet(), &format!("fleet status {}", quote(pm)))?;
    let agent_seq = v["agent_seq"].as_u64().unwrap_or(0);
    if v["lag"].as_u64() != Some(0) {
        return Ok(None);
    }
    let st = c.daffy(pm, "status")?;
    if st["last"].as_u64() != Some(agent_seq) {
        return Ok(None);
    }
    let running = v["running"]
        .as_u64()
        .ok_or_else(|| Fail::new(format!("fleetd's replica of {pm} has no definition_loaded")))?;
    let def = c.daffy(c.fleet(), &format!("def show {} --version {running}", quote(pm)))?;
    let model = def["text"].as_str().and_then(model_of).ok_or_else(|| {
        Fail::new(format!("v{running} of {pm}'s definition has no top-level model"))
    })?;
    let pending = st["pending_items"].as_u64().unwrap_or(0);
    Ok(Some(Facts { agent_seq, running, latest: v["latest"].as_u64(), model, pending }))
}

pub fn agent(c: &Ctx) -> Check {
    let pm = reach(c)?;
    let d = dashboard::dash(c)?;
    let mut last = String::from("its replica never caught up (lag 0, seq equal to daffy status)");
    let got = c.poll(EVERY, || {
        let Some(f) = facts(c, pm)? else { return Ok(None) };
        let pages = PAGES
            .iter()
            .map(|p| page(c, &d, &format!("/agents/{pm}{p}")))
            .collect::<Result<Vec<_>, _>>()?;
        // The agent moved while the pages were read: read again.
        if facts(c, pm)?.as_ref() != Some(&f) {
            return Ok(None);
        }
        let misses = agent_misses(&f, &pages);
        if misses.is_empty() {
            return Ok(Some(f));
        }
        last = misses.join("; ");
        Ok(None)
    })?;
    let f = got.ok_or_else(|| {
        Fail::new(format!("{pm}'s pages do not agree with its replica within {}s: {last}", c.opts.wait.as_secs()))
            .hint("each fact is fleetd's (daffy fleet status, def show) or the agent's own (daffy status) at the same seq")
    })?;
    Ok(format!(
        "{pm}: Overview and the five pages answer 200; seq {}, {}, model {}, {} pending as its replica",
        f.agent_seq,
        def_label(f.running, f.latest),
        f.model,
        f.pending
    ))
}

/// A child's pages: [`PAGES`], then its Log.
fn child_pages() -> impl Iterator<Item = &'static str> {
    PAGES.into_iter().chain(["/log"])
}

/// `html` without its `Read only` lines: the links a child page may have
/// to its parent's pages.
pub fn sans_read_only(html: &str) -> String {
    const OPEN: &str = "<p class=\"small gray\">Read only: ";
    let mut out = String::new();
    let mut rest = html;
    while let Some(at) = rest.find(OPEN) {
        out.push_str(&rest[..at]);
        rest = rest[at..].find("</p>").map_or("", |e| &rest[at + e + 4..]);
    }
    out.push_str(rest);
    out
}

/// What a child page (`body` of `path`, child `child` of `pm`) must never
/// have: another heading, a form that writes, or a link to `pm`'s
/// `state.md` or definition outside its `Read only` lines.
pub fn child_faults(pm: &str, child: &str, path: &str, body: &str) -> Vec<String> {
    let mut out = Vec::new();
    // The title line: under the agent's Children, the child's last segment.
    let last = child.rsplit('/').next().unwrap_or(child);
    if !body.contains(&format!("&gt; </span>{last} <span id=\"head-status\"")) {
        out.push(format!("{path}: no title line for {child}"));
    }
    let forms = writing_forms(body);
    if !forms.is_empty() {
        out.push(format!("{path}: a form that writes: {}", forms.join(" ")));
    }
    let own = format!("/agents/{pm}/children/");
    let links = sans_read_only(body);
    let bad = links.match_indices("href=\"").filter_map(|(at, m)| {
        let href = links[at + m.len()..].split('"').next()?;
        let parent = !href.starts_with(&own)
            && (href == format!("/agents/{pm}/harness") || href.contains("state.md"));
        parent.then_some(href)
    });
    out.extend(bad.map(|h| format!("{path}: a link to {pm}'s {h}")));
    out
}

/// A child's Harness Runtime's Replication: replicated seq and agent seq.
pub fn replication(harness: &str) -> Option<(u64, u64)> {
    let cell = value(harness, "harness-runtime", "Replication")?;
    let (a, b) = cell.split_once(" of ")?;
    Some((a.trim().parse().ok()?, b.trim().parse().ok()?))
}

/// What of `row` (its `daffy fleet status <path>`) the child's pages
/// (in [`child_pages`] order) do not show, and whether its Log ends at the
/// seq its replica holds.
pub fn child_misses(row: &Value, pages: &[String]) -> Vec<String> {
    let [overview, _, model, _, _, harness, log] = pages else {
        return vec![format!("{} pages, not 7", pages.len())];
    };
    let status = row["status"].as_str().unwrap_or("");
    let steps = row["steps"].as_u64().unwrap_or(0);
    let mut out = Vec::new();
    let want = status.to_uppercase();
    if value(overview, "child-summary", "Status").as_deref() != Some(want.as_str()) {
        out.push(format!("Overview: Status is not {want}"));
    }
    let want = format!("{status}, {steps} steps");
    if value(harness, "harness-runtime", "Status").as_deref() != Some(want.as_str()) {
        out.push(format!("Harness: Runtime's Status is not '{want}'"));
    }
    let running = value(model, "model-running", "Model").unwrap_or_default();
    match row["model"].as_str() {
        Some(m) if !m.is_empty() && !running.contains(m) => {
            out.push(format!("Model: Running lacks {m}"));
        }
        _ => {}
    }
    let newest = log_lines(log).iter().map(|(seq, _)| *seq).max();
    match replication(harness) {
        None => out.push("Harness: no Replication '<replicated> of <agent>'".into()),
        Some((held, _)) if newest != Some(held) => {
            out.push(format!("Log's newest event is {newest:?}, its replica holds seq {held}"));
        }
        Some(_) => {}
    }
    out
}

/// The first child fleetd lists for `pm` (running ones first), or a skip.
fn first_child(c: &Ctx, pm: &str) -> Result<String, Fail> {
    let all = c.daffy(c.fleet(), &format!("fleet children {}", quote(pm)))?;
    let path = all["children"].as_array().and_then(|r| r.first()).and_then(|r| r["path"].as_str());
    path.map(str::to_owned).ok_or_else(|| {
        Fail::skip(format!("fleetd lists no child of {pm}"))
            .hint("cargo xtask vm-live --write --only child-trace leaves an ended subsession")
    })
}

pub fn child(c: &Ctx) -> Check {
    let pm = reach(c)?;
    let d = dashboard::dash(c)?;
    let path = first_child(c, pm)?;
    let rel = path.strip_prefix(&format!("{pm}/")).unwrap_or(&path);
    let base = format!("/agents/{pm}/children/{rel}");
    let row = || c.daffy(c.fleet(), &format!("fleet status {}", quote(&path)));
    let mut last = String::new();
    let got = c.poll(EVERY, || {
        let before = row()?;
        let pages = child_pages()
            .map(|p| page(c, &d, &format!("{base}{p}")))
            .collect::<Result<Vec<_>, _>>()?;
        let faults: Vec<String> = child_pages()
            .zip(&pages)
            .flat_map(|(p, body)| child_faults(pm, &path, &format!("{base}{p}"), body))
            .collect();
        if !faults.is_empty() {
            return Err(Fail::new(faults.join("; "))
                .hint("a child page is read only (fleetd/dashboard.md, \"Child pages\")"));
        }
        let after = row()?;
        if after != before {
            return Ok(None);
        }
        let misses = child_misses(&after, &pages);
        if misses.is_empty() {
            return Ok(Some(after));
        }
        last = misses.join("; ");
        Ok(None)
    })?;
    let r = got.ok_or_else(|| {
        Fail::new(format!(
            "{path}'s pages do not agree with its replica within {}s: {last}",
            c.opts.wait.as_secs()
        ))
    })?;
    Ok(format!(
        "{path} ({}): its seven pages answer 200 with no form; status {}, {} steps, model {} and its Log as its replica",
        r["kind"].as_str().unwrap_or("-"),
        r["status"].as_str().unwrap_or("-"),
        r["steps"],
        r["model"].as_str().unwrap_or("-")
    ))
}

//! The live tests of `daffy-pm`, the PM agent (`spec/agents/pm.md`,
//! "Tests"; `spec/milestones.md` M6): its definition and agentd (`pm-up`)
//! and work the operator gives it in its web-chat DM (`pm-assign`); its
//! nightly check is in `nightly.rs`. They read the agent's log, which its
//! replica in fleetd copies event for event, and change nothing.

use std::collections::{BTreeMap, BTreeSet};

use super::parse::{self, Event, Send, clip};
use super::remote::{Target, quote};
use super::{Check, Ctx, Fail, Role};

/// The definition's source in the repo (D6).
pub const PM_TOML: &str = "agents/pm.toml";
/// The kinds a turn is read from.
pub const TURN_KINDS: &str = "inbox_delivered,step_started,step_completed";

/// `daffy-pm`'s VM, or a skip when it does not answer ssh: M6 makes it, so
/// a run before then skips the `pm-*` tests (preflight does not ask for it).
pub fn reach<'a>(c: &'a Ctx) -> Result<&'a str, Fail> {
    let pm = c.vm(Role::Pm);
    let why = match c.on(pm, "true") {
        Ok(out) if out.ok() => return Ok(pm),
        Ok(out) => format!("{pm}: `true` exited {:?}: {}", out.code, out.error_line()),
        Err(f) => f.detail,
    };
    Err(Fail::skip(why).hint(
        "provision it as in spec/agents/pm.md, \"Name and VM\", or name it with --pm or DAFFY_LIVE_PM",
    ))
}

/// The last seq of `vm`'s log.
pub fn last(c: &Ctx, vm: &str) -> Result<u64, Fail> {
    let s = c.daffy(vm, "status")?;
    s["last"].as_u64().ok_or_else(|| Fail::new(format!("{vm}: daffy status has no last seq")))
}

/// `vm`'s events after `since` of `kinds`.
pub fn log(c: &Ctx, vm: &str, since: u64, kinds: &str) -> Result<Vec<Event>, Fail> {
    Ok(parse::events(&c.daffy(vm, &format!("log --since {since} --kinds {kinds}"))?))
}

/// The VM's clock, in unix ms: the log's `ts` comes from it.
pub fn now_ms(c: &Ctx, vm: &str) -> Result<i64, Fail> {
    let out = c.on(vm, "date +%s")?;
    let secs: i64 = out.stdout.trim().parse().map_err(|_| {
        Fail::new(format!("{vm}: date +%s printed '{}'", clip(out.stdout.trim(), 60)))
    })?;
    Ok(secs * 1000)
}

pub fn up(c: &Ctx) -> Check {
    let pm = reach(c)?;
    let state = c.on(pm, "systemctl is-active agentd")?;
    if state.stdout.trim() != "active" {
        return Err(Fail::new(format!("agentd is {} on {pm}", state.stdout.trim()))
            .hint(format!("ssh {pm}.exe.xyz journalctl -u agentd -n 50")));
    }
    let version = c.on(pm, "agentd --version")?;
    let commit = parse::version_commit(&version.stdout).ok_or_else(|| {
        Fail::new(format!(
            "{pm}: agentd --version names no commit: {}",
            clip(version.stdout.trim(), 100)
        ))
    })?;
    let status = c.daffy(pm, "status")?;
    if status["agent"] != pm {
        return Err(Fail::new(format!("{pm}'s agentd says it is {}", status["agent"]))
            .hint("the definition's name must be the VM's name"));
    }
    let def = c.daffy(c.fleet(), &format!("def show {}", quote(pm)))?;
    let text =
        def["text"].as_str().ok_or_else(|| Fail::new(format!("def show {pm} has no text")))?;
    let file = at_commit(c, pm, commit)?;
    let v = &def["version"];
    match difference(&unversioned(text), &unversioned(&file)) {
        None => Ok(format!(
            "{pm} runs agentd {commit}; fleetd's v{v} equals {PM_TOML} at {commit} but for version"
        )),
        Some((line, fleetd, repo)) => Err(Fail::new(format!(
            "fleetd's v{v} of {pm} differs from {PM_TOML} at {commit} at line {line}: fleetd '{fleetd}', repo '{repo}'"
        ))
        .hint(format!(
            "save the repo's file (on the fleet VM: daffy def push {pm} <its copy of {PM_TOML}>), or bring fleetd's change into the repo by a pull request"
        ))),
    }
}

/// `agents/pm.toml` at `commit`, from this checkout.
fn at_commit(c: &Ctx, pm: &str, commit: &str) -> Result<String, Fail> {
    let object = quote(&format!("{commit}^{{commit}}"));
    if !c.run(&Target::Local, &format!("git cat-file -e {object}"))?.ok() {
        return Err(Fail::new(format!("this checkout has no commit {commit}, which {pm} runs"))
            .hint("git fetch origin, then run again"));
    }
    let out =
        c.run(&Target::Local, &format!("git show {}", quote(&format!("{commit}:{PM_TOML}"))))?;
    if !out.ok() {
        return Err(Fail::new(format!("{PM_TOML} is not in {commit}: {}", out.error_line())).hint(
            format!(
                "{pm}'s definition comes from {PM_TOML} (D6): add it to the repo, deploy a build that has it, and save it in fleetd (daffy def add {pm} {PM_TOML})"
            ),
        ));
    }
    Ok(out.stdout)
}

/// One line of a TOML text, with its end, and its dotted key
/// (`operator.address` under `[operator]` too) if it is a `key = value`
/// line outside a multi-line string.
struct Line<'a> {
    text: &'a str,
    key: Option<String>,
}

fn toml_lines(text: &str) -> Vec<Line<'_>> {
    let mut out = Vec::new();
    let (mut table, mut open) = (String::new(), None);
    for line in text.split_inclusive('\n') {
        let mut key = None;
        if open.is_none() {
            let t = line.trim();
            if t.starts_with('[') {
                t.trim_matches(['[', ']']).trim().clone_into(&mut table);
            } else if let Some((k, _)) = t.split_once('=') {
                let k = k.trim();
                let bare = !k.is_empty()
                    && k.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b));
                if bare {
                    key =
                        Some(if table.is_empty() { k.to_owned() } else { format!("{table}.{k}") });
                }
            }
        }
        open = strings_after(line, open);
        out.push(Line { text: line, key });
    }
    out
}

/// The multi-line string still open at the end of `line`, given the one
/// open at its start (as `daffy_core`'s `stamp` reads a text).
fn strings_after(line: &str, mut open: Option<&'static str>) -> Option<&'static str> {
    let mut rest = line;
    loop {
        if let Some(delim) = open {
            let Some(at) = rest.find(delim) else { return open };
            rest = &rest[at + delim.len()..];
            open = None;
        } else {
            let (at, delim) = ["\"\"\"", "'''"]
                .into_iter()
                .filter_map(|d| rest.find(d).map(|at| (at, d)))
                .min_by_key(|(at, _)| *at)?;
            rest = &rest[at + delim.len()..];
            open = Some(delim);
        }
    }
}

/// `text` without its top-level `version` line: fleetd's `stamp` sets
/// that line and changes no other byte (`fleetd/definitions.md`).
pub fn unversioned(text: &str) -> String {
    toml_lines(text)
        .into_iter()
        .filter(|l| l.key.as_deref() != Some("version"))
        .map(|l| l.text)
        .collect()
}

/// The first line where `a` and `b` differ: its number and both lines.
pub fn difference(fleetd: &str, repo: &str) -> Option<(usize, String, String)> {
    let (mut ours, mut theirs) = (fleetd.lines(), repo.lines());
    for n in 1.. {
        match (ours.next(), theirs.next()) {
            (None, None) => return None,
            (here, there) if here == there => {}
            (here, there) => {
                let show = |s: Option<&str>| s.map_or_else(|| "(end)".into(), |s| clip(s, 80));
                return Some((n, show(here), show(there)));
            }
        }
    }
    None
}

/// The definition's `operator.address`: the address a reply reaches the
/// operator by.
pub fn operator_address(text: &str) -> Option<String> {
    operator_field(text, "address")
}

/// The definition's `operator.<field>` string, if set and not empty.
fn operator_field(text: &str, field: &str) -> Option<String> {
    let key = format!("operator.{field}");
    let line = toml_lines(text).into_iter().find(|l| l.key.as_deref() == Some(key.as_str()))?;
    let value = line.text.split_once('=')?.1.trim();
    let value = value.strip_prefix('"')?.split('"').next()?;
    (!value.is_empty()).then(|| value.to_owned())
}

/// The addresses a reply to `item` reaches the operator by (identity rule
/// 4, `spec/agents/pm.md`): `operator`, the definition's
/// `operator.address`, and the item's own source if it is the operator's
/// DM (`chat:dm/<agent>`). Never a room, a thread or another conversation.
pub fn operator_addresses(def: &str, item: &Event) -> Vec<String> {
    let mut to = vec!["operator".to_owned()];
    to.extend(operator_field(def, "address"));
    if from_operator_dm(item)
        && let Some(source) = item.payload["source"].as_str()
        && !to.iter().any(|t| t == source)
    {
        to.push(source.to_owned());
    }
    to
}

/// The row ids (`w<n>`) of the `## Work` table in a `state.md`.
pub fn work_ids(state: &str) -> BTreeSet<String> {
    let mut on = false;
    let mut ids = BTreeSet::new();
    for line in state.lines() {
        if let Some(h) = line.strip_prefix("## ") {
            on = h.trim() == "Work";
            continue;
        }
        let cell = line.trim().strip_prefix('|').and_then(|r| r.split('|').next()).map(str::trim);
        let id = cell.filter(|c| {
            c.strip_prefix('w')
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        });
        if let (true, Some(id)) = (on, id) {
            ids.insert(id.to_owned());
        }
    }
    ids
}

/// The content of `state.md` after the last `state_changed` before seq
/// `before` (empty before the first).
pub fn state_before(events: &[Event], before: u64) -> String {
    let mut texts: BTreeMap<&str, &str> = BTreeMap::new();
    let mut now = "";
    for e in events.iter().filter(|e| e.kind == "state_changed" && e.seq < before) {
        let hash = e.payload["hash"].as_str().unwrap_or("");
        if let Some(t) = e.payload["text"].as_str() {
            texts.entry(hash).or_insert(t);
        }
        now = texts.get(hash).copied().unwrap_or("");
    }
    now.to_owned()
}

/// The turn the model sees item `item` in: from the `inbox_delivered`
/// that holds it to the first model step after it that ends with no
/// `tool_use` (`spec/README.md`, "turn"), or the end of `events` while
/// the turn is open.
pub fn turn_of(events: &[Event], item: u64) -> Option<&[Event]> {
    let start = events.iter().position(|e| {
        e.kind == "inbox_delivered"
            && e.payload["items"]
                .as_array()
                .is_some_and(|l| l.iter().any(|i| i.as_u64() == Some(item)))
    })?;
    let ends = |e: &Event| {
        let out = &e.payload["output"];
        e.kind == "step_completed"
            && out["type"] == "model"
            && !out["content"].as_array().is_some_and(|b| b.iter().any(|b| b["type"] == "tool_use"))
    };
    let end = events[start..].iter().position(ends).map_or(events.len(), |i| start + i + 1);
    Some(&events[start..end])
}

/// Whether the turn has an ok `send` to one of `to`, the operator's
/// addresses.
pub fn reported(turn: &[Event], to: &[&str]) -> Result<(), String> {
    match parse::send_to_any(turn, to) {
        Send::Done(o) if o == "ok" => Ok(()),
        Send::Done(o) => Err(format!("its send to operator ended {o}")),
        Send::Running => Err("its send to operator has not completed".into()),
        Send::None => Err("no send to operator in its turn".into()),
    }
}

/// Whether item `item`'s turn adds a `## Work` row and sends to one of
/// `operator`, the operator's addresses (M6 done-when 3): what it added, or why
/// not.
///
/// # Errors
///
/// What the turn lacks.
pub fn assigned(
    state: &[Event],
    steps: &[Event],
    item: u64,
    operator: &[&str],
) -> Result<String, String> {
    let turn =
        turn_of(steps, item).ok_or("the model has not seen it (no inbox_delivered holds it)")?;
    let (from, to) = (turn[0].seq, turn[turn.len() - 1].seq);
    let before = work_ids(&state_before(state, from));
    let after = work_ids(&state_before(state, to + 1));
    let added: Vec<String> = after.difference(&before).cloned().collect();
    if added.is_empty() {
        return Err(format!("no ## Work row added in its turn (seqs {from}-{to})"));
    }
    reported(turn, operator)?;
    Ok(format!(
        "{} added to ## Work and an ok send to operator in one turn (seqs {from}-{to})",
        added.join(", ")
    ))
}

/// An item from the operator's DM with this agent (`agentd/channels/web.md`,
/// "Inbound"): source `chat:dm/<agent>`, `sender_kind = operator`,
/// `addressed = dm`.
fn from_operator_dm(e: &Event) -> bool {
    e.kind == "inbox_received"
        && e.payload["meta"]["sender_kind"] == "operator"
        && e.payload["meta"]["addressed"] == "dm"
        && e.payload["source"].as_str().is_some_and(|s| s.starts_with("chat:dm/"))
}

pub fn assign(c: &Ctx) -> Check {
    let pm = reach(c)?;
    let def = c.daffy(c.fleet(), &format!("def show {}", quote(pm)))?;
    let text = def["text"].as_str().unwrap_or("");
    let address = operator_address(text).ok_or_else(|| {
        Fail::new(format!("fleetd's definition of {pm} has no operator.address"))
            .hint("spec/agents/pm.md, invariant 1: operator.address is chat:dm/<agent>")
    })?;
    if !address.starts_with("chat:dm/") {
        return Err(Fail::new(format!(
            "{pm}'s operator.address is '{address}', not chat:dm/<agent>"
        ))
        .hint("spec/agents/pm.md, invariant 1: operator.address is chat:dm/<agent>"));
    }
    let seen = log(c, pm, 0, "inbox_received,state_changed")?;
    let dms: Vec<&Event> = seen.iter().filter(|e| from_operator_dm(e)).collect();
    let Some(first) = dms.first() else {
        let msg = format!("{pm} has no item from the operator's DM");
        let hint = format!("assign {pm} work in its web-chat DM (M6 done-when 3), then run again");
        return Err(Fail::new(msg).hint(hint));
    };
    let steps = log(c, pm, first.seq.saturating_sub(1), TURN_KINDS)?;
    let mut why = Vec::new();
    for item in dms.iter().rev() {
        let to = operator_addresses(text, item);
        let to: Vec<&str> = to.iter().map(String::as_str).collect();
        match assigned(&seen, &steps, item.seq, &to) {
            Ok(done) => {
                let source = item.payload["source"].as_str().unwrap_or("");
                return Ok(format!(
                    "{pm}: item {} from the operator's DM ({source}): {done}",
                    item.seq
                ));
            }
            Err(e) => why.push(format!("item {}: {e}", item.seq)),
        }
    }
    let latest: Vec<&str> = why.iter().take(3).map(String::as_str).collect();
    Err(Fail::new(format!(
        "none of the operator's {} DM item(s) got a ## Work row and a send to operator in its turn (latest: {})",
        why.len(),
        latest.join("; ")
    ))
    .hint(format!(
        "identity rule 4 (spec/agents/pm.md); ssh {pm}.exe.xyz daffy log --since {}",
        first.seq.saturating_sub(1)
    )))
}

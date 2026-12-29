//! A subagent (`core/children.md`, "Subagent", "Parent link"): the
//! definition its parent writes, the subagents a log has started, and the
//! items of the parent link.

use std::fmt::Write as _;

use rusqlite::Connection;
use serde_json::{Map, Value as Json, json};

use super::{ChildPath, Kind, cut_tokens, subset};
use crate::Timestamp;
use crate::definition::{self, Definition, FieldError};
use crate::log::payloads::InboxItem;
use crate::log::{LogError, Source};

/// The family of a subagent's items in its parent's inbox, and of the
/// parent's address of it: `subagent:<name>`.
pub const SUBAGENT: &str = "subagent";

/// The family of the parent's items in a subagent's inbox, and of the
/// subagent's address of its parent.
pub const PARENT: &str = "parent";

/// The prefix of a subagent's systemd unit: `daffy-child@<name>.service`
/// (`agentd/vm.md`, "Units").
pub const CHILD_UNIT: &str = "daffy-child@";

/// The unit of subagent `name`.
#[must_use]
pub fn unit(name: &str) -> String {
    format!("{CHILD_UNIT}{name}.service")
}

/// The definition text of subagent `name` of `parent` from the spawn's
/// `text` (`core/children.md`, "Subagent"): its `name` is the path
/// `<parent>/<name>`, and `workdir`, when it has a worktree, is its
/// `tools.workdir`. A text that leaves them out gets `operator.address =
/// "parent"`, `channels.enabled = ["parent"]`, a `state.path` of its own
/// beside the parent's (`state-<name>.md`), the parent's
/// `provider.base_url`, the parent's upstream for its model
/// (`Definition::upstream_for`) as `provider.upstream`, the parent's
/// `children.upstreams` entries of the `children.models` it lists, and the
/// parent's `compaction.models` windows of the models it runs on
/// (`core/compaction.md`, "Model windows"), so its thresholds scale under
/// its own model's window. A limit or A21 cap that it leaves out takes its
/// default capped at the parent's value ([`subset::over`]), written into
/// the text. It must pass [`subset`] against `parent`.
///
/// # Errors
///
/// The [`FieldError`]s of the text, then those of [`subset`].
pub fn definition(
    text: &str,
    parent: &Definition,
    name: &str,
    workdir: Option<&str>,
) -> Result<(String, Definition), Vec<FieldError>> {
    let mut table: toml::Table = text.parse().map_err(|e| vec![FieldError::toml(text, &e)])?;
    table.insert("name".into(), format!("{}/{name}", parent.name).into());
    let state = parent.state.path.with_file_name(format!("state-{name}.md"));
    set(&mut table, ("operator", "address"), PARENT.into(), false);
    set(&mut table, ("channels", "enabled"), vec![PARENT].into(), false);
    set(&mut table, ("state", "path"), state.to_string_lossy().as_ref().into(), false);
    set(&mut table, ("provider", "base_url"), parent.provider.base_url.as_str().into(), false);
    if let Some(model) = table.get("model").and_then(toml::Value::as_str) {
        let upstream = parent.upstream_for(model).to_owned();
        set(&mut table, ("provider", "upstream"), upstream.into(), false);
    }
    let listed =
        table.get("children").and_then(|c| c.get("models")).and_then(toml::Value::as_array);
    let pins: toml::Table = listed
        .into_iter()
        .flatten()
        .filter_map(toml::Value::as_str)
        .filter_map(|m| parent.children.upstreams.get(m).map(|u| (m.to_owned(), u.as_str().into())))
        .collect();
    let own = table.get("model").and_then(toml::Value::as_str).unwrap_or_default().to_owned();
    let mut models = vec![own];
    for m in listed.into_iter().flatten().filter_map(toml::Value::as_str) {
        models.push(m.to_owned());
    }
    if !pins.is_empty() {
        set(&mut table, ("children", "upstreams"), pins.into(), false);
    }
    windows(&mut table, parent, &models);
    if let Some(dir) = workdir {
        set(&mut table, ("tools", "workdir"), dir.into(), true);
    }
    let defaults = definition::parse(&table.to_string())?;
    for (field, value) in subset::over(parent, &defaults) {
        let value =
            format!("v = {value}").parse::<toml::Table>().ok().and_then(|mut t| t.remove("v"));
        if let (Some((section, key)), Some(value)) = (field.split_once('.'), value) {
            set(&mut table, (section, key), value, false);
        }
    }
    let out = table.to_string();
    let child = definition::parse(&out)?;
    subset(parent, &child)?;
    Ok((out, child))
}

/// `v` as a TOML integer: a definition's text takes `i64` values.
fn integer(v: u64) -> toml::Value {
    toml::Value::Integer(i64::try_from(v).unwrap_or(i64::MAX))
}

/// Writes the parent's `compaction.models` windows of `models` into the
/// child's text, unless it declares one itself: a child's thresholds scale
/// under its own model's window (`core/compaction.md`, "Model windows").
fn windows(table: &mut toml::Table, parent: &Definition, models: &[String]) {
    let mut known = match table.get("compaction").and_then(|c| c.get("models")) {
        None => toml::Table::new(),
        Some(toml::Value::Table(t)) => t.clone(),
        Some(_) => return,
    };
    for m in models {
        if !known.contains_key(m)
            && let Some(&window) = parent.compaction.models.get(m)
        {
            known.insert(m.clone(), integer(window));
        }
    }
    if !known.is_empty() {
        set(table, ("compaction", "models"), known.into(), true);
    }
}

/// Sets `[section] key` of `table` to `value`, unless it is set and not
/// `replace`. A `section` that is not a table is left as it is: the parse
/// then names it.
fn set(table: &mut toml::Table, (section, key): (&str, &str), value: toml::Value, replace: bool) {
    let entry = table.entry(section).or_insert_with(|| toml::Table::new().into());
    if let toml::Value::Table(t) = entry
        && (replace || !t.contains_key(key))
    {
        t.insert(key.into(), value);
    }
}

/// One subagent of a log: its last `subagent_started`, and its
/// `subagent_ended` if one came after it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subagent {
    pub name: String,
    /// The `ts` of its first `subagent_started`.
    pub started_at: Timestamp,
    /// The definition version of its last `subagent_started`.
    pub definition: String,
    /// When and why it ended.
    pub ended: Option<(Timestamp, String)>,
}

/// Every subagent that the log of `db` started, in the order of its first
/// start.
///
/// # Errors
///
/// Log failures.
pub fn subagents(db: &Connection) -> Result<Vec<Subagent>, LogError> {
    let mut stmt = db.prepare_cached(
        "SELECT kind, ts, json_extract(payload, '$.name'),
                coalesce(json_extract(payload, '$.definition'), json_extract(payload, '$.reason'))
         FROM events WHERE kind IN ('subagent_started', 'subagent_ended') ORDER BY seq",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?, r.get(3)?))
    })?;
    let mut out: Vec<Subagent> = Vec::new();
    for row in rows {
        let (kind, ts, name, text): (String, i64, String, Option<String>) = row?;
        let (ts, text) = (Timestamp(ts), text.unwrap_or_default());
        match (out.iter_mut().find(|s| s.name == name), kind.as_str()) {
            (Some(s), "subagent_ended") => s.ended = Some((ts, text)),
            (Some(s), _) => {
                s.definition = text;
                s.ended = None;
            }
            (None, "subagent_started") => {
                out.push(Subagent { name, started_at: ts, definition: text, ended: None });
            }
            (None, _) => {}
        }
    }
    Ok(out)
}

/// The subagents of `db` that run: started, and not ended since.
///
/// # Errors
///
/// Log failures.
pub fn running(db: &Connection) -> Result<Vec<String>, LogError> {
    Ok(subagents(db)?.into_iter().filter(|s| s.ended.is_none()).map(|s| s.name).collect())
}

/// The addresses the parent link gives the log of `db` whose agent is
/// `agent` (`core/channels.md`, "Allowed addresses"): `parent` in a
/// subagent, `subagent:<name>` of each subagent that runs in an agent. They
/// need no entry in `channels.enabled`.
///
/// # Errors
///
/// Log failures.
pub fn links(db: &Connection, agent: &str) -> Result<Vec<String>, LogError> {
    Ok(match Kind::of(agent) {
        Kind::Subagent => vec![PARENT.to_owned()],
        Kind::Agent => running(db)?.into_iter().map(|n| format!("{SUBAGENT}:{n}")).collect(),
        Kind::Subsession => Vec::new(),
    })
}

/// One `send` over the parent link, as the receiving agentd's socket got it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Linked<'a> {
    /// The sender: a subagent's `<name>`, or the parent's path.
    pub from: &'a str,
    /// The idempotency key of the `send` step: the dedupe key.
    pub key: &'a str,
    /// The `send` step in the sender's log.
    pub step_id: u64,
    pub text: &'a str,
}

/// The source of the items from `from` over the parent link in the log
/// whose agent is `me`: `parent` in a subagent, `subagent:<from>` in an
/// agent.
#[must_use]
pub fn link_source(me: &str, from: &str) -> Source {
    match Kind::of(me) {
        Kind::Subagent => Source::new(PARENT),
        _ => Source::new(format!("{SUBAGENT}:{from}")),
    }
}

/// The item that a `send` over the parent link gives the log whose agent
/// is `me` (`core/inbox.md`, the `subagent` and `parent` families):
///
/// - in an agent, from its subagent `from` that runs (`running`): source
///   `subagent:<from>`, sender `<me>/<from>`, the text cut at
///   `children.result_max` of `def` with the A22 marker;
/// - in a subagent, from its parent: source `parent`, sender the parent's
///   path.
///
/// # Errors
///
/// A sender that is not this log's subagent that runs, or not its parent.
pub fn link_item(
    me: &str,
    running: &[String],
    msg: &Linked<'_>,
    def: &Definition,
    now: Timestamp,
) -> Result<InboxItem, String> {
    let mut meta = Map::new();
    meta.insert("step_id".into(), json!(msg.step_id));
    let (source, sender, body) = match ChildPath::parse(me).map(|p| (p.kind(), p.parent())) {
        Ok((Kind::Agent, _)) => {
            if !running.iter().any(|n| n == msg.from) {
                return Err(format!("{} is not a subagent of {me} that runs", msg.from));
            }
            meta.insert("name".into(), json!(msg.from));
            let body = cut(msg, def, &mut meta);
            (link_source(me, msg.from), format!("{me}/{}", msg.from), body)
        }
        Ok((Kind::Subagent, Some(parent))) if parent.to_string() == msg.from => {
            (link_source(me, msg.from), msg.from.to_owned(), msg.text.to_owned())
        }
        Ok((Kind::Subagent, _)) => return Err(format!("{} is not the parent of {me}", msg.from)),
        _ => return Err(format!("{me} has no parent link")),
    };
    Ok(InboxItem {
        source,
        sender: Some(sender),
        sent_at: now,
        dedupe_key: msg.key.to_owned(),
        body,
        meta: Json::Object(meta),
        ambient: false,
    })
}

/// The text of a subagent's `send`, cut at `children.result_max` tokens
/// with the A22 marker; `meta.cut` is then `true`.
fn cut(msg: &Linked<'_>, def: &Definition, meta: &mut Map<String, Json>) -> String {
    let Some(cut) = cut_tokens(msg.text, def.children.result_max, &def.provider) else {
        return msg.text.to_owned();
    };
    meta.insert("cut".into(), json!(true));
    let mut out = msg.text[..cut.at].to_owned();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    let _ = write!(
        out,
        "[cut: {} of {} tokens shown. Full message: step {} of subagent {}'s log.]",
        cut.shown, cut.total, msg.step_id, msg.from
    );
    out
}

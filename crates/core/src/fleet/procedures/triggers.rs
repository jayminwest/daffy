//! The event triggers (`fleetd/procedures.md`, "Triggers"): which
//! procedures a fleet event or a Slack message starts ([`match_fleet`],
//! [`match_slack`]), the `input` each trigger gives its run
//! (`core/procedure.md`, "Input"), and the tables of fleetd's
//! `proc_triggers` feature ([`SCHEMA`]).
//!
//! Only a live procedure's latest version is matched: enabled and not
//! deleted ([`live`]). Every match goes through [`super::queue_in`], so
//! the refusals are the one trigger check's.

use rusqlite::{Connection, params};
use serde_json::{Value, json};

use super::ProcedureError;
use super::queue::{Start, queue_in};
use crate::Timestamp;
use crate::fleet::{Actor, FleetEvent, FleetTx, Schema};
use crate::procedure::journal::RunId;
use crate::procedure::{FleetTrigger, Meta, MetaError, Procedure};
use crate::timefmt::rfc3339;

type Result<T> = std::result::Result<T, ProcedureError>;

/// The `proc_triggers` feature's tables: the trigger URL's tokens and the
/// cursor of the fleet events follower (`follow`). Never rename one.
pub const SCHEMA: Schema = Schema {
    feature: "proc_triggers",
    migrations: &[
        // 1: tokens; the cursor starts at the newest row, so no event from
        // before the feature starts a run or a notice.
        "CREATE TABLE procedure_tokens (
           id         INTEGER PRIMARY KEY,
           procedure  TEXT    NOT NULL REFERENCES procedures(name),
           hash       TEXT    NOT NULL UNIQUE,
           prefix     TEXT    NOT NULL,
           created_at INTEGER NOT NULL,
           created_by TEXT    NOT NULL,
           revoked_at INTEGER,
           revoked_by TEXT
         );
         CREATE INDEX procedure_tokens_procedure ON procedure_tokens(procedure);
         CREATE TABLE proc_follow (seq INTEGER NOT NULL);
         INSERT INTO proc_follow (seq) SELECT COALESCE(MAX(seq), 0) FROM fleet_events;",
    ],
};

/// The procedures triggers may start: enabled, not deleted, each with its
/// latest version's meta, by name.
///
/// # Errors
///
/// SQLite failures; a meta column that does not decode.
pub fn live(db: &Connection) -> Result<Vec<(String, Meta)>> {
    let mut stmt = db.prepare_cached(
        "SELECT p.name, v.meta FROM procedures p JOIN procedure_versions v
           ON v.procedure = p.name
          AND v.version = (SELECT MAX(version) FROM procedure_versions WHERE procedure = p.name)
        WHERE p.enabled = 1 AND p.deleted_at IS NULL ORDER BY p.name",
    )?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    let mut out = Vec::new();
    for row in rows {
        let (name, meta) = row?;
        let meta = serde_json::from_str(&meta).map_err(crate::fleet::FleetError::from)?;
        out.push((name, meta));
    }
    Ok(out)
}

/// The trigger save checks of procedure `name`'s file `p`: each
/// `trigger.slack[].match` is a regex, and no `trigger.fleet` entry names
/// the procedure's own `run_ended` ("Loops").
#[must_use]
pub fn check(p: &Procedure, name: &str) -> Vec<MetaError> {
    let mut errors = Vec::new();
    for (i, t) in p.meta.trigger.fleet.iter().enumerate() {
        if t.kind == "run_ended" && t.procedure.as_deref() == Some(name) {
            let problem = "names this procedure's own run_ended: each run would start the next";
            let valid = "another procedure's name".to_owned();
            errors.push(p.error(&format!("trigger.fleet[{i}].procedure"), problem, Some(valid)));
        }
    }
    for (i, s) in p.meta.trigger.slack.iter().enumerate() {
        if let Some(Err(e)) = s.pattern.as_deref().map(regex_lite::Regex::new) {
            let problem = format!("is not a regex: {e}");
            let valid = "a regex, for example \"deploy (failed|broke)\"".to_owned();
            errors.push(p.error(&format!("trigger.slack[{i}].match"), problem, Some(valid)));
        }
    }
    errors
}

/// The procedures whose `trigger.fleet` matches `event`, in `metas`'s
/// order: `kind` is the row's kind; `code` an alert's code; `agent` the
/// row's agent; `procedure` a `run_ended`'s procedure. A field the entry
/// sets and the row lacks does not match.
#[must_use]
pub fn match_fleet(event: &FleetEvent, metas: &[(String, Meta)]) -> Vec<String> {
    let payload: Value = serde_json::from_str(&event.payload).unwrap_or_default();
    metas
        .iter()
        .filter(|(_, m)| m.trigger.fleet.iter().any(|t| fleet_matches(t, event, &payload)))
        .map(|(name, _)| name.clone())
        .collect()
}

fn fleet_matches(t: &FleetTrigger, event: &FleetEvent, payload: &Value) -> bool {
    let field = |k: &str, want: Option<&str>| want.is_none_or(|w| payload[k].as_str() == Some(w));
    t.kind == event.kind
        && field("code", t.code.as_deref())
        && field("procedure", t.procedure.as_deref())
        && t.agent.as_ref().is_none_or(|a| event.agent.as_deref() == Some(a.as_str()))
}

/// Whether a Slack `event` that agent's app (bot `bot`) got can trigger:
/// a `message`, not its own bot's, and of no subtype that "Addressed"
/// drops (`fleetd/slack.md`), whatever its `addressed`.
#[must_use]
pub fn slack_message(event: &Value, bot: &str) -> bool {
    let s = |k: &str| event.get(k).and_then(Value::as_str);
    s("type") == Some("message")
        && s("user") != Some(bot)
        && s("subtype").is_none_or(|sub| crate::slack::route::DELIVERED_SUBTYPES.contains(&sub))
}

/// The procedures whose `trigger.slack` matches a message `event` to
/// `agent`'s app: the agent and the `channel` are the event's, and `match`,
/// a regex, finds its `text`. A `match` that is not a regex matches
/// nothing.
#[must_use]
pub fn match_slack(event: &Value, agent: &str, metas: &[(String, Meta)]) -> Vec<String> {
    let channel = event["channel"].as_str().unwrap_or_default();
    let text = event["text"].as_str().unwrap_or_default();
    metas
        .iter()
        .filter(|(_, m)| {
            m.trigger.slack.iter().any(|t| {
                t.agent.as_str() == agent
                    && t.channel == channel
                    && t.pattern
                        .as_deref()
                        .is_none_or(|p| regex_lite::Regex::new(p).is_ok_and(|re| re.is_match(text)))
            })
        })
        .map(|(name, _)| name.clone())
        .collect()
}

/// The `input` of a trigger URL run: the body as it came, as a string.
#[must_use]
pub fn url_input(at: Timestamp, content_type: &str, body: &str) -> Value {
    json!({ "trigger": { "kind": "url", "at": rfc3339(at), "content_type": content_type }, "body": body })
}

/// The `input` of a fleet event run: the row, its payload as JSON.
#[must_use]
pub fn fleet_input(at: Timestamp, e: &FleetEvent) -> Value {
    let payload: Value = serde_json::from_str(&e.payload).unwrap_or(Value::Null);
    json!({
        "trigger": { "kind": "fleet", "at": rfc3339(at) },
        "event": {
            "seq": e.seq.get(), "ts": rfc3339(e.ts), "kind": e.kind, "actor": e.actor,
            "agent": e.agent, "payload": payload,
        },
    })
}

/// The `input` of a Slack run: Slack's event object as fleetd got it.
#[must_use]
pub fn slack_input(agent: &str, at: Timestamp, event: &Value) -> Value {
    json!({ "trigger": { "kind": "slack", "agent": agent, "at": rfc3339(at) }, "event": event })
}

/// The `input` of an agent's `fleet.proc_run`.
#[must_use]
pub fn agent_input(agent: &str, at: Timestamp, args: &Value) -> Value {
    json!({ "trigger": { "kind": "agent", "agent": agent, "at": rfc3339(at) }, "args": args })
}

/// The `depth` of a run that `event` triggers ("Loops"): the run's own
/// `depth` + 1 when the row is about a run (a `run_ended`, or an alert
/// with a `run`, as `proc_failed`), else 0.
///
/// # Errors
///
/// SQLite failures.
pub fn depth_of(db: &Connection, event: &FleetEvent) -> Result<u32> {
    let payload: Value = serde_json::from_str(&event.payload).unwrap_or_default();
    let Some(run) = payload["run"].as_i64() else { return Ok(0) };
    let depth: Option<u32> = rusqlite::OptionalExtension::optional(db.query_row(
        "SELECT depth FROM runs WHERE id = ?1",
        params![run],
        |r| r.get(0),
    ))?;
    Ok(depth.map_or(0, |d| d.saturating_add(1)))
}

/// What one Slack event queued and refused.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Queued {
    pub runs: Vec<RunId>,
    /// The codes of the refusals.
    pub refused: Vec<&'static str>,
}

/// The settings a trigger queues with.
#[derive(Debug, Clone, Copy)]
pub struct Queue {
    /// `daffy.fleet.proc.maxDepth`.
    pub max_depth: u32,
    /// `supervision.alert_quiet`: one refusal row per procedure and code.
    pub quiet: std::time::Duration,
}

/// Queues a run of each procedure in `names` with `input` and `depth`, in
/// `tx`, each with a seed of `seed`.
///
/// # Errors
///
/// SQLite failures.
pub fn queue_each(
    tx: &mut FleetTx<'_>,
    names: &[String],
    trigger: &str,
    (input, depth): (&Value, u32),
    q: Queue,
    seed: &mut dyn FnMut() -> [u8; 32],
) -> Result<Queued> {
    let mut out = Queued::default();
    for name in names {
        let start = Start {
            procedure: name,
            trigger,
            actor: &Actor::Fleetd,
            input: input.clone(),
            depth,
            seed: seed(),
        };
        match queue_in(tx, &start, q.max_depth, Some(q.quiet))? {
            Ok(run) => out.runs.push(run),
            Err(e) => out.refused.push(e.code()),
        }
    }
    Ok(out)
}

/// The Slack trigger: in the transaction that inserted the event's
/// `slack_seen` row (so a retry starts no second run), a run of each live
/// procedure whose `trigger.slack` matches `event`, which `agent`'s app
/// (bot `bot`) got. The agent's delivery does not change.
///
/// # Errors
///
/// SQLite failures.
pub fn slack(
    tx: &mut FleetTx<'_>,
    (agent, bot): (&str, &str),
    event: &Value,
    q: Queue,
    seed: &mut dyn FnMut() -> [u8; 32],
) -> Result<Queued> {
    if !slack_message(event, bot) {
        return Ok(Queued::default());
    }
    let names = match_slack(event, agent, &live(tx.db())?);
    if names.is_empty() {
        return Ok(Queued::default());
    }
    let input = slack_input(agent, tx.now(), event);
    queue_each(tx, &names, "slack", (&input, 0), q, seed)
}

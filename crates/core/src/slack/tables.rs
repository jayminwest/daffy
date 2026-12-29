//! fleetd's Slack tables (`fleetd/slack.md`, "Tables") and the reads and
//! writes on them. Every function takes the connection of a [`FleetDb`] or
//! of a [`FleetTx`], so the caller picks the transaction.
//!
//! The secrets in `slack_config` and `slack_apps` never leave these
//! tables: no function here returns them to an agent, and no bot token
//! (`xoxb-`) is ever written (invariant 5).
//!
//! [`FleetDb`]: crate::fleet::FleetDb
//! [`FleetTx`]: crate::fleet::FleetTx

use std::collections::BTreeMap;
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::Serialize;
use serde_json::Value;

use super::{Addressed, FAMILY, Route, route};
use crate::Timestamp;
use crate::control::ErrorBody;
use crate::fleet::{Result, Schema, inbound};

/// How long `slack_seen` keeps an event id. Slack retries for about 1 h.
pub const SEEN_KEEP: Duration = Duration::from_hours(48);

/// The tables of the `slack` feature, with the inbound queue migration 1
/// still carries. `slack_apps` names its agent without a foreign key: the
/// `agents` table is the definitions feature's, and features do not depend
/// on each other's migrations.
///
/// Migration 1 still creates `inbound`: a `fleet.db` made before
/// daffy-4d0fb9 has it there, and `fleet_schema` counts migrations by index,
/// so the list stays as it is. The queue's own schema is
/// [`crate::fleet::inbound::SCHEMA`] (`CREATE TABLE IF NOT EXISTS`), which
/// adds nothing where this one ran and keeps its rows.
pub const SCHEMA: Schema = Schema {
    feature: "slack",
    migrations: &[
        // 1: fleetd/slack.md, "Tables".
        "CREATE TABLE slack_config (
           refresh_token TEXT NOT NULL,
           team_id       TEXT
         );
         CREATE TABLE slack_apps (
           agent          TEXT PRIMARY KEY,
           app_id         TEXT NOT NULL,
           client_id      TEXT NOT NULL,
           client_secret  TEXT NOT NULL,
           signing_secret TEXT NOT NULL,
           bot_user_id    TEXT,
           installed_by   TEXT,
           state          TEXT NOT NULL
         );
         CREATE TABLE inbound (
           id       INTEGER PRIMARY KEY,
           agent    TEXT    NOT NULL,
           family   TEXT    NOT NULL,
           item     TEXT    NOT NULL,
           received INTEGER NOT NULL
         );
         CREATE INDEX inbound_agent ON inbound(agent, id);
         CREATE TABLE slack_seen (
           agent    TEXT    NOT NULL,
           event_id TEXT    NOT NULL,
           ts       INTEGER NOT NULL,
           PRIMARY KEY (agent, event_id)
         );
         CREATE TABLE slack_threads (
           agent     TEXT NOT NULL,
           channel   TEXT NOT NULL,
           thread_ts TEXT NOT NULL,
           PRIMARY KEY (agent, channel, thread_ts)
         );",
        // 2: install links and outcomes survive a restart of fleetd.
        "CREATE TABLE slack_links (
           state   TEXT PRIMARY KEY,
           agent   TEXT    NOT NULL,
           name    TEXT    NOT NULL,
           expires INTEGER NOT NULL
         );
         CREATE TABLE slack_installs (
           agent   TEXT PRIMARY KEY,
           outcome TEXT
         );",
    ],
};

/// Where `daffy slack add` is for an agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AppState {
    /// The app exists; nobody installed it yet.
    Created,
    /// Installed; the bot token did not reach exe.dev.
    Installed,
    /// `slack-<agent>` is in exe.dev, attached to the agent's VM.
    Registered,
}

impl AppState {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Installed => "installed",
            Self::Registered => "registered",
        }
    }

    fn parse(s: &str) -> Self {
        match s {
            "registered" => Self::Registered,
            "installed" => Self::Installed,
            _ => Self::Created,
        }
    }
}

/// One agent's app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct App {
    pub agent: String,
    pub app_id: String,
    pub client_id: String,
    pub client_secret: String,
    pub signing_secret: String,
    pub bot_user_id: Option<String>,
    /// The Slack user id of the operator who clicked Allow.
    pub installed_by: Option<String>,
    pub state: AppState,
}

const APP: &str = "SELECT agent, app_id, client_id, client_secret, signing_secret, bot_user_id, \
                   installed_by, state FROM slack_apps";

fn app_of(r: &Row<'_>) -> rusqlite::Result<App> {
    Ok(App {
        agent: r.get(0)?,
        app_id: r.get(1)?,
        client_id: r.get(2)?,
        client_secret: r.get(3)?,
        signing_secret: r.get(4)?,
        bot_user_id: r.get(5)?,
        installed_by: r.get(6)?,
        state: AppState::parse(&r.get::<_, String>(7)?),
    })
}

/// The configuration refresh token, if the operator gave one.
///
/// # Errors
///
/// SQLite failures.
pub fn refresh_token(db: &Connection) -> Result<Option<String>> {
    Ok(db.query_row("SELECT refresh_token FROM slack_config", [], |r| r.get(0)).optional()?)
}

/// Replaces the refresh token (each is single use) and keeps the team.
///
/// # Errors
///
/// SQLite failures.
pub fn set_refresh_token(db: &Connection, token: &str) -> Result<()> {
    if db.execute("UPDATE slack_config SET refresh_token = ?1", [token])? == 0 {
        db.execute("INSERT INTO slack_config (refresh_token) VALUES (?1)", [token])?;
    }
    Ok(())
}

/// Sets the workspace at the first install.
///
/// # Errors
///
/// SQLite failures.
pub fn set_team(db: &Connection, team_id: &str) -> Result<()> {
    db.execute("UPDATE slack_config SET team_id = ?1 WHERE team_id IS NULL", [team_id])?;
    Ok(())
}

/// `agent`'s app, if it has one.
///
/// # Errors
///
/// SQLite failures.
pub fn app(db: &Connection, agent: &str) -> Result<Option<App>> {
    Ok(db.query_row(&format!("{APP} WHERE agent = ?1"), [agent], app_of).optional()?)
}

/// Every app, by agent.
///
/// # Errors
///
/// SQLite failures.
pub fn apps(db: &Connection) -> Result<Vec<App>> {
    let mut stmt = db.prepare(&format!("{APP} ORDER BY agent"))?;
    let rows = stmt.query_map([], app_of)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Stores a new app, `state = created`.
///
/// # Errors
///
/// SQLite failures; a second app for one agent.
pub fn insert_app(db: &Connection, app: &App) -> Result<()> {
    db.execute(
        "INSERT INTO slack_apps (agent, app_id, client_id, client_secret, signing_secret, state)
         VALUES (?1, ?2, ?3, ?4, ?5, 'created')",
        params![app.agent, app.app_id, app.client_id, app.client_secret, app.signing_secret],
    )?;
    Ok(())
}

/// After `oauth.v2.access`: the bot's user id and who clicked,
/// `state = installed`.
///
/// # Errors
///
/// SQLite failures.
pub fn set_installed(db: &Connection, agent: &str, bot: &str, by: &str) -> Result<()> {
    db.execute(
        "UPDATE slack_apps SET bot_user_id = ?2, installed_by = ?3, state = 'installed'
         WHERE agent = ?1",
        params![agent, bot, by],
    )?;
    Ok(())
}

/// `state = registered`: exe.dev has the token.
///
/// # Errors
///
/// SQLite failures.
pub fn set_registered(db: &Connection, agent: &str) -> Result<()> {
    db.execute("UPDATE slack_apps SET state = 'registered' WHERE agent = ?1", [agent])?;
    Ok(())
}

/// Each registered bot's user id → its agent: the `agents` of a poll.
///
/// # Errors
///
/// SQLite failures.
pub fn bots(db: &Connection) -> Result<BTreeMap<String, String>> {
    let mut stmt = db.prepare_cached(
        "SELECT bot_user_id, agent FROM slack_apps
         WHERE state = 'registered' AND bot_user_id IS NOT NULL",
    )?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// An install link not yet followed ("Adding an agent", step 3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    /// The random, single-use `state` of the OAuth redirect.
    pub state: String,
    pub agent: String,
    /// The bot's display name, for the message at the end.
    pub name: String,
    pub expires: Timestamp,
}

/// How an install ended: the message for the operator, or the error.
pub type Outcome = std::result::Result<String, ErrorBody>;

/// Stores `link` and clears its agent's last outcome: `slack_wait` then
/// waits for this install. Also drops the links expired at `now`.
///
/// # Errors
///
/// SQLite failures; a `state` used before.
pub fn add_link(db: &Connection, link: &Link, now: Timestamp) -> Result<()> {
    db.execute("DELETE FROM slack_links WHERE expires <= ?1", [now.as_millis()])?;
    db.execute(
        "INSERT INTO slack_links (state, agent, name, expires) VALUES (?1, ?2, ?3, ?4)",
        params![link.state, link.agent, link.name, link.expires.as_millis()],
    )?;
    db.execute(
        "INSERT INTO slack_installs (agent, outcome) VALUES (?1, NULL)
         ON CONFLICT (agent) DO UPDATE SET outcome = NULL",
        [&link.agent],
    )?;
    Ok(())
}

/// Takes the link of `state` (single use): `None` when there is none, or
/// it expired at `now`.
///
/// # Errors
///
/// SQLite failures.
pub fn take_link(db: &Connection, state: &str, now: Timestamp) -> Result<Option<Link>> {
    let link = db
        .query_row(
            "DELETE FROM slack_links WHERE state = ?1 RETURNING state, agent, name, expires",
            [state],
            |r| {
                Ok(Link {
                    state: r.get(0)?,
                    agent: r.get(1)?,
                    name: r.get(2)?,
                    expires: Timestamp(r.get(3)?),
                })
            },
        )
        .optional()?;
    Ok(link.filter(|l| l.expires > now))
}

/// Records how the install of `agent`'s app ended.
///
/// # Errors
///
/// SQLite and encoding failures.
pub fn set_outcome(db: &Connection, agent: &str, outcome: &Outcome) -> Result<()> {
    let v = match outcome {
        Ok(message) => serde_json::json!({ "message": message }),
        Err(e) => serde_json::json!({ "error": e }),
    };
    db.execute(
        "INSERT INTO slack_installs (agent, outcome) VALUES (?1, ?2)
         ON CONFLICT (agent) DO UPDATE SET outcome = ?2",
        params![agent, v.to_string()],
    )?;
    Ok(())
}

/// How the last install of `agent`'s app ended; `None` while it runs.
///
/// # Errors
///
/// SQLite and decoding failures.
pub fn outcome(db: &Connection, agent: &str) -> Result<Option<Outcome>> {
    let text: Option<Option<String>> = db
        .query_row("SELECT outcome FROM slack_installs WHERE agent = ?1", [agent], |r| r.get(0))
        .optional()?;
    let Some(text) = text.flatten() else { return Ok(None) };
    let v: Value = serde_json::from_str(&text)?;
    if let Some(m) = v["message"].as_str() {
        return Ok(Some(Ok(m.to_owned())));
    }
    Ok(Some(Err(serde_json::from_value(v["error"].clone())?)))
}

/// What [`receive`] did with an event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Received {
    /// A Slack retry of an event already seen.
    Duplicate,
    /// The agent's own message; its thread is recorded.
    Own,
    /// Not addressed to the agent.
    Skipped,
    /// Queued as inbound row `id`.
    Queued { id: i64, addressed: Addressed },
}

/// Step 5 of "Event requests": the dedupe, "Addressed", and the queue, for
/// `agent` whose bot is `bot`. Call it in one transaction. Also drops this
/// agent's `slack_seen` rows older than [`SEEN_KEEP`].
///
/// # Errors
///
/// SQLite and encoding failures.
pub fn receive(
    db: &Connection,
    agent: &str,
    bot: &str,
    event_id: &str,
    event: &Value,
    now: Timestamp,
) -> Result<Received> {
    let old = now.as_millis().saturating_sub(i64::try_from(SEEN_KEEP.as_millis()).unwrap_or(0));
    db.execute("DELETE FROM slack_seen WHERE agent = ?1 AND ts < ?2", params![agent, old])?;
    let seen = db.execute(
        "INSERT OR IGNORE INTO slack_seen (agent, event_id, ts) VALUES (?1, ?2, ?3)",
        params![agent, event_id, now.as_millis()],
    )?;
    if seen == 0 {
        return Ok(Received::Duplicate);
    }
    let s = |k: &str| event.get(k).and_then(Value::as_str).unwrap_or_default();
    let known: bool = db
        .query_row(
            "SELECT 1 FROM slack_threads WHERE agent = ?1 AND channel = ?2 AND thread_ts = ?3",
            params![agent, s("channel"), s("thread_ts")],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    match route(event, bot, |_, _| known) {
        Route::Own { channel, thread_ts } => {
            db.execute(
                "INSERT OR IGNORE INTO slack_threads (agent, channel, thread_ts) VALUES (?1, ?2, ?3)",
                params![agent, channel, thread_ts],
            )?;
            Ok(Received::Own)
        }
        Route::Skip => Ok(Received::Skipped),
        Route::Deliver(addressed) => {
            let mut item = event.clone();
            item["addressed"] = addressed.as_str().into();
            let id = inbound::enqueue(db, agent, FAMILY, &item, now)?;
            Ok(Received::Queued { id, addressed })
        }
    }
}

/// One row of `daffy slack status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Status {
    pub agent: String,
    pub app_id: String,
    pub bot_user_id: Option<String>,
    pub state: AppState,
    /// The last signed event in the last [`SEEN_KEEP`].
    pub last_event: Option<Timestamp>,
    /// Inbound rows the agent has not acked.
    pub queue: u64,
}

/// The status of every app.
///
/// # Errors
///
/// SQLite failures.
pub fn status(db: &Connection) -> Result<Vec<Status>> {
    let mut out = Vec::new();
    for app in apps(db)? {
        let last: Option<i64> =
            db.query_row("SELECT MAX(ts) FROM slack_seen WHERE agent = ?1", [&app.agent], |r| {
                r.get(0)
            })?;
        out.push(Status {
            queue: inbound::depth(db, &app.agent)?,
            last_event: last.map(Timestamp),
            agent: app.agent,
            app_id: app.app_id,
            bot_user_id: app.bot_user_id,
            state: app.state,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests;

//! The transcript of the inbox page (`fleetd/dashboard.md`, "The dashboard
//! channel"): in seq order, each `inbox_received` with source `dashboard`
//! and each `send` step to `dashboard`, from the agent's replica. The
//! replica is the only source: the dashboard keeps no copy.

use std::path::Path;

use rusqlite::{Connection, OpenFlags, params};
use serde_json::Value;

use super::FAMILY;
use crate::channels::Address;
use crate::log::payloads::{Outcome, OutputBody, StepOutput};
use crate::log::{EventKind, LogError, Row};
use crate::{Seq, Timestamp};

/// One message of the conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    /// The `inbox_received`, or the `step_started` of the send.
    pub seq: Seq,
    pub at: Timestamp,
    pub by: By,
    pub text: String,
}

/// One page of the transcript.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Transcript {
    /// The page's messages, oldest first.
    pub messages: Vec<Message>,
    /// The messages in all, on every page.
    pub total: usize,
    /// Messages older than the page's are left.
    pub older: bool,
}

/// Who wrote a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum By {
    /// The operator, from the send box: the item's sender.
    Operator { sender: String },
    /// The agent, with a `send` step.
    Agent(Delivery),
}

/// Where the agent's `send` step is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Delivery {
    /// No `step_completed` yet.
    Sending,
    Sent,
    /// The step ended with another outcome: its output.
    Failed {
        error: String,
    },
}

const SELECT: &str = "SELECT seq, ts, kind, v, source, step_id, payload FROM events";

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Row> {
    let seq = |n: i64| Seq(u64::try_from(n).unwrap_or(0));
    Ok(Row {
        seq: seq(r.get(0)?),
        ts: Timestamp(r.get(1)?),
        kind: r.get(2)?,
        v: r.get(3)?,
        source: r.get(4)?,
        step_id: r.get::<_, Option<i64>>(5)?.map(seq),
        payload: r.get(6)?,
    })
}

/// The newest `limit` messages of the replica at `path` before seq
/// `before` (none: the newest of all), and the total. No replica yet: none.
///
/// # Errors
///
/// SQLite failures on a replica file that exists, and a payload that does
/// not decode.
pub fn transcript(path: &Path, before: Option<Seq>, limit: u32) -> Result<Transcript, LogError> {
    let mut page = Transcript::default();
    if !path.exists() {
        return Ok(page);
    }
    // Read-only: the replication feature is the replica's one writer.
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(path, flags)?;
    // A send to `operator` may resolve to `dashboard`: its output says.
    let mut stmt = conn.prepare(&format!(
        "{SELECT} WHERE (kind = 'inbox_received' AND source = ?1)
            OR (kind = 'step_started'
                AND json_extract(payload, '$.kind.type') = 'tool'
                AND json_extract(payload, '$.kind.name') = 'send'
                AND (json_extract(payload, '$.input.to') IN (?1, 'operator')
                     OR json_extract(payload, '$.input.to') LIKE ?1 || ':%'))
         ORDER BY seq DESC"
    ))?;
    // A send to `operator` is a message only when it resolved to
    // `dashboard`, so each candidate is read to count it.
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    for r in stmt.query_map(params![FAMILY], row)? {
        let Some(m) = message(&conn, &r?)? else { continue };
        page.total += 1;
        if before.is_some_and(|b| m.seq >= b) {
            continue;
        }
        if page.messages.len() < limit {
            page.messages.push(m);
        } else {
            page.older = true;
        }
    }
    page.messages.reverse();
    Ok(page)
}

fn message(conn: &Connection, r: &Row) -> Result<Option<Message>, LogError> {
    let event = r.event()?;
    let (by, text) = match event.kind {
        EventKind::InboxReceived(item) => {
            (By::Operator { sender: item.sender.unwrap_or_default() }, item.body)
        }
        EventKind::StepStarted(s) => {
            let to = s.input.get("to").and_then(Value::as_str).unwrap_or_default();
            let text = s.input.get("text").and_then(Value::as_str).unwrap_or_default();
            let direct = Address::parse(to).is_ok_and(|a| a.family() == FAMILY);
            let (delivery, resolved) = completed(conn, r.seq)?;
            if !direct && !resolved {
                return Ok(None);
            }
            (By::Agent(delivery), text.to_owned())
        }
        _ => return Ok(None),
    };
    Ok(Some(Message { seq: r.seq, at: r.ts, by, text }))
}

/// The delivery of the send step `step`, and whether its output names
/// `dashboard` as the resolved address.
fn completed(conn: &Connection, step: Seq) -> Result<(Delivery, bool), LogError> {
    let mut stmt =
        conn.prepare_cached(&format!("{SELECT} WHERE kind = 'step_completed' AND step_id = ?1"))?;
    let step = i64::try_from(step.get()).unwrap_or(i64::MAX);
    let Some(r) = stmt.query_map([step], row)?.next().transpose()? else {
        return Ok((Delivery::Sending, false));
    };
    let EventKind::StepCompleted(c) = r.event()?.kind else {
        return Ok((Delivery::Sending, false));
    };
    let text = match &c.output {
        StepOutput::Tool(t) => match &t.body {
            OutputBody::Text { text } | OutputBody::Image { text, .. } => text.clone(),
            OutputBody::Blob { size, .. } => format!("({size} bytes)"),
        },
        StepOutput::Failed { error } => error.clone(),
        StepOutput::Model(_) => String::new(),
    };
    let resolved = text.starts_with(&format!("sent to {FAMILY} "));
    let delivery =
        if c.outcome == Outcome::Ok { Delivery::Sent } else { Delivery::Failed { error: text } };
    Ok((delivery, resolved))
}

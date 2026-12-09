//! `deliver` and the envelope (`core/inbox.md`, "Envelope"): rendered once,
//! stored in `inbox_delivered`, sent as is.

use std::fmt::Write as _;

use rusqlite::OptionalExtension;

use crate::definition::Definition;
use crate::log::payloads::{InboxDelivered, InboxItem};
use crate::log::{EventKind, Store};
use crate::timefmt::{Zone, absolute, both, duration, relative, weekday};
use crate::{Seq, Timestamp};

use super::tables::{Timer, pending, pending_timers};
use super::{Inbox, Result};

/// A timer item fired late when it fired more than this after `fire_at`.
const LATE_MS: i64 = 60_000;

/// `&`, `<`, `>` escaped, for a body or a `<timer>` text.
fn text(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// An envelope as a person reads it: the entities [`text`] and [`attr`]
/// wrote back to their characters (`&lt;1m ago` is `<1m ago`), `&amp;` last
/// so that an escaped entity stays one. The dashboard shows this; the model
/// got the text as stored.
#[must_use]
pub fn readable(envelope: &str) -> String {
    envelope.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&amp;", "&")
}

/// [`text`], and `"` too, for an attribute value.
fn attr(s: &str) -> String {
    text(s).replace('"', "&quot;")
}

/// ` name="value"`, or nothing for no value: an attribute is never empty.
fn put(out: &mut String, name: &str, value: Option<&str>) {
    if let Some(v) = value.filter(|v| !v.is_empty()) {
        let _ = write!(out, " {name}=\"{}\"", attr(v));
    }
}

fn meta_ts(item: &InboxItem, key: &str) -> Option<Timestamp> {
    item.meta.get(key).and_then(serde_json::Value::as_i64).map(Timestamp)
}

/// One `<item>` block, with a trailing newline. `received` is the event `ts`.
fn item_block(
    seq: Seq,
    item: &InboxItem,
    received: Timestamp,
    now: Timestamp,
    zone: &Zone,
) -> String {
    let mut out = format!("<item id=\"{seq}\"");
    put(&mut out, "source", Some(item.source.as_str()));
    put(&mut out, "from", item.sender.as_deref());
    put(&mut out, "sent", Some(&both(item.sent_at, now, zone)));
    if item.source.family() == "timer" {
        put(&mut out, "set", meta_ts(item, "set_at").map(|t| both(t, now, zone)).as_deref());
        let late = meta_ts(item, "fire_at")
            .filter(|f| received.as_millis().saturating_sub(f.as_millis()) > LATE_MS)
            .map(|f| duration(received.saturating_since(f)));
        put(&mut out, "late", late.as_deref());
    }
    let _ = write!(out, ">\n{}\n</item>\n", text(&item.body));
    out
}

/// The `<timers>` block of every pending timer, or `""` for none. Also the
/// output of `list_timers`.
pub(super) fn timers_block(timers: &[Timer], now: Timestamp, zone: &Zone) -> String {
    if timers.is_empty() {
        return String::new();
    }
    let mut out = String::from("<timers>\n");
    for t in timers {
        let _ = write!(out, "<timer id=\"{}\"", t.seq);
        put(&mut out, "fires", Some(&both(t.fire_at, now, zone)));
        put(&mut out, "repeat", t.repeat.as_deref());
        let _ = writeln!(out, ">{}</timer>", text(&t.reason));
    }
    out.push_str("</timers>\n");
    out
}

/// The `ts` of the last `step_completed` of a model step, if any.
fn last_model_step(store: &Store) -> crate::log::Result<Option<Timestamp>> {
    let ts: Option<i64> = store
        .db()
        .query_row(
            "SELECT ts FROM events WHERE kind = 'step_completed'
               AND json_extract(payload, '$.output.type') IN ('model', 'failed')
             ORDER BY seq DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    Ok(ts.map(Timestamp))
}

fn more_line(n: usize) -> String {
    format!("<more pending=\"{n}\"/>\n")
}

const CLOSE: &str = "</envelope>";

impl Inbox {
    /// The next envelope, or `None` when no item is pending or deferred.
    /// Takes pending and deferred items in seq order until the next one
    /// would pass `limits.envelope_items` or `limits.envelope_bytes`; the
    /// first item always goes. The loop appends the result with the model
    /// step's `step_started`, in one transaction.
    ///
    /// # Errors
    ///
    /// [`InboxError::NotOpen`](super::InboxError::NotOpen) before
    /// [`Inbox::open`] (R14); an unknown `timezone`; log failures.
    pub fn deliver(
        &self,
        store: &Store,
        def: &Definition,
        now: Timestamp,
    ) -> Result<Option<InboxDelivered>> {
        self.gate("deliver")?;
        let seqs = pending(store)?;
        if seqs.is_empty() {
            return Ok(None);
        }
        let zone = Zone::named(&def.timezone)?;
        let mut head =
            format!("<envelope now=\"{} ({})\"", absolute(now, &zone), weekday(now, &zone));
        let last = last_model_step(store)?.map(|t| relative(t, now));
        put(&mut head, "last_activity", last.as_deref());
        head.push_str(">\n");
        let timers = timers_block(&pending_timers(store.db())?, now, &zone);
        let fixed = head.len() + timers.len() + more_line(seqs.len()).len() + CLOSE.len();
        let max_items = usize::try_from(def.limits.envelope_items).unwrap_or(usize::MAX).max(1);
        let max_bytes = usize::try_from(def.limits.envelope_bytes.bytes()).unwrap_or(usize::MAX);
        let (mut items, mut body) = (Vec::new(), String::new());
        for seq in &seqs {
            if items.len() >= max_items {
                break;
            }
            let Some(event) = store.read(*seq..=*seq)?.pop() else { continue };
            let EventKind::InboxReceived(item) = &event.kind else { continue };
            let block = item_block(*seq, item, event.ts, now, &zone);
            if !items.is_empty() && fixed + body.len() + block.len() > max_bytes {
                break;
            }
            body.push_str(&block);
            items.push(*seq);
        }
        let more = seqs.len() - items.len();
        let mut text = head + &body + &timers;
        if more > 0 {
            text.push_str(&more_line(more));
        }
        text.push_str(CLOSE);
        Ok(Some(InboxDelivered { items, now, more: u32::try_from(more).unwrap_or(u32::MAX), text }))
    }
}

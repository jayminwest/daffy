//! `purge(match, reason)` (`core/log.md`, "Purge", O16): the only way to
//! remove a secret from the log. Payloads before the head lose each
//! occurrence of `match` in their string values; every projection, the
//! search index too, is rebuilt in the same transaction;
//! `events_purged{seqs, reason}` records it without the text. The replica
//! applies the same rewrites when it gets `events_purged`
//! (`agentd/replication.md`, "Purge").
//!
//! A match is text the agent saw: it is found in each JSON string value as
//! decoded, never across JSON escaping or in a field name. JSON inside
//! such a string (a tool output of `cat config.json`) is text the agent
//! saw, escapes and all, so it is not decoded again. A match that is also
//! a fixed value of the log's schema (a kind, an id) cannot be purged:
//! [`PurgeError::Structure`]. Blobs are never rewritten: only the tail has
//! them, and the compaction that moves the head past one deletes it.

use rusqlite::params;

use super::blobs::decode;
use super::payloads::EventsPurged;
use super::{EventKind, LogError, NewEvent, Result, Store};
use crate::Seq;

/// What replaces each occurrence.
pub const PURGED: &str = "[purged]";

/// A purge that changed nothing. Each message names the fix and none holds
/// the match text: it is the secret.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PurgeError {
    #[error("purge needs a text to remove")]
    EmptyMatch,
    #[error("purge needs a reason")]
    NoReason,
    /// No event holds the text.
    #[error("no event holds the text")]
    Absent,
    /// Only events at or after the head hold it: the cached context.
    #[error("only events at or after the head hold the text")]
    InTail,
    /// The text is also a value the log's schema fixes (a kind, a policy,
    /// an id): removing it would leave an event the binary cannot read.
    #[error("the text is also part of the log's structure, not only of what the agent saw")]
    Structure,
    #[error(transparent)]
    Log(#[from] LogError),
}

impl PurgeError {
    /// Stable code, one of the CLI contract's (`cli.md`). Never rename one.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::EmptyMatch | Self::NoReason | Self::Structure => "invalid",
            Self::Absent => "not_found",
            Self::InTail => "conflict",
            Self::Log(e) => e.code(),
        }
    }

    /// What to do.
    #[must_use]
    pub fn hint(&self) -> Option<String> {
        match self {
            Self::EmptyMatch => Some("give the exact text, for example a leaked key".into()),
            Self::NoReason => Some("say why with --reason; the log keeps it".into()),
            Self::Absent => Some("check the text; 'daffy log' prints the events".into()),
            Self::InTail => Some(
                "the tail is the model's context: run 'daffy compact', then purge again \
                 after the compaction completes"
                    .into(),
            ),
            Self::Structure => {
                Some("give the whole secret, a longer text that only the leaked value holds".into())
            }
            Self::Log(e) => e.hint().map(str::to_owned),
        }
    }
}

/// A row that may hold the match: `(seq, kind, v, payload)`.
type Candidate = (i64, String, u32, String);

impl Store {
    /// Purges `needle` from every payload before the head. Returns the seq
    /// of `events_purged`, or `None` when no such payload holds it (an
    /// empty `needle` holds nothing).
    ///
    /// # Errors
    ///
    /// [`PurgeError::Structure`] when a rewritten payload would no longer
    /// decode; SQLite failures. Nothing changes then.
    pub fn purge(&mut self, needle: &str, reason: &str) -> Result<Option<Seq>, PurgeError> {
        let mut rewrites = Vec::new();
        for (seq, kind, v, payload) in self.candidates(needle, false)? {
            let Some(new) = scrubbed(&payload, needle)? else { continue };
            match decode(seq, &kind, v, &new) {
                Err(LogError::BadPayload { .. }) => return Err(PurgeError::Structure),
                other => other?,
            };
            rewrites.push((Seq(u64::try_from(seq).unwrap_or(0)), new));
        }
        if rewrites.is_empty() {
            return Ok(None);
        }
        let seqs: Vec<Seq> = rewrites.iter().map(|(s, _)| *s).collect();
        Ok(self.transaction(|tx| {
            for (seq, payload) in &rewrites {
                tx.rewrite(*seq, payload)?;
            }
            tx.rebuild_projections()?;
            let event = EventsPurged { seqs, reason: reason.to_owned() };
            tx.append(NewEvent::new(EventKind::EventsPurged(event))).map(Some)
        })?)
    }

    /// Whether a payload at or after the head, or a blob that one refers
    /// to, holds `needle`: text that [`Store::purge`] leaves until a
    /// compaction moves the head past it (and deletes the blob).
    ///
    /// # Errors
    ///
    /// SQLite failures.
    pub fn in_tail(&self, needle: &str) -> Result<bool> {
        for (_, _, _, payload) in self.candidates(needle, true)? {
            if scrubbed(&payload, needle)?.is_some() {
                return Ok(true);
            }
        }
        self.tail_blob_holds(self.head()?, needle)
    }

    /// The rows before the head (or at and after it, with `tail`) whose
    /// payload holds `needle` as JSON writes it in a string. A superset of
    /// the rows whose string values hold it: JSON escapes each character on
    /// its own. Empty for an empty `needle`.
    fn candidates(&self, needle: &str, tail: bool) -> Result<Vec<Candidate>> {
        let encoded = serde_json::to_string(needle)?;
        let inner = &encoded[1..encoded.len() - 1];
        if inner.is_empty() {
            return Ok(Vec::new());
        }
        let head = i64::try_from(self.head()?.get()).unwrap_or(i64::MAX);
        let side = if tail { ">=" } else { "<" };
        let sql = format!(
            "SELECT seq, kind, v, payload FROM events WHERE seq {side} ?1 AND instr(payload, ?2) > 0"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt
            .query_map(params![head, inner], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }
}

/// `payload` with each occurrence of `needle` in a string value (not a
/// field name) replaced by [`PURGED`], or `None` when no string value
/// holds it. Every other byte stays as it was.
fn scrubbed(payload: &str, needle: &str) -> Result<Option<String>> {
    let bytes = payload.as_bytes();
    let mut out = String::new();
    let (mut copied, mut i, mut hit) = (0, 0, false);
    while let Some(start) = bytes.get(i..).and_then(|b| b.iter().position(|&c| c == b'"')) {
        let start = i + start;
        let mut end = start + 1;
        while let Some(&c) = bytes.get(end) {
            end += match c {
                b'"' => break,
                b'\\' => 2,
                _ => 1,
            };
        }
        end = (end + 1).min(bytes.len());
        i = end;
        let rest = bytes.get(end..).unwrap_or_default();
        if rest.iter().find(|c| !c.is_ascii_whitespace()) == Some(&b':') {
            continue;
        }
        let text: String = serde_json::from_str(payload.get(start..end).unwrap_or_default())?;
        if !text.contains(needle) {
            continue;
        }
        out.push_str(payload.get(copied..start).unwrap_or_default());
        out.push_str(&serde_json::to_string(&text.replace(needle, PURGED))?);
        copied = end;
        hit = true;
    }
    if !hit {
        return Ok(None);
    }
    out.push_str(payload.get(copied..).unwrap_or_default());
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_string_values_as_decoded_lose_the_text() {
        let s = |p: &str, n: &str| scrubbed(p, n).unwrap();
        assert_eq!(
            s(r#"{"a":"x key y","b":["key"]}"#, "key").unwrap(),
            r#"{"a":"x [purged] y","b":["[purged]"]}"#
        );
        // A field name keeps its text; so does a value that holds the text
        // only across an escape (`\n` + `nkey` is a newline + `key`).
        assert_eq!(s(r#"{"key" : "v"}"#, "key"), None);
        assert_eq!(s(r#"{"a":"line\nkey"}"#, "nkey"), None);
        // Escapes in the match itself are matched as decoded.
        assert_eq!(s(r#"{"a":"q\"k\\ z"}"#, "q\"k\\").unwrap(), r#"{"a":"[purged] z"}"#);
        assert_eq!(s(r#"{"n":1,"a":"é k"}"#, "k").unwrap(), r#"{"n":1,"a":"é [purged]"}"#);
    }
}

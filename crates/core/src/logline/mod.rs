//! The one line format of the agent log and of fleetd's log
//! (`fleetd/dashboard.md`, "Log lines"): the text of `daffy log` and
//! `daffy fleet log`, the dashboard's agent log and its fleet events. Columns `TIME SEQ KIND [BY]
//! DETAIL`: the time of day (`HH:MM:SS`), the seq and the kind padded to
//! fixed widths, the actor of a fleet event, and a one-line summary of the
//! payload per kind. The payload itself is the event's JSON.

mod agent;
mod fleet;
#[cfg(test)]
mod tests;

use crate::timefmt::{self, Zone};
use crate::{Seq, Timestamp};

pub use agent::agent;
pub use fleet::fleet;

/// Column widths, in characters: a longer value gets one space after it.
const TIME: usize = 10;
const SEQ: usize = 7;
const KIND: usize = 22;
const BY: usize = 23;

/// The longest detail, in characters; a longer one ends with `...`.
pub const DETAIL_MAX: usize = 160;

/// How much a line asks for attention: the dashboard's class for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Plain,
    /// Routine bookkeeping: wake decisions, timers.
    Quiet,
    /// A failure the agent goes on from: a tool step or gateway call that
    /// failed or was refused, a failed compaction, a refused login.
    Warn,
    /// A fault for the operator: alerts, poisoned steps.
    Alarm,
}

impl Tone {
    /// The dashboard's class of the line's row: empty, `gray`, `warn`
    /// (the amber tint) or `bad` (the red tint).
    #[must_use]
    pub fn class(self) -> &'static str {
        match self {
            Self::Plain => "",
            Self::Quiet => "gray",
            Self::Warn => "warn",
            Self::Alarm => "bad",
        }
    }
}

/// One event as one line. Every field is one line of text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogLine {
    /// `HH:MM:SS` in the reader's zone.
    pub time: String,
    pub seq: String,
    pub kind: String,
    /// The actor of a fleet event; `None` for an agent event.
    pub by: Option<String>,
    /// The summary of the payload, at most [`DETAIL_MAX`] characters.
    pub detail: String,
    pub tone: Tone,
}

impl LogLine {
    fn new(
        ts: Timestamp,
        zone: &Zone,
        seq: Seq,
        kind: &str,
        by: Option<&str>,
        detail: &str,
        tone: Tone,
    ) -> Self {
        Self {
            time: timefmt::clock_secs(ts, zone),
            seq: seq.to_string(),
            kind: one_line(kind),
            by: by.map(one_line),
            detail: one_line(detail),
            tone,
        }
    }

    /// The column titles, as a line: `TIME      SEQ    KIND  ...  DETAIL`.
    #[must_use]
    pub fn header(by: bool) -> String {
        Self {
            time: "TIME".into(),
            seq: "SEQ".into(),
            kind: "KIND".into(),
            by: by.then(|| "BY".into()),
            detail: "DETAIL".into(),
            tone: Tone::Quiet,
        }
        .text()
    }

    /// Whether the detail is cut at [`DETAIL_MAX`] characters.
    #[must_use]
    pub fn is_cut(&self) -> bool {
        self.detail.chars().count() == DETAIL_MAX && self.detail.ends_with("...")
    }

    /// The whole line: [`head`](Self::head), the seq, [`rest`](Self::rest).
    /// The dashboard puts a link on the seq.
    #[must_use]
    pub fn text(&self) -> String {
        format!("{}{}{}", self.head(), self.seq, self.rest())
    }

    /// The line before the seq: the time and its padding.
    #[must_use]
    pub fn head(&self) -> String {
        format!("{}{}", self.time, gap(&self.time, TIME))
    }

    /// The line after the seq: the seq's padding, then the other columns.
    #[must_use]
    pub fn rest(&self) -> String {
        let mut out = gap(&self.seq, SEQ);
        out.push_str(&self.kind);
        out.push_str(&gap(&self.kind, KIND));
        if let Some(by) = &self.by {
            out.push_str(by);
            out.push_str(&gap(by, BY));
        }
        out.push_str(&self.detail);
        out.trim_end().to_owned()
    }
}

/// The date lines of a text log (`daffy log`, `daffy fleet log`), whose
/// lines show only the time of day: `-- 2026-11-04 Wed --` before the
/// first line and before each line on a new day, in the log's zone.
#[derive(Debug, Clone)]
pub struct Days {
    zone: Zone,
    last: Option<String>,
}

impl Days {
    #[must_use]
    pub fn new(zone: Zone) -> Self {
        Self { zone, last: None }
    }

    /// The date line to print before a line at `ts`, if `ts` is on a new day.
    pub fn before(&mut self, ts: Timestamp) -> Option<String> {
        let day = timefmt::day(ts, &self.zone);
        if self.last.as_deref() == Some(day.as_str()) {
            return None;
        }
        let line = format!("-- {day} --");
        self.last = Some(day);
        Some(line)
    }
}

/// The spaces after `s` up to `width`, and at least one.
fn gap(s: &str, width: usize) -> String {
    " ".repeat(width.saturating_sub(s.chars().count()).max(1))
}

/// `s` on one line: each run of whitespace one space, cut at
/// [`DETAIL_MAX`] characters with `...`.
fn one_line(s: &str) -> String {
    let words: Vec<&str> = s.split_whitespace().collect();
    let line = words.join(" ");
    if line.chars().count() <= DETAIL_MAX {
        return line;
    }
    let mut cut: String = line.chars().take(DETAIL_MAX - 3).collect();
    cut.push_str("...");
    cut
}

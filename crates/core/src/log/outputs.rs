//! Output caps and the full-output files (`core/log.md`, "Blobs", rules 1, 2
//! and 6): a tool result over a cap is cut before the model sees it, and its
//! full text goes to `<data>/outputs/`.
//!
//! The step runner calls [`Outputs::cap_step`] on every tool result (ok or
//! error), then stores the returned text with [`Tx::output_body`](super::Tx::output_body)
//! in the `step_completed` transaction. After a `compaction_completed`
//! commits, compaction calls [`Outputs::gc`].

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use super::payloads::WakeVerdict;
use super::{EventKind, Result, Store, blobs::decode};
use crate::definition::Limits;
use crate::{Hash, Seq};

/// The two caps on one tool result (`limits.tool_output_lines`,
/// `limits.tool_output_bytes`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Caps {
    pub lines: u64,
    pub bytes: u64,
}

impl Caps {
    /// The caps in `limits`.
    #[must_use]
    pub fn new(limits: &Limits) -> Self {
        Self { lines: u64::from(limits.tool_output_lines), bytes: limits.tool_output_bytes.bytes() }
    }
}

/// The cap a text passed first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapUnit {
    Lines,
    Bytes,
}

impl CapUnit {
    /// The word in the cut marker.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lines => "lines",
            Self::Bytes => "bytes",
        }
    }
}

/// Where and how a text over a cap is cut.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cut {
    /// Bytes of the text that stay.
    pub at: usize,
    /// `<a>` of the marker: lines or bytes shown.
    pub shown: u64,
    /// `<b>` of the marker: lines or bytes in the full text.
    pub total: u64,
    pub unit: CapUnit,
}

fn count(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// Where `text` passes the line cap: the byte after line `lines`, if more
/// text follows it.
fn line_cut(text: &str, lines: u64) -> Option<usize> {
    if lines == 0 {
        return (!text.is_empty()).then_some(0);
    }
    let n = usize::try_from(lines - 1).unwrap_or(usize::MAX);
    let at = text.match_indices('\n').nth(n)?.0 + 1;
    (at < text.len()).then_some(at)
}

/// Rule 1: where `text` is cut, or `None` when it is within both caps. The
/// text is cut at the first cap it passes; a byte cut never splits a
/// character.
#[must_use]
pub fn cut(text: &str, caps: Caps) -> Option<Cut> {
    let byte_cap = usize::try_from(caps.bytes).unwrap_or(usize::MAX);
    let by_lines = line_cut(text, caps.lines).filter(|&at| at <= byte_cap);
    if let Some(at) = by_lines {
        let shown = caps.lines;
        return Some(Cut { at, shown, total: count(text.lines().count()), unit: CapUnit::Lines });
    }
    if text.len() <= byte_cap {
        return None;
    }
    let at = text.floor_char_boundary(byte_cap);
    Some(Cut { at, shown: count(at), total: count(text.len()), unit: CapUnit::Bytes })
}

/// The cut marker: `[cut: showed <a> of <b> <lines|bytes>. Full output: <path>]`.
#[must_use]
pub fn marker(cut: &Cut, path: &Path) -> String {
    format!(
        "[cut: showed {} of {} {}. Full output: {}]",
        cut.shown,
        cut.total,
        cut.unit.as_str(),
        path.display()
    )
}

/// `text` cut at `cut`, then the marker on its own line.
fn capped(text: &str, cut: &Cut, path: &Path) -> String {
    let mut out = text[..cut.at].to_owned();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(&marker(cut, path));
    out
}

/// The full-output files of one agent: `<data>/outputs/`. (A background
/// job's files under `<data>/bg/` are the watch's: it removes them once the
/// job's item is in the log, `core/step.md`.)
#[derive(Debug, Clone)]
pub struct Outputs {
    data: PathBuf,
}

impl Outputs {
    /// The files under the data directory `data`.
    #[must_use]
    pub fn new(data: &Path) -> Self {
        Self { data: data.to_owned() }
    }

    fn dir(&self) -> PathBuf {
        self.data.join("outputs")
    }

    fn step_name(step_id: Seq) -> String {
        format!("{step_id}.txt")
    }

    fn item_name(dedupe_key: &str) -> String {
        format!("item-{}.txt", Hash::of(dedupe_key.as_bytes()).hex())
    }

    /// `<data>/outputs/<step_id>.txt`: the full output of a tool step.
    #[must_use]
    pub fn step_path(&self, step_id: Seq) -> PathBuf {
        self.dir().join(Self::step_name(step_id))
    }

    /// `<data>/outputs/item-<sha256 of dedupe key>.txt`: the full body of an
    /// inbox item (`core/inbox.md`).
    #[must_use]
    pub fn item_path(&self, dedupe_key: &str) -> PathBuf {
        self.dir().join(Self::item_name(dedupe_key))
    }

    /// Rule 1 for a tool result: `text` as the model sees it. Over a cap, the
    /// full text goes to [`Outputs::step_path`] and the result is cut and
    /// ends with the marker. A rerun of the step replaces the file.
    ///
    /// # Errors
    ///
    /// [`LogError::Storage`](super::LogError::Storage) when the file cannot
    /// be written. The result must not be stored then: its marker would name
    /// a missing file.
    pub fn cap_step(&self, step_id: Seq, text: String, caps: Caps) -> Result<String> {
        self.cap_to(&self.step_path(step_id), text, caps)
    }

    /// [`Outputs::cap_step`] for a tool whose last line is a status the model
    /// needs (`bash`: `exit <code>`, `timed out after <t>`). When the result is
    /// cut, that last line of the full text follows the marker.
    ///
    /// # Errors
    ///
    /// As [`Outputs::cap_step`].
    pub fn cap_step_keeping_last_line(
        &self,
        step_id: Seq,
        text: &str,
        caps: Caps,
    ) -> Result<String> {
        let last = text.lines().next_back().unwrap_or_default().to_owned();
        let mut shown = self.cap_to(&self.step_path(step_id), text.to_owned(), caps)?;
        if shown != text {
            shown.push('\n');
            shown.push_str(&last);
        }
        Ok(shown)
    }

    /// [`Outputs::cap_step`] for an inbox item body, with
    /// [`Outputs::item_path`].
    ///
    /// # Errors
    ///
    /// As [`Outputs::cap_step`].
    pub fn cap_item(&self, dedupe_key: &str, text: String, caps: Caps) -> Result<String> {
        self.cap_to(&self.item_path(dedupe_key), text, caps)
    }

    fn cap_to(&self, path: &Path, text: String, caps: Caps) -> Result<String> {
        let Some(cut) = cut(&text, caps) else { return Ok(text) };
        fs::create_dir_all(self.dir())?;
        let tmp = path.with_extension("txt.tmp");
        fs::write(&tmp, &text)?;
        fs::rename(&tmp, path)?;
        Ok(capped(&text, &cut, path))
    }

    /// Rule 6, after the commit of `compaction_completed`: deletes each file
    /// in `<data>/outputs/` that no event at or after `head` refers to. A
    /// step file is kept while an event of that step is at or after `head`.
    /// An item file is kept while its item is at or after `head`, is in an
    /// envelope at or after `head`, or was never delivered or dropped.
    /// Returns how many entries it deleted.
    ///
    /// # Errors
    ///
    /// Events it cannot read; SQLite and file system failures.
    pub fn gc(&self, store: &Store, head: Seq) -> Result<usize> {
        let keep = keep(store, head)?;
        let entries = match fs::read_dir(self.dir()) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(e) => return Err(e.into()),
        };
        let mut deleted = 0;
        for entry in entries {
            let entry = entry?;
            if keep.contains(&entry.file_name().to_string_lossy().into_owned()) {
                continue;
            }
            if entry.file_type()?.is_dir() {
                fs::remove_dir_all(entry.path())?;
            } else {
                fs::remove_file(entry.path())?;
            }
            deleted += 1;
        }
        Ok(deleted)
    }
}

/// The entry names in `<data>/outputs/` that [`Outputs::gc`] keeps.
fn keep(store: &Store, head: Seq) -> Result<BTreeSet<String>> {
    let head_i = i64::try_from(head.get()).unwrap_or(i64::MAX);
    let db = store.conn();
    let mut steps =
        db.prepare("SELECT DISTINCT step_id FROM events WHERE seq >= ?1 AND step_id IS NOT NULL")?;
    let steps: Vec<i64> =
        steps.query_map([head_i], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    let mut keep: BTreeSet<String> = steps.iter().map(|step| format!("{step}.txt")).collect();
    // Items: (seq, dedupe key) of each item, and the items that are done.
    let mut items = Vec::new();
    let mut done = BTreeSet::new();
    let mut live = BTreeSet::new();
    let mut stmt = db.prepare(
        "SELECT seq, kind, v, payload FROM events
         WHERE kind IN ('inbox_received', 'inbox_delivered', 'wake_decided') ORDER BY seq",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get(2)?, r.get::<_, String>(3)?))
    })?;
    for row in rows {
        let (seq, kind, v, payload) = row?;
        let at_head = seq >= head_i;
        match decode(seq, &kind, v, &payload)? {
            EventKind::InboxReceived(item) => {
                if at_head {
                    live.insert(seq);
                }
                items.push((seq, item.dedupe_key));
            }
            EventKind::InboxDelivered(d) => {
                for item in d.items {
                    let item = i64::try_from(item.get()).unwrap_or(i64::MAX);
                    done.insert(item);
                    if at_head {
                        live.insert(item);
                    }
                }
            }
            EventKind::WakeDecided(w) if w.verdict == WakeVerdict::Drop => {
                done.insert(i64::try_from(w.item.get()).unwrap_or(i64::MAX));
            }
            _ => {}
        }
    }
    for (seq, key) in items {
        if live.contains(&seq) || !done.contains(&seq) {
            keep.insert(Outputs::item_name(&key));
        }
    }
    Ok(keep)
}

#[cfg(test)]
#[path = "outputs_tests.rs"]
mod tests;

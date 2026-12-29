//! The definition a subject runs (`fleetd/dashboard.md`, "Child pages",
//! "Definition"): an agent's and a subagent's is the last
//! `definition_loaded` of its own replica; a subsession has none, so its
//! pages read its parent's at the spawn step, narrowed by the spawn.

use std::path::Path;

use rusqlite::{Connection, OptionalExtension as _};

use super::{Subject, read_only};
use crate::children::subsession;
use crate::children::{ChildPath, Kind, Spawn};
use crate::definition::{self, Definition};
use crate::log::payloads::SubsessionStarted;
use crate::log::{EventKind, LogError, read_on};
use crate::{Seq, replica};

/// The fields a spawn narrows, in the order of "Fields".
const NARROWED: [&str; 4] = ["model", "provider.upstream", "tools.enabled", "tools.workdir"];

/// The definition a subject's pages read.
#[derive(Debug, Clone, PartialEq)]
pub struct Effective {
    /// The definition text.
    pub text: String,
    pub def: Definition,
    /// A subsession's: the parent and the version it ran at the spawn step.
    pub base: Option<Base>,
    /// A subsession's: each field the spawn changed.
    pub narrowed: Vec<Narrowed>,
}

impl Effective {
    /// fleetd's version number of the text (`version = <n>`).
    #[must_use]
    pub fn version(&self) -> Option<u64> {
        self.def.version
    }
}

/// The definition a subsession's was narrowed from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Base {
    pub parent: ChildPath,
    /// Its version at the spawn step.
    pub version: Option<u64>,
}

/// A field a spawn narrowed: its value in the parent's definition and in
/// the subsession's, as TOML.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Narrowed {
    pub field: &'static str,
    pub base: Option<String>,
    pub value: Option<String>,
}

/// The definition of `subject`, from the replicas under fleetd's data
/// directory `data`. `None` before one is loaded (or, for a subsession,
/// without its spawn in the parent's replica), and for a text that does
/// not parse.
///
/// # Errors
///
/// SQLite failures; an event this binary cannot read.
pub fn effective(subject: &Subject, data: &Path) -> Result<Option<Effective>, LogError> {
    let path = subject.path();
    if path.kind() != Kind::Subsession {
        let text = replica::running_text(&replica::file(data, &path.to_string()))?;
        return Ok(text.and_then(|text| {
            let def = definition::parse(&text).ok()?;
            Some(Effective { text, def, base: None, narrowed: Vec::new() })
        }));
    }
    let (Some(parent), Some(step_id)) = (path.parent(), path.step_id()) else { return Ok(None) };
    let Some(db) = read_only(&replica::file(data, &parent.to_string()))? else { return Ok(None) };
    let Some((base_text, started, task)) = spawn_of(&db, step_id)? else { return Ok(None) };
    let Ok(base) = definition::parse(&base_text) else { return Ok(None) };
    let parent_name = parent.to_string();
    let spawn = Spawn {
        parent: &parent_name,
        step_id,
        task: &task,
        context: started.context,
        model: &started.model.0,
        reasoning: None,
    };
    let Ok(text) =
        subsession::definition(&base_text, &spawn, &started.tools, started.worktree.as_deref())
    else {
        return Ok(None);
    };
    let Ok(def) = definition::parse(&text) else { return Ok(None) };
    let (was, now) = (definition::leaves(&base), definition::leaves(&def));
    let shown = |l: &std::collections::BTreeMap<String, serde_json::Value>, f: &str| {
        l.get(f).and_then(|v| toml::Value::try_from(v).ok()).map(|v| v.to_string())
    };
    let narrowed = NARROWED
        .into_iter()
        .map(|field| Narrowed { field, base: shown(&was, field), value: shown(&now, field) })
        .filter(|n| n.base != n.value)
        .collect();
    let base = Some(Base { parent, version: base.version });
    Ok(Some(Effective { text, def, base, narrowed }))
}

/// In the parent's replica: its definition text at spawn step `step_id`
/// (the last `definition_loaded` before it), the `subsession_started` of
/// that step and the spawn's task.
fn spawn_of(
    db: &Connection,
    step_id: Seq,
) -> Result<Option<(String, SubsessionStarted, String)>, LogError> {
    let at = i64::try_from(step_id.get()).unwrap_or(i64::MAX);
    let loaded: Option<i64> = db
        .query_row(
            "SELECT MAX(seq) FROM events WHERE kind = 'definition_loaded' AND seq < ?1",
            [at],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let started: Option<i64> = db
        .query_row(
            "SELECT seq FROM events WHERE kind = 'subsession_started'
             AND json_extract(payload, '$.step_id') = ?1 ORDER BY seq LIMIT 1",
            [at],
            |r| r.get(0),
        )
        .optional()?;
    let (Some(loaded), Some(started)) = (loaded, started) else { return Ok(None) };
    let mut text = None;
    let mut spawn = None;
    let mut task = String::new();
    for e in read_on(db, loaded, loaded)?
        .into_iter()
        .chain(read_on(db, at, at)?)
        .chain(read_on(db, started, started)?)
    {
        match e.kind {
            EventKind::DefinitionLoaded(d) => text = Some(d.text),
            EventKind::StepStarted(s) => {
                s.input
                    .get("task")
                    .and_then(|t| t.as_str())
                    .unwrap_or_default()
                    .clone_into(&mut task);
            }
            EventKind::SubsessionStarted(s) => spawn = Some(s),
            _ => {}
        }
    }
    Ok(text.zip(spawn).map(|(text, spawn)| (text, spawn, task)))
}

#[cfg(test)]
#[path = "effective_tests.rs"]
mod tests;

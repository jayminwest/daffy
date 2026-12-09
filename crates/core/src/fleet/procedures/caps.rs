//! The operator's caps of a procedure (`fleetd/procedures.md`, "Data",
//! "Budgets"): `procedure_caps`, its daily cost over a rolling 24 h and
//! the models its agent calls may use. No procedure text and no agent sets
//! them (invariant 8): only `daffy proc cap` (or the dashboard).
//!
//! Meta limits only narrow; these are outside the file, so a push cannot
//! raise them.

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::ProcedureError;
use super::store::{known, live, transaction};
use crate::fleet::{Actor, FleetDb, FleetKind, Schema};
use crate::units::Usd;

type Result<T> = std::result::Result<T, ProcedureError>;

/// The caps' table: a feature of its own (`proc_caps`), after
/// `procedures`, whose name it refers to.
pub const SCHEMA: Schema = Schema {
    feature: "proc_caps",
    migrations: &[
        // 1: the operator's caps of each procedure.
        "CREATE TABLE procedure_caps (
           procedure  TEXT    PRIMARY KEY REFERENCES procedures(name),
           daily_cost INTEGER,
           models     TEXT,
           set_at     INTEGER NOT NULL,
           set_by     TEXT    NOT NULL
         );",
    ],
};

/// A procedure's caps; `None` is no cap.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Caps {
    /// USD over a rolling 24 h, every run of the procedure together.
    pub daily_cost: Option<Usd>,
    /// The model ids its agent calls may use.
    pub models: Option<Vec<String>>,
}

/// What `daffy proc cap` changes: `None` leaves a cap as it is,
/// `Some(None)` turns it off.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CapChange {
    pub daily_cost: Option<Option<Usd>>,
    pub models: Option<Option<Vec<String>>>,
}

/// Kind `proc_cap_set`: the operator changed a procedure's caps. USD as
/// `"12.50"`; `None` is no cap.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcCapSet {
    pub procedure: String,
    pub daily_cost: Option<String>,
    pub models: Option<Vec<String>>,
}

impl FleetKind for ProcCapSet {
    const KIND: &'static str = "proc_cap_set";
    const V: u32 = 1;
}

impl Caps {
    /// The answer of `daffy proc cap`: `{procedure, daily_cost, models}`.
    #[must_use]
    pub fn row(&self, procedure: &str) -> ProcCapSet {
        ProcCapSet {
            procedure: procedure.to_owned(),
            daily_cost: self.daily_cost.map(|u| u.to_string()),
            models: self.models.clone(),
        }
    }
}

/// No row is no caps; a failed read is [`ProcedureError::Caps`], never
/// a refusal.
fn read(db: &Connection, name: &str) -> Result<Caps> {
    row(db, name).map_err(|source| ProcedureError::Caps { procedure: name.to_owned(), source })
}

fn row(db: &Connection, name: &str) -> crate::fleet::Result<Caps> {
    let row: Option<(Option<i64>, Option<String>)> = db
        .query_row(
            "SELECT daily_cost, models FROM procedure_caps WHERE procedure = ?1",
            [name],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((daily, models)) = row else { return Ok(Caps::default()) };
    let models = match models {
        None => None,
        Some(json) => Some(serde_json::from_str(&json)?),
    };
    Ok(Caps { daily_cost: daily.map(|m| Usd(u64::try_from(m).unwrap_or(0))), models })
}

/// The caps of procedure `name` (a deleted one's too).
///
/// # Errors
///
/// [`ProcedureError::NotFound`]; SQLite failures.
pub fn caps(db: &Connection, name: &str) -> Result<Caps> {
    known(db, name)?;
    read(db, name)
}

/// The caps of procedure `name` once `change` applies, by `by`, its
/// `proc_cap_set` in the same transaction. An unchanged cap writes nothing
/// and appends nothing. Model ids are trimmed; empty ones are dropped.
///
/// # Errors
///
/// [`ProcedureError::NotFound`], [`ProcedureError::Deleted`]; SQLite
/// failures.
pub fn set_caps(db: &mut FleetDb, name: &str, change: &CapChange, by: &Actor) -> Result<Caps> {
    transaction(db, |tx| {
        live(tx.db(), name)?;
        let old = read(tx.db(), name)?;
        let models = change.models.clone().map(|m| {
            m.map(|list| {
                list.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).map(str::to_owned).collect()
            })
        });
        let new = Caps {
            daily_cost: change.daily_cost.unwrap_or(old.daily_cost),
            models: models.unwrap_or_else(|| old.models.clone()),
        };
        if new == old {
            return Ok(new);
        }
        let json = new.models.as_ref().map(serde_json::to_string).transpose();
        let json = json.map_err(crate::fleet::FleetError::from)?;
        let micros = new.daily_cost.map(|u| i64::try_from(u.0).unwrap_or(i64::MAX));
        tx.append(by, None, &new.row(name))?;
        tx.db().execute(
            "INSERT INTO procedure_caps (procedure, daily_cost, models, set_at, set_by)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(procedure) DO UPDATE SET daily_cost = excluded.daily_cost,
               models = excluded.models, set_at = excluded.set_at, set_by = excluded.set_by",
            params![name, micros, json, tx.now().as_millis(), by.to_string()],
        )?;
        Ok(new)
    })
}

/// The refusal text (`model_not_allowed`) when the caps of `procedure`
/// do not let an agent call use `model`; `None` when they do.
///
/// # Errors
///
/// [`ProcedureError::Caps`] when the caps cannot be read: an error, never
/// a refusal.
pub fn model_refusal(db: &Connection, procedure: &str, model: &str) -> Result<Option<String>> {
    Ok(read(db, procedure)?.models.filter(|m| !m.iter().any(|m| m == model)).map(|models| {
        format!(
            "model {model} is not in the caps of procedure {procedure} ({}). Use one of them in agent(opts), or the operator widens them with daffy proc cap {procedure} --models <m,...>",
            models.join(", ")
        )
    }))
}

/// The refusal text (`model_not_allowed`) when the caps of `run`'s
/// procedure do not let the agent call whose call definition is `text`
/// run. fleetd answers that call `Done` at once, before any model request
/// (`fleetd/procedures.md`, "Runner API").
///
/// # Errors
///
/// [`ProcedureError::Caps`]; SQLite failures.
pub fn call_refusal(
    db: &Connection,
    run: crate::procedure::journal::RunId,
    text: &str,
) -> Result<Option<String>> {
    let model = crate::definition::parse(text).map(|d| d.model).unwrap_or_default();
    let procedure: String = db.query_row(
        "SELECT procedure FROM runs WHERE id = ?1",
        [i64::try_from(run.0).unwrap_or(i64::MAX)],
        |r| r.get(0),
    )?;
    model_refusal(db, &procedure, &model)
}

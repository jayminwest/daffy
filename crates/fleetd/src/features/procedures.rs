//! Procedures (`fleetd/procedures.md`): the `procedures` and
//! `procedure_versions` tables, the run journal's tables, and the socket
//! ops behind `daffy proc`: the versioned CRUD, enable and disable, and
//! the reads of runs. The checks and the rows are
//! `daffy_core::fleet::procedures`; the journal is
//! `daffy_core::procedure::runs`.
//!
//! Two features: [`FEATURE`] owns the procedures' tables and the ops,
//! [`RUNS`] the run journal's (`runs.procedure` refers to
//! `procedures(name)`, so it starts after). Nothing here starts a run or
//! a VM: the triggers and the runner come later (daffy-f565dd,
//! daffy-88b574).

use daffy_core::control::ErrorBody;
use daffy_core::fleet::definitions::line_diff;
use daffy_core::fleet::procedures::{
    self as procs, ProcedureError, Rules, RunFilter, Saved, Version, VersionHead,
};
use daffy_core::fleet::{Actor, FleetDb};
use daffy_core::procedure::runs;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::fleet::error_body;
use crate::{Feature, Fleet, Parts, blocking, no_recover};

pub const FEATURE: Feature = Feature { schema: procs::SCHEMA, recover: no_recover, mount };

/// The run journal's tables; no ops of its own.
pub const RUNS: Feature =
    Feature { schema: runs::SCHEMA, recover: no_recover, mount: |_| Parts::new() };

/// The runs `proc_runs` answers when the request gives no `limit`.
const RUNS_LIMIT: usize = 20;

#[derive(Clone)]
struct Procs {
    fleet: Fleet,
    /// The fleet's `daffy.fleet.proc.*` options a save checks.
    rules: Rules,
}

type Op = fn(&Procs, Value) -> Result<Value, ErrorBody>;

fn mount(fleet: &Fleet) -> Parts {
    let s = Procs { fleet: fleet.clone(), rules: fleet.settings().proc.rules() };
    let op = |f: Op| {
        let s = s.clone();
        move |v: Value| {
            let s = s.clone();
            async move { blocking(move || f(&s, v)).await }
        }
    };
    Parts::new()
        .op("proc_add", op(add))
        .op("proc_push", op(push))
        .op("proc_revert", op(revert))
        .op("proc_show", op(show))
        .op("proc_log", op(log))
        .op("proc_diff", op(diff))
        .op("proc_rm", op(rm))
        .op("proc_ls", op(ls))
        .op("proc_enable", op(enable))
        .op("proc_disable", op(disable))
        .op("proc_runs", op(list_runs))
        .op("proc_status", op(status))
        .op("proc_logs", op(logs))
}

fn body(e: &ProcedureError) -> ErrorBody {
    ErrorBody::new(e.code(), e.to_string(), e.hint())
}

fn args<T: DeserializeOwned>(v: Value) -> Result<T, ErrorBody> {
    serde_json::from_value(v).map_err(|e| {
        let hint = Some("see 'daffy proc --help'".into());
        ErrorBody::new("invalid", format!("bad request: {e}"), hint)
    })
}

#[derive(Deserialize)]
struct Save {
    name: String,
    text: String,
    #[serde(default)]
    comment: String,
}

#[derive(Deserialize)]
struct Revert {
    name: String,
    version: u64,
    #[serde(default)]
    comment: String,
}

#[derive(Deserialize)]
struct Show {
    name: String,
    version: Option<u64>,
}

#[derive(Deserialize)]
struct Name {
    name: String,
}

#[derive(Deserialize)]
struct Diff {
    name: String,
    a: u64,
    b: u64,
}

#[derive(Deserialize)]
struct Runs {
    name: Option<String>,
    status: Option<String>,
    limit: Option<usize>,
}

#[derive(Deserialize)]
struct Run {
    run: u64,
}

fn head(h: &VersionHead) -> Value {
    let mut v = serde_json::to_value(h).unwrap_or_default();
    v["label"] = json!(h.label());
    v
}

/// A version with its text and meta, as `proc_show` answers it.
pub(crate) fn full(v: &Version) -> Value {
    let mut out = head(&v.head);
    out["text"] = json!(v.text);
    out["meta"] = serde_json::to_value(&v.meta).unwrap_or_default();
    out
}

/// A write on the writer, by the socket's one peer: the operator.
fn write<T>(
    s: &Procs,
    f: impl FnOnce(&mut FleetDb, &Actor) -> Result<T, ProcedureError>,
) -> Result<T, ErrorBody> {
    let done = s.fleet.write(|db| Ok(f(db, &Actor::Operator))).map_err(|e| error_body(&e))?;
    done.map_err(|e| body(&e))
}

fn saved(
    s: &Procs,
    f: impl FnOnce(&mut FleetDb, &Actor) -> Result<Saved, ProcedureError>,
) -> Result<Value, ErrorBody> {
    write(s, f).map(|saved| saved_value(&saved))
}

/// A save's answer: the version's head, and whether a row was added.
pub(crate) fn saved_value(saved: &Saved) -> Value {
    let mut out = head(&saved.version.head);
    out["added"] = json!(saved.added);
    out
}

/// A read on a connection of its own.
fn read<T>(
    s: &Procs,
    f: impl FnOnce(&FleetDb) -> Result<T, ProcedureError>,
) -> Result<T, ErrorBody> {
    let db = s.fleet.reader().map_err(|e| error_body(&e))?;
    f(&db).map_err(|e| body(&e))
}

fn add(s: &Procs, v: Value) -> Result<Value, ErrorBody> {
    let a: Save = args(v)?;
    saved(s, |db, by| procs::add(db, &a.name, &a.text, by, &a.comment, &s.rules))
}

fn push(s: &Procs, v: Value) -> Result<Value, ErrorBody> {
    let a: Save = args(v)?;
    saved(s, |db, by| procs::save(db, &a.name, &a.text, by, &a.comment, &s.rules))
}

fn revert(s: &Procs, v: Value) -> Result<Value, ErrorBody> {
    let a: Revert = args(v)?;
    saved(s, |db, by| procs::revert(db, &a.name, a.version, by, &a.comment, &s.rules))
}

fn show(s: &Procs, v: Value) -> Result<Value, ErrorBody> {
    let a: Show = args(v)?;
    let now = s.fleet.clock().now();
    let (v, next) = read(s, |db| {
        let v = match a.version {
            Some(n) => procs::get(db.db(), &a.name, n)?,
            None => procs::latest(db.db(), &a.name)?,
        };
        // The procedure's next fire: of its latest version, while enabled.
        let listed = procs::procedures(db.db(), now)?;
        Ok((v, listed.into_iter().find(|p| p.name == a.name).and_then(|p| p.next_fire)))
    })?;
    let mut out = full(&v);
    out["next_fire"] = json!(next);
    Ok(out)
}

fn log(s: &Procs, v: Value) -> Result<Value, ErrorBody> {
    let a: Name = args(v)?;
    let versions = read(s, |db| procs::list(db.db(), &a.name))?;
    let latest = versions.last().map(|h| h.version);
    Ok(json!({
        "procedure": a.name,
        "versions": versions.iter().map(head).collect::<Vec<_>>(),
        "latest": latest,
    }))
}

fn diff(s: &Procs, v: Value) -> Result<Value, ErrorBody> {
    let a: Diff = args(v)?;
    let (old, new) =
        read(s, |db| Ok((procs::get(db.db(), &a.name, a.a)?, procs::get(db.db(), &a.name, a.b)?)))?;
    Ok(json!({
        "procedure": a.name,
        "a": head(&old.head),
        "b": head(&new.head),
        "fields": procs::meta_fields(&old.meta, &new.meta),
        "diff": line_diff(&old.text, &new.text),
    }))
}

fn rm(s: &Procs, v: Value) -> Result<Value, ErrorBody> {
    let a: Name = args(v)?;
    write(s, |db, by| procs::remove(db, &a.name, by))?;
    Ok(json!({ "procedure": a.name }))
}

fn enabled(s: &Procs, v: Value, on: bool) -> Result<Value, ErrorBody> {
    let a: Name = args(v)?;
    let changed = write(s, |db, by| procs::set_enabled(db, &a.name, on, by))?;
    Ok(json!({ "procedure": a.name, "enabled": on, "changed": changed }))
}

fn enable(s: &Procs, v: Value) -> Result<Value, ErrorBody> {
    enabled(s, v, true)
}

fn disable(s: &Procs, v: Value) -> Result<Value, ErrorBody> {
    enabled(s, v, false)
}

fn ls(s: &Procs, _: Value) -> Result<Value, ErrorBody> {
    let now = s.fleet.clock().now();
    let all = read(s, |db| procs::procedures(db.db(), now))?;
    Ok(json!({ "procedures": all }))
}

fn list_runs(s: &Procs, v: Value) -> Result<Value, ErrorBody> {
    let a: Runs = args(v)?;
    let filter =
        RunFilter { procedure: a.name, status: a.status, limit: a.limit.unwrap_or(RUNS_LIMIT) };
    let rows = read(s, |db| procs::runs(db.db(), &filter))?;
    Ok(json!({ "runs": rows }))
}

fn status(s: &Procs, v: Value) -> Result<Value, ErrorBody> {
    let a: Run = args(v)?;
    let (run, passes, journal) = read(s, |db| {
        let db = db.db();
        Ok((procs::run(db, a.run)?, procs::passes(db, a.run)?, procs::journal(db, a.run)?))
    })?;
    Ok(json!({ "run": run, "passes": passes, "journal": journal }))
}

#[derive(Deserialize)]
struct Logs {
    run: u64,
    /// Only lines after this `seq`.
    #[serde(default)]
    after: u64,
}

/// The most lines one `proc_logs` answers; `daffy proc logs` asks again
/// after the last.
const LOGS_LIMIT: usize = 1000;

/// A run's lines after `after`, and whether the run has ended (for
/// `--follow`). `next` is the `after` of the next ask.
fn logs(s: &Procs, v: Value) -> Result<Value, ErrorBody> {
    let a: Logs = args(v)?;
    let (run, lines) = read(s, |db| {
        let db = db.db();
        Ok((procs::run(db, a.run)?, procs::logs::lines(db, a.run, a.after, LOGS_LIMIT)?))
    })?;
    let next = lines.last().map_or(a.after, |l| l.seq);
    let ended = procs::runner::ENDED.contains(&run.status.as_str());
    let more = lines.len() == LOGS_LIMIT;
    Ok(json!({ "run": a.run, "lines": lines, "next": next, "more": more, "ended": ended }))
}

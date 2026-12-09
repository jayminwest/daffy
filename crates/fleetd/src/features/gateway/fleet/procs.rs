//! The procedure tools of the `fleet` backend (`fleetd/procedures.md`,
//! "Agent tools"): the reads of `daffy proc ls|show|runs|status`, and the
//! writes of `daffy proc run|cancel|push|revert|rm` as the calling agent.
//! Each write is the core's one transaction, the same one the socket op
//! runs, so a save is checked alike whoever makes it. No tool here sets a
//! cap, a token, a grant or `enabled`: those are the operator's (K8).

use daffy_core::control::ErrorBody;
use daffy_core::fleet::gateway::builtin::Call;
use daffy_core::fleet::gateway::grants;
use daffy_core::fleet::procedures::{self as procs, ProcedureError, RunFilter, RunRow, triggers};
use daffy_core::fleet::{Actor, AgentName, FleetDb};
use daffy_core::procedure::attribution::RunPath;
use daffy_core::procedure::journal::RunId;
use serde_json::{Value, json};

use crate::features::{proc_runner, procedures};
use crate::fleet::error_body;
use crate::{Fleet, blocking};

/// Who calls: an agent (a child counts as its root, whose grants it has),
/// or a run's script through `execute`.
#[derive(Clone)]
enum Who {
    Agent(AgentName),
    Run(RunId),
}

impl Who {
    fn of(caller: &str) -> Result<Self, ErrorBody> {
        if let Some(path) = RunPath::parse(caller) {
            return Ok(Self::Run(path.run()));
        }
        let root = grants::grantee(caller);
        AgentName::parse(root)
            .map(Self::Agent)
            .map_err(|e| ErrorBody::new("invalid", format!("caller {caller}: {e}"), None))
    }

    /// The agent, for a tool only an agent may call.
    fn agent(&self, tool: &str) -> Result<&AgentName, ErrorBody> {
        match self {
            Self::Agent(name) => Ok(name),
            Self::Run(run) => Err(ErrorBody::new(
                "invalid",
                format!("fleet.{tool} is for agents; run {} is a procedure's script", run.0),
                Some("a script may call the fleet.proc_* read tools and fleet.proc_run".into()),
            )),
        }
    }
}

fn body(e: &ProcedureError) -> ErrorBody {
    ErrorBody::new(e.code(), e.to_string(), e.hint())
}

async fn read<T: Send + 'static>(
    fleet: &Fleet,
    f: impl FnOnce(&FleetDb) -> Result<T, ProcedureError> + Send + 'static,
) -> Result<T, ErrorBody> {
    let fleet = fleet.clone();
    blocking(move || {
        let db = fleet.reader().map_err(|e| error_body(&e))?;
        f(&db).map_err(|e| body(&e))
    })
    .await
}

async fn write<T: Send + 'static>(
    fleet: &Fleet,
    f: impl FnOnce(&mut FleetDb) -> Result<T, ProcedureError> + Send + 'static,
) -> Result<T, ErrorBody> {
    let fleet = fleet.clone();
    blocking(move || {
        let done = fleet.write(|db| Ok(f(db))).map_err(|e| error_body(&e))?;
        done.map_err(|e| body(&e))
    })
    .await
}

/// A run without its `input`, and in a list without its `result`: a
/// list stays small, and `proc_run_status` has the result.
fn run_row(row: &RunRow, with_result: bool) -> Value {
    let mut v = serde_json::to_value(row).unwrap_or_default();
    if let Some(o) = v.as_object_mut() {
        o.remove("input");
        if !with_result {
            o.remove("result");
        }
    }
    v
}

/// Answers a `fleet.proc_*` call of `caller`, a verified path.
pub(super) async fn call(fleet: &Fleet, caller: &str, call: Call) -> Result<Value, ErrorBody> {
    let who = Who::of(caller)?;
    match call {
        Call::ProcRun { name, args } => run(fleet, who, name, args).await,
        Call::ProcCancel { run } => cancel(fleet, &who, run).await,
        Call::ProcSave { name, text, comment } => {
            let by = Actor::Agent(who.agent("proc_save")?.clone());
            let rules = fleet.settings().proc.rules();
            let saved = write(fleet, move |db| {
                match procs::save(db, &name, &text, &by, &comment, &rules) {
                    Err(ProcedureError::NotFound { .. } | ProcedureError::Deleted { .. }) => {
                        procs::add(db, &name, &text, &by, &comment, &rules)
                    }
                    done => done,
                }
            })
            .await?;
            Ok(procedures::saved_value(&saved))
        }
        Call::ProcRevert { name, version, comment } => {
            let by = Actor::Agent(who.agent("proc_revert")?.clone());
            let rules = fleet.settings().proc.rules();
            let saved =
                write(fleet, move |db| procs::revert(db, &name, version, &by, &comment, &rules))
                    .await?;
            Ok(procedures::saved_value(&saved))
        }
        Call::ProcDelete { name } => {
            let by = Actor::Agent(who.agent("proc_delete")?.clone());
            let n = name.clone();
            write(fleet, move |db| procs::remove(db, &n, &by)).await?;
            Ok(json!({ "procedure": name }))
        }
        other => reads(fleet, other).await,
    }
}

async fn reads(fleet: &Fleet, call: Call) -> Result<Value, ErrorBody> {
    let now = fleet.clock().now();
    match call {
        Call::ProcShow { name, version } => {
            let v = read(fleet, move |db| match version {
                Some(n) => procs::get(db.db(), &name, n),
                None => procs::latest(db.db(), &name),
            })
            .await?;
            Ok(procedures::full(&v))
        }
        Call::ProcRuns { name, status, limit } => {
            let limit = usize::try_from(limit).unwrap_or(usize::MAX);
            let filter = RunFilter { procedure: name, status, limit };
            let rows = read(fleet, move |db| procs::runs(db.db(), &filter)).await?;
            Ok(json!({ "runs": rows.iter().map(|r| run_row(r, false)).collect::<Vec<_>>() }))
        }
        Call::ProcRunStatus { run } => {
            let (row, journal) = read(fleet, move |db| {
                Ok((procs::run(db.db(), run)?, procs::journal(db.db(), run)?))
            })
            .await?;
            let journal: Vec<Value> = journal
                .iter()
                .map(|c| {
                    json!({ "n": c.n, "kind": c.kind, "name": c.name, "state": c.state,
                        "outcome": c.outcome, "error_code": c.error_code, "error": c.error })
                })
                .collect();
            Ok(json!({ "run": run_row(&row, true), "journal": journal }))
        }
        // `proc_list`; the calls with a branch of their own never reach here.
        _ => {
            let all = read(fleet, move |db| procs::procedures(db.db(), now)).await?;
            let rows: Vec<Value> = all
                .iter()
                .map(|p| {
                    let mut v = serde_json::to_value(p).unwrap_or_default();
                    v["last_run"] = json!(p.last_run.as_ref().map(|r| run_row(r, false)));
                    v
                })
                .collect();
            Ok(json!({ "procedures": rows }))
        }
    }
}

/// `fleet.proc_run`: trigger `agent`. An agent must be in the latest
/// version's `trigger.agents`. A run's script (through `execute`) starts
/// a run one deeper than its own, so a chain stops at `maxDepth` ("Loops").
async fn run(fleet: &Fleet, who: Who, name: String, args: Value) -> Result<Value, ErrorBody> {
    let (n, w) = (name.clone(), who.clone());
    let depth = read(fleet, move |db| {
        let latest = procs::latest(db.db(), &n)?;
        match &w {
            Who::Run(run) => Ok(Ok(procs::run(db.db(), run.0)?.depth + 1)),
            Who::Agent(a) if latest.meta.trigger.agents.contains(a) => Ok(Ok(0)),
            Who::Agent(a) => Ok(Err(a.to_string())),
        }
    })
    .await?;
    let depth = depth.map_err(|agent| {
        ErrorBody::new(
            "not_listed",
            format!("{agent} is not in trigger.agents of procedure {name}"),
            Some(format!(
                "its meta lists who may start it: trigger: {{ agents: [\"{agent}\"] }}. Save a version with it (fleet.proc_save), or ask the operator"
            )),
        )
    })?;
    let (actor, by) = match who {
        Who::Agent(a) => (Actor::Agent(a.clone()), a.to_string()),
        Who::Run(run) => (Actor::Fleetd, format!("run-{}", run.0)),
    };
    let input = triggers::agent_input(&by, fleet.clock().now(), &args);
    let run = proc_runner::start_run(fleet, &name, "agent", actor, input, depth).await?;
    Ok(json!({ "run": run }))
}

/// `fleet.proc_cancel`: only a run this agent started.
async fn cancel(fleet: &Fleet, who: &Who, run: u64) -> Result<Value, ErrorBody> {
    let agent = who.agent("proc_cancel")?.clone();
    let by = Actor::Agent(agent.clone());
    let row = read(fleet, move |db| procs::run(db.db(), run)).await?;
    if row.actor != by.to_string() {
        return Err(ErrorBody::new(
            "not_yours",
            format!("run {run} was started by {}, not by {agent}", row.actor),
            Some("an agent cancels only the runs it started; the operator cancels any (daffy proc cancel)".into()),
        ));
    }
    proc_runner::cancel_run(fleet, run, by, String::new()).await?;
    Ok(json!({ "run": run, "changed": true }))
}

//! The procedure of the stress fixture (`dash_stress`, `fleetd/dashboard-design.md`,
//! "Stress fixture"): one with a 38-character name, 40 versions of a
//! 200-line source with comments to 80 characters, and 70 runs. Run 1
//! made 12 steps (one result of 6 KB) and an agent call of pm's, logged
//! 120 console lines (to 400 characters, some `err`), ended with a 3 KB
//! result and then restarted into epoch 2, so its call has a try of an
//! earlier epoch (`c13-1`) and one of the current (`e2-c13-1`), each with
//! its replica and 30 model calls. Run 2 failed with an error of 1.5 KB;
//! the rest are queued. `audit-pages.txt` names the pages.

use daffy_core::Clock;
use daffy_core::fleet::Actor;
use daffy_core::fleet::procedures::runner::{self, Reported};
use daffy_core::fleet::procedures::{self as procs, Start};
use daffy_core::log::NewEvent;
use daffy_core::procedure::journal::{CallKind, Outcome, RunId, call_hash};
use daffy_core::procedure::passes;
use daffy_core::procedure::wire::{CallDone, LogLine, Report, RunEnd, RunError};
use daffy_core::{Timestamp, fleet::FleetDb};
use serde_json::{Value, json};

use super::dash_stress::{MODEL, prose, replica};
use super::dashboard_reads::World;
use super::socket;

/// The procedure's name: 38 characters.
pub(super) const NAME: &str = "nightly-review-of-merged-pull-requests";
/// The agent call of run 1: its call number.
const CALL: u32 = 13;

/// Version `v`'s source: a description of 300 characters, then 200 lines.
fn source(v: u32) -> String {
    let body: String = (1..=196usize)
        .map(|i| format!("  // step {i}: {}", prose("", 20 + (i * 13) % 90)))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "export const meta = {{\n  name: \"{NAME}\",\n  description: \"{}\",\n  \
         trigger: {{ schedule: [{{ cron: \"0 3 * * *\", tz: \"UTC\" }}] }},\n  \
         limits: {{ timeout: \"30m\", queue_max: 100 }},\n}};\n\n\
         export default async function (input, {{ step, agent }}) {{\n{body}\n  \
         return agent({{ definition: \"pm\", prompt: \"Summarise the day's PRs ({v}).\" }});\n}}\n",
        prose("Reviews", 300),
    )
}

async fn op(w: &World, request: Value) {
    let answer = socket::ask(w.fleetd.socket(), &[&request.to_string()]).await.remove(0);
    assert!(answer.get("code").is_none(), "{request}: {answer}");
}

fn start(args: &Value) -> Start<'static> {
    Start {
        procedure: NAME,
        trigger: "manual",
        actor: &Actor::Operator,
        input: json!({ "args": args }),
        depth: 0,
        seed: [7; 32],
    }
}

/// A run queued with `args`, and its first pass taken.
fn begun(db: &mut FleetDb, args: &Value) -> (RunId, u32) {
    let run = procs::queue(db, &start(args), 4).unwrap();
    let pass = db.transaction(|tx| Ok(passes::start(tx, run, 1, "f", 8).unwrap().unwrap().pass));
    let pass = pass.unwrap();
    procs::starting(db, run, pass).unwrap();
    runner::take(db, run, pass, 30_000).unwrap();
    (run, pass)
}

/// Run 1's calls: 12 steps, then the agent call; each asked and done.
fn calls(db: &mut FleetDb, run: RunId, pass: u32) {
    let mut asked: Vec<(CallKind, String, Value, Value)> = (1..CALL)
        .map(|i| {
            let n = if i == 3 { 6000 } else { 40 + i as usize * 60 };
            let result = json!({ "pr": 400 + i, "notes": prose("", n) });
            (CallKind::Step, format!("fetch-pr-{i}"), json!(null), result)
        })
        .collect();
    let prompt = json!({ "definition": "pm", "prompt": prose("Summarise", 1500) });
    asked.push((CallKind::Agent, "agent".into(), prompt, json!(prose("Merged:", 2000))));
    for ((kind, name, args, result), n) in asked.into_iter().zip(1..) {
        let report =
            Report { kind, args_hash: call_hash(kind, &name, &args), name: name.clone(), args };
        let decided = runner::report(db, run, pass, n, &report).unwrap();
        assert!(matches!(decided, Reported::Decided(_)), "{name}: {decided:?}");
        let done = CallDone { outcome: Outcome::Ok, result: Some(result) };
        runner::call_done(db, run, pass, n, &done, 1 << 20).unwrap();
    }
}

/// 120 console lines of run 1, to 400 characters, every seventh `err`.
fn lines(db: &mut FleetDb, run: RunId, pass: u32) {
    let lines: Vec<LogLine> = (0..120u32)
        .map(|i| LogLine {
            pass,
            after: i / 10,
            stream: if i % 7 == 6 { "err" } else { "out" }.into(),
            line: prose(&format!("line {i}:"), 20 + (i as usize * 41) % 380),
        })
        .collect();
    procs::logs::append(db, run, pass, &lines).unwrap();
}

/// 30 model calls of `agent`, the newest `now`.
fn model_calls(db: &mut FleetDb, agent: &str, now: i64) {
    for i in 0..30i64 {
        db.db()
            .execute(
                "INSERT INTO model_calls (agent, step_id, started_at, model, request_hash,
                 bytes, input_tokens, output_tokens, cache_read, cache_write, cost_micros)
                 VALUES (?1, ?2, ?3, ?4, 'h', 212000, 1800, 640, 98000, 1000, 41000)",
                rusqlite::params![agent, i + 1, now - 60_000 * i, MODEL],
            )
            .unwrap();
    }
}

#[test]
fn the_procedure_is_as_long_as_the_stress_extremes() {
    assert_eq!(NAME.len(), 38);
    assert!(source(40).lines().count() > 200);
}

/// Adds the procedure, its versions and runs; `log`: each agent call try's
/// events, as `dash_stress::replica` writes them.
pub(super) async fn procedure(w: &World, log: impl Fn() -> Vec<(Timestamp, NewEvent)>) {
    op(w, json!({ "op": "proc_add", "name": NAME, "text": source(1) })).await;
    for v in 2..=40 {
        let comment = prose(&format!("v{v}:"), 20 + (v as usize * 7) % 61);
        op(w, json!({ "op": "proc_push", "name": NAME, "text": source(v), "comment": comment }))
            .await;
    }
    let fleet = w.fleetd.fleet();
    let now = w.clock.now().as_millis();
    fleet
        .write(|db| {
            let days: Vec<Value> =
                (1..=30).map(|d| json!({ "day": d, "repo": prose("", 60) })).collect();
            let (run, pass) = begun(db, &json!({ "days": days }));
            calls(db, run, pass);
            lines(db, run, pass);
            let result = json!({ "summary": prose("Merged:", 3000) });
            runner::end(db, run, pass, &RunEnd::Ok { ok: true, result }, 1 << 20).unwrap();
            // A restart moved run 1 to epoch 2, which made its calls again.
            db.db().execute_batch(
                "UPDATE runs SET epoch = 2 WHERE id = 1;
                 INSERT INTO run_calls SELECT run, 2, n, kind, name, args, args_hash, state,
                   outcome, error_code, error, result, pass, tries, started_at, ended_at,
                   copied_from FROM run_calls WHERE run = 1 AND epoch = 1;",
            )?;
            for try_ in [format!("run-1/c{CALL}-1"), format!("run-1/e2-c{CALL}-1")] {
                model_calls(db, &try_, now);
            }
            let (run, pass) = begun(db, &json!({}));
            let error =
                RunError { code: "step_failed".into(), message: prose("fetch-pr-9:", 1500) };
            runner::end(db, run, pass, &RunEnd::Error { error }, 1 << 20).unwrap();
            for i in 3..=70 {
                procs::queue(db, &start(&json!({ "day": i, "note": prose("", i * 5) })), 4)
                    .unwrap();
            }
            Ok(())
        })
        .unwrap();
    replica(w, &format!("run-1/c{CALL}-1"), log());
    replica(w, &format!("run-1/e2-c{CALL}-1"), log());
}

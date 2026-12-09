//! The dashboard's reads: the next fire, a save from a stale base, a run's
//! passes and what the proxy recorded for a run and a procedure.

use std::sync::Arc;

use super::*;
use crate::fleet::{Actor, BASE, DB, FleetDb};
use crate::procedure::journal::RunId;
use crate::procedure::runs::{self, NewRun};
use crate::procedure::{parse, passes as pass_rows};
use crate::{Clock, FakeClock, Timestamp, proxy};

fn text(extra: &str) -> String {
    format!(
        "export const meta = {{ name: \"a\", {extra} }};\n\
         export default async function (input) {{ return 1; }}\n"
    )
}

fn db(dir: &std::path::Path) -> FleetDb {
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
    let mut db = FleetDb::open(&dir.join(DB), clock).unwrap();
    let schemas = [BASE, SCHEMA, runs::SCHEMA, pass_rows::SCHEMA, proxy::SCHEMA];
    db.migrate(&schemas).unwrap();
    add(&mut db, "a", &text(""), &Actor::Operator, "", &Rules::default()).unwrap();
    db
}

fn queue(db: &mut FleetDb) -> RunId {
    let run = NewRun {
        procedure: "a".into(),
        version: 1,
        trigger: "manual".into(),
        actor: "operator".into(),
        input: serde_json::json!({}),
        seed: [1; 32],
        depth: 0,
        fork_of: None,
    };
    db.transaction(|tx| Ok(runs::insert(tx, &run).unwrap())).unwrap()
}

fn call(db: &FleetDb, agent: &str, at: i64, micros: i64) {
    db.db()
        .execute(
            "INSERT INTO model_calls (agent, step_id, started_at, model, request_hash, bytes,
               input_tokens, output_tokens, cache_read, cache_write, cost_micros)
             VALUES (?1, 1, ?2, 'm', 'h', 1, 1, 1, 0, 0, ?3)",
            rusqlite::params![agent, at, micros],
        )
        .unwrap();
}

#[test]
fn the_next_fire_is_the_earliest_entry_s_and_none_while_disabled() {
    let meta =
        parse(&text("trigger: { schedule: [{ cron: \"0 3 * * *\" }, { cron: \"30 1 * * *\" }] }"))
            .unwrap()
            .meta;
    // 2026-01-01T00:00:00Z.
    let now = Timestamp(1_767_225_600_000);
    assert_eq!(next_fire(&meta, true, now), Some(Timestamp(now.as_millis() + 90 * 60_000)));
    assert_eq!(next_fire(&meta, false, now), None);
    assert_eq!(next_fire(&parse(&text("")).unwrap().meta, true, now), None);

    let dir = tempfile::tempdir().unwrap();
    let mut db = db(dir.path());
    let t = text("trigger: { schedule: [{ cron: \"30 1 * * *\" }] }");
    save(&mut db, "a", &t, &Actor::Operator, "", &Rules::default()).unwrap();
    let ls = procedures(db.db(), now).unwrap();
    assert_eq!(ls[0].next_fire, Some(Timestamp(now.as_millis() + 90 * 60_000)));
}

#[test]
fn a_save_from_a_base_that_is_not_the_latest_adds_no_row() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = db(dir.path());
    let (op, r) = (Actor::Operator, Rules::default());
    let v2 = text("description: \"two\"");
    assert_eq!(save_on(&mut db, "a", 1, &v2, &op, "", &r).unwrap().version.head.version, 2);
    let e = save_on(&mut db, "a", 1, &text("description: \"x\""), &op, "", &r).unwrap_err();
    assert_eq!(e.code(), "conflict");
    assert_eq!(e.to_string(), "procedure a is at v2; the text was made from v1");
    assert_eq!(latest(db.db(), "a").unwrap().text, v2);
}

#[test]
fn a_run_s_passes_and_costs_and_a_procedure_s_day() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = db(dir.path());
    let (r1, r2) = (queue(&mut db), queue(&mut db));
    db.transaction(|tx| {
        pass_rows::start(tx, r1, 1, "f", 4).unwrap().unwrap();
        Ok(())
    })
    .unwrap();
    let p = passes(db.db(), r1.0).unwrap();
    assert_eq!((p.len(), p[0].vm.as_str(), p[0].end.as_deref()), (1, "f-r1-pass1", None));
    assert_eq!(passes(db.db(), r2.0).unwrap(), []);

    let day = 86_400_000;
    call(&db, "run-1/c1-1", day * 2, 300);
    call(&db, "run-1/c1-2", day * 2, 200);
    call(&db, "run-1/c2-1", 10, 50);
    call(&db, "run-10/c1-1", day * 2, 7);
    call(&db, "run-2/c1-1", day * 2, 1);
    let costs = run_costs(db.db(), 1).unwrap();
    let want = [("run-1/c1-1", 300), ("run-1/c1-2", 200), ("run-1/c2-1", 50)];
    assert_eq!(costs, want.map(|(k, v)| (k.to_owned(), v)).into_iter().collect());
    assert_eq!(cost_since(db.db(), "a", Timestamp(day)).unwrap(), 501);
}

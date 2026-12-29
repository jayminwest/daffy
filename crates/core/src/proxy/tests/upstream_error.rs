//! `model_calls.upstream_error` (daffy-0f5f95): the type of a stream
//! `error` event of a failed attempt, so a provider's outage reads back per
//! upstream (`fleetd/model-proxy.md`, "Calls table"), and the additive
//! migration that gives an existing `fleet.db` the column.

use super::*;
use crate::fleet::Schema;
use crate::proxy::meter::MAX_ERROR;

fn call(fx: &Fx, step_id: u64) -> Call {
    Call {
        path: "pm".into(),
        step_id,
        started_at: fx.clock.now(),
        model: "m4".into(),
        pinned: None,
        request_hash: Hash::of(b"x"),
        bytes: 1,
        run: None,
    }
}

#[test]
fn an_existing_db_gains_the_column_and_keeps_its_rows() {
    let dir = tempfile::tempdir().unwrap();
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
    let mut fleet = FleetDb::open(&dir.path().join("fleet.db"), clock).unwrap();
    // The proxy's schema as fleetd shipped it before this column.
    let before = Schema { feature: SCHEMA.feature, migrations: &SCHEMA.migrations[..2] };
    fleet.migrate(&[BASE, before]).unwrap();
    fleet
        .db()
        .execute(
            "INSERT INTO model_calls (agent, step_id, started_at, model, request_hash, bytes)
             VALUES ('pm', 1, 1, 'm4', 'h', 1)",
            [],
        )
        .unwrap();
    // A newer fleetd applies the migrations after it to the same file: the
    // old row stays and has no error.
    fleet.migrate(&[BASE, SCHEMA]).unwrap();
    let applied: i64 = fleet
        .db()
        .query_row("SELECT applied FROM fleet_schema WHERE feature = 'proxy'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(applied, 4);
    let error: Option<String> = fleet
        .db()
        .query_row("SELECT upstream_error FROM model_calls WHERE id = 1", [], |r| r.get(0))
        .unwrap();
    assert_eq!(error, None);
}

#[test]
fn a_failed_attempt_keeps_its_status_and_the_error_type_only() {
    let mut fx = fx();
    let first = call(&fx, 1);
    let good = calls::start(&mut fx.fleet, &first).unwrap();
    let second = call(&fx, 2);
    let failed = calls::start(&mut fx.fleet, &second).unwrap();
    let mut meter = Meter::default();
    meter.push(b"data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\"}}\n\ndata: {\"type\":\"message_delta\",\"usage\":{\"cost\":0.5}}\n\n");
    calls::finish(&mut fx.fleet, good, &End { duration_ms: 5, status: Some(200), meter }).unwrap();
    // A 200 whose stream carries an `error` event (O26): the attempt failed
    // upstream, and its type is kept, never its message.
    let mut meter = Meter::default();
    meter.push(b"data: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded; key sk-live-0123456789\"}}\n\n");
    calls::finish(&mut fx.fleet, failed, &End { duration_ms: 7, status: Some(200), meter })
        .unwrap();
    let row = |id: i64| -> (Option<i64>, Option<String>, Option<i64>) {
        let sql = "SELECT status, upstream_error, cost_micros FROM model_calls WHERE id = ?1";
        let db = fx.fleet.db();
        db.query_row(sql, [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap()
    };
    assert_eq!(row(good), (Some(200), None, Some(500_000)));
    assert_eq!(row(failed), (Some(200), Some("overloaded_error".into()), Some(0)));
    // Nothing of the event's message reached the row: no key can be read
    // back from it.
    let sql = "SELECT COUNT(*) FROM model_calls WHERE upstream_error LIKE '%sk-%' \
               OR upstream_error LIKE '%key%'";
    let leaked: i64 = fx.fleet.db().query_row(sql, [], |r| r.get(0)).unwrap();
    assert_eq!(leaked, 0);
}

#[test]
fn a_long_error_type_is_cut_and_an_empty_one_is_dropped() {
    let long = "x".repeat(MAX_ERROR + 20);
    let event = format!("data: {{\"type\":\"error\",\"error\":{{\"type\":\"{long}\"}}}}\n\n");
    let mut meter = Meter::default();
    meter.push(event.as_bytes());
    assert_eq!(meter.error.as_deref().map(str::len), Some(MAX_ERROR));
    let mut none = Meter::default();
    none.push(b"data: {\"type\":\"error\",\"error\":{\"message\":\"busy\"}}\n\n");
    assert_eq!(none.error, None);
}

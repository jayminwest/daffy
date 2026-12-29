//! A call in flight counts against the budgets (daffy-088544): of calls
//! that [`admit`] checks at once, only as many as have room go upstream.

use std::sync::Barrier;

use super::attribution::child;
use super::*;

/// A subsession's definition: no limits of its own, so pm's apply.
const SUB: &str = "name = \"lead\"\nidentity = \"x\"\nmodel = \"m4\"\nmax_tokens = 1000\n\
                   provider.upstream = \"anthropic\"\n";

fn call(fx: &Fx, path: &str, step: Seq, bytes: &[u8]) -> Call {
    Call {
        path: path.into(),
        step_id: step.get(),
        started_at: fx.clock.now(),
        model: "m4".into(),
        pinned: None,
        request_hash: Hash::of(bytes),
        bytes: bytes.len() as u64,
        run: None,
    }
}

fn rows(fx: &Fx) -> i64 {
    fx.fleet.db().query_row("SELECT COUNT(*) FROM model_calls", [], |r| r.get(0)).unwrap()
}

#[test]
fn of_two_calls_at_once_with_room_for_one_only_one_goes_upstream() {
    let mut fx = fx();
    let pm = AgentName::parse("pm").unwrap();
    definitions::add(&mut fx.fleet, &pm, DEF, "operator", "").unwrap();
    // pm's limits.daily_cost is $5: $0.05 of room lets one call go, and
    // the next sees it in flight at calls::IN_FLIGHT ($0.10).
    fx.spend("pm", 4.95);
    let bytes = body("m4", 1000);
    let mut subs = Vec::new();
    for path in ["pm/sub-1", "pm/sub-2"] {
        let (mut replica, step, dir) = child(&fx, path, SUB, &bytes);
        let now = fx.clock.now();
        // Alone, each passes.
        let c = super::of(path, step, &bytes);
        check(fx.fleet.db(), replica.store().db(), &c, None, &bytes, now).unwrap();
        subs.push((replica, call(&fx, path, step, &bytes), dir));
    }
    // Both at once, each on its own connection as fleetd's writer and a
    // second process would be: the write transactions take turns.
    let (db, clock, bytes) = (fx.fleet.path().to_owned(), fx.clock.clone(), &bytes);
    let gate = Barrier::new(2);
    let got: Vec<Result<i64, Stop>> = std::thread::scope(|s| {
        let runs: Vec<_> = subs
            .iter_mut()
            .map(|(replica, call, _)| {
                let (db, clock, gate) = (&db, clock.clone(), &gate);
                s.spawn(move || {
                    let mut fleet = FleetDb::open(db, clock).unwrap();
                    gate.wait();
                    admit(&mut fleet, replica.store().db(), call, None, bytes).unwrap()
                })
            })
            .collect();
        runs.into_iter().map(|r| r.join().unwrap()).collect()
    });
    let ids: Vec<i64> = got.iter().filter_map(|r| r.as_ref().ok().copied()).collect();
    assert_eq!(ids.len(), 1, "exactly one call goes upstream: {got:?}");
    let r = match got.into_iter().find_map(Result::err) {
        Some(Stop::Refused(r)) => r,
        other => panic!("not refused: {other:?}"),
    };
    assert_eq!(r.code, Code::Budget);
    assert!(r.message.contains("agent pm, an ancestor of pm/sub-"), "{r:?}");
    assert!(r.message.contains("spent $5.05"), "the call in flight counts: {r:?}");
    assert_eq!(rows(&fx), 2, "a refused admit writes no row; fleetd records it");
    // Once the call in flight finishes at its real cost, the other fits.
    let mut meter = Meter::default();
    meter.push(b"data: {\"type\":\"message_delta\",\"usage\":{\"cost\":0.01}}\n\n");
    let end = End { duration_ms: 5, status: Some(200), meter };
    calls::finish(&mut fx.fleet, ids[0], &end).unwrap();
    assert_eq!(calls::spent(fx.fleet.db(), Some("pm"), fx.clock.now()).unwrap(), 4_960_000);
    let sql = "SELECT agent FROM model_calls WHERE id = ?1";
    let first: String = fx.fleet.db().query_row(sql, [ids[0]], |r| r.get(0)).unwrap();
    let (replica, call, _) = subs.iter_mut().find(|(_, c, _)| c.path != first).unwrap();
    admit(&mut fx.fleet, replica.store().db(), call, None, bytes).unwrap().unwrap();
}

#[test]
fn a_call_in_flight_counts_until_it_finishes_or_a_restart_closes_it() {
    let mut fx = fx();
    let bytes = body("m4", 1000);
    let now = fx.clock.now();
    let c = call(&fx, "pm", Seq(1), &bytes);
    let open = calls::start(&mut fx.fleet, &c).unwrap();
    let spent = |fx: &Fx| calls::spent(fx.fleet.db(), Some("pm"), now).unwrap();
    assert_eq!(spent(&fx), calls::IN_FLIGHT.0);
    let room = calls::room_at(fx.fleet.db(), Some("pm"), calls::IN_FLIGHT.0, now).unwrap();
    assert_eq!(room, Timestamp(now.as_millis() + DAY_MS), "in flight, it holds the room");
    calls::recover(&mut fx.fleet).unwrap();
    assert_eq!(spent(&fx), 0, "a cut call counts no cost");
    let done = calls::start(&mut fx.fleet, &c).unwrap();
    let end = End { duration_ms: 1, status: None, meter: Meter::default() };
    calls::finish(&mut fx.fleet, done, &end).unwrap();
    assert_ne!(open, done);
    assert_eq!(spent(&fx), 0, "a broken stream with no usage counts 0");
}

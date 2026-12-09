//! Test fixtures of the primitive pages' reads: `fleet.db` with the
//! tables they read, and `model_calls` rows.

use std::sync::Arc;

use rusqlite::params;

use crate::fleet::{BASE, DB, FleetDb, definitions, gateway, supervision};
use crate::{Clock, FakeClock, proxy};

/// `fleet.db` in `dir` with every schema the reads use.
pub(crate) fn fleet_db(dir: &std::path::Path) -> FleetDb {
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
    let mut db = FleetDb::open(&dir.join(DB), clock).unwrap();
    db.migrate(&[BASE, definitions::SCHEMA, supervision::SCHEMA, proxy::SCHEMA, gateway::SCHEMA])
        .unwrap();
    db
}

/// A finished `model_calls` row of `agent` at `at` (ms) for `step`.
pub(crate) fn call(db: &FleetDb, agent: &str, at: i64, step: i64, upstream: &str, cost: i64) {
    db.db()
        .execute(
            "INSERT INTO model_calls (agent, step_id, started_at, duration_ms, model, request_hash,
               bytes, status, upstream, input_tokens, output_tokens, cache_read, cache_write,
               cost_micros)
             VALUES (?1, ?2, ?3, 900, 'm', 'h', 10, 200, ?4, 100, 10, 300, 0, ?5)",
            params![agent, step, at, upstream, cost],
        )
        .unwrap();
}

/// `fx`'s store with the `steps` projection a replica has.
pub(crate) fn replica_fx() -> crate::context::tests::Fx {
    let mut fx = crate::context::tests::Fx::new();
    fx.store.add_projection(Box::new(crate::step::StepsTable));
    fx
}

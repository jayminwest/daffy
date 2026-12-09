//! The pusher: every `alert` row, in seq order, to the `notify`
//! integration, once. A row coalesced by `supervision.alert_quiet` is
//! passed without a push. A failed push stays first in line and is tried
//! again with backoff, 1 s to 60 s (`fleetd/supervision.md`, "Failures");
//! one notify refuses for good (a 4xx but 408 and 429) is `rejected` and
//! passed, so it cannot hold up the rows after it.
//! Each outcome is the row's delivery (`alerts::Delivery`), which `daffy
//! fleet alerts` shows: fleetd has no other place to report it.
//!
//! A push that arrived is recorded ([`record`]) before the pusher looks
//! for the next row: a failed write is tried again, never the push, so a
//! `fleet.db` that refuses writes delays the cursor, not the operator's
//! phone. Only a crash between the push and its record pushes it twice.

use std::time::Duration;

use daffy_core::fleet::supervision::alerts::{self, Due};

use super::Sup;
use crate::blocking;
use crate::fleet::error_body;

/// How often the pusher looks for a new row.
const TICK: Duration = Duration::from_millis(500);
const BACKOFF_MIN: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(60);

pub(super) async fn run(s: Sup) {
    let mut backoff = BACKOFF_MIN;
    loop {
        let (f, quiet) = (s.fleet.clone(), s.fleet.settings().alert_quiet);
        let due = blocking(move || {
            let db = f.reader().map_err(|e| error_body(&e))?;
            alerts::next(db.db(), quiet).map_err(|e| error_body(&e))
        })
        .await;
        let Ok(Some(due)) = due else {
            tokio::time::sleep(TICK).await;
            continue;
        };
        if due.push
            && let Err(error) = s.notify.push(&due.title(), &due.body()).await
        {
            if error.permanent {
                reject(&s, due, error.text).await;
                continue;
            }
            let error = error.text;
            // The row stays first in line; its delivery says why. A failed
            // write of that leaves the last delivery: the next try records.
            let f = s.fleet.clone();
            let _ = blocking(move || {
                f.write(|db| alerts::failed(db, &due, &error)).map_err(|e| error_body(&e))
            })
            .await;
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(BACKOFF_MAX);
            continue;
        }
        backoff = BACKOFF_MIN;
        record(&s, due).await;
    }
}

/// Records `due` as rejected ([`alerts::rejected`]), as [`record`] does a push.
async fn reject(s: &Sup, due: Due, error: String) {
    let mut backoff = BACKOFF_MIN;
    loop {
        let (f, d, e) = (s.fleet.clone(), due.clone(), error.clone());
        let done = blocking(move || {
            f.write(|db| alerts::rejected(db, &d, &e)).map_err(|e| error_body(&e))
        })
        .await;
        if done.is_ok() {
            return;
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(BACKOFF_MAX);
    }
}

/// Records `due` as handled ([`alerts::done`]), trying again with backoff
/// until the write succeeds: until then the cursor is before `due`, and
/// the next look would push it again.
async fn record(s: &Sup, due: Due) {
    let mut backoff = BACKOFF_MIN;
    loop {
        let (f, d) = (s.fleet.clone(), due.clone());
        let done =
            blocking(move || f.write(|db| alerts::done(db, &d)).map_err(|e| error_body(&e))).await;
        if done.is_ok() {
            return;
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(BACKOFF_MAX);
    }
}

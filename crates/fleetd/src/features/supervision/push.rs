//! The pusher: every `alert` row, in seq order, to the `notify`
//! integration, once. A row coalesced by `supervision.alert_quiet` is
//! passed without a push. A failed push stays first in line and is tried
//! again with backoff, 1 s to 60 s (`fleetd/supervision.md`, "Failures");
//! one notify refuses for good (a 4xx other than 408 and 429) is one
//! journal line, then `rejected` and passed, so it cannot hold up the rows
//! after it (daffy-b1f115).
//! Each outcome is the row's delivery (`alerts::Delivery`), which `daffy
//! fleet alerts` shows: fleetd has no other place to report it.
//!
//! A push that arrived is recorded ([`record`]) before the pusher looks
//! for the next row: a failed write is tried again, never the push, so a
//! `fleet.db` that refuses writes delays the cursor, not the operator's
//! phone. Only a crash between the push and its record pushes it twice.
//!
//! - A row the operator acked is never pushed, and one stale row or a
//!   backlog of them is one summary push: the operator's phone does not
//!   burst after a fleetd that was not pushing (daffy-fd3dbb).
//! - A read or a record that keeps failing is a journal line on every try
//!   and one `alert_push_stalled` alert after [`STALL_AFTER`] in a row, with
//!   backoff up to [`BACKOFF_MAX`]: a stuck pusher says so instead of
//!   looping silently (daffy-21a89e).
//! - An empty `notify_url` disables notify ([`crate::notify::Notify::push`]):
//!   no request is made, no failure is recorded, and the rows are handled
//!   and the cursor moves on as usual.

use std::io::Write as _;
use std::time::Duration;

use daffy_core::control::ErrorBody;
use daffy_core::fleet::supervision::alerts::{self, Batch};

use super::Sup;
use crate::blocking;
use crate::fleet::error_body;

/// How often the pusher looks for a new row.
const TICK: Duration = Duration::from_millis(500);
const BACKOFF_MIN: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(60);
/// Consecutive failures of a read or a record that raise one alert: a
/// pusher that cannot make progress must not stall silently (daffy-21a89e).
const STALL_AFTER: u32 = 3;
/// The code of that alert.
const STALLED: &str = "alert_push_stalled";

pub(super) async fn run(s: Sup) {
    let mut push_backoff = BACKOFF_MIN;
    let mut read_backoff = BACKOFF_MIN;
    let mut failures = 0;
    loop {
        let (f, quiet, now) =
            (s.fleet.clone(), s.fleet.settings().alert_quiet, s.fleet.clock().now());
        let read = blocking(move || {
            let db = f.reader().map_err(|e| error_body(&e))?;
            alerts::batch(db.db(), quiet, now).map_err(|e| error_body(&e))
        })
        .await;
        let batch = match read {
            Ok(None) => {
                failures = 0;
                read_backoff = BACKOFF_MIN;
                tokio::time::sleep(TICK).await;
                continue;
            }
            Ok(Some(batch)) => {
                failures = 0;
                read_backoff = BACKOFF_MIN;
                batch
            }
            Err(e) => {
                failures += 1;
                journal(&format!(
                    "cannot read the next alert row ({failures} in a row): {} {}",
                    e.code, e.error
                ));
                if failures % STALL_AFTER == 0 {
                    stalled(&s, "read the alert rows", &e).await;
                }
                tokio::time::sleep(read_backoff).await;
                read_backoff = (read_backoff * 2).min(BACKOFF_MAX);
                continue;
            }
        };
        if let Some(push) = &batch.push {
            match s.notify.push(&push.title(), &push.body()).await {
                Ok(()) => {}
                Err(error) if error.permanent => {
                    // A refusal no retry can fix is never silent: the
                    // journal line names it before the delivery does.
                    journal(&format!("notify refused a push for good: {}", error.text));
                    reject(&s, &batch, error.text).await;
                    continue;
                }
                Err(error) => {
                    // The rows stay first in line; the first one's delivery
                    // says why. A failed write of that leaves the last
                    // delivery: the next try records.
                    let error = error.text;
                    let (f, b) = (s.fleet.clone(), batch.clone());
                    let _ = blocking(move || {
                        f.write(|db| match b.first() {
                            Some(due) => alerts::failed(db, due, &error),
                            None => Ok(()),
                        })
                        .map_err(|e| error_body(&e))
                    })
                    .await;
                    tokio::time::sleep(push_backoff).await;
                    push_backoff = (push_backoff * 2).min(BACKOFF_MAX);
                    continue;
                }
            }
        }
        push_backoff = BACKOFF_MIN;
        record(&s, &batch).await;
    }
}

/// One line on fleetd's stderr, which its unit writes to the journal: the
/// pusher's failures are never silent (daffy-21a89e).
fn journal(line: &str) {
    let _ = std::io::stderr().write_all(format!("alert_pusher: {line}\n").as_bytes());
}

/// Raises one alert about the pusher: it cannot `what`, and retries with
/// backoff, so the rows wait (daffy-21a89e). At most one row per
/// `alert_quiet`, as fleetd's other repeated alerts.
async fn stalled(s: &Sup, what: &str, e: &ErrorBody) {
    let text = format!(
        "the alert pusher cannot {what}: {} ({}). It retries with backoff, so alerts wait \
         until it can. Read the fleetd journal.",
        e.error, e.code
    );
    let quiet = s.fleet.settings().alert_quiet;
    super::raise_every(&s.fleet, None, STALLED, text, quiet).await;
}

/// Records `batch` as rejected ([`alerts::rejected_batch`]), as [`record`]
/// does a push: each failure is a journal line and [`STALL_AFTER`] in a row
/// raise one alert.
async fn reject(s: &Sup, batch: &Batch, error: String) {
    let mut backoff = BACKOFF_MIN;
    let mut failures = 0;
    loop {
        let (f, b, e) = (s.fleet.clone(), batch.clone(), error.clone());
        let done = blocking(move || {
            f.write(|db| alerts::rejected_batch(db, &b, &e)).map_err(|e| error_body(&e))
        })
        .await;
        match done {
            Ok(()) => return,
            Err(e) => {
                failures += 1;
                journal(&format!(
                    "cannot record a rejection ({failures} in a row): {} {}",
                    e.code, e.error
                ));
                if failures % STALL_AFTER == 0 {
                    stalled(s, "record a refusal", &e).await;
                }
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(BACKOFF_MAX);
            }
        }
    }
}

/// Records `batch` as handled ([`alerts::done_batch`]), trying again with
/// backoff until the write succeeds: until then the cursor is before it,
/// and the next look would push it again. Each failure is a journal line,
/// and [`STALL_AFTER`] in a row raise one alert (daffy-21a89e).
async fn record(s: &Sup, batch: &Batch) {
    let mut backoff = BACKOFF_MIN;
    let mut failures = 0;
    loop {
        let (f, b) = (s.fleet.clone(), batch.clone());
        let done =
            blocking(move || f.write(|db| alerts::done_batch(db, &b)).map_err(|e| error_body(&e)))
                .await;
        match done {
            Ok(()) => return,
            Err(e) => {
                failures += 1;
                journal(&format!(
                    "cannot record a delivery ({failures} in a row): {} {}",
                    e.code, e.error
                ));
                if failures % STALL_AFTER == 0 {
                    stalled(s, "record a delivery", &e).await;
                }
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(BACKOFF_MAX);
            }
        }
    }
}

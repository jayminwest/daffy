//! The fleet events follower: each `fleet_events` row once, in seq order
//! (`procs::follow`): the `trigger.fleet` runs it starts, the notices of
//! a run's end and its operator push (a `proc_push` row, which the alert
//! pusher sends: `features::supervision`), in the transaction that moves
//! the cursor. A crash loses none of them and repeats none.

use std::time::Duration;

use daffy_core::fleet::procedures::follow::{Follow, Followed, follow};

use crate::fleet::error_body;
use crate::{Fleet, blocking};

/// How often the follower looks for new rows.
const TICK: Duration = Duration::from_millis(500);

/// The task: until the stop.
pub(super) async fn run(fleet: Fleet) {
    let s = fleet.settings();
    let f = Follow::new(s.proc.enable, s.proc.max_depth, s.alert_quiet, &s.dashboard_url);
    loop {
        let (db, f2) = (fleet.clone(), f.clone());
        let done = blocking(move || {
            db.write(|db| Ok(follow(db, &f2, &mut crate::features::proc_runner::seed)))
                .map_err(|e| error_body(&e))
        })
        .await;
        let more = match done {
            Ok(Ok(done)) => {
                let more = done.rows >= usize::try_from(f.limit).unwrap_or(usize::MAX);
                after(&fleet, &done);
                more
            }
            // Left for the next tick: the cursor did not move.
            Ok(Err(_)) | Err(_) => false,
        };
        if more {
            continue;
        }
        tokio::select! {
            () = tokio::time::sleep(TICK) => {}
            () = fleet.stopping() => return,
        }
    }
}

/// Wakes the dispatch and the agents' polls.
fn after(fleet: &Fleet, done: &Followed) {
    if !done.runs.is_empty() {
        super::queued(fleet);
    }
    if done.inbound {
        crate::features::inbound::wake(fleet);
    }
}

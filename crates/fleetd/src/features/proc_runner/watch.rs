//! The dispatch and the watch of passes (`fleetd/procedures.md`, "Run
//! lifecycle", "Lost passes"): one task, each second and whenever a run is
//! queued or a pass ends.
//!
//! - Lost: a pass the sweep found unlisted, one whose runner never asked
//!   within `bootTimeout` (`vm_failed`), and one with no heartbeat for
//!   `lostAfter`, counted from this fleetd's start so a restart loses none.
//!   Each ends; then the run is queued again, in a new epoch, or failed
//!   (`runner::settle`).
//! - Kill switch: while it is on, every run not ended is cancelled
//!   `kill_switch` (within a tick of its setting).
//! - Timeouts: a run past its `limits.timeout` fails `timeout`.
//! - Dispatch: each startable run gets a pass and its VM ([`ProcVms::create`])
//!   within `maxVms`, oldest first; then it is `starting`.
//!
//! [`ProcVms::create`]: crate::features::procedure_vms::ProcVms::create

use std::time::Duration;

use daffy_core::Timestamp;
use daffy_core::fleet::procedures::{self as procs, runner};
use daffy_core::procedure::passes::{self, End};

use super::{Runs, Wake};
use crate::blocking;
use crate::fleet::error_body;

/// How often the watch looks when nothing wakes it.
const TICK: Duration = Duration::from_secs(1);

/// The task: until the stop.
pub(super) async fn watch(runs: Runs) {
    let started = runs.fleet.clock().now();
    let wake = runs.fleet.shared(Wake::default);
    loop {
        runs.killed().await;
        runs.lost(started).await;
        runs.dispatch().await;
        tokio::select! {
            () = tokio::time::sleep(TICK) => {}
            () = wake.0.notified() => {}
            () = runs.fleet.stopping() => return,
        }
    }
}

fn ms(d: Duration) -> i64 {
    i64::try_from(d.as_millis()).unwrap_or(i64::MAX)
}

impl Runs {
    /// With the kill switch on, cancels every run not ended and removes its VM.
    async fn killed(&self) {
        if let Ok(freed) = self.write(procs::kill::cancel_all).await {
            self.free(freed).await;
        }
    }

    /// Ends each lost pass and each timed-out run, and removes their VMs.
    /// A failure is left for the next tick.
    async fn lost(&self, started: Timestamp) {
        let s = &self.fleet.settings().proc;
        let mut lost: Vec<(daffy_core::procedure::journal::RunId, u32, End, String)> = self
            .vms
            .unlisted()
            .into_iter()
            .map(|(run, pass)| (run, pass, End::Lost, "exe.dev's ls no longer lists its VM".into()))
            .collect();
        let boot = format!(
            "its runner did not ask within daffy.fleet.proc.bootTimeout ({}s)",
            s.boot_timeout.as_secs()
        );
        for p in self.vms.overdue().await.unwrap_or_default() {
            lost.push((p.run, p.pass, End::VmFailed, boot.clone()));
        }
        let now = self.fleet.clock().now();
        if now.as_millis() - started.as_millis() >= ms(s.lost_after) {
            let before = Timestamp(now.as_millis() - ms(s.lost_after));
            let fleet = self.fleet.clone();
            let silent = blocking(move || {
                let db = fleet.reader().map_err(|e| error_body(&e))?;
                passes::silent(db.db(), before).map_err(|e| error_body(&e))
            })
            .await
            .unwrap_or_default();
            let why = format!("no heartbeat for {}s", s.lost_after.as_secs());
            lost.extend(silent.into_iter().map(|p| (p.run, p.pass, End::Lost, why.clone())));
        }
        for (run, pass, how, why) in lost {
            if let Ok(freed) = self.write(move |db| runner::lose(db, run, pass, how, &why)).await {
                self.free(freed).await;
            }
        }
        if let Ok(freed) = self.write(runner::time_out).await {
            self.free(freed).await;
        }
    }

    /// Starts a pass for each startable run, oldest first, until `maxVms`.
    async fn dispatch(&self) {
        let fleet = self.fleet.clone();
        let todo = blocking(move || {
            let db = fleet.reader().map_err(|e| error_body(&e))?;
            procs::startable(db.db()).map_err(|e| super::body(&e))
        })
        .await
        .unwrap_or_default();
        for (run, epoch) in todo {
            match self.vms.create(run, epoch).await {
                Ok(pass) => {
                    let pass = pass.pass;
                    let _ = self.write(move |db| procs::starting(db, run, pass)).await;
                }
                // The pass ended `vm_failed`: the run waits for its next
                // pass, or fails at `max_passes`.
                Err(e) if e.code == "vm_failed" => {
                    let why = e.error;
                    if let Ok(freed) = self.write(move |db| runner::settle(db, run, &why)).await {
                        self.free(freed).await;
                    }
                }
                // `no_slot` at `maxVms`, or a failure that is not this run's.
                Err(_) => return,
            }
        }
    }
}

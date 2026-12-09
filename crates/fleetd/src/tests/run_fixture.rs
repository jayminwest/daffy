//! A procedure run for the model proxy's and the gateway's tests: run 1
//! of `nightly` with live pass 1 on VM [`VM`] (fleet VM `f`), its journal,
//! and requests from its VM.

use daffy_core::fleet::procedures::{self as procs, Rules};
use daffy_core::fleet::{Actor, SOURCE_VM};
use daffy_core::procedure::journal::{Call, RunId};
use daffy_core::procedure::passes;
use daffy_core::procedure::runs::{self, NewRun};
use serde_json::json;

use crate::Fleet;

/// `daffy.fleetVm` of these tests.
pub(crate) const FLEET_VM: &str = "f";
/// Pass 1 of run 1.
pub(crate) const VM: &str = "f-r1-pass1";
pub(crate) const RUN: RunId = RunId(1);

/// Procedure `nightly` and its run 1, `running` with live pass 1.
pub(crate) fn run(fleet: &Fleet) {
    run_with(fleet, "");
}

/// As [`run`], with `extra` in the procedure's meta (`limits: {...}`).
pub(crate) fn run_with(fleet: &Fleet, extra: &str) {
    let text = format!(
        "export const meta = {{ name: \"nightly\", {extra} }};\n\
         export default async function (input) {{ return 1; }}\n"
    );
    fleet
        .write(|db| {
            procs::add(db, "nightly", &text, &Actor::Operator, "", &Rules::default()).unwrap();
            let new = NewRun {
                procedure: "nightly".into(),
                version: 1,
                trigger: "manual".into(),
                actor: "operator".into(),
                input: json!({}),
                seed: [0; 32],
                depth: 0,
                fork_of: None,
            };
            db.transaction(|tx| {
                runs::insert(tx, &new).map_err(|e| daffy_core::fleet::FleetError::Storage {
                    detail: e.to_string(),
                })?;
                passes::start(tx, RUN, 1, FLEET_VM, 9)?.ok();
                Ok(())
            })?;
            db.db().execute("UPDATE runs SET status = 'running'", [])?;
            Ok(())
        })
        .unwrap();
}

/// Reports `call` as pass 1 of run 1: an entry `Started`.
pub(crate) fn report(fleet: &Fleet, call: &Call) {
    fleet
        .write(|db| {
            db.transaction(|tx| {
                runs::report(tx, RUN, 1, 1, call, 100).unwrap();
                Ok(())
            })
        })
        .unwrap();
}

/// Sets run 1's status.
pub(crate) fn status(fleet: &Fleet, status: &str) {
    fleet.write(|db| Ok(db.db().execute("UPDATE runs SET status = ?1", [status])?)).unwrap();
}

/// `req` as sent from the run's VM with `x-daffy-agent: path`.
pub(crate) fn from_run(
    req: reqwest::RequestBuilder,
    vm: &str,
    path: &str,
) -> reqwest::RequestBuilder {
    req.header(SOURCE_VM, vm).header("x-daffy-agent", path)
}

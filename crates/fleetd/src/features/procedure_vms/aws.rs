//! `--vm-driver aws`: ephemeral pass VMs through `Driver::Aws`
//! (`fleetd/self-hosted.md`, "Ephemeral pass `user_data` schema (v1)").
//! Each launch invites a single-use pass machine (`machines::invite_machine`
//! with `DEFAULT_PASS_JOIN_TTL`), builds the v1 `user_data` (its only
//! secret is the `join_token`, which is cleared after the call and never
//! logged), and launches through the driver. Terminating a pass revokes the
//! machine and terminates the instance.

use base64::Engine as _;
use daffy_core::fleet::FleetError;
use daffy_core::fleet::machines::{self, DEFAULT_PASS_JOIN_TTL, EnrollError, MachineKind};
use daffy_core::fleet::vm_driver::{
    PassSpec, PassUserData, PassVm, ROLE_PASS, TAG_PASS, TAG_RUN, USER_DATA_SCHEMA,
};
use daffy_core::procedure::journal::RunId;
use daffy_core::procedure::passes::Pass;
use daffy_core::procedure::vms;
use ring::rand::{SecureRandom as _, SystemRandom};

use super::ProcVms;
use crate::blocking;
use crate::fleet::error_body;
use crate::vm_driver::VmDriver as _;

/// Launches the pass VM of `pass` through `proc`'s AWS driver at logical
/// `size`. The join token is never logged or returned in an error.
///
/// # Errors
///
/// The join token cannot be made, the machine cannot be invited, or the
/// driver's `launch_pass` failed. The text never holds the join token.
pub(super) async fn launch(proc: &ProcVms, pass: &Pass, size: &str) -> Result<(), String> {
    let token = join_token()?;
    let now = proc.fleet.clock().now().as_millis().div_euclid(1000);
    let expires = now.saturating_add(DEFAULT_PASS_JOIN_TTL);
    let (fleet, machine, invite_token) = (proc.fleet.clone(), pass.vm.clone(), token.clone());
    blocking(move || {
        fleet
            .write(|db| {
                let invited = machines::invite_machine(
                    db,
                    &machine,
                    MachineKind::Pass,
                    &invite_token,
                    expires,
                    now,
                );
                invited.map_err(|e| match e {
                    EnrollError::Db(e) => e,
                    other => FleetError::Storage { detail: other.to_string() },
                })
            })
            .map_err(|e| error_body(&e))
    })
    .await
    .map_err(|e| e.error)?;
    let settings = &proc.fleet.settings().vm_driver.aws;
    let mut user_data = PassUserData {
        schema: USER_DATA_SCHEMA,
        fleet: settings.fleet_tag.clone(),
        machine: pass.vm.clone(),
        role: ROLE_PASS.to_owned(),
        run_id: pass.run.0,
        pass: pass.pass,
        fleetd_url: settings.fleetd_url.clone(),
        join_token: token,
        join_expires_at: expires,
        release_tag: format!("build-{}", proc.settings().build),
    };
    let spec = PassSpec {
        machine: pass.vm.clone(),
        run_id: pass.run.0,
        pass: pass.pass,
        size: Some(size.to_owned()),
    };
    let answer = proc.driver.launch_pass(&spec, &user_data).await;
    user_data.clear_join_token();
    let vm = proc.driver_call(answer).await?;
    if vm.instance_id.trim().is_empty() {
        return Err("AWS launched a pass VM with no instance id".to_owned());
    }
    Ok(())
}

/// Terminates `machine`'s pass VM through `proc`'s AWS driver, if it is
/// listed. A pass with no VM is already gone.
///
/// # Errors
///
/// `list_passes` or `terminate_pass` failed (an outage counts as one).
pub(super) async fn terminate(proc: &ProcVms, machine: &str) -> Result<(), String> {
    let passes = proc.driver_call(proc.driver.list_passes().await).await?;
    let fleet_vm = &proc.settings().fleet_vm;
    let run_pass = vms::parse_name(fleet_vm, machine).map(|(run, pass)| (run.0, pass));
    let Some(found) = passes.into_iter().find(|vm| matches_pass(vm, machine, run_pass)) else {
        return Ok(());
    };
    let answer = proc.driver.terminate_pass(&found.instance_id).await;
    proc.driver_call(answer).await
}

/// The fleet's pass VMs as the sweep reads them (`ls --json`'s
/// [`vms::Listed`]): each pass is tagged [`vms::TAG`].
///
/// # Errors
///
/// `list_passes` failed (an outage counts as one).
pub(super) async fn list(proc: &ProcVms) -> Result<Vec<vms::Listed>, String> {
    let passes = proc.driver_call(proc.driver.list_passes().await).await?;
    let fleet_vm = &proc.settings().fleet_vm;
    Ok(passes
        .into_iter()
        .map(|vm| {
            let name = listed_name(fleet_vm, &vm);
            vms::Listed { name, tags: vec![vms::TAG.to_owned()] }
        })
        .collect())
}

fn run_pass_tags(tags: &[(String, String)]) -> Option<(u64, u32)> {
    let value = |key| tags.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str());
    let run = value(TAG_RUN)?.parse::<u64>().ok()?;
    let pass = value(TAG_PASS)?.parse::<u32>().ok()?;
    Some((run, pass))
}

fn matches_pass(vm: &PassVm, machine: &str, run_pass: Option<(u64, u32)>) -> bool {
    vm.machine == machine || (run_pass.is_some() && run_pass_tags(&vm.tags) == run_pass)
}

fn listed_name(fleet_vm: &str, vm: &PassVm) -> String {
    match run_pass_tags(&vm.tags) {
        Some((run, pass)) => vms::vm_name(fleet_vm, RunId(run), pass),
        None => vm.machine.clone(),
    }
}

/// A fresh single-use join token: 32 random bytes, base64url without
/// padding (`fleetd/self-hosted.md`, "One-time enrollment").
fn join_token() -> Result<String, String> {
    let mut bytes = [0_u8; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "cannot make a pass join token: the random source failed".to_owned())?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
}

//! `RunInstances` launch guards of `Driver::Aws` (`fleetd/self-hosted.md`,
//! "AWS driver contract (`Driver::Aws`)"): the pass `user_data` must describe
//! the pass the spec names, and a stable `ClientToken` makes a retried
//! launch idempotent.

use daffy_core::fleet::machines::sha256_hex;
use daffy_core::fleet::vm_driver::{PassSpec, PassUserData};

use super::DriverError;

/// Checks that `data` describes the same pass as `spec` in `fleet`: fleet,
/// machine, run id and pass number must all agree.
///
/// # Errors
///
/// [`DriverError::Config`] naming the first field that differs.
pub(super) fn validate_launch(
    fleet: &str,
    spec: &PassSpec,
    data: &PassUserData,
) -> Result<(), DriverError> {
    let checks = [
        ("fleet", data.fleet == fleet),
        ("machine", data.machine == spec.machine),
        ("run_id", data.run_id == spec.run_id),
        ("pass", data.pass == spec.pass),
    ];
    for (field, ok) in checks {
        if !ok {
            let message = format!("pass user_data {field} does not match the launch spec");
            return Err(DriverError::Config(message));
        }
    }
    Ok(())
}

/// The `ClientToken` of `RunInstances` for `machine`: `daffy-`, the machine
/// sanitized to `[A-Za-z0-9-]` and cut to 44 characters, and 12 hex digits
/// of its SHA-256. Always at most 64 ASCII characters.
#[must_use]
pub(super) fn client_token(machine: &str) -> String {
    let safe: String = machine
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' })
        .take(44)
        .collect();
    let digest = sha256_hex(machine.as_bytes());
    format!("daffy-{safe}-{}", &digest[..12])
}

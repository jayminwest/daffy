//! `RunInstances` launch guards of `Driver::Aws` (`fleetd/self-hosted.md`,
//! "AWS driver contract (`Driver::Aws`)"): the pass `user_data` must describe
//! the pass the spec names, and a stable `ClientToken` makes a retried
//! launch idempotent.

use base64::Engine as _;
use daffy_core::fleet::machines::sha256_hex;
use daffy_core::fleet::vm_driver::{PassSpec, PassUserData, TAG_NAME, pass_tags};

use super::DriverError;
use super::aws::{AwsConfig, EC2_VERSION};

/// Builds the EC2 `RunInstances` Query API form parameters for a pass VM.
///
/// # Errors
///
/// [`DriverError::Config`] when `data` disagrees with `spec` or fails
/// validation.
pub(super) fn run_instances_params(
    config: &AwsConfig,
    instance_type: &str,
    spec: &PassSpec,
    user_data: &PassUserData,
) -> Result<Vec<(String, String)>, DriverError> {
    validate_launch(&config.fleet, spec, user_data)?;
    let json = user_data
        .to_json()
        .map_err(|e| DriverError::Config(format!("invalid pass user_data: {e}")))?;
    let encoded = base64::engine::general_purpose::STANDARD.encode(json.as_bytes());
    let mut params = vec![
        ("Action".to_owned(), "RunInstances".to_owned()),
        ("Version".to_owned(), EC2_VERSION.to_owned()),
        ("ClientToken".to_owned(), client_token(&spec.machine)),
        ("ImageId".to_owned(), config.pass_ami.clone()),
        ("InstanceType".to_owned(), instance_type.to_owned()),
        ("MinCount".to_owned(), "1".to_owned()),
        ("MaxCount".to_owned(), "1".to_owned()),
        ("SubnetId".to_owned(), config.pass_subnet.clone()),
        ("SecurityGroupId.1".to_owned(), config.pass_security_group.clone()),
        ("MetadataOptions.HttpEndpoint".to_owned(), "enabled".to_owned()),
        ("MetadataOptions.HttpTokens".to_owned(), "required".to_owned()),
        ("MetadataOptions.HttpPutResponseHopLimit".to_owned(), "1".to_owned()),
        ("UserData".to_owned(), encoded),
        ("TagSpecification.1.ResourceType".to_owned(), "instance".to_owned()),
    ];
    let mut tags = pass_tags(&config.fleet, spec.run_id, spec.pass);
    if let Some((_, name)) = tags.iter_mut().find(|(key, _)| key == TAG_NAME) {
        spec.machine.clone_into(name);
    }
    for (idx, (key, value)) in tags.into_iter().enumerate() {
        let n = idx + 1;
        params.push((format!("TagSpecification.1.Tag.{n}.Key"), key));
        params.push((format!("TagSpecification.1.Tag.{n}.Value"), value));
    }
    Ok(params)
}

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

//! The SSM Run Command wire protocol (`fleetd/self-hosted.md`, "AWS
//! driver contract (`Driver::Aws`)"): the AWS JSON 1.1 payloads of
//! `SendCommand` and `GetCommandInvocation`, their answers, and the JSON
//! 1.1 error shape.

use daffy_core::fleet::vm_driver::CommandOutput;
use serde_json::{Value, json};

use super::DriverError;

/// The only SSM document the driver runs (invariant 7).
pub(super) const DOCUMENT: &str = "AWS-RunShellScript";
/// The `X-Amz-Target` of `SendCommand`.
pub(super) const SEND_TARGET: &str = "AmazonSSM.SendCommand";
/// The `X-Amz-Target` of `GetCommandInvocation`.
pub(super) const GET_TARGET: &str = "AmazonSSM.GetCommandInvocation";
/// The AWS JSON 1.1 content type.
pub(super) const CONTENT_TYPE: &str = "application/x-amz-json-1.1";

/// One `GetCommandInvocation` answer.
pub(super) struct Invocation {
    pub(super) status: String,
    pub(super) response_code: Option<i64>,
    pub(super) stdout: String,
    pub(super) stderr: String,
}

/// The `SendCommand` request body.
#[must_use]
pub(super) fn send_command_body(instance_id: &str, command: &str) -> Value {
    json!({
        "DocumentName": DOCUMENT,
        "InstanceIds": [instance_id],
        "Parameters": { "commands": [command] },
    })
}

/// The `CommandId` of a `SendCommand` answer.
///
/// # Errors
///
/// [`DriverError::Parse`] when the answer is not JSON or has no
/// `Command.CommandId`.
pub(super) fn parse_command_id(text: &str) -> Result<String, DriverError> {
    let answer = parse_json(text, "SendCommand")?;
    let id = answer.pointer("/Command/CommandId").and_then(Value::as_str);
    id.map(str::to_owned)
        .ok_or_else(|| DriverError::Parse("SendCommand answer has no CommandId".into()))
}

/// The `GetCommandInvocation` request body.
#[must_use]
pub(super) fn invocation_body(command_id: &str, instance_id: &str) -> Value {
    json!({ "CommandId": command_id, "InstanceId": instance_id })
}

/// The answer of `GetCommandInvocation`; missing strings are empty and a
/// missing `ResponseCode` is `None`.
///
/// # Errors
///
/// [`DriverError::Parse`] when the answer is not JSON.
pub(super) fn parse_invocation(text: &str) -> Result<Invocation, DriverError> {
    let answer = parse_json(text, "GetCommandInvocation")?;
    let field = |key: &str| answer.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
    Ok(Invocation {
        status: field("Status"),
        response_code: answer.get("ResponseCode").and_then(Value::as_i64),
        stdout: field("StandardOutputContent"),
        stderr: field("StandardErrorContent"),
    })
}

/// The `(code, message)` of a JSON 1.1 error body: `__type` without its
/// namespace (`com.amazonaws.ssm#InvocationDoesNotExist` is
/// `InvocationDoesNotExist`), and `message` or `Message`.
pub(super) fn json_error(text: &str) -> Option<(String, String)> {
    let value: Value = serde_json::from_str(text).ok()?;
    let raw = value.get("__type").and_then(Value::as_str)?;
    let code = raw.rsplit_once('#').map_or(raw, |(_, name)| name);
    let message = value
        .get("message")
        .or_else(|| value.get("Message"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    Some((code.to_owned(), message.to_owned()))
}

/// Turns a finished `GetCommandInvocation` into [`CommandOutput`]; returns
/// `Ok(None)` while the command is still running.
pub(super) fn finished(invocation: Invocation) -> Result<Option<CommandOutput>, DriverError> {
    let code = match invocation.status.as_str() {
        "Pending" | "InProgress" | "Delayed" | "Cancelling" => return Ok(None),
        "Success" => invocation.response_code.unwrap_or(0),
        "Failed" | "Cancelled" | "TimedOut" => invocation.response_code.unwrap_or(1),
        other => return Err(DriverError::Parse(format!("unknown SSM status {other:?}"))),
    };
    Ok(Some(CommandOutput { code, stdout: invocation.stdout, stderr: invocation.stderr }))
}

fn parse_json(text: &str, what: &str) -> Result<Value, DriverError> {
    serde_json::from_str(text)
        .map_err(|e| DriverError::Parse(format!("{what} answer is not JSON: {e}")))
}

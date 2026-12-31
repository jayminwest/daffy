//! The fake AWS server's SSM JSON 1.1 answers, and the tests that the
//! driver speaks and signs that protocol.

use std::collections::BTreeMap;

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use super::super::aws_sigv4::{SignInput, sign_aws_request};
use super::super::aws_ssm::{json_error, parse_command_id, parse_invocation};
use super::super::{DriverError, VmDriver};
use super::{
    AGENT_ID, COMMAND_ID, FakeAws, JSON_TYPE, Recorded, agent_instance, credentials, driver,
    find_header,
};

const SEND_TARGET: &str = "AmazonSSM.SendCommand";
const GET_TARGET: &str = "AmazonSSM.GetCommandInvocation";

/// Answers one SSM JSON 1.1 request after checking its `Content-Type` and
/// that `x-amz-target` is in the `Authorization` `SignedHeaders`.
pub(super) fn answer(
    aws: &FakeAws,
    target: &str,
    headers: &BTreeMap<String, String>,
    body: &str,
) -> Response {
    if let Err((code, message)) = check_request(headers) {
        return json_failure(&json!({ "__type": code, "message": message }));
    }
    let Ok(payload) = serde_json::from_str::<Value>(body) else {
        let error = json!({ "__type": "SerializationException", "message": "body is not JSON" });
        return json_failure(&error);
    };
    match target {
        "AmazonSSM.SendCommand" => send_command(aws, &payload),
        "AmazonSSM.GetCommandInvocation" => get_invocation(aws, &payload),
        other => {
            let message = format!("unknown target {other}");
            json_failure(&json!({ "__type": "InvalidAction", "message": message }))
        }
    }
}

/// Asserts that `request` is an SSM JSON 1.1 call of `target` whose
/// `Authorization` `SignedHeaders` are sorted and include `x-amz-target`.
pub(super) fn assert_signed(request: &Recorded, target: &str) {
    assert_eq!(request.action, target);
    let content = request.headers.get("content-type").map(String::as_str);
    assert_eq!(content, Some(JSON_TYPE));
    let header = request.headers.get("x-amz-target").map(String::as_str);
    assert_eq!(header, Some(target));
    let auth = request.headers.get("authorization").unwrap();
    let signed = auth.split_once("SignedHeaders=").unwrap().1.split(',').next().unwrap();
    let names: Vec<&str> = signed.split(';').collect();
    assert!(names.contains(&"x-amz-target"), "{auth}");
    let mut ordered = names.clone();
    ordered.sort_unstable();
    assert_eq!(names, ordered, "{auth}");
}

fn check_request(headers: &BTreeMap<String, String>) -> Result<(), (&'static str, String)> {
    let content = headers.get("content-type").map(String::as_str).unwrap_or_default();
    if content != JSON_TYPE {
        return Err(("InvalidRequest", format!("content-type is {content:?}")));
    }
    let auth = headers.get("authorization").map(String::as_str).unwrap_or_default();
    let signed = auth.split_once("SignedHeaders=").and_then(|(_, rest)| rest.split(',').next());
    let names: Vec<&str> = signed.unwrap_or_default().split(';').collect();
    if !names.contains(&"x-amz-target") {
        return Err(("InvalidSignature", format!("x-amz-target not signed: {auth}")));
    }
    Ok(())
}

fn send_command(aws: &FakeAws, payload: &Value) -> Response {
    if payload["DocumentName"] != "AWS-RunShellScript" {
        let error = json!({ "__type": "ValidationException", "message": "bad document" });
        return json_failure(&error);
    }
    let command = payload["Parameters"]["commands"][0].as_str().unwrap_or_default();
    aws.commands.lock().unwrap().push(command.to_owned());
    json_answer(&json!({ "Command": { "CommandId": COMMAND_ID } }))
}

fn get_invocation(aws: &FakeAws, payload: &Value) -> Response {
    if payload["CommandId"].as_str() != Some(COMMAND_ID) {
        let error = json!({ "__type": "InvalidCommandId", "message": "unknown command" });
        return json_failure(&error);
    }
    if let Some(error) = aws.ssm_errors.lock().unwrap().pop_front() {
        return json_failure(&error);
    }
    let stdout = aws.stdout.lock().unwrap().clone();
    json_answer(&json!({
        "Status": "Success",
        "ResponseCode": 0,
        "StandardOutputContent": stdout,
        "StandardErrorContent": "",
    }))
}

fn json_answer(body: &Value) -> Response {
    (StatusCode::OK, [("content-type", JSON_TYPE)], body.to_string()).into_response()
}

fn json_failure(body: &Value) -> Response {
    (StatusCode::BAD_REQUEST, [("content-type", JSON_TYPE)], body.to_string()).into_response()
}

#[tokio::test(flavor = "multi_thread")]
async fn ssm_retries_json_invocation_does_not_exist_errors() {
    let aws = FakeAws::default();
    aws.with(agent_instance());
    {
        let mut errors = aws.ssm_errors.lock().unwrap();
        errors.push_back(json!({
            "__type": "com.amazonaws.ssm#InvocationDoesNotExist",
            "message": "invocation not yet visible",
        }));
        errors.push_back(json!({
            "__type": "InvocationDoesNotExist",
            "Message": "invocation still not visible",
        }));
    }
    *aws.stdout.lock().unwrap() = "tail".into();
    let driver = driver(&aws).await;
    let tail = driver.journal_tail("agent-a", "agentd", 5).await.unwrap();
    assert_eq!(tail, "tail");
    let calls = aws
        .actions()
        .into_iter()
        .filter(|action| action == "AmazonSSM.GetCommandInvocation")
        .count();
    assert_eq!(calls, 3);
    assert!(aws.ssm_errors.lock().unwrap().is_empty());
    let send = aws.last(SEND_TARGET);
    assert_signed(&send, SEND_TARGET);
    let poll = aws.last(GET_TARGET);
    assert_signed(&poll, GET_TARGET);
    assert_eq!(poll.json["InstanceId"], AGENT_ID);
    assert_eq!(poll.json["CommandId"], COMMAND_ID);
}

#[test]
fn json_errors_strip_the_namespace_and_read_both_message_keys() {
    let wrapped = r#"{"__type":"com.amazonaws.ssm#InvocationDoesNotExist","message":"not yet"}"#;
    let want = ("InvocationDoesNotExist".to_owned(), "not yet".to_owned());
    assert_eq!(json_error(wrapped), Some(want));
    let bare = r#"{"__type":"InvocationDoesNotExist","Message":"still not"}"#;
    let want_bare = ("InvocationDoesNotExist".to_owned(), "still not".to_owned());
    assert_eq!(json_error(bare), Some(want_bare));
    assert_eq!(json_error("<Response><Errors/></Response>"), None);
}

#[test]
fn ssm_answers_parse_and_default_missing_fields() {
    let answer = r#"{"Status":"Success","ResponseCode":3,"StandardOutputContent":"out"}"#;
    let invocation = parse_invocation(answer).unwrap();
    assert_eq!(invocation.status, "Success");
    assert_eq!(invocation.response_code, Some(3));
    assert_eq!(invocation.stdout, "out");
    assert_eq!(invocation.stderr, "");
    let bare = parse_invocation(r#"{"Status":"Failed"}"#).unwrap();
    assert_eq!(bare.response_code, None);
    let missing = parse_command_id(r#"{"Command":{}}"#);
    assert!(matches!(missing, Err(DriverError::Parse(_))));
    let id = parse_command_id(r#"{"Command":{"CommandId":"cmd-1"}}"#).unwrap();
    assert_eq!(id, "cmd-1");
}

#[test]
fn sigv4_sorts_and_signs_x_amz_target() {
    let body = br#"{"CommandId":"cmd-00000000000000001","InstanceId":"i-00000000000000002"}"#;
    let input = SignInput::post(
        "ssm.us-east-1.amazonaws.com",
        "/",
        "us-east-1",
        "ssm",
        body,
        1_767_225_600,
    );
    let extra = [("x-amz-target", GET_TARGET)];
    let mut creds = credentials();
    creds.session_token = Some("example-session-token".into());
    let plain = sign_aws_request(&input, &creds);
    let with_target = sign_aws_request(&input.clone().with_headers(&extra), &creds);
    let plain_auth = find_header(&plain, "Authorization").unwrap();
    let expected_plain = concat!(
        "AWS4-HMAC-SHA256 Credential=AKIAEXAMPLE0000000000/20260101/us-east-1/ssm/",
        "aws4_request, SignedHeaders=host;x-amz-content-sha256;x-amz-date;",
        "x-amz-security-token, Signature=",
        "75eeb5ecb208b0d95b61ab799cf9fb4556eb248a8e30b0ada0a93a4c0f20dccc",
    );
    assert_eq!(plain_auth, expected_plain);
    let auth = find_header(&with_target, "Authorization").unwrap();
    let expected = concat!(
        "AWS4-HMAC-SHA256 Credential=AKIAEXAMPLE0000000000/20260101/us-east-1/ssm/",
        "aws4_request, SignedHeaders=host;x-amz-content-sha256;x-amz-date;",
        "x-amz-security-token;x-amz-target, Signature=",
        "7f747973cf62f6e4fa3ef397405b57a4d932e97a5ef101769e34b87e26c37af8",
    );
    assert_eq!(auth, expected);
    assert_ne!(auth, plain_auth);
    assert_eq!(find_header(&with_target, "x-amz-target"), Some(GET_TARGET));
    let upper = [("X-Amz-Target", " AmazonSSM.GetCommandInvocation ")];
    let trimmed = sign_aws_request(&input.with_headers(&upper), &creds);
    assert_eq!(find_header(&trimmed, "Authorization"), Some(expected));
    assert_eq!(find_header(&trimmed, "X-Amz-Target"), Some(GET_TARGET));
}

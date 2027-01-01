//! Tests of the driver's refusals, listing scope, launch guards, poll
//! timeout and outage classification.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use daffy_core::FakeClock;
use daffy_core::fleet::vm_driver::{PassSpec, PassUserData};

use super::super::aws::AwsDriver;
use super::super::exe_dev::ExeDevDriver;
use super::super::{DriverError, VmDriver};
use super::{FLEET, FakeAws, JSON_TYPE, agent_instance, config, credentials};
use super::{driver, param, pass_spec, serve, user_data};
use crate::exe_api::ExeApi;

const LISTING: &str = r#"{"vms":[
  {"name":"example-fleet-agent-a","state":"running"},
  {"name":"other-fleet-agent-b","state":"running"},
  {"name":"example-fleet-r42-pass1","state":"running","tags":["daffy-proc"]},
  {"name":"other-fleet-r42-pass1","state":"running","tags":["daffy-proc"]},
  {"name":"example-fleet-stray","state":"running","tags":["daffy-proc"]}
]}"#;

#[derive(Clone, Default)]
struct FakeExe {
    commands: Arc<Mutex<Vec<String>>>,
    listing: Arc<Mutex<String>>,
}

async fn fake_exe(State(exe): State<FakeExe>, body: String) -> Response {
    exe.commands.lock().unwrap().push(body.clone());
    let text = if body.starts_with("ls --json") {
        exe.listing.lock().unwrap().clone()
    } else {
        String::new()
    };
    (StatusCode::OK, [("content-type", "text/plain")], text).into_response()
}

async fn serve_exe(exe: &FakeExe) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new().route("/exec", post(fake_exe)).with_state(exe.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

#[tokio::test(flavor = "multi_thread")]
async fn exe_dev_terminate_pass_refuses_non_pass_names() {
    let exe = FakeExe::default();
    let url = serve_exe(&exe).await;
    let driver = ExeDevDriver::new(ExeApi::new(&url), FLEET).with_proc(ExeApi::new(&url));
    let names = ["agent-a", "example-fleet-agent-a", "example-fleet-r42-pass1x", "-F", "-i"];
    for name in names {
        let refused = driver.terminate_pass(name).await;
        assert!(matches!(refused, Err(DriverError::Refused(_))), "{name}: {refused:?}");
    }
    assert!(exe.commands.lock().unwrap().is_empty());
    driver.terminate_pass("example-fleet-r42-pass1").await.unwrap();
    let commands = exe.commands.lock().unwrap().clone();
    assert_eq!(commands, ["rm example-fleet-r42-pass1"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn exe_dev_refuses_option_like_names_for_ssh_and_rm() {
    let exe = FakeExe::default();
    let url = serve_exe(&exe).await;
    let driver = ExeDevDriver::new(ExeApi::new(&url), FLEET).with_proc(ExeApi::new(&url));
    for name in ["-F", "-i", "--help"] {
        let ssh = driver.unit_status(name, "agentd").await;
        assert!(matches!(ssh, Err(DriverError::Refused(_))), "{name}: {ssh:?}");
        let rm = driver.terminate_pass(name).await;
        assert!(matches!(rm, Err(DriverError::Refused(_))), "{name}: {rm:?}");
    }
    assert!(exe.commands.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn exe_dev_lists_agents_without_pass_vms_and_scopes_passes() {
    let exe = FakeExe::default();
    *exe.listing.lock().unwrap() = LISTING.to_owned();
    let url = serve_exe(&exe).await;
    let driver = ExeDevDriver::new(ExeApi::new(&url), FLEET).with_proc(ExeApi::new(&url));
    let agents: Vec<String> =
        driver.list_agents().await.unwrap().into_iter().map(|vm| vm.name).collect();
    assert_eq!(agents, ["example-fleet-agent-a", "example-fleet-stray", "other-fleet-agent-b"]);
    let passes: Vec<String> =
        driver.list_passes().await.unwrap().into_iter().map(|vm| vm.machine).collect();
    assert_eq!(passes, ["example-fleet-r42-pass1"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn launch_pass_rejects_user_data_that_does_not_match_the_spec() {
    let aws = FakeAws::default();
    let driver = driver(&aws).await;
    let spec = pass_spec(42, 1);
    let cases = [
        PassUserData { fleet: "other-fleet".into(), ..user_data() },
        PassUserData { machine: "other-fleet-r42-pass1".into(), ..user_data() },
        PassUserData { run_id: 43, ..user_data() },
        PassUserData { pass: 2, ..user_data() },
    ];
    for data in cases {
        let refused = driver.launch_pass(&spec, &data).await;
        assert!(matches!(refused, Err(DriverError::Config(_))), "{refused:?}");
    }
    assert!(!aws.actions().iter().any(|action| action == "RunInstances"));
}

#[tokio::test(flavor = "multi_thread")]
async fn launch_pass_sends_a_stable_client_token() {
    let aws = FakeAws::default();
    let driver = driver(&aws).await;
    let (spec, data) = (pass_spec(42, 1), user_data());
    driver.launch_pass(&spec, &data).await.unwrap();
    let token = aws.last("RunInstances").form.get("ClientToken").cloned().unwrap();
    assert!(token.len() <= 64 && token.is_ascii(), "{token}");
    assert!(token.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'), "{token}");
    driver.launch_pass(&spec, &data).await.unwrap();
    let again = aws.last("RunInstances").form.get("ClientToken").cloned().unwrap();
    assert_eq!(again, token);
    let other = pass_spec(42, 2);
    let other_data = PassUserData { machine: other.machine.clone(), pass: 2, ..user_data() };
    driver.launch_pass(&other, &other_data).await.unwrap();
    let other_token = aws.last("RunInstances").form.get("ClientToken").cloned().unwrap();
    assert_ne!(other_token, token);
    let machine = format!("{FLEET}-r42-pass1-{}", "a/b c".repeat(20));
    let long_spec = PassSpec { machine: machine.clone(), run_id: 42, pass: 1, size: None };
    let long_data = PassUserData { machine, ..user_data() };
    driver.launch_pass(&long_spec, &long_data).await.unwrap();
    let long = aws.last("RunInstances").form.get("ClientToken").cloned().unwrap();
    assert!(long.len() <= 64 && long.is_ascii(), "{long}");
    assert!(long.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'), "{long}");
}

#[tokio::test(flavor = "multi_thread")]
async fn list_passes_asks_for_live_instance_states() {
    let aws = FakeAws::default();
    let driver = driver(&aws).await;
    assert_eq!(driver.list_passes().await.unwrap(), []);
    let request = aws.last("DescribeInstances");
    assert_eq!(param(&request.form, "Filter.3.Name"), Some("instance-state-name"));
    let states = ["pending", "running", "stopping", "stopped"];
    for (index, state) in states.iter().enumerate() {
        let n = index + 1;
        let key = format!("Filter.3.Value.{n}");
        assert_eq!(param(&request.form, &key), Some(*state), "{key}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn launch_pass_tags_name_with_spec_machine() {
    let aws = FakeAws::default();
    let driver = driver(&aws).await;
    let machine = format!("{FLEET}-vm-r42-pass1");
    let spec = PassSpec { machine: machine.clone(), run_id: 42, pass: 1, size: None };
    let data = PassUserData { machine: machine.clone(), ..user_data() };
    let launched = driver.launch_pass(&spec, &data).await.unwrap();
    assert_eq!(launched.machine, machine);
    let form = aws.last("RunInstances").form;
    let tags: Vec<(Option<&str>, Option<&str>)> = (1..=5)
        .map(|n| {
            let key = format!("TagSpecification.1.Tag.{n}.Key");
            let val = format!("TagSpecification.1.Tag.{n}.Value");
            (param(&form, &key), param(&form, &val))
        })
        .collect();
    assert!(tags.contains(&(Some("Name"), Some(machine.as_str()))), "{tags:?}");
    assert!(tags.contains(&(Some("daffy:fleet"), Some(FLEET))), "{tags:?}");
}

#[derive(Clone)]
struct SlowSsm {
    hits: Arc<Mutex<usize>>,
}

async fn slow_ssm(State(ssm): State<SlowSsm>, headers: HeaderMap) -> Response {
    let target = headers.get("x-amz-target").and_then(|v| v.to_str().ok()).unwrap_or_default();
    if target == "AmazonSSM.SendCommand" {
        let answer = r#"{"Command":{"CommandId":"cmd-00000000000000001"}}"#;
        return (StatusCode::OK, [("content-type", JSON_TYPE)], answer).into_response();
    }
    *ssm.hits.lock().unwrap() += 1;
    tokio::time::sleep(Duration::from_secs(5)).await;
    let answer = r#"{"Status":"Success","ResponseCode":0}"#;
    (StatusCode::OK, [("content-type", JSON_TYPE)], answer).into_response()
}

#[tokio::test(flavor = "multi_thread")]
async fn wait_invocation_times_out_through_a_hung_poll() {
    let aws = FakeAws::default();
    aws.with(agent_instance());
    let ec2 = serve(&aws).await;
    let slow = SlowSsm { hits: Arc::new(Mutex::new(0)) };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new().route("/", post(slow_ssm)).with_state(slow.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut cfg = config(&ec2);
    cfg.ssm_endpoint = Some(format!("http://{addr}"));
    cfg.ssm_timeout = Duration::from_millis(50);
    cfg.ssm_poll_interval = Duration::from_millis(1);
    let driver = AwsDriver::new(cfg, credentials(), Arc::new(FakeClock::default())).unwrap();
    let started = Instant::now();
    let err = driver.unit_status("agent-a", "agentd").await.unwrap_err();
    assert!(matches!(err, DriverError::Timeout(_)), "{err:?}");
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
    let hits = *slow.hits.lock().unwrap();
    assert_eq!(hits, 1);
}

#[test]
fn outage_classification_excludes_not_found_auth_and_validation_codes() {
    let api = |code: &str| DriverError::Api { code: code.to_owned(), message: String::new() };
    for code in [
        "InvalidInstanceID.NotFound",
        "AgentNotFound",
        "AgentStopped",
        "AccessDenied",
        "UnauthorizedOperation",
        "InvalidClientTokenId",
        "ExpiredToken",
        "ExpiredTokenException",
        "ValidationError",
    ] {
        assert!(!api(code).is_outage(), "{code}");
    }
    for code in ["InternalError", "Throttling", "ServiceUnavailable", "RequestTimeout"] {
        assert!(api(code).is_outage(), "{code}");
    }
    assert!(DriverError::Transport("down".into()).is_outage());
    assert!(DriverError::Timeout("slow".into()).is_outage());
    assert!(DriverError::Parse("bad".into()).is_outage());
    assert!(!DriverError::Config("bad".into()).is_outage());
    assert!(!DriverError::Refused("no".into()).is_outage());
    assert!(!DriverError::Command { code: 1, stderr: String::new() }.is_outage());
}

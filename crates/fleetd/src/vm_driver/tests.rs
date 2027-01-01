//! Unit tests of the VM drivers (`fleetd/self-hosted.md`): `SigV4` signing, the
//! EC2 XML reader, and `AwsDriver` against a local mock of the EC2 Query and
//! SSM JSON 1.1 APIs.

use std::collections::{BTreeMap, VecDeque};
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use base64::Engine as _;
use daffy_core::FakeClock;
use daffy_core::fleet::vm_driver::{
    DEFAULT_PASS_INSTANCE_TYPE, PassSpec, PassUserData, ROLE_PASS, TAG_FLEET, TAG_ROLE,
    USER_DATA_SCHEMA, UnitState, agent_tags, pass_tags,
};

use super::aws::{AwsConfig, AwsDriver};
use super::aws_sigv4::{AwsCredentials, SignInput, format_amz_date, sign_aws_request, uri_encode};
use super::aws_xml::{AwsInstance, parse_error, parse_instances};
use super::exe_dev::ExeDevDriver;
use super::{DriverError, VmDriver, parse_systemctl_show, shell_quote};
use crate::exe_api::ExeApi;

mod agent_pool;
mod checks;
mod ssm;

const FLEET: &str = "example-fleet";
const REGION: &str = "us-east-1";
const AMI: &str = "ami-00000000000000001";
const SUBNET: &str = "subnet-00000001";
const SECURITY_GROUP: &str = "sg-00000001";
const LAUNCHED_ID: &str = "i-00000000000000001";
const AGENT_ID: &str = "i-00000000000000002";
const PASS_ID: &str = "i-00000000000000003";
const FOREIGN_PASS: &str = "i-00000000000000004";
const ABSENT_ID: &str = "i-00000000000000099";
const COMMAND_ID: &str = "cmd-00000000000000001";
const JSON_TYPE: &str = "application/x-amz-json-1.1";

fn credentials() -> AwsCredentials {
    AwsCredentials {
        access_key_id: "AKIAEXAMPLE0000000000".into(),
        secret_access_key: "example-secret-key-not-real".into(),
        session_token: None,
    }
}

fn user_data() -> PassUserData {
    PassUserData {
        schema: USER_DATA_SCHEMA,
        fleet: FLEET.into(),
        machine: "example-fleet-r42-pass1".into(),
        role: ROLE_PASS.into(),
        run_id: 42,
        pass: 1,
        fleetd_url: "http://fleet.internal:8081".into(),
        join_token: "test-join-token-value".into(),
        join_expires_at: 1_767_226_200,
        release_tag: "build-0123456789ab".into(),
    }
}

fn pass_spec(run_id: u64, pass: u32) -> PassSpec {
    PassSpec { machine: format!("{FLEET}-r{run_id}-pass{pass}"), run_id, pass, size: None }
}

fn sample_input() -> SignInput<'static> {
    let body: &'static [u8] =
        b"Action=DescribeInstances&Version=2016-11-15&Filter.1.Name=tag%3Adaffy%3Afleet\
          &Filter.1.Value.1=example-fleet";
    let host = "ec2.us-east-1.amazonaws.com";
    SignInput::post(host, "/", "us-east-1", "ec2", body, 1_767_225_600)
}

fn find_header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
}

#[test]
fn amz_dates_and_uri_encoding_follow_sigv4() {
    let stamp = |ts: &str, day: &str| (ts.to_owned(), day.to_owned());
    assert_eq!(format_amz_date(1_440_938_160), stamp("20150830T123600Z", "20150830"));
    assert_eq!(format_amz_date(0), stamp("19700101T000000Z", "19700101"));
    assert_eq!(format_amz_date(1_709_164_800), stamp("20240229T000000Z", "20240229"));
    assert_eq!(format_amz_date(4_102_444_800), stamp("21000101T000000Z", "21000101"));
    assert_eq!(format_amz_date(-1), stamp("19691231T235959Z", "19691231"));
    assert_eq!(uri_encode("AZaz09-_.~", true), "AZaz09-_.~");
    assert_eq!(uri_encode("a b/c", true), "a%20b%2Fc");
    assert_eq!(uri_encode("a b/c", false), "a%20b/c");
    assert_eq!(uri_encode("é", true), "%C3%A9");
    assert_eq!(uri_encode("daffy:fleet", true), "daffy%3Afleet");
}

#[test]
fn credentials_debug_redacts_secrets() {
    let creds = AwsCredentials {
        access_key_id: "AKIAEXAMPLE0000000000".into(),
        secret_access_key: "example-secret-key-not-real".into(),
        session_token: Some("example-session-token".into()),
    };
    let shown = format!("{creds:?}");
    assert!(shown.contains("AKIAEXAMPLE0000000000"), "{shown}");
    assert!(shown.contains("<redacted>"), "{shown}");
    assert!(!shown.contains("example-secret-key-not-real"), "{shown}");
    assert!(!shown.contains("example-session-token"), "{shown}");
}

#[test]
fn signing_matches_a_known_vector_and_is_deterministic() {
    let input = sample_input();
    let headers = sign_aws_request(&input, &credentials());
    assert_eq!(find_header(&headers, "Host"), Some("ec2.us-east-1.amazonaws.com"));
    assert_eq!(find_header(&headers, "X-Amz-Date"), Some("20260101T000000Z"));
    assert_eq!(find_header(&headers, "X-Amz-Security-Token"), None);
    assert_eq!(
        find_header(&headers, "X-Amz-Content-Sha256"),
        Some("320314fb096c072d77399f2cb8fb9dc6b34f4df867ced4d5b7741bfcd3fe9be6")
    );
    let expected = concat!(
        "AWS4-HMAC-SHA256 Credential=AKIAEXAMPLE0000000000/20260101/us-east-1/ec2/",
        "aws4_request, SignedHeaders=host;x-amz-content-sha256;x-amz-date, Signature=",
        "e17c9ca68215e66bf222eceab8880b91953ae953c23d664b782ae0281d7b7536",
    );
    assert_eq!(find_header(&headers, "Authorization"), Some(expected));
    assert_eq!(sign_aws_request(&input, &credentials()), headers);
    let mut other = credentials();
    other.secret_access_key = "another-example-secret".into();
    assert_ne!(sign_aws_request(&sample_input(), &other), headers);
}

#[test]
fn session_token_is_signed_and_sent() {
    let mut creds = credentials();
    creds.session_token = Some("example-session-token".into());
    let headers = sign_aws_request(&sample_input(), &creds);
    assert_eq!(find_header(&headers, "X-Amz-Security-Token"), Some("example-session-token"));
    let expected = concat!(
        "AWS4-HMAC-SHA256 Credential=AKIAEXAMPLE0000000000/20260101/us-east-1/ec2/",
        "aws4_request, SignedHeaders=host;x-amz-content-sha256;x-amz-date;",
        "x-amz-security-token, Signature=",
        "8b1df8d9b26c99d2aa93fc24ce89edb669465f5c90729b14032cccd7902c5a5c",
    );
    assert_eq!(find_header(&headers, "Authorization"), Some(expected));
}

const INSTANCES_XML: &str = "\
<DescribeInstancesResponse xmlns=\"http://ec2.amazonaws.com/doc/2016-11-15/\">\
<reservationSet><item><instancesSet>\
<item><instanceId>i-00000000000000002</instanceId>\
<instanceState><name>running</name></instanceState><tagSet>\
<item><key>daffy:fleet</key><value>example-fleet</value></item>\
<item><key>daffy:role</key><value>agent</value></item>\
<item><key>daffy:agent</key><value>agent-a</value></item>\
<item><key>Name</key><value>example-fleet-agent-a</value></item>\
</tagSet></item>\
<item><instanceId>i-00000000000000003</instanceId>\
<instanceState><name>stopped</name></instanceState>\
<tagSet><item><key>note</key>\
<value>a &amp; b &lt;c&gt; &quot;d&quot; &apos;e&apos;</value></item></tagSet>\
</item>\
</instancesSet></item></reservationSet></DescribeInstancesResponse>";

#[test]
fn parse_instances_reads_items_and_tags() {
    let parsed = parse_instances(INSTANCES_XML).unwrap();
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].instance_id, AGENT_ID);
    assert_eq!(parsed[0].state, "running");
    assert!(parsed[0].tags.contains(&(TAG_FLEET.to_owned(), FLEET.to_owned())));
    assert!(parsed[0].tags.contains(&(TAG_ROLE.to_owned(), "agent".to_owned())));
    assert_eq!(parsed[1].instance_id, PASS_ID);
    assert_eq!(parsed[1].state, "stopped");
    assert_eq!(parsed[1].tags, vec![("note".to_owned(), "a & b <c> \"d\" 'e'".to_owned())]);
    let empty = "<DescribeInstancesResponse><reservationSet/></DescribeInstancesResponse>";
    assert_eq!(parse_instances(empty).unwrap(), []);
    assert!(parse_instances("<html>not xml</html>").is_err());
}

#[test]
fn parse_error_reads_code_and_message() {
    let xml = "<Response><Errors><Error><Code>InvalidInstanceID.NotFound</Code>\
               <Message>no such instance</Message></Error></Errors></Response>";
    let expected = ("InvalidInstanceID.NotFound".to_owned(), "no such instance".to_owned());
    assert_eq!(parse_error(xml), Some(expected));
    assert!(parse_instances(xml).is_err());
}

#[test]
fn shell_quote_wraps_in_single_quotes() {
    assert_eq!(shell_quote("agentd"), "'agentd'");
    assert_eq!(shell_quote("it's"), "'it'\\''s'");
    assert_eq!(shell_quote(""), "''");
    assert_eq!(shell_quote("a b;c"), "'a b;c'");
}

#[test]
fn parse_systemctl_show_reads_unit_state() {
    let text = "ActiveState=failed\nSubState=failed\nNRestarts=5\nResult=exit-code\n";
    let expected = UnitState {
        active: "failed".into(),
        sub: "failed".into(),
        restarts: Some(5),
        result: Some("exit-code".into()),
    };
    assert_eq!(parse_systemctl_show(text), expected);
    let bare = parse_systemctl_show("ActiveState=inactive\nNRestarts=x\n");
    assert_eq!((bare.active.as_str(), bare.sub.as_str()), ("inactive", ""));
    assert_eq!((bare.restarts, bare.result), (None, None));
}

#[derive(Clone, Debug)]
struct Recorded {
    action: String,
    form: BTreeMap<String, String>,
    json: serde_json::Value,
    headers: BTreeMap<String, String>,
}

/// A fake of the EC2 Query API and the SSM JSON 1.1 API.
#[derive(Clone, Default)]
struct FakeAws {
    instances: Arc<Mutex<Vec<AwsInstance>>>,
    requests: Arc<Mutex<Vec<Recorded>>>,
    commands: Arc<Mutex<Vec<String>>>,
    stdout: Arc<Mutex<String>>,
    /// SSM `GetCommandInvocation` JSON error answers, in order, before the
    /// success answer.
    ssm_errors: Arc<Mutex<VecDeque<serde_json::Value>>>,
}

impl FakeAws {
    fn with(&self, instance: AwsInstance) {
        self.instances.lock().unwrap().push(instance);
    }

    fn last(&self, action: &str) -> Recorded {
        let seen = self.requests.lock().unwrap();
        seen.iter().rev().find(|request| request.action == action).unwrap().clone()
    }

    fn actions(&self) -> Vec<String> {
        self.requests.lock().unwrap().iter().map(|request| request.action.clone()).collect()
    }

    fn sent_commands(&self) -> Vec<String> {
        self.commands.lock().unwrap().clone()
    }
}

async fn serve(aws: &FakeAws) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new().route("/", post(fake_aws)).with_state(aws.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

fn config(url: &str) -> AwsConfig {
    AwsConfig {
        fleet: FLEET.into(),
        region: REGION.into(),
        pass_ami: AMI.into(),
        pass_subnet: SUBNET.into(),
        pass_security_group: SECURITY_GROUP.into(),
        ec2_endpoint: Some(url.into()),
        ssm_endpoint: Some(url.into()),
        ssm_poll_interval: Duration::from_millis(1),
        ssm_timeout: Duration::from_secs(5),
        ..AwsConfig::default()
    }
}

async fn driver(aws: &FakeAws) -> AwsDriver {
    let url = serve(aws).await;
    AwsDriver::new(config(&url), credentials(), Arc::new(FakeClock::default())).unwrap()
}

fn agent_instance() -> AwsInstance {
    AwsInstance {
        instance_id: AGENT_ID.to_owned(),
        state: "running".to_owned(),
        tags: agent_tags(FLEET, "agent-a"),
    }
}

fn pass_instance(id: &str, fleet: &str) -> AwsInstance {
    AwsInstance {
        instance_id: id.to_owned(),
        state: "running".to_owned(),
        tags: pass_tags(fleet, 7, 2),
    }
}

fn param<'a>(form: &'a BTreeMap<String, String>, key: &str) -> Option<&'a str> {
    form.get(key).map(String::as_str)
}

async fn fake_aws(State(aws): State<FakeAws>, headers: HeaderMap, body: String) -> Response {
    let mut recorded = BTreeMap::new();
    for (name, value) in &headers {
        if let Ok(text) = value.to_str() {
            recorded.insert(name.as_str().to_owned(), text.to_owned());
        }
    }
    if let Some(target) = recorded.get("x-amz-target").cloned() {
        let json = serde_json::from_str(&body).unwrap_or_default();
        let request = Recorded {
            action: target.clone(),
            form: BTreeMap::new(),
            json,
            headers: recorded.clone(),
        };
        aws.requests.lock().unwrap().push(request);
        return ssm::answer(&aws, &target, &recorded, &body);
    }
    let form = parse_form(&body);
    let action = form.get("Action").cloned().unwrap_or_default();
    let request = Recorded {
        action: action.clone(),
        form: form.clone(),
        json: serde_json::Value::Null,
        headers: recorded,
    };
    aws.requests.lock().unwrap().push(request);
    let xml = match action.as_str() {
        "DescribeInstances" => describe(&aws, &form),
        "RunInstances" => Ok(run_instances(&aws, &form)),
        "TerminateInstances" => terminate(&aws, &form),
        other => Err(("InvalidAction".to_owned(), format!("unknown action {other}"))),
    };
    xml.map_or_else(|(code, message)| api_failure(&code, &message), |text| xml_answer(&text))
}

fn parse_form(body: &str) -> BTreeMap<String, String> {
    body.split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(key, value)| (percent_decode(key), percent_decode(value)))
        .collect()
}

fn percent_decode(text: &str) -> String {
    let mut out = Vec::new();
    let raw = text.as_bytes();
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%' && i + 2 < raw.len() {
            let hex = std::str::from_utf8(&raw[i + 1..i + 3]).unwrap();
            out.push(u8::from_str_radix(hex, 16).unwrap());
            i += 3;
        } else {
            out.push(raw[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap()
}

fn describe(aws: &FakeAws, form: &BTreeMap<String, String>) -> Result<String, (String, String)> {
    let instances = aws.instances.lock().unwrap().clone();
    if let Some(id) = form.get("InstanceId.1") {
        let Some(selected) = instances.into_iter().find(|inst| &inst.instance_id == id) else {
            return Err(("InvalidInstanceID.NotFound".into(), "instance not found".into()));
        };
        return Ok(answer_xml("DescribeInstancesResponse", &[selected]));
    }
    let fleet = form.get("Filter.1.Value.1").cloned().unwrap_or_default();
    let role = form.get("Filter.2.Value.1").cloned().unwrap_or_default();
    let matched: Vec<AwsInstance> = instances
        .into_iter()
        .filter(|inst| has_tag(inst, TAG_FLEET, &fleet) && has_tag(inst, TAG_ROLE, &role))
        .collect();
    Ok(answer_xml("DescribeInstancesResponse", &matched))
}

fn has_tag(inst: &AwsInstance, key: &str, value: &str) -> bool {
    inst.tags.iter().any(|(k, v)| k == key && v == value)
}

fn run_instances(aws: &FakeAws, form: &BTreeMap<String, String>) -> String {
    let mut tags = Vec::new();
    let mut slot = 1;
    while let (Some(key), Some(value)) = (
        form.get(&format!("TagSpecification.1.Tag.{slot}.Key")),
        form.get(&format!("TagSpecification.1.Tag.{slot}.Value")),
    ) {
        tags.push((key.clone(), value.clone()));
        slot += 1;
    }
    let inst = AwsInstance { instance_id: LAUNCHED_ID.into(), state: "pending".into(), tags };
    aws.with(inst.clone());
    answer_xml("RunInstancesResponse", &[inst])
}

fn terminate(aws: &FakeAws, form: &BTreeMap<String, String>) -> Result<String, (String, String)> {
    let Some(id) = form.get("InstanceId.1") else {
        return Err(("InvalidParameterValue".into(), "InstanceId.1 is required".into()));
    };
    aws.instances.lock().unwrap().retain(|inst| &inst.instance_id != id);
    Ok(format!(
        "<TerminateInstancesResponse><instancesSet><item><instanceId>{id}</instanceId>\
         </item></instancesSet></TerminateInstancesResponse>"
    ))
}

fn answer_xml(root: &str, instances: &[AwsInstance]) -> String {
    let mut xml = format!("<{root}><instancesSet>");
    for inst in instances {
        let _ = write!(
            xml,
            "<item><instanceId>{}</instanceId><instanceState><name>{}</name></instanceState>",
            inst.instance_id, inst.state
        );
        xml.push_str("<tagSet>");
        for (key, value) in &inst.tags {
            let _ = write!(xml, "<item><key>{key}</key><value>{value}</value></item>");
        }
        xml.push_str("</tagSet></item>");
    }
    xml.push_str("</instancesSet>");
    format!("{xml}</{root}>")
}

fn xml_answer(xml: &str) -> Response {
    (StatusCode::OK, [("content-type", "text/xml")], xml.to_owned()).into_response()
}

fn api_failure(code: &str, message: &str) -> Response {
    let xml = format!(
        "<Response><Errors><Error><Code>{code}</Code><Message>{message}</Message></Error>\
         </Errors></Response>"
    );
    (StatusCode::BAD_REQUEST, [("content-type", "text/xml")], xml).into_response()
}

fn assert_hardened_launch_form(form: &BTreeMap<String, String>) {
    assert_eq!(param(form, "ImageId"), Some(AMI));
    assert_eq!(param(form, "InstanceType"), Some(DEFAULT_PASS_INSTANCE_TYPE));
    assert_eq!(param(form, "SubnetId"), Some(SUBNET));
    assert_eq!(param(form, "SecurityGroupId.1"), Some(SECURITY_GROUP));
    assert_eq!(param(form, "MetadataOptions.HttpEndpoint"), Some("enabled"));
    assert_eq!(param(form, "MetadataOptions.HttpTokens"), Some("required"));
    assert_eq!(param(form, "MetadataOptions.HttpPutResponseHopLimit"), Some("1"));
    assert_eq!(param(form, "TagSpecification.1.ResourceType"), Some("instance"));
    assert!(!form.keys().any(|key| key.to_ascii_lowercase().contains("iam")));
}

#[tokio::test(flavor = "multi_thread")]
async fn launch_pass_requests_hardened_metadata_and_tags() {
    let aws = FakeAws::default();
    let driver = driver(&aws).await;
    let (spec, data) = (pass_spec(42, 1), user_data());
    let launched = driver.launch_pass(&spec, &data).await.unwrap();
    assert_eq!(launched.machine, "example-fleet-r42-pass1");
    assert_eq!(launched.instance_id, LAUNCHED_ID);
    assert_eq!(launched.state, "pending");
    assert!(launched.tags.contains(&(TAG_FLEET.to_owned(), FLEET.to_owned())));
    let request = aws.last("RunInstances");
    let form = &request.form;
    assert_hardened_launch_form(form);

    let tags: BTreeMap<String, String> = (1..=5)
        .map(|n| {
            let key = form.get(&format!("TagSpecification.1.Tag.{n}.Key")).unwrap();
            let value = form.get(&format!("TagSpecification.1.Tag.{n}.Value")).unwrap();
            (key.clone(), value.clone())
        })
        .collect();
    assert_eq!(tags, pass_tags(FLEET, 42, 1).into_iter().collect::<BTreeMap<_, _>>());

    let encoded = form.get("UserData").unwrap();
    let payload = base64::engine::general_purpose::STANDARD.decode(encoded).unwrap();
    let json = String::from_utf8(payload).unwrap();
    assert_eq!(json, data.to_json().unwrap());
    assert_eq!(PassUserData::from_json(&json).unwrap(), data);

    let auth = request.headers.get("authorization").unwrap();
    assert!(auth.starts_with("AWS4-HMAC-SHA256 Credential="), "{auth}");
    assert!(request.headers.contains_key("x-amz-date"));
}

#[tokio::test(flavor = "multi_thread")]
async fn terminate_pass_refuses_non_pass_instances() {
    let aws = FakeAws::default();
    aws.with(agent_instance());
    aws.with(pass_instance(FOREIGN_PASS, "other-fleet"));
    let driver = driver(&aws).await;
    for id in [AGENT_ID, FOREIGN_PASS] {
        let refused = driver.terminate_pass(id).await;
        assert!(matches!(refused, Err(DriverError::Refused(_))), "{refused:?}");
    }
    let missing = driver.terminate_pass(ABSENT_ID).await;
    let code = match &missing {
        Err(DriverError::Api { code, .. }) => code.as_str(),
        other => panic!("unexpected {other:?}"),
    };
    assert_eq!(code, "InvalidInstanceID.NotFound");
    let seen = aws.actions();
    assert!(!seen.iter().any(|action| action == "TerminateInstances"), "{seen:?}");
    assert_eq!(seen.iter().filter(|action| *action == "DescribeInstances").count(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn terminate_pass_terminates_a_tagged_pass() {
    let aws = FakeAws::default();
    aws.with(pass_instance(PASS_ID, FLEET));
    let driver = driver(&aws).await;
    driver.terminate_pass(PASS_ID).await.unwrap();
    assert_eq!(aws.actions(), vec!["DescribeInstances", "TerminateInstances"]);
    let request = aws.last("TerminateInstances");
    assert_eq!(param(&request.form, "InstanceId.1"), Some(PASS_ID));
}

#[tokio::test(flavor = "multi_thread")]
async fn unit_status_uses_ssm_run_command() {
    let aws = FakeAws::default();
    aws.with(agent_instance());
    let driver = driver(&aws).await;
    *aws.stdout.lock().unwrap() =
        "ActiveState=active\nSubState=running\nNRestarts=2\nResult=ok\n".into();
    let state = driver.unit_status("agent-a", "agentd").await.unwrap();
    assert_eq!((state.active.as_str(), state.sub.as_str()), ("active", "running"));
    assert_eq!(state.restarts, Some(2));
    assert_eq!(state.result.as_deref(), Some("ok"));
    let describe = aws.last("DescribeInstances");
    assert_eq!(param(&describe.form, "Filter.1.Name"), Some("tag:daffy:fleet"));
    assert_eq!(param(&describe.form, "Filter.1.Value.1"), Some(FLEET));
    assert_eq!(param(&describe.form, "Filter.2.Value.1"), Some("agent"));
    let send = aws.last("AmazonSSM.SendCommand");
    ssm::assert_signed(&send, "AmazonSSM.SendCommand");
    assert_eq!(send.json["DocumentName"], "AWS-RunShellScript");
    assert_eq!(send.json["InstanceIds"][0], AGENT_ID);
    let command = aws.sent_commands().remove(0);
    assert!(command.starts_with("/run/wrappers/bin/sudo -n "), "{command}");
    assert!(command.contains("systemctl show 'agentd'"), "{command}");
    assert!(command.contains("-p ActiveState,SubState,Result,NRestarts"));
    assert_eq!(send.json["Parameters"]["commands"][0], command.as_str());
    let poll = aws.last("AmazonSSM.GetCommandInvocation");
    ssm::assert_signed(&poll, "AmazonSSM.GetCommandInvocation");
    assert_eq!(poll.json["CommandId"], COMMAND_ID);
    assert_eq!(poll.json["InstanceId"], AGENT_ID);
}

#[tokio::test(flavor = "multi_thread")]
async fn files_command_uses_ssm_run_command() {
    let aws = FakeAws::default();
    aws.with(agent_instance());
    let driver = driver(&aws).await;
    *aws.stdout.lock().unwrap() = "{\"success\":true}".into();
    let file_args = ["ls", "--path-b64", "Lw==", "--json"].map(str::to_owned);
    let output = driver.files_command("agent-a", &file_args).await.unwrap();
    assert_eq!(output.code, 0);
    assert_eq!(output.stdout, "{\"success\":true}");
    let command = aws.sent_commands().remove(0);
    assert!(command.contains("daffy files"), "{command}");
    assert!(command.contains("'--path-b64' 'Lw==' '--json'"));
    assert!(command.contains("-u agent"));
}

#[tokio::test(flavor = "multi_thread")]
async fn exe_dev_refuses_pass_launch_and_unsafe_names() {
    let exe = ExeDevDriver::new(ExeApi::new("http://127.0.0.1:1"), FLEET);
    let refused = exe.launch_pass(&pass_spec(42, 1), &user_data()).await;
    assert!(matches!(refused, Err(DriverError::Refused(_))));
    let unsafe_name = exe.terminate_pass("bad name; rm").await;
    assert!(matches!(unsafe_name, Err(DriverError::Refused(_))));
}

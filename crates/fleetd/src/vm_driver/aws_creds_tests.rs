//! Unit tests of [`super`]: RFC 3339 parsing, EC2 `IMDSv2` credential
//! acquisition and refresh, STS `AssumeRole` with per-scope caching, and
//! `AwsDriver` routing each scope through its role.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use daffy_core::{Clock, FakeClock};

use super::super::aws::{AwsConfig, AwsDriver};
use super::super::aws_sigv4::{AwsCredentials, SignInput, host_header, sign_aws_request};
use super::super::{DriverError, VmDriver};
use super::{
    AwsCredentialsProvider, BaseSource, CachedCredentials, IMDS_TOKEN_TTL_SECS, RoleConfig,
    RoleScope, parse_rfc3339_unix,
};

const REGION: &str = "us-east-1";
const AGENT_ROLE: &str = "arn:aws:iam::123456789012:role/example-agent";
const PASS_ROLE: &str = "arn:aws:iam::123456789012:role/example-pass";
const ROLE_NAME: &str = "example-instance-role";
const IMDS_TOKEN: &str = "imds-session-token-not-real";
const ACCESS_KEY: &str = "AKIAEXAMPLE0000000000";
const SECRET_KEY: &str = "example-secret-key-not-real";
const SESSION_TOKEN: &str = "example-session-token-not-real";
const STS_ACCESS_KEY: &str = "ASIAEXAMPLE0000000000";
const STS_SECRET_KEY: &str = "example-assumed-secret-not-real";
const STS_SESSION_TOKEN: &str = "example-assumed-token-not-real";
const EXPIRATION: &str = "2026-01-01T01:00:00Z";
/// `FakeClock::START` (2026-01-01T00:00:00Z) in Unix seconds.
const START_UNIX: i64 = 1_767_225_600;
const DESCRIBE_XML: &str =
    "<DescribeInstancesResponse><reservationSet/></DescribeInstancesResponse>";

fn credentials() -> AwsCredentials {
    AwsCredentials {
        access_key_id: ACCESS_KEY.to_owned(),
        secret_access_key: SECRET_KEY.to_owned(),
        session_token: Some(SESSION_TOKEN.to_owned()),
    }
}

fn imds_base(url: &str) -> BaseSource {
    BaseSource::Imds { endpoint: url.to_owned() }
}

fn roles_at(url: &str, agent: Option<&str>, pass: Option<&str>) -> RoleConfig {
    RoleConfig {
        region: REGION.to_owned(),
        agent_role_arn: agent.map(str::to_owned),
        pass_role_arn: pass.map(str::to_owned),
        sts_endpoint: Some(format!("{url}/sts/")),
    }
}

fn assuming_provider(
    url: &str,
    base: BaseSource,
    clock: Arc<dyn Clock>,
) -> AwsCredentialsProvider {
    let config = roles_at(url, Some(AGENT_ROLE), Some(PASS_ROLE));
    AwsCredentialsProvider::new(base, config, reqwest::Client::new(), clock)
}

fn plain_provider(url: &str, base: BaseSource, clock: Arc<dyn Clock>) -> AwsCredentialsProvider {
    let config = roles_at(url, None, None);
    AwsCredentialsProvider::new(base, config, reqwest::Client::new(), clock)
}

fn role_json(expiration: &str) -> String {
    format!(
        "{{\"Code\":\"Success\",\"AccessKeyId\":\"{ACCESS_KEY}\",\
         \"SecretAccessKey\":\"{SECRET_KEY}\",\"Token\":\"{SESSION_TOKEN}\",\
         \"Expiration\":\"{expiration}\"}}"
    )
}

fn sts_answer(expiration: &str) -> String {
    format!(
        "<AssumeRoleResponse><AssumeRoleResult><Credentials>\
         <AccessKeyId>{STS_ACCESS_KEY}</AccessKeyId>\
         <SecretAccessKey>{STS_SECRET_KEY}</SecretAccessKey>\
         <SessionToken>{STS_SESSION_TOKEN}</SessionToken>\
         <Expiration>{expiration}</Expiration>\
         </Credentials></AssumeRoleResult></AssumeRoleResponse>"
    )
}

#[derive(Clone, Debug)]
struct Seen {
    method: String,
    path: String,
    headers: BTreeMap<String, String>,
    body: String,
}

/// A fake of the EC2 `IMDSv2` endpoints, the STS endpoint at `/sts/`, and
/// `DescribeInstances` at `/`.
#[derive(Clone)]
struct FakeAws {
    seen: Arc<Mutex<Vec<Seen>>>,
    token_status: Arc<Mutex<StatusCode>>,
    token: Arc<Mutex<String>>,
    role: Arc<Mutex<String>>,
    document: Arc<Mutex<String>>,
    sts_status: Arc<Mutex<StatusCode>>,
    sts_body: Arc<Mutex<String>>,
}

impl Default for FakeAws {
    fn default() -> Self {
        Self {
            seen: Arc::default(),
            token_status: Arc::new(Mutex::new(StatusCode::OK)),
            token: Arc::new(Mutex::new(IMDS_TOKEN.to_owned())),
            role: Arc::new(Mutex::new(ROLE_NAME.to_owned())),
            document: Arc::new(Mutex::new(role_json(EXPIRATION))),
            sts_status: Arc::new(Mutex::new(StatusCode::OK)),
            sts_body: Arc::new(Mutex::new(sts_answer(EXPIRATION))),
        }
    }
}

impl FakeAws {
    fn set_document(&self, text: &str) {
        *self.document.lock().unwrap() = text.to_owned();
    }

    fn set_token(&self, status: StatusCode, body: &str) {
        *self.token_status.lock().unwrap() = status;
        *self.token.lock().unwrap() = body.to_owned();
    }

    fn set_sts(&self, status: StatusCode, body: &str) {
        *self.sts_status.lock().unwrap() = status;
        *self.sts_body.lock().unwrap() = body.to_owned();
    }

    fn requests(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    fn sts_requests(&self) -> Vec<Seen> {
        self.requests().into_iter().filter(|seen| seen.path == "/sts/").collect()
    }
}

async fn fake_aws(
    State(aws): State<FakeAws>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: String,
) -> Response {
    let path = uri.path().to_owned();
    let mut recorded = BTreeMap::new();
    for (name, value) in &headers {
        if let Ok(text) = value.to_str() {
            recorded.insert(name.as_str().to_owned(), text.to_owned());
        }
    }
    let seen = Seen {
        method: method.as_str().to_owned(),
        path: path.clone(),
        headers: recorded,
        body: body.clone(),
    };
    aws.seen.lock().unwrap().push(seen);
    if path == "/latest/api/token" {
        let status = *aws.token_status.lock().unwrap();
        let token = aws.token.lock().unwrap().clone();
        return text_response(status, &token);
    }
    if path == "/latest/meta-data/iam/security-credentials/" {
        let role = aws.role.lock().unwrap().clone();
        return text_response(StatusCode::OK, &role);
    }
    if let Some(role) = path.strip_prefix("/latest/meta-data/iam/security-credentials/") {
        if role == aws.role.lock().unwrap().as_str() {
            let document = aws.document.lock().unwrap().clone();
            return text_response(StatusCode::OK, &document);
        }
        return text_response(StatusCode::NOT_FOUND, "not found");
    }
    if path == "/sts/" {
        let status = *aws.sts_status.lock().unwrap();
        let answer = aws.sts_body.lock().unwrap().clone();
        return text_response(status, &answer);
    }
    if path == "/" && body.contains("Action=DescribeInstances") {
        return text_response(StatusCode::OK, DESCRIBE_XML);
    }
    text_response(StatusCode::NOT_FOUND, "not found")
}

fn text_response(status: StatusCode, body: &str) -> Response {
    (status, [("content-type", "text/plain")], body.to_owned()).into_response()
}

async fn serve(aws: &FakeAws) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new().fallback(fake_aws).with_state(aws.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

fn form_of(body: &str) -> BTreeMap<String, String> {
    body.split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(key, value)| (percent_decode(key), percent_decode(value)))
        .collect()
}

fn form_value<'a>(form: &'a BTreeMap<String, String>, key: &str) -> Option<&'a str> {
    form.get(key).map(String::as_str)
}

fn percent_decode(text: &str) -> String {
    let raw = text.as_bytes();
    let mut out = Vec::new();
    let mut at = 0;
    while at < raw.len() {
        if raw[at] == b'%' && at + 2 < raw.len() {
            let hex = std::str::from_utf8(&raw[at + 1..at + 3]).unwrap();
            out.push(u8::from_str_radix(hex, 16).unwrap());
            at += 3;
        } else {
            out.push(raw[at]);
            at += 1;
        }
    }
    String::from_utf8(out).unwrap()
}

fn expected_sts_authorization(url: &str, body: &str, base: &AwsCredentials) -> String {
    let parsed = reqwest::Url::parse(&format!("{url}/sts/")).unwrap();
    let host = host_header(&parsed);
    let input = SignInput::post(&host, "/sts/", REGION, "sts", body.as_bytes(), START_UNIX);
    let headers = sign_aws_request(&input, base);
    headers
        .into_iter()
        .find_map(|(name, value)| (name == "Authorization").then_some(value))
        .unwrap()
}

#[test]
fn rfc3339_parses_utc_and_offsets() {
    assert_eq!(parse_rfc3339_unix("1970-01-01T00:00:00Z"), Some(0));
    assert_eq!(parse_rfc3339_unix("2015-08-30T12:36:00Z"), Some(1_440_938_160));
    assert_eq!(parse_rfc3339_unix("2015-08-30T12:36:00.123Z"), Some(1_440_938_160));
    assert_eq!(parse_rfc3339_unix("2024-02-29T00:00:00Z"), Some(1_709_164_800));
    assert_eq!(parse_rfc3339_unix("2100-01-01T00:00:00Z"), Some(4_102_444_800));
    assert_eq!(parse_rfc3339_unix("1969-12-31T23:59:59Z"), Some(-1));
    assert_eq!(parse_rfc3339_unix("2026-01-01T02:00:00+02:00"), Some(START_UNIX));
    assert_eq!(parse_rfc3339_unix("2025-12-31T19:00:00-05:00"), Some(START_UNIX));
}

#[test]
fn rfc3339_rejects_malformed_timestamps() {
    for bad in [
        "",
        "2026-01-01",
        "2026-01-01 00:00:00Z",
        "2026-01-01T00:00:00",
        "2026-00-01T00:00:00Z",
        "2026-13-01T00:00:00Z",
        "2026-01-00T00:00:00Z",
        "2026-01-32T00:00:00Z",
        "2026-02-30T00:00:00Z",
        "2025-02-29T00:00:00Z",
        "2026-01-01T24:00:00Z",
        "2026-01-01T00:60:00Z",
        "2026-01-01T00:00:60Z",
        "2026-01-01T00:00:00.Z",
        "2026-01-01T00:00:00X",
        "2026-01-01T00:00:00+2:00",
        "2026-01-01T00:00:00+24:00",
        "garbage",
    ] {
        assert_eq!(parse_rfc3339_unix(bad), None, "{bad}");
    }
}

#[test]
fn cached_credentials_stay_fresh_until_the_refresh_margin() {
    let expiring = CachedCredentials { creds: credentials(), expires_at_unix: Some(1_000) };
    assert!(expiring.is_fresh(699));
    assert!(!expiring.is_fresh(700));
    let fixed = CachedCredentials { creds: credentials(), expires_at_unix: None };
    assert!(fixed.is_fresh(i64::MAX));
}

#[tokio::test(flavor = "multi_thread")]
async fn static_credentials_without_roles_need_no_http() {
    let aws = FakeAws::default();
    let url = serve(&aws).await;
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
    let base = credentials();
    let provider = plain_provider(&url, BaseSource::Static(base.clone()), clock);
    assert_eq!(provider.credentials_for(RoleScope::Agent).await.unwrap(), base);
    assert_eq!(provider.credentials_for(RoleScope::Pass).await.unwrap(), base);
    assert_eq!(aws.requests().len(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn imds_v2_acquires_and_caches_credentials() {
    let aws = FakeAws::default();
    let url = serve(&aws).await;
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
    let provider = plain_provider(&url, imds_base(&url), clock);
    let creds = provider.credentials_for(RoleScope::Agent).await.unwrap();
    assert_eq!(creds.access_key_id, ACCESS_KEY);
    assert_eq!(creds.secret_access_key, SECRET_KEY);
    assert_eq!(creds.session_token.as_deref(), Some(SESSION_TOKEN));
    let seen = aws.requests();
    assert_eq!(seen.len(), 3);
    assert_eq!((seen[0].method.as_str(), seen[0].path.as_str()), ("PUT", "/latest/api/token"));
    let ttl = seen[0].headers.get("x-aws-ec2-metadata-token-ttl-seconds").map(String::as_str);
    assert_eq!(ttl, Some(IMDS_TOKEN_TTL_SECS));
    assert_eq!(seen[1].path, "/latest/meta-data/iam/security-credentials/");
    let listing = seen[1].headers.get("x-aws-ec2-metadata-token").map(String::as_str);
    assert_eq!(listing, Some(IMDS_TOKEN));
    assert_eq!(seen[2].path, format!("/latest/meta-data/iam/security-credentials/{ROLE_NAME}"));
    let document = seen[2].headers.get("x-aws-ec2-metadata-token").map(String::as_str);
    assert_eq!(document, Some(IMDS_TOKEN));
    let again = provider.credentials_for(RoleScope::Pass).await.unwrap();
    assert_eq!(again, creds);
    assert_eq!(aws.requests().len(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn imds_refreshes_within_the_refresh_margin() {
    let aws = FakeAws::default();
    let url = serve(&aws).await;
    let clock = Arc::new(FakeClock::default());
    let provider = plain_provider(&url, imds_base(&url), clock.clone());
    provider.credentials_for(RoleScope::Agent).await.unwrap();
    assert_eq!(aws.requests().len(), 3);
    clock.advance(Duration::from_secs(3_299));
    provider.credentials_for(RoleScope::Agent).await.unwrap();
    assert_eq!(aws.requests().len(), 3);
    clock.advance(Duration::from_secs(1));
    provider.credentials_for(RoleScope::Agent).await.unwrap();
    assert_eq!(aws.requests().len(), 6);
}

#[tokio::test(flavor = "multi_thread")]
async fn imds_non_success_code_is_an_api_error_without_secrets() {
    let aws = FakeAws::default();
    let doc = format!(
        "{{\"Code\":\"AssumeRoleUnauthorizedAccess\",\"AccessKeyId\":\"{ACCESS_KEY}\",\
         \"SecretAccessKey\":\"{SECRET_KEY}\",\"Token\":\"{SESSION_TOKEN}\",\
         \"Expiration\":\"{EXPIRATION}\"}}"
    );
    aws.set_document(&doc);
    let url = serve(&aws).await;
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
    let provider = plain_provider(&url, imds_base(&url), clock);
    let err = provider.credentials_for(RoleScope::Agent).await.unwrap_err();
    assert!(matches!(err, DriverError::Api { .. }), "{err:?}");
    let text = err.to_string();
    assert!(!text.contains(SECRET_KEY), "{text}");
    assert!(!text.contains(SESSION_TOKEN), "{text}");
    assert!(!text.contains(IMDS_TOKEN), "{text}");
}

#[tokio::test(flavor = "multi_thread")]
async fn imds_malformed_document_is_a_parse_error_without_secrets() {
    let aws = FakeAws::default();
    let missing_key = format!(
        "{{\"Code\":\"Success\",\"AccessKeyId\":\"\",\"SecretAccessKey\":\"{SECRET_KEY}\",\
         \"Token\":\"{SESSION_TOKEN}\",\"Expiration\":\"{EXPIRATION}\"}}"
    );
    aws.set_document(&missing_key);
    let url = serve(&aws).await;
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
    let provider = plain_provider(&url, imds_base(&url), clock);
    let err = provider.credentials_for(RoleScope::Agent).await.unwrap_err();
    assert!(matches!(err, DriverError::Parse(_)), "{err:?}");
    let bad_expiry = format!(
        "{{\"Code\":\"Success\",\"AccessKeyId\":\"{ACCESS_KEY}\",\
         \"SecretAccessKey\":\"{SECRET_KEY}\",\"Expiration\":\"not-a-time\"}}"
    );
    aws.set_document(&bad_expiry);
    let err = provider.credentials_for(RoleScope::Agent).await.unwrap_err();
    assert!(matches!(err, DriverError::Parse(_)), "{err:?}");
    let text = err.to_string();
    assert!(!text.contains(SECRET_KEY), "{text}");
    assert!(!text.contains(SESSION_TOKEN), "{text}");
}

#[tokio::test(flavor = "multi_thread")]
async fn imds_token_failure_is_reported_without_the_token() {
    let aws = FakeAws::default();
    aws.set_token(StatusCode::FORBIDDEN, "Unauthorized");
    let url = serve(&aws).await;
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
    let provider = plain_provider(&url, imds_base(&url), clock);
    let err = provider.credentials_for(RoleScope::Agent).await.unwrap_err();
    assert!(matches!(err, DriverError::Api { .. }), "{err:?}");
    assert!(!err.to_string().contains(IMDS_TOKEN), "{err}");
    assert_eq!(aws.requests().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn assume_role_caches_each_scope() {
    let aws = FakeAws::default();
    let url = serve(&aws).await;
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
    let provider = assuming_provider(&url, BaseSource::Static(credentials()), clock);
    let agent = provider.credentials_for(RoleScope::Agent).await.unwrap();
    assert_eq!(
        (
            agent.access_key_id.as_str(),
            agent.secret_access_key.as_str(),
            agent.session_token.as_deref(),
        ),
        (STS_ACCESS_KEY, STS_SECRET_KEY, Some(STS_SESSION_TOKEN))
    );
    assert_eq!(provider.credentials_for(RoleScope::Agent).await.unwrap(), agent);
    assert_eq!(provider.credentials_for(RoleScope::Pass).await.unwrap(), agent);
    provider.credentials_for(RoleScope::Pass).await.unwrap();
    provider.credentials_for(RoleScope::Agent).await.unwrap();
    let sts = aws.sts_requests();
    assert_eq!(sts.len(), 2);
    let first = form_of(&sts[0].body);
    assert_eq!(form_value(&first, "Action"), Some("AssumeRole"));
    assert_eq!(form_value(&first, "Version"), Some("2011-06-15"));
    assert_eq!(form_value(&first, "RoleArn"), Some(AGENT_ROLE));
    assert_eq!(form_value(&first, "RoleSessionName"), Some("daffy-fleetd-agent"));
    let second = form_of(&sts[1].body);
    assert_eq!(form_value(&second, "RoleArn"), Some(PASS_ROLE));
    assert_eq!(form_value(&second, "RoleSessionName"), Some("daffy-fleetd-pass"));
}

#[tokio::test(flavor = "multi_thread")]
async fn assume_role_signs_with_sigv4_and_the_base_token() {
    let aws = FakeAws::default();
    let url = serve(&aws).await;
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
    let provider = assuming_provider(&url, BaseSource::Static(credentials()), clock);
    provider.credentials_for(RoleScope::Agent).await.unwrap();
    let sts = aws.sts_requests();
    assert_eq!(sts.len(), 1);
    let expected = expected_sts_authorization(&url, &sts[0].body, &credentials());
    let authorization = sts[0].headers.get("authorization").map(String::as_str);
    assert_eq!(authorization, Some(expected.as_str()));
    assert!(expected.contains("/us-east-1/sts/aws4_request"), "{expected}");
    assert!(expected.contains("x-amz-security-token"), "{expected}");
    let sent_token = sts[0].headers.get("x-amz-security-token").map(String::as_str);
    assert_eq!(sent_token, Some(SESSION_TOKEN));
    let content_type = sts[0].headers.get("content-type").map(String::as_str);
    assert_eq!(content_type, Some("application/x-www-form-urlencoded"));
}

#[tokio::test(flavor = "multi_thread")]
async fn assumed_credentials_refresh_within_the_refresh_margin() {
    let aws = FakeAws::default();
    let url = serve(&aws).await;
    let clock = Arc::new(FakeClock::default());
    let provider = assuming_provider(&url, BaseSource::Static(credentials()), clock.clone());
    provider.credentials_for(RoleScope::Agent).await.unwrap();
    assert_eq!(aws.sts_requests().len(), 1);
    clock.advance(Duration::from_secs(3_299));
    provider.credentials_for(RoleScope::Agent).await.unwrap();
    assert_eq!(aws.sts_requests().len(), 1);
    clock.advance(Duration::from_secs(1));
    provider.credentials_for(RoleScope::Agent).await.unwrap();
    assert_eq!(aws.sts_requests().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn sts_error_answer_is_an_api_error() {
    let aws = FakeAws::default();
    aws.set_sts(
        StatusCode::FORBIDDEN,
        "<ErrorResponse><Error><Code>AccessDenied</Code>\
         <Message>not authorized to assume role</Message></Error></ErrorResponse>",
    );
    let url = serve(&aws).await;
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
    let provider = assuming_provider(&url, BaseSource::Static(credentials()), clock);
    let err = provider.credentials_for(RoleScope::Agent).await.unwrap_err();
    let expected = DriverError::Api {
        code: "AccessDenied".to_owned(),
        message: "not authorized to assume role".to_owned(),
    };
    assert_eq!(err, expected);
}

#[tokio::test(flavor = "multi_thread")]
async fn imds_credentials_are_assumed_through_sts() {
    let aws = FakeAws::default();
    let url = serve(&aws).await;
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
    let provider = assuming_provider(&url, imds_base(&url), clock);
    let creds = provider.credentials_for(RoleScope::Pass).await.unwrap();
    assert_eq!(creds.access_key_id, STS_ACCESS_KEY);
    assert_eq!(creds.session_token.as_deref(), Some(STS_SESSION_TOKEN));
    let seen = aws.requests();
    assert_eq!(seen.len(), 4);
    assert_eq!(seen[0].path, "/latest/api/token");
    assert_eq!(seen[3].path, "/sts/");
    let form = form_of(&seen[3].body);
    assert_eq!(form_value(&form, "RoleArn"), Some(PASS_ROLE));
    let sent_token = seen[3].headers.get("x-amz-security-token").map(String::as_str);
    assert_eq!(sent_token, Some(SESSION_TOKEN));
    provider.credentials_for(RoleScope::Pass).await.unwrap();
    assert_eq!(aws.requests().len(), 4);
}

#[tokio::test(flavor = "multi_thread")]
async fn aws_driver_routes_each_scope_through_its_role() {
    let aws = FakeAws::default();
    let url = serve(&aws).await;
    let config = AwsConfig {
        fleet: "example-fleet".to_owned(),
        region: REGION.to_owned(),
        pass_ami: "ami-00000000000000001".to_owned(),
        pass_subnet: "subnet-00000001".to_owned(),
        pass_security_group: "sg-00000001".to_owned(),
        agent_role_arn: Some(AGENT_ROLE.to_owned()),
        pass_role_arn: Some(PASS_ROLE.to_owned()),
        ec2_endpoint: Some(url.clone()),
        ssm_endpoint: Some(url.clone()),
        sts_endpoint: Some(format!("{url}/sts/")),
        ..AwsConfig::default()
    };
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
    let driver = AwsDriver::new(config, credentials(), clock).unwrap();
    assert_eq!(driver.list_agents().await.unwrap(), []);
    assert_eq!(driver.list_passes().await.unwrap(), []);
    let sts = aws.sts_requests();
    assert_eq!(sts.len(), 2);
    let first = form_of(&sts[0].body);
    assert_eq!(form_value(&first, "RoleArn"), Some(AGENT_ROLE));
    let second = form_of(&sts[1].body);
    assert_eq!(form_value(&second, "RoleArn"), Some(PASS_ROLE));
}

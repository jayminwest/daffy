//! Tests of the optional HTTP agent-pool client on `Driver::Aws`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use daffy_core::FakeClock;
use daffy_core::fleet::vm_driver::{AgentVm, agent_tags};
use serde_json::{Value, json};

use super::super::agent_pool::{CREDENTIAL, PoolToken, load_token, timeout_secs_ceil};
use super::super::aws::{AwsConfig, AwsDriver};
use super::super::aws_xml::AwsInstance;
use super::super::{DriverError, VmDriver};
use super::{AGENT_ID, FLEET, FakeAws, config, credentials, serve};

const POOL_TOKEN: &str = "pool-secret-token-value";
const AGENT_ROLE: &str = "arn:aws:iam::123456789012:role/example-agent";
const ASSUME_ROLE_XML: &str = "<AssumeRoleResponse><AssumeRoleResult><Credentials>\
     <AccessKeyId>ASIAEXAMPLE0000000000</AccessKeyId>\
     <SecretAccessKey>example-assumed-secret-not-real</SecretAccessKey>\
     <SessionToken>example-assumed-token-not-real</SessionToken>\
     <Expiration>2026-01-01T01:00:00Z</Expiration>\
     </Credentials></AssumeRoleResult></AssumeRoleResponse>";

#[derive(Clone, Default)]
struct RecordedPool {
    method: String,
    path: String,
    auth: Option<String>,
    body: Value,
}

#[derive(Clone)]
struct FakePool {
    agents: Arc<Mutex<Vec<AgentVm>>>,
    list_status: Arc<Mutex<Option<(StatusCode, String)>>>,
    exec_reply: Arc<Mutex<(StatusCode, String)>>,
    requests: Arc<Mutex<Vec<RecordedPool>>>,
}

impl Default for FakePool {
    fn default() -> Self {
        let ok = json!({ "code": 0, "stdout": "ok", "stderr": "" }).to_string();
        Self {
            agents: Arc::new(Mutex::new(Vec::new())),
            list_status: Arc::new(Mutex::new(None)),
            exec_reply: Arc::new(Mutex::new((StatusCode::OK, ok))),
            requests: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

impl FakePool {
    fn with_agent(&self, name: &str) {
        self.agents.lock().unwrap().push(AgentVm {
            name: name.to_owned(),
            state: "running".to_owned(),
            instance_id: format!("pool:{name}"),
        });
    }

    fn set_exec(&self, status: StatusCode, body: String) {
        *self.exec_reply.lock().unwrap() = (status, body);
    }

    fn set_exec_error(&self, status: StatusCode, code: &str, message: &str) {
        let body = json!({ "code": code, "message": message }).to_string();
        self.set_exec(status, body);
    }

    fn hits(&self) -> Vec<RecordedPool> {
        self.requests.lock().unwrap().clone()
    }
}

fn auth_header(headers: &HeaderMap) -> Option<String> {
    headers.get("authorization").and_then(|v| v.to_str().ok()).map(str::to_owned)
}

fn json_resp(status: StatusCode, body: String) -> Response {
    (status, [("content-type", "application/json")], body).into_response()
}

async fn pool_list(State(pool): State<FakePool>, headers: HeaderMap) -> Response {
    pool.requests.lock().unwrap().push(RecordedPool {
        method: "GET".into(),
        path: "/v1/agents".into(),
        auth: auth_header(&headers),
        body: Value::Null,
    });
    if let Some((status, body)) = pool.list_status.lock().unwrap().clone() {
        return json_resp(status, body);
    }
    let body = serde_json::to_string(&*pool.agents.lock().unwrap()).unwrap();
    json_resp(StatusCode::OK, body)
}

async fn pool_exec(
    State(pool): State<FakePool>,
    Path(name): Path<String>,
    headers: HeaderMap,
    body: String,
) -> Response {
    let parsed = serde_json::from_str(&body).unwrap_or(Value::Null);
    pool.requests.lock().unwrap().push(RecordedPool {
        method: "POST".into(),
        path: format!("/v1/agents/{name}/exec"),
        auth: auth_header(&headers),
        body: parsed,
    });
    let (status, reply) = pool.exec_reply.lock().unwrap().clone();
    json_resp(status, reply)
}

async fn serve_pool(pool: &FakePool) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new()
        .route("/v1/agents", get(pool_list))
        .route("/v1/agents/{name}/exec", post(pool_exec))
        .with_state(pool.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

async fn serve_sts() -> String {
    let handler = || async { (StatusCode::OK, [("content-type", "text/xml")], ASSUME_ROLE_XML) };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new().route("/", post(handler));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

async fn failing_ec2() -> String {
    let handler = || async {
        let xml = "<Response><Errors><Error><Code>InternalError</Code>\
                   <Message>ec2 down</Message></Error></Errors></Response>";
        (StatusCode::INTERNAL_SERVER_ERROR, [("content-type", "text/xml")], xml)
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new().route("/", post(handler));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

fn pool_driver(
    ec2_url: &str,
    sts_url: &str,
    pool_url: &str,
    agent_role: Option<&str>,
    token: Option<&str>,
) -> AwsDriver {
    let cfg = AwsConfig {
        agent_role_arn: agent_role.map(str::to_owned),
        agent_pool_url: Some(pool_url.to_owned()),
        agent_pool_token: token.and_then(PoolToken::new),
        sts_endpoint: Some(sts_url.to_owned()),
        ..config(ec2_url)
    };
    AwsDriver::new(cfg, credentials(), Arc::new(FakeClock::default())).unwrap()
}

fn ec2_agent(id: &str, name: &str) -> AwsInstance {
    AwsInstance {
        instance_id: id.to_owned(),
        state: "running".into(),
        tags: agent_tags(FLEET, name),
    }
}

#[test]
fn pool_token_debug_redacts_and_load_fails_closed() {
    let tok = PoolToken::new("  my-secret  ").unwrap();
    assert_eq!(tok.expose(), "my-secret");
    assert_eq!(format!("{tok:?}"), "PoolToken(<redacted>)");
    assert_eq!(PoolToken::new(" \n\t"), None);
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(load_token(None, None).unwrap(), None);
    assert_eq!(load_token(None, Some(dir.path())).unwrap(), None);
    let cred = dir.path().join(CREDENTIAL);
    std::fs::write(&cred, "  tok-1\n").unwrap();
    assert_eq!(load_token(None, Some(dir.path())).unwrap().unwrap().expose(), "tok-1");
    std::fs::write(&cred, " \n").unwrap();
    let err = load_token(None, Some(dir.path())).unwrap_err();
    assert!(err.contains(CREDENTIAL) && err.contains("empty"), "{err}");
    let flag = dir.path().join("explicit-token");
    let err = load_token(Some(&flag), None).unwrap_err();
    assert!(err.contains("cannot read") && !err.contains("tok-1"), "{err}");
}

#[test]
fn pool_url_validation_and_timeout_rounding() {
    assert_eq!(timeout_secs_ceil(Duration::from_millis(50)), 1);
    assert_eq!(timeout_secs_ceil(Duration::from_millis(1500)), 2);
    assert_eq!(timeout_secs_ceil(Duration::from_secs(30)), 30);
    for bad in ["ftp://127.0.0.1:8082", "http://user:pass@127.0.0.1:8082", "not-a-url"] {
        let cfg = AwsConfig { agent_pool_url: Some(bad.into()), ..config("http://127.0.0.1:1") };
        let err = AwsDriver::new(cfg, credentials(), Arc::new(FakeClock::default())).unwrap_err();
        assert!(matches!(err, DriverError::Config(_)), "{bad}: {err:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn pool_only_list_and_exec_never_touch_ec2_or_ssm() {
    let aws = FakeAws::default();
    let pool = FakePool::default();
    pool.with_agent("agent-a");
    let stdout = "ActiveState=active\nSubState=running\nNRestarts=1\nResult=success\n";
    let reply = json!({ "code": 0, "stdout": stdout, "stderr": "" }).to_string();
    pool.set_exec(StatusCode::OK, reply);
    let ec2_url = serve(&aws).await;
    let sts_url = serve_sts().await;
    let pool_url = serve_pool(&pool).await;
    let drv = pool_driver(&ec2_url, &sts_url, &pool_url, None, Some(POOL_TOKEN));
    let listed = drv.list_agents().await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].instance_id, "pool:agent-a");
    let unit = drv.unit_status("agent-a", "agentd").await.unwrap();
    assert_eq!((unit.active.as_str(), unit.restarts), ("active", Some(1)));
    assert_eq!(aws.actions(), Vec::<String>::new());
    let hits = pool.hits();
    let bearer = format!("Bearer {POOL_TOKEN}");
    assert_eq!((hits[0].method.as_str(), hits[0].auth.as_deref()), ("GET", Some(bearer.as_str())));
    assert_eq!(hits[1].path, "/v1/agents/agent-a/exec");
    assert_eq!(hits[1].body["timeout_secs"], 5);
}

#[tokio::test(flavor = "multi_thread")]
async fn pool_only_returns_404_agent_not_found_without_fallback() {
    let aws = FakeAws::default();
    aws.with(ec2_agent(AGENT_ID, "agent-a"));
    let pool = FakePool::default();
    pool.set_exec_error(StatusCode::NOT_FOUND, "AgentNotFound", "missing in pool");
    let ec2_url = serve(&aws).await;
    let sts_url = serve_sts().await;
    let pool_url = serve_pool(&pool).await;
    let drv = pool_driver(&ec2_url, &sts_url, &pool_url, None, None);
    let err = drv.unit_status("agent-a", "agentd").await.unwrap_err();
    let expected =
        DriverError::Api { code: "AgentNotFound".into(), message: "missing in pool".into() };
    assert_eq!(err, expected);
    assert!(!err.is_outage());
    assert_eq!(aws.actions(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn hybrid_list_merges_with_pool_precedence_and_exec_falls_back_on_404() {
    let aws = FakeAws::default();
    aws.with(ec2_agent("i-00000000000000010", "agent-both"));
    aws.with(ec2_agent(AGENT_ID, "agent-ec2"));
    *aws.stdout.lock().unwrap() = "ec2-tail".into();
    let pool = FakePool::default();
    pool.with_agent("agent-both");
    pool.set_exec_error(StatusCode::NOT_FOUND, "AgentNotFound", "not in pool");
    let ec2_url = serve(&aws).await;
    let sts_url = serve_sts().await;
    let pool_url = serve_pool(&pool).await;
    let drv = pool_driver(&ec2_url, &sts_url, &pool_url, Some(AGENT_ROLE), None);
    let listed = drv.list_agents().await.unwrap();
    let names: Vec<(&str, &str)> =
        listed.iter().map(|vm| (vm.name.as_str(), vm.instance_id.as_str())).collect();
    assert_eq!(names, [("agent-both", "pool:agent-both"), ("agent-ec2", AGENT_ID)]);
    let before = pool.hits().len();
    let tail = drv.journal_tail("agent-ec2", "agentd", 5).await.unwrap();
    assert_eq!(tail, "ec2-tail");
    let exec_hits = &pool.hits()[before..];
    assert_eq!(exec_hits.len(), 1);
    assert_eq!(exec_hits[0].method, "POST");
    assert_eq!(exec_hits[0].path, "/v1/agents/agent-ec2/exec");
    assert!(aws.actions().iter().any(|a| a == "AmazonSSM.SendCommand"));
}

#[tokio::test(flavor = "multi_thread")]
async fn hybrid_list_agents_fails_loud_when_ec2_or_pool_errors() {
    let pool = FakePool::default();
    pool.with_agent("agent-a");
    let pool_url = serve_pool(&pool).await;
    let sts_url = serve_sts().await;
    let bad_ec2 = failing_ec2().await;
    let drv = pool_driver(&bad_ec2, &sts_url, &pool_url, Some(AGENT_ROLE), None);
    assert!(drv.list_agents().await.is_err());
    let ok_ec2 = serve(&FakeAws::default()).await;
    let err_body = json!({ "code": "InternalError", "message": "boom" }).to_string();
    *pool.list_status.lock().unwrap() = Some((StatusCode::INTERNAL_SERVER_ERROR, err_body));
    let drv2 = pool_driver(&ok_ec2, &sts_url, &pool_url, Some(AGENT_ROLE), None);
    assert!(drv2.list_agents().await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn pool_error_codes_map_outage_and_timeout_without_fallback() {
    let cases = [
        (StatusCode::CONFLICT, "AgentStopped", false, false),
        (StatusCode::UNAUTHORIZED, "AccessDenied", false, false),
        (StatusCode::FORBIDDEN, "AccessDenied", false, false),
        (StatusCode::GATEWAY_TIMEOUT, "CommandTimeout", true, true),
        (StatusCode::INTERNAL_SERVER_ERROR, "InternalError", true, false),
    ];
    let sts_url = serve_sts().await;
    for (status, code, outage, is_timeout) in cases {
        let aws = FakeAws::default();
        aws.with(ec2_agent(AGENT_ID, "agent-a"));
        let pool = FakePool::default();
        pool.set_exec_error(status, code, "detail");
        let (ec2_url, pool_url) = (serve(&aws).await, serve_pool(&pool).await);
        let drv = pool_driver(&ec2_url, &sts_url, &pool_url, Some(AGENT_ROLE), None);
        let err = drv.unit_status("agent-a", "agentd").await.unwrap_err();
        assert_eq!(err.is_outage(), outage, "{code}: {err:?}");
        assert_eq!(matches!(err, DriverError::Timeout(_)), is_timeout, "{code}: {err:?}");
        assert_eq!(aws.actions(), Vec::<String>::new(), "{code} must not fall back");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn pool_exec_rejects_unsafe_agent_names() {
    let (aws, pool) = (FakeAws::default(), FakePool::default());
    let ec2_url = serve(&aws).await;
    let sts_url = serve_sts().await;
    let pool_url = serve_pool(&pool).await;
    let drv = pool_driver(&ec2_url, &sts_url, &pool_url, None, None);
    for bad in ["", " ", ".", "..", "a/b", "a?b", "a#b"] {
        let err = drv.unit_status(bad, "agentd").await.unwrap_err();
        assert!(matches!(err, DriverError::Refused(_)), "{bad:?}: {err:?}");
    }
    assert_eq!(pool.hits().len(), 0);
}

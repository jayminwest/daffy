//! Optional HTTP agent-pool client for durable-agent supervision on
//! `Driver::Aws`. When configured, `list_agents` and remote commands go to
//! the pool daemon first; if an IAM agent role ARN is also configured,
//! `list_agents` merges EC2 durable agents (fail-loud on either error) and
//! commands fall back to EC2 + SSM only on `404 AgentNotFound`.
//!
//! Ephemeral procedure passes are unaffected and stay on EC2.

use std::collections::HashSet;
use std::fmt;
use std::io::ErrorKind;
use std::path::Path;
use std::time::Duration;

use daffy_core::fleet::vm_driver::{AgentVm, CommandOutput};
use serde::{Deserialize, Serialize};

use super::DriverError;

/// The credential's name in `$CREDENTIALS_DIRECTORY` (`LoadCredential=`).
pub const CREDENTIAL: &str = "pool-token";
/// Extra seconds added to the client HTTP timeout so the pool daemon can
/// return `504 CommandTimeout` before the socket times out locally.
const HTTP_TIMEOUT_GRACE: Duration = Duration::from_secs(5);
/// Maximum characters copied from a non-JSON error body into an API message.
const ERROR_PREVIEW_CHARS: usize = 300;
/// Error code for a durable agent not managed by the pool.
pub(super) const AGENT_NOT_FOUND: &str = "AgentNotFound";
/// Error code returned by the pool daemon when a command exceeds its timeout.
const COMMAND_TIMEOUT: &str = "CommandTimeout";

/// Bearer token sent to the agent pool daemon. Its `Debug` is redacted.
#[derive(Clone, PartialEq, Eq)]
pub struct PoolToken(String);

impl PoolToken {
    /// A token from `raw`, trimmed; `None` when it is blank.
    #[must_use]
    pub fn new(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() { None } else { Some(Self(trimmed.to_owned())) }
    }

    /// The token text, for the `Authorization: Bearer` header only.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for PoolToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PoolToken(<redacted>)")
    }
}

/// Loads the pool bearer token fail-closed from `file`
/// (`--aws-agent-pool-token-file`), or `$CREDENTIALS_DIRECTORY/pool-token`.
///
/// - When `file` is given, it must exist, be readable, and be non-blank.
/// - Otherwise, an absent `$CREDENTIALS_DIRECTORY/pool-token` is `Ok(None)`;
///   an existing file that is unreadable or blank stops startup.
/// - Errors name the path and never include any byte of the token.
///
/// # Errors
///
/// A token file that cannot be read or is empty after trimming.
pub fn load_token(
    file: Option<&Path>,
    credentials: Option<&Path>,
) -> Result<Option<PoolToken>, String> {
    if let Some(path) = file {
        return read_token(path, "--aws-agent-pool-token-file").map(Some);
    }
    let Some(dir) = credentials else { return Ok(None) };
    let path = dir.join(CREDENTIAL);
    match std::fs::read_to_string(&path) {
        Ok(text) => parse_token(&path, CREDENTIAL, &text).map(Some),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(read_error(&path, CREDENTIAL, &e)),
    }
}

fn read_token(path: &Path, label: &str) -> Result<PoolToken, String> {
    let text = std::fs::read_to_string(path).map_err(|e| read_error(path, label, &e))?;
    parse_token(path, label, &text)
}

fn parse_token(path: &Path, label: &str, text: &str) -> Result<PoolToken, String> {
    PoolToken::new(text).ok_or_else(|| {
        format!(
            "fleetd: agent pool token file {} ({label}) is empty\nhint: write the bearer token",
            path.display()
        )
    })
}

fn read_error(path: &Path, label: &str, error: &std::io::Error) -> String {
    format!(
        "fleetd: cannot read agent pool token file {} ({label}): {error}\nhint: make it a file \
         fleetd can read holding the bearer token",
        path.display()
    )
}

/// Validates an agent-pool base URL (`http` or `https`, host present, no userinfo).
///
/// # Errors
///
/// A string naming `flag` when `raw` is not a valid `http`/`https` base URL.
pub(super) fn check_url(raw: &str, flag: &str) -> Result<reqwest::Url, String> {
    let url = reqwest::Url::parse(raw).map_err(|_| format!("{flag} is not a valid URL"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!("{flag} must use http or https"));
    }
    if url.host_str().is_none() {
        return Err(format!("{flag} must include a host"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(format!("{flag} must not contain userinfo"));
    }
    Ok(url)
}

/// Validates the optional `agent_pool_url` field of `AwsConfig`.
pub(super) fn validate_config(url: Option<&str>) -> Result<(), DriverError> {
    if let Some(raw) = url {
        check_url(raw, "agent_pool_url").map_err(DriverError::Config)?;
    }
    Ok(())
}

/// Whether `error` is a `404 AgentNotFound` from the pool daemon.
pub(super) fn is_agent_not_found(error: &DriverError) -> bool {
    matches!(error, DriverError::Api { code, .. } if code == AGENT_NOT_FOUND)
}

/// Merges `ec2` durable agents into `pool`, keeping pool entries on name match.
pub(super) fn merge_agents(mut pool: Vec<AgentVm>, ec2: Vec<AgentVm>) -> Vec<AgentVm> {
    let seen: HashSet<String> = pool.iter().map(|vm| vm.name.clone()).collect();
    for vm in ec2 {
        if !seen.contains(&vm.name) {
            pool.push(vm);
        }
    }
    pool
}

/// Lists durable agents managed by the pool (`GET /v1/agents`).
pub(super) async fn list_agents(
    http: &reqwest::Client,
    base_url: &str,
    token: Option<&PoolToken>,
) -> Result<Vec<AgentVm>, DriverError> {
    let url = build_url(base_url, &["v1", "agents"])?;
    let mut request = http.get(url);
    if let Some(tok) = token {
        request = request.bearer_auth(tok.expose());
    }
    let text = send_pool_text(request).await?;
    serde_json::from_str(&text)
        .map_err(|e| DriverError::Parse(format!("agent-pool list answer is not JSON: {e}")))
}

#[derive(Serialize)]
struct ExecRequest<'a> {
    command: &'a str,
    timeout_secs: u64,
}

#[derive(Deserialize)]
struct ExecResponse {
    code: i64,
    #[serde(default)]
    stdout: String,
    #[serde(default)]
    stderr: String,
}

/// Runs `command` on `agent` through the pool (`POST /v1/agents/{name}/exec`).
pub(super) async fn exec(
    http: &reqwest::Client,
    base_url: &str,
    token: Option<&PoolToken>,
    agent: &str,
    command: &str,
    timeout: Duration,
) -> Result<CommandOutput, DriverError> {
    check_agent_name(agent)?;
    let url = build_url(base_url, &["v1", "agents", agent, "exec"])?;
    let timeout_secs = timeout_secs_ceil(timeout);
    let body = ExecRequest { command, timeout_secs };
    let payload = serde_json::to_vec(&body)
        .map_err(|e| DriverError::Config(format!("bad agent-pool exec payload: {e}")))?;
    let http_timeout = timeout.saturating_add(HTTP_TIMEOUT_GRACE);
    let mut request = http
        .post(url)
        .header("content-type", "application/json")
        .timeout(http_timeout)
        .body(payload);
    if let Some(tok) = token {
        request = request.bearer_auth(tok.expose());
    }
    let text = send_pool_text(request).await?;
    let parsed: ExecResponse = serde_json::from_str(&text)
        .map_err(|e| DriverError::Parse(format!("agent-pool exec answer is not JSON: {e}")))?;
    Ok(CommandOutput { code: parsed.code, stdout: parsed.stdout, stderr: parsed.stderr })
}

/// Rounds `timeout` up to whole seconds, with a minimum of `1`.
pub(super) fn timeout_secs_ceil(timeout: Duration) -> u64 {
    timeout.as_secs().saturating_add(u64::from(timeout.subsec_nanos() > 0)).max(1)
}

fn check_agent_name(agent: &str) -> Result<(), DriverError> {
    let invalid = agent.trim().is_empty()
        || agent == "."
        || agent == ".."
        || agent.contains(['/', '\\', '?', '#']);
    if invalid {
        return Err(DriverError::Refused(format!("invalid agent name {agent:?}")));
    }
    Ok(())
}

fn build_url(base_url: &str, segments: &[&str]) -> Result<reqwest::Url, DriverError> {
    let mut url = check_url(base_url, "agent_pool_url").map_err(DriverError::Config)?;
    let mut path = url
        .path_segments_mut()
        .map_err(|()| DriverError::Config("agent_pool_url cannot be a base URL".into()))?;
    path.pop_if_empty();
    for segment in segments {
        path.push(segment);
    }
    drop(path);
    Ok(url)
}

async fn send_pool_text(request: reqwest::RequestBuilder) -> Result<String, DriverError> {
    let response = request.send().await.map_err(transport_error)?;
    let status = response.status();
    let text = response.text().await.map_err(transport_error)?;
    if status.is_success() { Ok(text) } else { Err(pool_api_error(status.as_u16(), &text)) }
}

fn transport_error(error: reqwest::Error) -> DriverError {
    let is_timeout = error.is_timeout();
    let detail = format!("agent-pool request failed: {}", error.without_url());
    if is_timeout { DriverError::Timeout(detail) } else { DriverError::Transport(detail) }
}

#[derive(Deserialize)]
struct PoolErrorBody {
    #[serde(default)]
    code: String,
    #[serde(default)]
    message: String,
}

/// Parses a pool daemon error response (`{"code": "...", "message": "..."}`).
/// `504` and `CommandTimeout` become [`DriverError::Timeout`].
pub(super) fn pool_api_error(status: u16, text: &str) -> DriverError {
    let parsed = serde_json::from_str::<PoolErrorBody>(text).ok();
    let (code, message) = match parsed {
        Some(body) if !body.code.is_empty() => (body.code, body.message),
        Some(body) if !body.message.is_empty() => (format!("http_{status}"), body.message),
        _ => (format!("http_{status}"), text.trim().chars().take(ERROR_PREVIEW_CHARS).collect()),
    };
    if status == 504 || code == COMMAND_TIMEOUT {
        let detail =
            if message.is_empty() { "agent-pool command timed out".into() } else { message };
        return DriverError::Timeout(detail);
    }
    DriverError::Api { code, message }
}

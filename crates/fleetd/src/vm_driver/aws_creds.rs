//! AWS credential acquisition for `Driver::Aws` (`fleetd/self-hosted.md`,
//! "AWS driver contract (`Driver::Aws`)"): base credentials from the
//! environment or EC2 `IMDSv2`, and cross-account STS `AssumeRole` for the
//! agent and pass roles, each cached until shortly before expiry.

use std::fmt;
use std::sync::Arc;

use daffy_core::Clock;

use super::DriverError;
use super::aws::send_text;
use super::aws_sigv4::{AwsCredentials, SignInput, encode_form, host_header, sign_aws_request};
use super::aws_xml::element_text;

/// Credentials are refreshed this many seconds before they expire.
pub const REFRESH_MARGIN_SECS: i64 = 300;
/// The EC2 Instance Metadata Service endpoint used when none is configured.
pub const DEFAULT_IMDS_ENDPOINT: &str = "http://169.254.169.254";
/// Lifetime of an `IMDSv2` session token, in seconds.
pub const IMDS_TOKEN_TTL_SECS: &str = "21600";
/// STS Query API version.
const STS_VERSION: &str = "2011-06-15";
/// The form content type of the Query API.
const FORM_TYPE: &str = "application/x-www-form-urlencoded";
/// The `IMDSv2` session token header.
const TOKEN_HEADER: &str = "X-aws-ec2-metadata-token";
/// The `IMDSv2` session token TTL header.
const TTL_HEADER: &str = "X-aws-ec2-metadata-token-ttl-seconds";

/// Which role a credential request is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoleScope {
    /// Durable-agent supervision: EC2 describe and SSM Run Command.
    Agent,
    /// Ephemeral pass launch, describe and termination.
    Pass,
}

impl RoleScope {
    /// The STS `RoleSessionName` of this scope.
    #[must_use]
    pub const fn session_name(self) -> &'static str {
        match self {
            Self::Agent => "daffy-fleetd-agent",
            Self::Pass => "daffy-fleetd-pass",
        }
    }
}

/// Credentials with the Unix second at which they expire.
#[derive(Debug, Clone)]
pub struct CachedCredentials {
    /// The credentials.
    pub creds: AwsCredentials,
    /// Expiry in Unix seconds; `None` for static credentials that never expire.
    pub expires_at_unix: Option<i64>,
}

impl CachedCredentials {
    /// Whether the credentials are still valid at `now_secs` (Unix seconds),
    /// with [`REFRESH_MARGIN_SECS`] to spare.
    #[must_use]
    pub fn is_fresh(&self, now_secs: i64) -> bool {
        self.expires_at_unix.is_none_or(|limit| now_secs < limit - REFRESH_MARGIN_SECS)
    }
}

/// Where the base (unassumed) credentials come from.
#[derive(Debug, Clone)]
pub enum BaseSource {
    /// Fixed credentials: the environment, or tests.
    Static(AwsCredentials),
    /// EC2 `IMDSv2` at `endpoint`.
    Imds {
        /// Base URL of the metadata service.
        endpoint: String,
    },
}

/// The roles to assume and where to assume them.
#[derive(Debug, Clone)]
pub struct RoleConfig {
    /// AWS region, for example `us-east-1`.
    pub region: String,
    /// IAM role ARN for [`RoleScope::Agent`]; `None` uses the base credentials.
    pub agent_role_arn: Option<String>,
    /// IAM role ARN for [`RoleScope::Pass`]; `None` uses the base credentials.
    pub pass_role_arn: Option<String>,
    /// Override of the STS endpoint (tests and local fakes).
    pub sts_endpoint: Option<String>,
}

impl RoleConfig {
    /// The role ARN configured for `scope`, if any.
    #[must_use]
    pub fn role_arn(&self, scope: RoleScope) -> Option<&str> {
        match scope {
            RoleScope::Agent => self.agent_role_arn.as_deref(),
            RoleScope::Pass => self.pass_role_arn.as_deref(),
        }
    }

    /// The STS endpoint URL: [`RoleConfig::sts_endpoint`] when set, else
    /// `https://sts.<region>.amazonaws.com/`.
    #[must_use]
    pub fn sts_url(&self) -> String {
        self.sts_endpoint
            .clone()
            .unwrap_or_else(|| format!("https://sts.{}.amazonaws.com/", self.region))
    }
}

/// Cached credentials: one slot per role plus the base.
#[derive(Debug, Default)]
struct CredsCache {
    base: Option<CachedCredentials>,
    agent: Option<CachedCredentials>,
    pass: Option<CachedCredentials>,
}

/// Acquires base credentials (static or `IMDSv2`) and assumes the configured
/// per-scope roles through STS, caching each with its expiry.
#[derive(Clone)]
pub struct AwsCredentialsProvider {
    base_source: BaseSource,
    roles: RoleConfig,
    http: reqwest::Client,
    clock: Arc<dyn Clock>,
    state: Arc<tokio::sync::Mutex<CredsCache>>,
}

impl fmt::Debug for AwsCredentialsProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AwsCredentialsProvider")
            .field("base_source", &self.base_source)
            .field("roles", &self.roles)
            .finish_non_exhaustive()
    }
}

impl AwsCredentialsProvider {
    /// A provider over `base_source` that assumes the roles in `roles`,
    /// calling `IMDSv2` and STS with `http` and reading expiry from `clock`.
    #[must_use]
    pub fn new(
        base_source: BaseSource,
        roles: RoleConfig,
        http: reqwest::Client,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            base_source,
            roles,
            http,
            clock,
            state: Arc::new(tokio::sync::Mutex::new(CredsCache::default())),
        }
    }

    /// Credentials for `scope`: the cached role credentials while fresh,
    /// else the base credentials assumed into the scope's role (or the base
    /// credentials themselves when the scope has no role). The cache lock is
    /// never held across an `IMDSv2` or STS request.
    ///
    /// # Errors
    ///
    /// [`DriverError::Transport`], [`DriverError::Api`], [`DriverError::Parse`]
    /// or [`DriverError::Config`] when `IMDSv2` or STS fails or answers
    /// something unexpected. No secret or token appears in the message.
    pub async fn credentials_for(&self, scope: RoleScope) -> Result<AwsCredentials, DriverError> {
        let now_secs = self.clock.now().as_millis().div_euclid(1000);
        let base = self.base_credentials(now_secs).await?;
        let Some(role_arn) = self.roles.role_arn(scope) else {
            return Ok(base);
        };
        if let Some(creds) = self.cached_fresh(Some(scope), now_secs).await {
            return Ok(creds);
        }
        let assumed = self.assume_role(scope, role_arn, &base, now_secs).await?;
        let creds = assumed.creds.clone();
        let mut cache = self.state.lock().await;
        let fresher = cached_creds(&cache, scope)
            .filter(|entry| entry.is_fresh(now_secs))
            .map(|entry| entry.creds.clone());
        if let Some(fresher) = fresher {
            return Ok(fresher);
        }
        store_creds(&mut cache, scope, assumed);
        Ok(creds)
    }

    /// The cached credentials of `scope` (or the base credentials for `None`)
    /// while fresh at `now_secs`.
    async fn cached_fresh(
        &self,
        scope: Option<RoleScope>,
        now_secs: i64,
    ) -> Option<AwsCredentials> {
        let cache = self.state.lock().await;
        let entry = match scope {
            Some(scope) => cached_creds(&cache, scope),
            None => cache.base.as_ref(),
        };
        entry.filter(|entry| entry.is_fresh(now_secs)).map(|entry| entry.creds.clone())
    }

    async fn base_credentials(&self, now_secs: i64) -> Result<AwsCredentials, DriverError> {
        match &self.base_source {
            BaseSource::Static(creds) => Ok(creds.clone()),
            BaseSource::Imds { endpoint } => {
                if let Some(creds) = self.cached_fresh(None, now_secs).await {
                    return Ok(creds);
                }
                let fetched = self.imds_credentials(endpoint, now_secs).await?;
                let creds = fetched.creds.clone();
                let mut cache = self.state.lock().await;
                let fresher = cache
                    .base
                    .as_ref()
                    .filter(|entry| entry.is_fresh(now_secs))
                    .map(|entry| entry.creds.clone());
                if let Some(fresher) = fresher {
                    return Ok(fresher);
                }
                cache.base = Some(fetched);
                Ok(creds)
            }
        }
    }

    async fn imds_credentials(
        &self,
        endpoint: &str,
        now_secs: i64,
    ) -> Result<CachedCredentials, DriverError> {
        let base = endpoint.trim_end_matches('/');
        let token = self.imds_token(base).await?;
        let prefix = format!("{base}/latest/meta-data/iam/security-credentials/");
        let listing = self.imds_get(&prefix, &token).await?;
        let role = first_line(&listing)?;
        let document = self.imds_get(&format!("{prefix}{role}"), &token).await?;
        parse_imds_document(&document, now_secs)
    }

    async fn imds_token(&self, base: &str) -> Result<String, DriverError> {
        let request = self
            .http
            .put(format!("{base}/latest/api/token"))
            .header(TTL_HEADER, IMDS_TOKEN_TTL_SECS);
        let body = send_text(request, "imds").await?;
        let token = body.trim();
        if token.is_empty() {
            return Err(DriverError::Parse("IMDS token answer is empty".into()));
        }
        Ok(token.to_owned())
    }

    async fn imds_get(&self, url: &str, token: &str) -> Result<String, DriverError> {
        let request = self.http.get(url).header(TOKEN_HEADER, token);
        send_text(request, "imds").await
    }

    async fn assume_role(
        &self,
        scope: RoleScope,
        role_arn: &str,
        base: &AwsCredentials,
        now_secs: i64,
    ) -> Result<CachedCredentials, DriverError> {
        let url = reqwest::Url::parse(&self.roles.sts_url())
            .map_err(|e| DriverError::Config(format!("bad STS endpoint: {e}")))?;
        let host = host_header(&url);
        let body = encode_form(&[
            ("Action".to_owned(), "AssumeRole".to_owned()),
            ("Version".to_owned(), STS_VERSION.to_owned()),
            ("RoleArn".to_owned(), role_arn.to_owned()),
            ("RoleSessionName".to_owned(), scope.session_name().to_owned()),
        ]);
        let region = self.roles.region.as_str();
        let input = SignInput::post(&host, url.path(), region, "sts", body.as_bytes(), now_secs);
        let headers = sign_aws_request(&input, base);
        let mut request = self.http.post(url).header("content-type", FORM_TYPE);
        for (name, value) in headers {
            request = request.header(name, value);
        }
        let xml = send_text(request.body(body), "sts").await?;
        parse_assumed_credentials(&xml)
    }
}

fn cached_creds(cache: &CredsCache, scope: RoleScope) -> Option<&CachedCredentials> {
    match scope {
        RoleScope::Agent => cache.agent.as_ref(),
        RoleScope::Pass => cache.pass.as_ref(),
    }
}

fn store_creds(cache: &mut CredsCache, scope: RoleScope, creds: CachedCredentials) {
    match scope {
        RoleScope::Agent => cache.agent = Some(creds),
        RoleScope::Pass => cache.pass = Some(creds),
    }
}

fn first_line(text: &str) -> Result<&str, DriverError> {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .ok_or_else(|| DriverError::Parse("IMDS security-credentials answer is empty".into()))
}

fn json_string(doc: &serde_json::Value, key: &str) -> Result<String, DriverError> {
    let value = doc.get(key).and_then(serde_json::Value::as_str).unwrap_or_default();
    if value.is_empty() {
        return Err(DriverError::Parse(format!("IMDS credentials answer has no {key}")));
    }
    Ok(value.to_owned())
}

fn parse_imds_document(text: &str, now_secs: i64) -> Result<CachedCredentials, DriverError> {
    let doc: serde_json::Value = serde_json::from_str(text)
        .map_err(|_| DriverError::Parse("IMDS credentials answer is not JSON".into()))?;
    let code = doc.get("Code").and_then(serde_json::Value::as_str);
    if let Some(code) = code.filter(|code| *code != "Success") {
        return Err(DriverError::Api {
            code: "ImdsCredentialsError".to_owned(),
            message: format!("IMDS credentials answer has Code {code}"),
        });
    }
    let access_key_id = json_string(&doc, "AccessKeyId")?;
    let secret_access_key = json_string(&doc, "SecretAccessKey")?;
    let session_token = doc
        .get("Token")
        .and_then(serde_json::Value::as_str)
        .filter(|token| !token.is_empty())
        .map(str::to_owned);
    let expires_at_unix = parse_rfc3339_unix(&json_string(&doc, "Expiration")?)
        .ok_or_else(|| DriverError::Parse("IMDS credentials Expiration is not RFC 3339".into()))?;
    if expires_at_unix <= now_secs {
        return Err(DriverError::Parse("IMDS credentials are expired".into()));
    }
    let creds = AwsCredentials { access_key_id, secret_access_key, session_token };
    Ok(CachedCredentials { creds, expires_at_unix: Some(expires_at_unix) })
}

fn parse_assumed_credentials(xml: &str) -> Result<CachedCredentials, DriverError> {
    let access_key_id = required_text(xml, "AccessKeyId")?;
    let secret_access_key = required_text(xml, "SecretAccessKey")?;
    let session_token = required_text(xml, "SessionToken")?;
    let expires_at_unix = parse_rfc3339_unix(&required_text(xml, "Expiration")?)
        .ok_or_else(|| DriverError::Parse("STS Credentials Expiration is not RFC 3339".into()))?;
    let creds =
        AwsCredentials { access_key_id, secret_access_key, session_token: Some(session_token) };
    Ok(CachedCredentials { creds, expires_at_unix: Some(expires_at_unix) })
}

fn required_text(xml: &str, tag: &str) -> Result<String, DriverError> {
    let value = element_text(xml, tag).unwrap_or_default();
    if value.trim().is_empty() {
        return Err(DriverError::Parse(format!("STS AssumeRole answer has no {tag}")));
    }
    Ok(value)
}

/// Parses an RFC 3339 timestamp (`YYYY-MM-DDTHH:MM:SS` with optional
/// fractional seconds and `Z` or `±HH:MM`) into Unix seconds.
#[must_use]
pub fn parse_rfc3339_unix(text: &str) -> Option<i64> {
    let (date, rest) = text.split_once('T')?;
    let (time, zone) = split_zone(rest)?;
    let (year, month, day) = parse_date(date)?;
    let (hour, minute, second) = parse_time(time)?;
    let offset = parse_offset(zone)?;
    let within_day = i64::from(hour) * 3_600 + i64::from(minute) * 60 + i64::from(second);
    let unix_days = days_from_civil(year, month, day);
    unix_days.checked_mul(86_400)?.checked_add(within_day)?.checked_sub(offset)
}

fn split_zone(rest: &str) -> Option<(&str, &str)> {
    if let Some(time) = rest.strip_suffix('Z') {
        return Some((time, "Z"));
    }
    let zone_at = rest.rfind(['+', '-'])?;
    Some(rest.split_at(zone_at))
}

fn parse_date(text: &str) -> Option<(i64, u32, u32)> {
    let bytes = text.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let year = i64::from(digits(&bytes[0..4])?);
    let month = digits(&bytes[5..7])?;
    let day = digits(&bytes[8..10])?;
    if !(1..=12).contains(&month) || day == 0 || day > days_in_month(year, month) {
        return None;
    }
    Some((year, month, day))
}

fn parse_time(text: &str) -> Option<(u32, u32, u32)> {
    let (whole, fraction) = text.split_at_checked(8)?;
    if !fraction.is_empty() {
        let suffix = fraction.strip_prefix('.')?;
        if suffix.is_empty() || !suffix.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
    }
    let bytes = whole.as_bytes();
    if bytes[2] != b':' || bytes[5] != b':' {
        return None;
    }
    let hour = digits(&bytes[0..2])?;
    let minute = digits(&bytes[3..5])?;
    let second = digits(&bytes[6..8])?;
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    Some((hour, minute, second))
}

fn parse_offset(zone: &str) -> Option<i64> {
    if zone == "Z" {
        return Some(0);
    }
    let bytes = zone.as_bytes();
    if bytes.len() != 6 || bytes[3] != b':' || !matches!(bytes[0], b'+' | b'-') {
        return None;
    }
    let hour = digits(&bytes[1..3])?;
    let minute = digits(&bytes[4..6])?;
    if hour > 23 || minute > 59 {
        return None;
    }
    let sign = if bytes[0] == b'-' { -1 } else { 1 };
    let offset = i64::from(hour) * 3_600 + i64::from(minute) * 60;
    Some(sign * offset)
}

fn digits(bytes: &[u8]) -> Option<u32> {
    let mut value = 0_u32;
    for &digit in bytes {
        if !digit.is_ascii_digit() {
            return None;
        }
        value = value * 10 + u32::from(digit - b'0');
    }
    Some(value)
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

/// Howard Hinnant's `days_from_civil`: days since 1970-01-01 of the
/// proleptic Gregorian `(year, month, day)`.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let month = i64::from(month);
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy_num = (153 * mp + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy_num;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
#[path = "aws_creds_tests.rs"]
mod tests;

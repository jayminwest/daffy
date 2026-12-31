//! Pure AWS Signature Version 4 signing for the EC2 Query API and the SSM
//! JSON 1.1 API (`fleetd/self-hosted.md`, "AWS driver contract
//! (`Driver::Aws`)"): no SDK, only `ring::hmac` and `daffy_core`'s SHA-256.

use std::fmt;

use daffy_core::fleet::machines::{hex_encode, sha256_hex};
use ring::hmac;

/// AWS credentials for signing: a long-term key pair, or temporary
/// credentials with a session token.
#[derive(Clone, PartialEq, Eq)]
pub struct AwsCredentials {
    /// Access key id (it appears in the `Authorization` header).
    pub access_key_id: String,
    /// Secret access key; never logged.
    pub secret_access_key: String,
    /// Session token of temporary credentials; never logged.
    pub session_token: Option<String>,
}

impl fmt::Debug for AwsCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AwsCredentials")
            .field("access_key_id", &self.access_key_id)
            .field("secret_access_key", &"<redacted>")
            .field("session_token", &self.session_token.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// One AWS request to sign: a Query API form `POST` or a JSON 1.1 `POST`.
#[derive(Debug, Clone)]
pub struct SignInput<'a> {
    /// HTTP method (`POST`).
    pub method: &'a str,
    /// `Host` header value, for example `ec2.us-east-1.amazonaws.com`.
    pub host: &'a str,
    /// Request path, unencoded (`/`).
    pub path: &'a str,
    /// Canonical query string; empty for the Query API's form `POST`.
    pub query: &'a str,
    /// AWS region, for example `us-east-1`.
    pub region: &'a str,
    /// AWS service, for example `ec2`, `ssm` or `sts`.
    pub service: &'a str,
    /// Request body bytes (the form-encoded parameters or the JSON body).
    pub body: &'a [u8],
    /// Request time in Unix seconds.
    pub unix_secs: i64,
    /// Extra headers to sign and send, for example `x-amz-target`; names
    /// are lowercased and values trimmed in the signature, and each must
    /// not repeat a header [`sign_aws_request`] already sets.
    pub headers: &'a [(&'a str, &'a str)],
}

/// Signs `input` with AWS Signature Version 4 and returns the headers to
/// send: `Host`, `X-Amz-Date`, `X-Amz-Security-Token` (when `creds` has a
/// session token), `X-Amz-Content-Sha256`, every header of `input.headers`
/// (value trimmed) and `Authorization`.
///
/// The canonical headers and `SignedHeaders` hold the lowercased names
/// sorted by name, so `x-amz-target` sorts after `x-amz-security-token`.
#[must_use]
pub fn sign_aws_request(input: &SignInput<'_>, creds: &AwsCredentials) -> Vec<(String, String)> {
    let (amz_date, date_stamp) = format_amz_date(input.unix_secs);
    let payload_hash = sha256_hex(input.body);
    let canonical_uri = uri_encode(input.path, false);
    let token = creds.session_token.as_deref();
    let (header_block, signed) = canonical_headers(input, &amz_date, &payload_hash, token);
    let canonical_request = format!(
        "{}\n{canonical_uri}\n{}\n{header_block}\n{signed}\n{payload_hash}",
        input.method, input.query
    );
    let scope = format!("{date_stamp}/{}/{}/aws4_request", input.region, input.service);
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        sha256_hex(canonical_request.as_bytes())
    );
    let key = signing_key(&creds.secret_access_key, &date_stamp, input.region, input.service);
    let signature = hex_encode(&hmac_bytes(&key, string_to_sign.as_bytes()));
    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed}, Signature={signature}",
        creds.access_key_id
    );
    response_headers(input, &amz_date, &payload_hash, token, authorization)
}

/// The `X-Amz-Date` stamp (`YYYYMMDDTHHMMSSZ`) and its date
/// (`YYYYMMDD`) for `unix_secs` (Unix seconds), in UTC.
#[must_use]
pub fn format_amz_date(unix_secs: i64) -> (String, String) {
    let epoch_days = unix_secs.div_euclid(86_400);
    let rem = unix_secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(epoch_days);
    let (hour, minute, second) = (rem / 3_600, (rem % 3_600) / 60, rem % 60);
    let date_stamp = format!("{year:04}{month:02}{day:02}");
    let amz_date = format!("{date_stamp}T{hour:02}{minute:02}{second:02}Z");
    (amz_date, date_stamp)
}

/// Howard Hinnant's `civil_from_days`: the proleptic Gregorian
/// `(year, month, day)` of `epoch_days` since 1970-01-01.
fn civil_from_days(epoch_days: i64) -> (i64, i64, i64) {
    let shifted = epoch_days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let mp = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    (year, month, day)
}

/// AWS `SigV4` URI encoding: `A-Za-z0-9-_.~` unchanged, every other byte
/// as uppercase `%XX`; `/` unchanged when `encode_slash` is false.
#[must_use]
pub fn uri_encode(input: &str, encode_slash: bool) -> String {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        let unreserved = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~');
        if unreserved || (b == b'/' && !encode_slash) {
            out.push(char::from(b));
        } else {
            out.push('%');
            out.push(char::from(DIGITS[usize::from(b >> 4)]));
            out.push(char::from(DIGITS[usize::from(b & 0x0f)]));
        }
    }
    out
}

fn canonical_headers(
    input: &SignInput<'_>,
    amz_date: &str,
    payload_hash: &str,
    token: Option<&str>,
) -> (String, String) {
    let mut pairs = vec![
        ("host".to_owned(), input.host.to_owned()),
        ("x-amz-content-sha256".to_owned(), payload_hash.to_owned()),
        ("x-amz-date".to_owned(), amz_date.to_owned()),
    ];
    if let Some(token) = token {
        pairs.push(("x-amz-security-token".to_owned(), token.to_owned()));
    }
    for &(name, value) in input.headers {
        pairs.push((name.to_ascii_lowercase(), value.trim().to_owned()));
    }
    pairs.sort_by(|a, b| a.0.cmp(&b.0));
    let lines: Vec<String> = pairs.iter().map(|(name, value)| format!("{name}:{value}")).collect();
    let mut block = lines.join("\n");
    block.push('\n');
    let signed = pairs.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>().join(";");
    (block, signed)
}

fn signing_key(secret: &str, date_stamp: &str, region: &str, service: &str) -> [u8; 32] {
    let prefixed = format!("AWS4{secret}");
    let date_key = hmac_bytes(prefixed.as_bytes(), date_stamp.as_bytes());
    let region_key = hmac_bytes(&date_key, region.as_bytes());
    let service_key = hmac_bytes(&region_key, service.as_bytes());
    hmac_bytes(&service_key, b"aws4_request")
}

fn hmac_bytes(key: &[u8], data: &[u8]) -> [u8; 32] {
    let signing = hmac::Key::new(hmac::HMAC_SHA256, key);
    let tag = hmac::sign(&signing, data);
    let mut out = [0_u8; 32];
    out.copy_from_slice(tag.as_ref());
    out
}

fn response_headers(
    input: &SignInput<'_>,
    amz_date: &str,
    payload_hash: &str,
    token: Option<&str>,
    authorization: String,
) -> Vec<(String, String)> {
    let mut headers = vec![
        ("Host".to_owned(), input.host.to_owned()),
        ("X-Amz-Date".to_owned(), amz_date.to_owned()),
    ];
    if let Some(token) = token {
        headers.push(("X-Amz-Security-Token".to_owned(), token.to_owned()));
    }
    headers.push(("X-Amz-Content-Sha256".to_owned(), payload_hash.to_owned()));
    for &(name, value) in input.headers {
        headers.push((name.to_owned(), value.trim().to_owned()));
    }
    headers.push(("Authorization".to_owned(), authorization));
    headers
}

impl<'a> SignInput<'a> {
    /// A `POST` to `path` on `host` for `service` in `region` at
    /// `unix_secs`, with no query string or extra headers (the Query
    /// API's form `POST`).
    #[must_use]
    pub fn post(
        host: &'a str,
        path: &'a str,
        region: &'a str,
        service: &'a str,
        body: &'a [u8],
        unix_secs: i64,
    ) -> Self {
        Self {
            method: "POST",
            host,
            path,
            query: "",
            region,
            service,
            body,
            unix_secs,
            headers: &[],
        }
    }

    /// Signs and sends `headers` as well (for example `x-amz-target`).
    #[must_use]
    pub fn with_headers(mut self, headers: &'a [(&'a str, &'a str)]) -> Self {
        self.headers = headers;
        self
    }
}

/// The `Host` header of `url`: its host, and its port when not the
/// scheme's default.
#[must_use]
pub fn host_header(url: &reqwest::Url) -> String {
    let host = url.host_str().unwrap_or_default();
    url.port().map_or_else(|| host.to_owned(), |port| format!("{host}:{port}"))
}

/// The `application/x-www-form-urlencoded` body of `params`: each key and
/// value `SigV4`-encoded, joined with `&` in order.
#[must_use]
pub fn encode_form(params: &[(String, String)]) -> String {
    params
        .iter()
        .map(|(key, value)| format!("{}={}", uri_encode(key, true), uri_encode(value, true)))
        .collect::<Vec<_>>()
        .join("&")
}

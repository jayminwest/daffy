//! fleetd's chat API through the `fleetd` peer integration
//! (`agentd/channels/web.md`, "Outbound"): send, verify, upload and the
//! attachment download. The VM holds no chat credential (R1).

use std::time::Duration;

use daffy_core::control::ErrorBody;
use daffy_core::fleet::inbound::answered;
use serde_json::{Value, json};

use crate::machine_auth::{self, MachineSigner};

/// One call waits at most this long: an upload is up to 20 MB.
const TIMEOUT: Duration = Duration::from_mins(2);
/// Retries of a 429 or a 5xx from the edge, inside the step.
const RETRIES: u32 = 3;
/// The first wait between retries of a 5xx: doubled each time.
const FIRST_BACKOFF: Duration = Duration::from_secs(1);
/// The longest wait between retries.
const MAX_BACKOFF: Duration = Duration::from_mins(1);
/// The longest `Retry-After` the adapter waits.
const MAX_RETRY_AFTER: u64 = 60;

/// `{error, code, hint}`: fleetd refused the call (`fleetd/chat.md`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Refusal {
    pub error: String,
    pub code: String,
    pub hint: Option<String>,
}

impl Refusal {
    fn of(e: ErrorBody) -> Self {
        Self { error: e.error, code: e.code, hint: e.hint }
    }
}

/// A failed call, as the model reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ApiError {
    /// HTTP 404 from the edge: no `fleetd` integration for this VM.
    NoIntegration,
    /// fleetd's refusal.
    Refused(Refusal),
    /// Another failure: the proxy's or fleetd's answer, or no answer.
    Other(String),
}

/// fleetd's chat API at `--fleetd`.
#[derive(Debug, Clone)]
pub(super) struct Api {
    http: reqwest::Client,
    base: Option<String>,
    /// Signs fleetd `:8081` calls when `--machine-key` is set.
    signer: Option<MachineSigner>,
}

impl Api {
    /// The API at `base` (`--fleetd`, without a trailing `/`); `None`:
    /// agentd has no `--fleetd`, so every call is [`ApiError::NoIntegration`].
    pub(super) fn new(base: Option<&str>) -> Self {
        let http = reqwest::Client::builder()
            .timeout(TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_default();
        Self { http, base: base.map(|u| u.trim_end_matches('/').to_owned()), signer: None }
    }

    /// Sets the machine signer for fleetd's `:8081` plane.
    pub(super) fn with_signer(mut self, signer: Option<MachineSigner>) -> Self {
        self.signer = signer;
        self
    }

    fn url(&self, path: &str) -> Result<String, ApiError> {
        let base = self.base.as_deref().ok_or(ApiError::NoIntegration)?;
        Ok(format!("{base}{path}"))
    }

    /// `req` with the five signed headers when a machine key is configured.
    fn signed(
        &self,
        req: reqwest::RequestBuilder,
        method: &reqwest::Method,
        url: &str,
        body: &[u8],
    ) -> Result<reqwest::RequestBuilder, ApiError> {
        machine_auth::sign(self.signer.as_ref(), req, method, url, body)
            .map_err(|e| ApiError::Other(e.to_string()))
    }

    /// Sends the request `build` makes. A 429 waits its `Retry-After` and a
    /// 5xx a doubled backoff, up to [`RETRIES`] times: the edge's 502, 503
    /// and 504 included. Gives the last answer.
    async fn request(
        &self,
        build: impl Fn() -> Result<reqwest::RequestBuilder, ApiError>,
    ) -> Result<reqwest::Response, ApiError> {
        let mut tries = 0;
        let mut backoff = FIRST_BACKOFF;
        loop {
            let res = build()?.send().await.map_err(|e| {
                ApiError::Other(format!("cannot reach fleetd: {}", e.without_url()))
            })?;
            let status = res.status().as_u16();
            let retry = status == 429 || (500..600).contains(&status);
            if !retry || tries >= RETRIES {
                return Ok(res);
            }
            tries += 1;
            let wait = if status == 429 {
                retry_after(&res)
            } else {
                let wait = backoff;
                backoff = (backoff * 2).min(MAX_BACKOFF);
                wait
            };
            tokio::time::sleep(wait).await;
        }
    }

    /// `POST /v1/chat/send {place, text, blobs, key}`: `{id, conv}`; gives
    /// the message's id.
    pub(super) async fn send(
        &self,
        conv: &str,
        thread: Option<i64>,
        text: &str,
        blobs: &[String],
        key: &str,
    ) -> Result<String, ApiError> {
        let url = self.url("/v1/chat/send")?;
        let mut place = json!({"conv": conv});
        if let Some(root) = thread {
            place["thread"] = json!(root);
        }
        let body = json!({"place": place, "text": text, "blobs": blobs, "key": key}).to_string();
        let res = self
            .request(|| {
                let req = self.http.post(url.as_str()).header("content-type", "application/json");
                let req = self.signed(req, &reqwest::Method::POST, &url, body.as_bytes())?;
                Ok(req.body(body.clone()))
            })
            .await?;
        let v = reply("the send", res).await?;
        match v["id"].as_i64() {
            Some(id) => Ok(id.to_string()),
            None => Err(ApiError::Other("fleetd's send gave no message id".to_owned())),
        }
    }

    /// `POST /v1/chat/verify {key}`: `Some(id)` when the key committed (the
    /// key itself when fleetd gives no id), `None` when it did not.
    pub(super) async fn verify(&self, key: &str) -> Result<Option<String>, ApiError> {
        let url = self.url("/v1/chat/verify")?;
        let body = json!({"key": key}).to_string();
        let res = self
            .request(|| {
                let req = self.http.post(url.as_str()).header("content-type", "application/json");
                let req = self.signed(req, &reqwest::Method::POST, &url, body.as_bytes())?;
                Ok(req.body(body.clone()))
            })
            .await?;
        let v = reply("the verify", res).await?;
        match v["happened"].as_bool() {
            Some(true) => {
                let id = v["id"].as_i64().map_or_else(|| key.to_owned(), |id| id.to_string());
                Ok(Some(id))
            }
            Some(false) => Ok(None),
            None => Err(ApiError::Other("fleetd's verify gave no happened".to_owned())),
        }
    }

    /// `POST /v1/chat/blob` with the raw bytes, `Content-Type` and
    /// `X-Daffy-Filename`: the stored blob's hash.
    pub(super) async fn upload(
        &self,
        name: &str,
        mime: &str,
        bytes: &[u8],
    ) -> Result<String, ApiError> {
        let url = self.url("/v1/chat/blob")?;
        let header = header_name(name);
        let res = self
            .request(|| {
                let req = self
                    .http
                    .post(url.as_str())
                    .header("content-type", mime)
                    .header("x-daffy-filename", header.clone());
                let req = self.signed(req, &reqwest::Method::POST, &url, bytes)?;
                Ok(req.body(bytes.to_vec()))
            })
            .await?;
        let v = reply("the upload", res).await?;
        match v["hash"].as_str() {
            Some(hash) => Ok(hash.to_owned()),
            None => Err(ApiError::Other("fleetd's upload gave no hash".to_owned())),
        }
    }

    /// `GET /v1/chat/blob/<hash>`: the response, streamed by the caller.
    /// No retry here: `inbound::fetch` retries the download.
    pub(super) async fn blob(&self, hash: &str) -> Result<reqwest::Response, ApiError> {
        let url = self.url(&format!("/v1/chat/blob/{hash}"))?;
        let req = self.signed(self.http.get(url.as_str()), &reqwest::Method::GET, &url, b"")?;
        req.send()
            .await
            .map_err(|e| ApiError::Other(format!("cannot reach fleetd: {}", e.without_url())))
    }
}

/// One JSON call about `doing` ("the send"): a 404 that is not a refusal
/// is [`ApiError::NoIntegration`]; `{error, code, hint}` is
/// [`ApiError::Refused`]; another failed answer is [`ApiError::Other`]
/// with [`answered`], naming the integration proxy for its 502, 503 and
/// 504.
async fn reply(doing: &str, res: reqwest::Response) -> Result<Value, ApiError> {
    let status = res.status().as_u16();
    let body = res.text().await.map_err(|e| ApiError::Other(e.to_string()))?;
    let value: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    if !(200..300).contains(&status) {
        if let Some(e) = ErrorBody::of(&value) {
            return Err(ApiError::Refused(Refusal::of(e)));
        }
        if status == 404 {
            return Err(ApiError::NoIntegration);
        }
        return Err(ApiError::Other(answered(doing, status, &body)));
    }
    Ok(value)
}

/// The wait a 429's `Retry-After` asks for, at most [`MAX_RETRY_AFTER`]
/// seconds; 1 s when the header is missing or not a number.
fn retry_after(res: &reqwest::Response) -> Duration {
    let secs = res
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(1)
        .min(MAX_RETRY_AFTER);
    Duration::from_secs(secs)
}

/// The `X-Daffy-Filename` value of `name`: printable ASCII, with `"` and
/// `\` replaced by `_`; `attachment` when empty.
fn header_name(name: &str) -> String {
    let ok = |c: char| (c.is_ascii_graphic() && !matches!(c, '"' | '\\')) || c == ' ';
    let safe: String = name.chars().map(|c| if ok(c) { c } else { '_' }).collect();
    if safe.is_empty() { "attachment".to_owned() } else { safe }
}

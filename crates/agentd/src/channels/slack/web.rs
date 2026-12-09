//! The Slack Web API through the agent's `slack-<agent>` integration
//! (`agentd/channels/slack.md`, "Outbound"). The integration adds the bot
//! token at the edge: this module holds none (invariant 4).

use std::time::Duration;

use serde_json::Value;

/// One Slack call waits at most this long.
const TIMEOUT: Duration = Duration::from_secs(30);
/// One file upload waits at most this long: a file is up to 20 MB.
const UPLOAD_TIMEOUT: Duration = Duration::from_mins(2);
/// Retries of an HTTP 429, inside the step.
const RETRIES: u32 = 3;
/// The longest `Retry-After` that the adapter waits.
const MAX_RETRY_AFTER: u64 = 60;
/// Pages of one listing, at most.
const PAGES: usize = 20;

/// A failed call, as the model reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum WebError {
    /// HTTP 404 from the edge: no integration for this VM.
    NoIntegration,
    /// Slack's `ok: false` with its `error`.
    Slack(String),
    /// No answer, or not one Slack gives.
    Transport(String),
}

#[derive(Debug, Clone)]
pub(super) struct Web {
    http: reqwest::Client,
    url: String,
}

impl Web {
    /// Slack at `url` (`https://slack-<agent>.int.exe.xyz`).
    pub fn new(url: &str) -> Self {
        let http = reqwest::Client::builder()
            .timeout(TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_default();
        Self { http, url: url.trim_end_matches('/').to_owned() }
    }

    /// Sends the request that `build` makes. Retries a 429 after its
    /// `Retry-After`, up to [`RETRIES`] times; gives the last answer.
    async fn send(
        &self,
        build: impl Fn() -> reqwest::RequestBuilder,
    ) -> Result<reqwest::Response, WebError> {
        let mut tries = 0;
        loop {
            let res = build()
                .send()
                .await
                .map_err(|e| WebError::Transport(e.without_url().to_string()))?;
            if res.status().as_u16() == 429 && tries < RETRIES {
                tries += 1;
                let after = res
                    .headers()
                    .get("retry-after")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(1u64);
                tokio::time::sleep(Duration::from_secs(after.min(MAX_RETRY_AFTER))).await;
                continue;
            }
            return Ok(res);
        }
    }

    /// `POST /api/<method>` with `form`. Retries a 429 after its
    /// `Retry-After`, up to [`RETRIES`] times.
    pub async fn call(&self, method: &str, form: &[(&str, &str)]) -> Result<Value, WebError> {
        let url = format!("{}/api/{method}", self.url);
        let res = self.send(|| self.http.post(&url).form(form)).await?;
        let status = res.status().as_u16();
        if status == 404 {
            return Err(WebError::NoIntegration);
        }
        let body = res.bytes().await.map_err(|e| WebError::Transport(e.to_string()))?;
        let v: Value = serde_json::from_slice(&body)
            .map_err(|_| WebError::Transport(format!("{method}: HTTP {status}")))?;
        if v["ok"] == true {
            Ok(v)
        } else {
            Err(WebError::Slack(v["error"].as_str().unwrap_or("an error").to_owned()))
        }
    }

    /// `POST <upload_url>` with the raw bytes of a file: the second step of
    /// Slack's external upload (`files.getUploadURLExternal` gives the URL).
    /// The URL is Slack's own upload host (`files.slack.com`), not the
    /// `slack-<agent>` integration: it is signed for one file and needs no
    /// token, but the VM must reach that host directly. Retries a 429 as
    /// [`Web::call`] does. Any 2xx is success.
    pub async fn upload(&self, upload_url: &str, bytes: &[u8]) -> Result<(), WebError> {
        let res = self
            .send(|| {
                self.http
                    .post(upload_url)
                    .timeout(UPLOAD_TIMEOUT)
                    .header("content-type", "application/octet-stream")
                    .body(bytes.to_vec())
            })
            .await?;
        let status = res.status();
        if status.is_success() {
            Ok(())
        } else {
            Err(WebError::Transport(format!("the file upload got HTTP {}", status.as_u16())))
        }
    }

    /// Every page of a cursor listing: the `field` arrays, joined.
    pub async fn list(
        &self,
        method: &str,
        form: &[(&str, &str)],
        field: &str,
    ) -> Result<Vec<Value>, WebError> {
        let mut out = Vec::new();
        let mut cursor = String::new();
        for _ in 0..PAGES {
            let mut args = form.to_vec();
            if !cursor.is_empty() {
                args.push(("cursor", &cursor));
            }
            let v = self.call(method, &args).await?;
            out.extend(v[field].as_array().cloned().unwrap_or_default());
            v["response_metadata"]["next_cursor"]
                .as_str()
                .unwrap_or_default()
                .clone_into(&mut cursor);
            if cursor.is_empty() {
                break;
            }
        }
        Ok(out)
    }
}

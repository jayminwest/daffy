//! The exe.dev `notify` integration (`fleetd/supervision.md`, "Alerts to
//! the operator"; P10): a push to the operator's devices. fleetd posts
//! `{"title": ..., "body": ...}` as JSON to `/` (the integration answers 400
//! to any other body); it is attached to the fleet VM only.

use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(30);

/// Why a push did not arrive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushError {
    pub text: String,
    /// notify refused this push for good: a 4xx other than 408 or 429.
    /// Trying it again cannot help.
    pub permanent: bool,
}

/// A client of the integration. Cheap to clone.
#[derive(Debug, Clone)]
pub struct Notify {
    http: reqwest::Client,
    url: String,
}

impl Notify {
    /// A client of the integration at `url` (`https://notify.int.exe.xyz/`).
    #[must_use]
    pub fn new(url: &str) -> Self {
        let http = reqwest::Client::builder()
            .timeout(TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_default();
        Self { http, url: url.to_owned() }
    }

    /// Pushes `title` and `body`.
    ///
    /// # Errors
    ///
    /// Why the push did not arrive: no answer, or a status other than 2xx.
    pub async fn push(&self, title: &str, body: &str) -> Result<(), PushError> {
        let json = serde_json::json!({"title": title, "body": body}).to_string();
        let res = self
            .http
            .post(&self.url)
            .header("content-type", "application/json")
            .body(json)
            .send()
            .await
            .map_err(|e| PushError {
                text: format!("cannot reach notify: {}", e.without_url()),
                permanent: false,
            })?;
        let status = res.status();
        if status.is_success() {
            return Ok(());
        }
        let permanent = status.is_client_error() && !matches!(status.as_u16(), 408 | 429);
        let body = res.text().await.unwrap_or_default();
        Err(PushError {
            text: format!("notify answered {}: {}", status.as_u16(), body.trim()),
            permanent,
        })
    }
}

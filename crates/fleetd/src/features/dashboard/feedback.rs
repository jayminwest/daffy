//! `POST /feedback` (`daffy-6995c2`): forwards operator feedback from the
//! built-in Feedback modal to the configured `daffy-feedback` procedure
//! webhook server-side so webhook URLs and bearer tokens never reach the
//! browser.
//!
//! Configuration (host-agnostic env / systemd credential):
//! - `DAFFY_FEEDBACK_URL`: target webhook URL (empty/unset disables sending
//!   and answers `503`).
//! - Bearer token (optional), first non-empty of:
//!   `DAFFY_FEEDBACK_TOKEN`, file at `DAFFY_FEEDBACK_TOKEN_FILE`, or
//!   `$CREDENTIALS_DIRECTORY/feedback-token`.

use std::path::Path;
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::header::{ACCEPT, CONTENT_TYPE, LOCATION};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use daffy_core::timefmt::{self, Zone};
use serde::Deserialize;
use serde_json::json;

use super::Dash;
use super::page::VERSION_BADGE;
use super::post::is_local;
use crate::features::auth::Operator;

/// Timeout for forwarding a single feedback submission to the webhook.
const TIMEOUT: Duration = Duration::from_secs(15);

/// Maximum accepted feedback message length in bytes.
const MAX_MESSAGE: usize = 16 * 1024;

/// Maximum accepted raw request body size in bytes.
const MAX_BODY: usize = 32 * 1024;

/// Routes mounted by the dashboard router.
pub(super) fn routes() -> Router<Dash> {
    Router::new().route("/feedback", post(submit))
}

#[derive(Debug, Default, Deserialize)]
struct Payload {
    #[serde(default)]
    page: String,
    #[serde(default)]
    category: String,
    #[serde(default)]
    message: String,
}

/// `POST /feedback`: accepts JSON or `application/x-www-form-urlencoded`.
async fn submit(
    State(d): State<Dash>,
    Operator(user): Operator,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let wants_json = wants_json(&headers);
    if body.len() > MAX_BODY {
        return reply_err(wants_json, StatusCode::PAYLOAD_TOO_LARGE, "feedback body is too large");
    }
    let payload = match parse(&headers, &body) {
        Ok(p) => p,
        Err(msg) => return reply_err(wants_json, StatusCode::BAD_REQUEST, msg),
    };
    let message = payload.message.trim();
    if message.is_empty() {
        return reply_err(wants_json, StatusCode::BAD_REQUEST, "please write a feedback message");
    }
    if message.len() > MAX_MESSAGE {
        return reply_err(
            wants_json,
            StatusCode::BAD_REQUEST,
            "feedback message exceeds 16 KB limit",
        );
    }
    let page = clean_field(&payload.page, "/", 512);
    let category = clean_category(&payload.category);
    let Some(webhook_url) = webhook_url() else {
        return reply_err(
            wants_json,
            StatusCode::SERVICE_UNAVAILABLE,
            "feedback webhook is not configured (set DAFFY_FEEDBACK_URL)",
        );
    };
    let token = webhook_token();
    let operator = if user.email.is_empty() { user.id } else { user.email };
    let submitted_at = timefmt::absolute(d.fleet.clock().now(), &Zone::utc());
    let outgoing = json!({
        "page": page,
        "category": category,
        "message": message,
        "version": VERSION_BADGE,
        "operator": operator,
        "submitted_at": submitted_at,
    });
    match send_webhook(&webhook_url, token.as_deref(), &outgoing).await {
        Ok(()) => reply_ok(wants_json, &page),
        Err(err) => reply_err(wants_json, StatusCode::BAD_GATEWAY, &err),
    }
}

fn wants_json(headers: &HeaderMap) -> bool {
    let accept = headers.get(ACCEPT).and_then(|v| v.to_str().ok()).unwrap_or("");
    let ctype = headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("");
    accept.contains("application/json") || ctype.contains("application/json")
}

fn parse(headers: &HeaderMap, body: &[u8]) -> Result<Payload, &'static str> {
    let ctype = headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("");
    if ctype.contains("application/json") {
        serde_json::from_slice(body).map_err(|_| "invalid JSON feedback payload")
    } else {
        parse_form(body)
    }
}

fn parse_form(body: &[u8]) -> Result<Payload, &'static str> {
    let text = std::str::from_utf8(body).map_err(|_| "invalid UTF-8 feedback payload")?;
    let mut out = Payload::default();
    for pair in text.split('&').filter(|p| !p.is_empty()) {
        let (raw_k, raw_v) = pair.split_once('=').unwrap_or((pair, ""));
        let key = percent_decode(raw_k)?;
        let val = percent_decode(raw_v)?;
        match key.as_str() {
            "page" => out.page = val,
            "category" => out.category = val,
            "message" => out.message = val,
            _ => {}
        }
    }
    Ok(out)
}

fn percent_decode(raw: &str) -> Result<String, &'static str> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' => {
                if i + 2 >= bytes.len() {
                    return Err("invalid percent-encoding in feedback form");
                }
                let hi = hex_digit(bytes[i + 1]).ok_or("invalid hex in feedback form")?;
                let lo = hex_digit(bytes[i + 2]).ok_or("invalid hex in feedback form")?;
                out.push((hi << 4) | lo);
                i += 2;
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8(out).map_err(|_| "invalid UTF-8 in feedback form")
}

fn hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn clean_field<'a>(value: &'a str, fallback: &'a str, max: usize) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return fallback.to_owned();
    }
    trimmed.chars().take(max).collect()
}

fn clean_category(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "bug" => "bug",
        "feature" => "feature",
        "other" => "other",
        _ => "ui",
    }
}

fn webhook_url() -> Option<String> {
    non_empty(std::env::var("DAFFY_FEEDBACK_URL").ok())
}

fn webhook_token() -> Option<String> {
    if let Some(t) = non_empty(std::env::var("DAFFY_FEEDBACK_TOKEN").ok()) {
        return Some(t);
    }
    if let Some(path) = non_empty(std::env::var("DAFFY_FEEDBACK_TOKEN_FILE").ok()) {
        return read_token(Path::new(&path));
    }
    let dir = non_empty(std::env::var("CREDENTIALS_DIRECTORY").ok())?;
    read_token(&Path::new(&dir).join("feedback-token"))
}

fn read_token(path: &Path) -> Option<String> {
    non_empty(std::fs::read_to_string(path).ok())
}

fn non_empty(v: Option<String>) -> Option<String> {
    v.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

async fn send_webhook(
    url: &str,
    token: Option<&str>,
    body: &serde_json::Value,
) -> Result<(), String> {
    let client = reqwest::Client::builder()
        .timeout(TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| "could not build feedback HTTP client".to_owned())?;
    let mut req = client.post(url).header(CONTENT_TYPE, "application/json");
    if let Some(secret) = token {
        req = req.bearer_auth(secret);
    }
    let resp = req
        .body(body.to_string())
        .send()
        .await
        .map_err(|e| format!("feedback webhook unreachable: {}", e.without_url()))?;
    if resp.status().is_success() {
        return Ok(());
    }
    Err(format!("feedback webhook returned HTTP {}", resp.status().as_u16()))
}

fn reply_ok(wants_json: bool, page: &str) -> Response {
    if wants_json {
        return (
            StatusCode::OK,
            [(CONTENT_TYPE, HeaderValue::from_static("application/json"))],
            "{\"ok\":true}",
        )
            .into_response();
    }
    let dest = if is_local(page) { page } else { "/" };
    let val = HeaderValue::from_str(dest).unwrap_or_else(|_| HeaderValue::from_static("/"));
    (StatusCode::SEE_OTHER, [(LOCATION, val)]).into_response()
}

fn reply_err(wants_json: bool, status: StatusCode, msg: &str) -> Response {
    if wants_json {
        let body = json!({ "ok": false, "error": msg }).to_string();
        return (status, [(CONTENT_TYPE, HeaderValue::from_static("application/json"))], body)
            .into_response();
    }
    (
        status,
        [(CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"))],
        msg.to_owned(),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn categories_normalize_cleanly() {
        assert_eq!(clean_category("UI"), "ui");
        assert_eq!(clean_category("bug"), "bug");
        assert_eq!(clean_category(" Feature "), "feature");
        assert_eq!(clean_category("other"), "other");
        assert_eq!(clean_category("unknown"), "ui");
    }

    #[test]
    fn parse_handles_json_and_form() {
        let mut h = HeaderMap::new();
        h.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        let p = parse(&h, br#"{"page":"/chat","category":"ui","message":"fix gap"}"#).unwrap();
        assert_eq!(
            (p.page.as_str(), p.category.as_str(), p.message.as_str()),
            ("/chat", "ui", "fix gap"),
        );

        let mut h = HeaderMap::new();
        h.insert(CONTENT_TYPE, HeaderValue::from_static("application/x-www-form-urlencoded"));
        let p = parse(&h, b"page=%2Fchat&category=bug&message=hello+world").unwrap();
        assert_eq!(
            (p.page.as_str(), p.category.as_str(), p.message.as_str()),
            ("/chat", "bug", "hello world"),
        );
    }
}

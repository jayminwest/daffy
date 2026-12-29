//! Provider errors and the only map from an HTTP status to a class
//! (`spec/core/provider.md`, "Errors"). `core/step.md` says what each class does.

use std::time::Duration;

/// The longest error body kept, in bytes. A larger body is cut.
const MAX_BODY: usize = 4096;

/// The longest error text an alert carries, in chars.
const MAX_BRIEF: usize = 200;

/// The hint on the pause of a request that the provider rejected over its
/// `thinking` object: the object is the provider's and depends on the model,
/// so the definition's field is the one to check (`core/context.md`).
const THINKING_HINT: &str = "The provider refused the request over `thinking`: that object is \
                             the provider's and depends on the model, so check the definition's \
                             `thinking` field (core/context.md)";

/// A failed model call.
#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    /// No complete HTTP response: connect failure, broken stream, idle or
    /// total timeout.
    #[error("model call got no complete response: {0}. agentd retries with backoff")]
    Transport(String),
    /// The upstream is overloaded or failing: 429, 500, 529, 502-504 from the
    /// upstream, or an `error` event in the stream whatever its status
    /// (`decisions.md`, O26).
    #[error(
        "model upstream is down (HTTP {status}): {body}. agentd retries until it answers; no action is needed"
    )]
    UpstreamDown { status: u16, retry_after: Option<Duration>, body: String },
    /// An answer that waiting does not fix: a response from an upstream other
    /// than the pinned one, or a status that no other class names.
    #[error(
        "model upstream failed (HTTP {status}): {body}. agentd retries up to limits.model_retries"
    )]
    Upstream { status: u16, retry_after: Option<Duration>, body: String },
    /// The request was refused as bad: 400, 401, 403, 404, 413, or a stream
    /// agentd cannot join. Retrying cannot help.
    #[error(
        "model request rejected (HTTP {status}): {body}. agentd does not retry: check the key, model and context, then resume the agent"
    )]
    Rejected { status: u16, body: String },
    /// fleetd refused the call (M3).
    #[error("fleetd refused the model call: {reason}")]
    Refused { reason: String },
}

/// What the step does with an error (`core/step.md`, "Calls to fleetd").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorClass {
    /// Retry with backoff, no limit.
    Unreachable,
    /// The provider is overloaded or failing: retry with backoff, no limit,
    /// and never pause (O26).
    UpstreamDown,
    /// Retry with backoff, at most `limits.model_retries` times.
    UpstreamFails,
    /// No retry. The step completes as `Error` and the agent pauses.
    Rejected,
    /// No retry. The step completes as `Blocked`.
    Refused,
}

impl ProviderError {
    /// The class of this error.
    #[must_use]
    pub fn class(&self) -> ErrorClass {
        match self {
            Self::Transport(_) => ErrorClass::Unreachable,
            Self::UpstreamDown { .. } => ErrorClass::UpstreamDown,
            Self::Upstream { .. } => ErrorClass::UpstreamFails,
            Self::Rejected { .. } => ErrorClass::Rejected,
            Self::Refused { .. } => ErrorClass::Refused,
        }
    }

    /// Stable machine-readable code. Never rename one.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::Transport(_) => "transport",
            Self::UpstreamDown { .. } | Self::Upstream { .. } => "upstream",
            Self::Rejected { .. } => "rejected",
            Self::Refused { .. } => "refused",
        }
    }

    /// The error for an HTTP response with a non-success `status` (M0-M2).
    ///
    /// 429, 500, 502, 503, 504 and 529 are `UpstreamDown` (O26). 400, 401,
    /// 403, 404, 413 and every other 4xx are `Rejected`. Every other status
    /// is `Upstream`.
    #[must_use]
    pub fn from_status(status: u16, retry_after: Option<Duration>, body: &str) -> Self {
        let body = clip(body);
        match status {
            429 | 500 | 502..=504 | 529 => Self::UpstreamDown { status, retry_after, body },
            400..=499 => Self::Rejected { status, body },
            _ => Self::Upstream { status, retry_after, body },
        }
    }

    /// The error for a non-success response through fleetd (M3). `upstream`:
    /// the response has `x-daffy-upstream: 1`. 502, 503 and 504 without it
    /// come from the exe.dev edge or fleetd itself: `Transport`. The rest as
    /// [`ProviderError::from_status`].
    #[must_use]
    pub fn from_fleetd(
        status: u16,
        upstream: bool,
        retry_after: Option<Duration>,
        body: &str,
    ) -> Self {
        if matches!(status, 502..=504) && !upstream {
            return Self::Transport(format!(
                "fleetd or the exe.dev edge answered HTTP {status}: {}",
                clip(body)
            ));
        }
        Self::from_status(status, retry_after, body)
    }

    /// The error in one line, for an alert (`core/log.md`, "Alerts"): `HTTP
    /// <status>: <body>` for an answer, else the error's own words. Cut at
    /// 200 chars.
    #[must_use]
    pub fn brief(&self) -> String {
        let text = match self {
            Self::UpstreamDown { status, body, .. } | Self::Upstream { status, body, .. } => {
                format!("HTTP {status}: {body}")
            }
            other => other.to_string(),
        };
        cut(&text, MAX_BRIEF)
    }

    /// A hint for the pause of a request that the provider rejected over its
    /// `thinking` object: that object is the provider's and depends on the
    /// model. `None` for every other error, and for a rejection whose body
    /// does not name the field.
    #[must_use]
    pub fn pause_hint(&self) -> Option<&'static str> {
        let Self::Rejected { body, .. } = self else { return None };
        body.to_lowercase().contains("thinking").then_some(THINKING_HINT)
    }

    /// The error for a response with `x-daffy-refused: 1`, whatever its
    /// status: fleetd's `error.message`, else the body.
    #[must_use]
    pub fn refused(body: &str) -> Self {
        let message = serde_json::from_str::<serde_json::Value>(body)
            .ok()
            .and_then(|v| v["error"]["message"].as_str().map(str::to_owned));
        Self::Refused { reason: message.unwrap_or_else(|| clip(body)) }
    }
}

/// Parse a `retry-after` header value given in seconds. An HTTP date or junk
/// gives `None`: the step then uses its own backoff.
#[must_use]
pub fn parse_retry_after(value: &str) -> Option<Duration> {
    value.trim().parse::<u64>().ok().map(Duration::from_secs)
}

fn clip(body: &str) -> String {
    if body.len() <= MAX_BODY {
        return body.to_owned();
    }
    let mut end = MAX_BODY;
    while !body.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}... ({} bytes cut)", &body[..end], body.len() - end)
}

/// `text` cut at `max` chars, with `...` when it was longer.
fn cut(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((end, _)) => format!("{}...", &text[..end]),
        None => text.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_map_follows_the_spec_table() {
        for s in [400, 401, 403, 404, 413, 402, 422] {
            assert_eq!(
                ProviderError::from_status(s, None, "").class(),
                ErrorClass::Rejected,
                "{s}"
            );
        }
        for s in [429, 500, 502, 503, 504, 529] {
            assert_eq!(
                ProviderError::from_status(s, None, "").class(),
                ErrorClass::UpstreamDown,
                "{s}"
            );
        }
        for s in [501, 505] {
            assert_eq!(
                ProviderError::from_status(s, None, "").class(),
                ErrorClass::UpstreamFails,
                "{s}"
            );
        }
    }

    #[test]
    fn through_fleetd_the_edge_is_unreachable_and_a_refusal_keeps_its_message() {
        for s in [502, 503, 504] {
            assert_eq!(
                ProviderError::from_fleetd(s, false, None, "").class(),
                ErrorClass::Unreachable
            );
            assert_eq!(
                ProviderError::from_fleetd(s, true, None, "").class(),
                ErrorClass::UpstreamDown
            );
        }
        assert_eq!(
            ProviderError::from_fleetd(529, true, None, "").class(),
            ErrorClass::UpstreamDown
        );
        assert_eq!(ProviderError::from_fleetd(400, false, None, "").class(), ErrorClass::Rejected);
        let body = r#"{"type":"error","error":{"type":"daffy_refused","code":"budget","message":"budget: spent"}}"#;
        let ProviderError::Refused { reason } = ProviderError::refused(body) else {
            unreachable!("a refusal")
        };
        assert_eq!(reason, "budget: spent");
        assert!(
            matches!(ProviderError::refused("nope"), ProviderError::Refused { reason } if reason == "nope")
        );
    }

    #[test]
    fn retry_after_seconds_are_kept() {
        let wait = parse_retry_after(" 7 ");
        assert_eq!(wait, Some(Duration::from_secs(7)));
        let err = ProviderError::from_status(429, wait, "slow down");
        assert!(
            matches!(err, ProviderError::UpstreamDown { retry_after: Some(d), .. } if d.as_secs() == 7)
        );
        assert_eq!(parse_retry_after("Wed, 21 Oct 2015 07:28:00 GMT"), None);
    }

    #[test]
    fn codes_and_classes_are_stable() {
        let all = [
            (ProviderError::Transport("x".into()), "transport", ErrorClass::Unreachable),
            (
                ProviderError::UpstreamDown { status: 503, retry_after: None, body: "busy".into() },
                "upstream",
                ErrorClass::UpstreamDown,
            ),
            (
                ProviderError::Upstream { status: 200, retry_after: None, body: "other".into() },
                "upstream",
                ErrorClass::UpstreamFails,
            ),
            (ProviderError::Refused { reason: "budget".into() }, "refused", ErrorClass::Refused),
            (
                ProviderError::Rejected { status: 400, body: String::new() },
                "rejected",
                ErrorClass::Rejected,
            ),
        ];
        for (err, code, class) in all {
            assert_eq!(err.code(), code);
            assert_eq!(err.class(), class);
        }
    }

    #[test]
    fn a_brief_error_is_one_short_line_for_an_alert() {
        let err = ProviderError::from_status(503, None, "busy");
        assert_eq!(err.brief(), "HTTP 503: busy");
        let long = ProviderError::from_status(503, None, &"x".repeat(MAX_BRIEF * 2));
        let brief = long.brief();
        assert!(brief.ends_with("..."), "{brief}");
        assert_eq!(brief.chars().count(), MAX_BRIEF + 3);
        assert!(
            ProviderError::Transport("connect refused".into()).brief().contains("connect refused")
        );
    }

    #[test]
    fn only_a_rejection_that_names_thinking_gives_a_pause_hint() {
        let body = "messages.0: Thinking is not enabled for this model";
        let rejected = ProviderError::from_status(400, None, body);
        assert_eq!(rejected.pause_hint(), Some(THINKING_HINT));
        assert!(rejected.pause_hint().is_some_and(|h| h.contains("`thinking` field")));
        let other = ProviderError::from_status(400, None, "invalid api key");
        assert_eq!(other.pause_hint(), None);
        let wrong_key = ProviderError::from_status(401, None, "thinking");
        assert_eq!(wrong_key.pause_hint(), Some(THINKING_HINT));
        assert_eq!(ProviderError::from_status(503, None, "thinking").pause_hint(), None);
        assert_eq!(ProviderError::Transport("thinking".into()).pause_hint(), None);
    }

    #[test]
    fn long_bodies_are_cut_on_a_char_boundary() {
        let body = "é".repeat(MAX_BODY);
        let ProviderError::Rejected { body: kept, .. } =
            ProviderError::from_status(400, None, &body)
        else {
            unreachable!("400 is rejected")
        };
        assert!(kept.len() < body.len());
        assert!(kept.ends_with("bytes cut)"));
    }
}

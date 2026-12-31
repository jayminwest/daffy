//! The model provider (`spec/core/provider.md`): sends one model request and
//! returns one model response. The only upstream is `OpenRouter`'s
//! Anthropic-shape `/messages` endpoint.
//!
//! This module owns the request bytes, the SSE join, the error-to-class map
//! and the upstream pin. Callers build a [`Request`] and get a [`Response`] or
//! a [`ProviderError`] whose [`class`](ProviderError::class) says what the step
//! does next.

mod config;
mod error;
mod fixture;
mod openrouter;
mod serialize;
pub(crate) mod sse;
#[cfg(test)]
mod tests;

use std::future::Future;
use std::pin::Pin;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value as Json;
use serde_json::value::RawValue;

use crate::Seq;
use crate::definition::Reasoning;

pub use config::{ApiKey, CacheTtl, KEY_VAR, ProviderConfig, takes_key, upstream_matches};
pub use error::{ErrorClass, ProviderError, TimeoutPhase};
pub use fixture::{Faux, Record, Replay, Script};
pub use openrouter::OpenRouter;
pub use serialize::{
    IMAGE_TOKENS, estimate, estimate_messages, estimate_request, serialize, sized,
};

/// Signs one model request to fleetd's `:8081` plane
/// (`fleetd/self-hosted.md`, "Agent/Pass auth on `:8081`").
pub trait RequestSigner: std::fmt::Debug + Send + Sync {
    /// The signed headers for `method` to `path_and_query` with `body`.
    ///
    /// # Errors
    ///
    /// The text of a failure (a bad URL or a random source error).
    fn sign(
        &self,
        method: &str,
        path_and_query: &str,
        body: &[u8],
    ) -> Result<Vec<(String, String)>, String>;
}

/// The future a [`Provider`] call returns.
pub type CallFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Response, ProviderError>> + Send + 'a>>;

/// Sends one model request and returns the joined response.
///
/// `step_id` identifies the model step and `attempt` its `step_started`
/// (1, then +1 per rerun). Retries of one attempt pass the same both;
/// `Record` and `Replay` use `step_id` to count model steps, not attempts.
pub trait Provider: Send + Sync {
    /// Serialize `req`, send it, read the whole stream, return the response.
    fn call<'a>(&'a self, req: &'a Request, step_id: Seq, attempt: u32) -> CallFuture<'a>;
}

/// One model request. `core/context.md` builds it; [`serialize`] turns it into
/// the exact body bytes.
#[derive(Debug, Clone)]
pub struct Request {
    /// `prefix.model`, for example `anthropic/claude-haiku-4.5`.
    pub model: String,
    /// From the current definition.
    pub max_tokens: u32,
    /// `prefix.thinking`, sent as given. `null` leaves the key out.
    pub thinking: Json,
    /// `prefix.reasoning`, sent as the request's effort level
    /// (`core/provider.md`, "Request"). `None`: no level, and the bytes as
    /// they were before the field existed.
    pub reasoning: Option<Reasoning>,
    /// The three system blocks.
    pub system: System,
    /// `prefix.tools`: the canonical tools array, as bytes. Sent verbatim.
    pub tools: Box<RawValue>,
    /// The tail and the envelope.
    pub messages: Vec<Message>,
    /// `prefix.cache_ttl`, used on every cache breakpoint.
    pub cache_ttl: CacheTtl,
    /// The upstream to pin instead of `provider.upstream`: the old model's,
    /// for the fork of a model switch (R17). `None`: `provider.upstream`.
    pub upstream: Option<String>,
}

impl Request {
    /// The upstream this request pins: [`Request::upstream`], else
    /// `cfg.upstream`.
    #[must_use]
    pub fn pinned<'a>(&'a self, cfg: &'a ProviderConfig) -> &'a str {
        self.upstream.as_deref().unwrap_or(&cfg.upstream)
    }
}

/// The `system` text blocks, in order: identity, state snapshot and
/// handoff, or the 1 to 3 blocks of a context function (`core/context.md`).
/// Breakpoints go after block 1 and after the last block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct System {
    pub blocks: Vec<String>,
}

impl System {
    /// The three default blocks.
    #[must_use]
    pub fn new(identity: String, state: String, handoff: String) -> Self {
        Self { blocks: vec![identity, state, handoff] }
    }

    /// Block 1: the identity, with no context function.
    #[must_use]
    pub fn identity(&self) -> &str {
        self.block(0)
    }

    /// Block 2: the state snapshot, with no context function.
    #[must_use]
    pub fn state(&self) -> &str {
        self.block(1)
    }

    /// Block 3: the handoff, with no context function.
    #[must_use]
    pub fn handoff(&self) -> &str {
        self.block(2)
    }

    fn block(&self, i: usize) -> &str {
        self.blocks.get(i).map_or("", String::as_str)
    }
}

/// One message of the tail. Each content block is raw JSON, sent unchanged
/// except for the rolling cache breakpoint on the last block of the last
/// message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: Vec<Json>,
}

/// Who wrote a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Assistant,
}

/// One joined model response. The model step logs it as `step_completed.output`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Response {
    /// The provider's message id.
    pub id: String,
    /// The content array as joined from the stream: every block type, thinking
    /// blocks and signatures included. Blocks that agentd does not know are
    /// kept as raw JSON.
    pub content: Json,
    pub stop_reason: StopReason,
    pub usage: Usage,
    /// The upstream that served the call, as the provider names it, if reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream: Option<String>,
}

/// Why the model stopped. On the wire, the provider's own string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopReason {
    EndTurn,
    ToolUse,
    MaxTokens,
    Refusal,
    /// Any other value; the log keeps it.
    Other(String),
}

impl StopReason {
    const KNOWN: [(&str, Self); 4] = [
        ("end_turn", Self::EndTurn),
        ("tool_use", Self::ToolUse),
        ("max_tokens", Self::MaxTokens),
        ("refusal", Self::Refusal),
    ];

    /// The wire string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Other(s) => s,
            known => Self::KNOWN.iter().find(|(_, k)| k == known).map_or("", |(s, _)| s),
        }
    }

    /// The reason a wire string names; unknown strings are [`StopReason::Other`].
    #[must_use]
    pub fn parse(s: &str) -> Self {
        Self::KNOWN
            .iter()
            .find(|(name, _)| *name == s)
            .map_or_else(|| Self::Other(s.to_owned()), |(_, k)| k.clone())
    }
}

impl Serialize for StopReason {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for StopReason {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d).map(|s| Self::parse(&s))
    }
}

/// Token counts and cost of one model call (R9).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    /// Input tokens not read from or written to the cache.
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    /// 5 min and 1 h cache writes added together.
    pub cache_write_tokens: u64,
    /// USD, as `OpenRouter` reports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<f64>,
}

#[cfg(test)]
mod stop_reason_tests {
    use serde_json::json;

    use super::StopReason;

    #[test]
    fn stop_reason_is_the_provider_string() {
        for (s, r) in StopReason::KNOWN {
            assert_eq!(serde_json::to_value(&r).unwrap(), json!(s));
            assert_eq!(StopReason::parse(s), r);
        }
        let other = StopReason::parse("pause_turn");
        assert_eq!(other, StopReason::Other("pause_turn".into()));
        assert_eq!(serde_json::to_value(&other).unwrap(), json!("pause_turn"));
        assert_eq!(
            serde_json::from_value::<StopReason>(json!("refusal")).unwrap(),
            StopReason::Refusal
        );
    }
}

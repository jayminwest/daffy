//! HTTP to `OpenRouter`'s Anthropic-shape `/messages` endpoint: directly
//! with a key (M0-M2), or through fleetd's model proxy with none (M3,
//! `fleetd/model-proxy.md`).

use std::time::Duration;

use tokio::time::{Instant, timeout, timeout_at};

use super::error::parse_retry_after;
use super::sse::Joiner;
use super::{
    ApiKey, CallFuture, Provider, ProviderConfig, ProviderError, Request, Response, serialize,
    upstream_matches,
};
use crate::proxy::{AGENT, ATTEMPT, REFUSED, STEP, UPSTREAM};
use crate::{Seq, source_chain};

/// The live provider.
#[derive(Debug, Clone)]
pub struct OpenRouter {
    cfg: ProviderConfig,
    /// `None`: through fleetd. No `Authorization`; `x-daffy-step` and
    /// `x-daffy-attempt` name the step's `step_started`, and the status map
    /// of fleetd applies.
    key: Option<ApiKey>,
    /// `x-daffy-agent` through fleetd: the log's agent, a caller's path
    /// (M7). `None` sends none: fleetd takes the VM's agent.
    agent: Option<String>,
    http: reqwest::Client,
}

impl OpenRouter {
    /// A client for `cfg`, authenticated with `key`, or through fleetd with
    /// `None`.
    ///
    /// # Errors
    ///
    /// `Transport` when the HTTP client cannot start (no TLS roots).
    pub fn new(cfg: ProviderConfig, key: Option<ApiKey>) -> Result<Self, ProviderError> {
        let http = reqwest::Client::builder()
            .connect_timeout(cfg.connect_timeout)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| ProviderError::Transport(format!("cannot start the HTTP client: {e}")))?;
        Ok(Self { cfg, key, agent: None, http })
    }

    /// The same client, whose calls through fleetd name `agent`, the
    /// path of the log they belong to (`fleetd/model-proxy.md`, "Request").
    #[must_use]
    pub fn for_agent(self, agent: &str) -> Self {
        Self { agent: Some(agent.to_owned()), ..self }
    }

    /// The settings this client uses.
    #[must_use]
    pub fn config(&self) -> &ProviderConfig {
        &self.cfg
    }

    /// Send `body`, which pins `pinned`, for `attempt` of model step
    /// `step_id` and join the stream.
    pub(crate) async fn send(
        &self,
        body: Vec<u8>,
        pinned: &str,
        step_id: Seq,
        attempt: u32,
    ) -> Result<Response, ProviderError> {
        let deadline = Instant::now() + self.cfg.total_timeout;
        let url = format!("{}/messages", self.cfg.base_url.trim_end_matches('/'));
        let post = self
            .http
            .post(&url)
            .header("X-OpenRouter-Metadata", "enabled")
            .header("content-type", "application/json");
        let post = match (&self.key, &self.agent) {
            (Some(key), _) => post.bearer_auth(key.expose()),
            (None, agent) => {
                let post = post.header(STEP, step_id.get()).header(ATTEMPT, attempt);
                if let Some(agent) = agent { post.header(AGENT, agent) } else { post }
            }
        };
        let sent = post.body(body).send();
        let mut resp = within(deadline, self.cfg.idle_timeout, sent)
            .await?
            .map_err(|e| ProviderError::Transport(format!("POST {url}: {}", source_chain(&e))))?;
        let status = resp.status();
        let header = |name: &str| resp.headers().get(name).and_then(|v| v.to_str().ok());
        // fleetd's refusal is checked before the status (`core/provider.md`, "Errors").
        let refused = header(REFUSED) == Some("1");
        let upstream = header(UPSTREAM) == Some("1");
        let retry_after = header("retry-after").and_then(parse_retry_after);
        let mut chunks = HttpChunks(&mut resp);
        if refused || !status.is_success() {
            let mut body = Vec::new();
            while let Some(c) = within(deadline, self.cfg.idle_timeout, chunks.next()).await?? {
                body.extend_from_slice(&c);
            }
            let (status, body) = (status.as_u16(), String::from_utf8_lossy(&body));
            return Err(match (refused, &self.key) {
                (true, _) => ProviderError::refused(&body),
                (false, Some(_)) => ProviderError::from_status(status, retry_after, &body),
                (false, None) => ProviderError::from_fleetd(status, upstream, retry_after, &body),
            });
        }
        let response = read_stream(&mut chunks, self.cfg.idle_timeout, deadline).await?;
        check_upstream(pinned, response)
    }
}

impl Provider for OpenRouter {
    fn call<'a>(&'a self, req: &'a Request, step_id: Seq, attempt: u32) -> CallFuture<'a> {
        Box::pin(self.send(serialize(req, &self.cfg), req.pinned(&self.cfg), step_id, attempt))
    }
}

/// A source of stream bytes. `None` is the end of the stream.
pub(crate) trait Chunks {
    async fn next(&mut self) -> Result<Option<Vec<u8>>, ProviderError>;
}

struct HttpChunks<'a>(&'a mut reqwest::Response);

impl Chunks for HttpChunks<'_> {
    async fn next(&mut self) -> Result<Option<Vec<u8>>, ProviderError> {
        match self.0.chunk().await {
            Ok(c) => Ok(c.map(|b| b.to_vec())),
            Err(e) => {
                Err(ProviderError::Transport(format!("the stream broke: {}", source_chain(&e))))
            }
        }
    }
}

/// Read and join a whole stream. Each chunk must come within `idle`, and the
/// stream must end by `deadline`. Otherwise: `Transport`.
pub(crate) async fn read_stream(
    chunks: &mut impl Chunks,
    idle: Duration,
    deadline: Instant,
) -> Result<Response, ProviderError> {
    let mut joiner = Joiner::default();
    while let Some(chunk) = within(deadline, idle, chunks.next()).await?? {
        joiner.push(&chunk)?;
    }
    joiner.finish()
}

/// Run `f` with the idle and total timeouts. Either one gives `Transport`.
async fn within<F: Future>(
    deadline: Instant,
    idle: Duration,
    f: F,
) -> Result<F::Output, ProviderError> {
    match timeout_at(deadline, timeout(idle, f)).await {
        Ok(Ok(out)) => Ok(out),
        Ok(Err(_)) => Err(ProviderError::Transport(format!(
            "no stream event for {}s (provider.idle_timeout)",
            idle.as_secs()
        ))),
        Err(_) => Err(ProviderError::Transport("the call ran past provider.total_timeout".into())),
    }
}

/// A response from an upstream other than `pinned` is an `Upstream` error
/// (O23). A response that names no upstream is accepted.
pub(crate) fn check_upstream(pinned: &str, r: Response) -> Result<Response, ProviderError> {
    match &r.upstream {
        Some(u) if !upstream_matches(pinned, u) => Err(ProviderError::Upstream {
            status: 200,
            retry_after: None,
            body: format!(
                "served by upstream {u:?}, but the request pins {pinned:?}; the response is not used"
            ),
        }),
        _ => Ok(r),
    }
}

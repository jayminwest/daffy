//! fleetd's gateway as agentd reaches it (`fleetd/gateway.md`, "Call",
//! "Search") through the `fleetd` peer integration: the requests, the
//! class of each answer (`core/step.md`, "Calls to fleetd"), and the
//! retries while fleetd is unreachable, with the `fleetd_unreachable` alert
//! once per outage.
//!
//! A call goes out only once the replication task has pushed the log up to
//! its `gateway_call_started`: fleetd's check 2 takes a step it cannot find
//! in a replica that has every event agentd reported for `not_logged`.

use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use daffy_core::codemode::gateway::{
    ATTEMPT, Answer, CALL, CALL_PATH, Call, Found, REFUSED, SEARCH_PATH, STEP, Search,
};
use daffy_core::hooks::Sink;
use daffy_core::log::Store;
use daffy_core::log::payloads::AlertRaised;
use daffy_core::provider::ProviderError;
use daffy_core::proxy::AGENT;
use daffy_core::step::{CEILING, FIRST, Sleep};
use daffy_core::{Clock, Seq, Timestamp};
use tokio::runtime::Handle;
use tokio::sync::watch;

use crate::machine_auth::{self, MachineSigner};

/// One request waits at most this long: more than fleetd's
/// `gateway.call_timeout` and `proxy.replica_wait` together. A request cut
/// here is sent again with the same key, and fleetd answers from its record.
const TIMEOUT: Duration = Duration::from_mins(5);

/// The longest body text kept in an error.
const MAX_BODY: usize = 1024;

/// fleetd's gateway: `POST /v1/tools/call` and `GET /v1/tools/search`.
#[derive(Clone)]
pub struct Gateway {
    inner: Arc<Inner>,
}

struct Inner {
    /// fleetd's URL with no trailing `/` (`--fleetd`).
    base: String,
    /// `x-daffy-agent`: the log's agent, read at start; `None` if the log
    /// could not say (fleetd then takes the VM's agent).
    agent: Option<String>,
    http: reqwest::Client,
    /// The runtime the requests run on.
    runtime: Handle,
    /// The last seq fleetd accepted from the replication task. Its end
    /// (the task stopped) lets every call go.
    replicated: watch::Receiver<Seq>,
    /// The writer, for the alert.
    store: Arc<Mutex<Store>>,
    clock: Arc<dyn Clock>,
    sleep: Arc<dyn Sleep>,
    stderr: Sink,
    /// Signs `:8081` requests when `--machine-key` is set.
    signer: Option<MachineSigner>,
    /// The start of the current outage, and whether it was alerted: one
    /// for every call, so parallel calls raise one alert.
    outage: Mutex<Option<(Timestamp, bool)>>,
}

/// fleetd's answer, once fleetd was reached.
#[derive(Debug, Clone, PartialEq)]
pub enum Reply<T> {
    /// 200.
    Ok(T),
    /// fleetd refused (`x-daffy-refused: 1`): its reason.
    Refused(String),
    /// Any other answer, which a retry would not change: the text.
    Rejected(String),
}

/// One try. `Err`: fleetd was not reached; try again.
type Try<T> = Result<Reply<T>, String>;

/// What the gateway is built on.
pub struct Parts {
    /// The replication task's last accepted seq.
    pub replicated: watch::Receiver<Seq>,
    pub store: Arc<Mutex<Store>>,
    pub clock: Arc<dyn Clock>,
    pub sleep: Arc<dyn Sleep>,
    pub stderr: Sink,
    /// Signs `:8081` requests when `--machine-key` is set.
    pub signer: Option<MachineSigner>,
}

impl Gateway {
    /// The gateway of the fleetd at `base` (`https://fleetd.int.exe.xyz`),
    /// whose requests run on `runtime`.
    #[must_use]
    pub fn new(base: &str, runtime: Handle, parts: Parts) -> Self {
        let http = reqwest::Client::builder()
            .timeout(TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_default();
        let Parts { replicated, store, clock, sleep, stderr, signer } = parts;
        let base = base.trim_end_matches('/').to_owned();
        let agent =
            store.lock().unwrap_or_else(PoisonError::into_inner).agent().ok().map(|a| a.name);
        Self {
            inner: Arc::new(Inner {
                base,
                agent,
                http,
                runtime,
                replicated,
                store,
                clock,
                sleep,
                stderr,
                signer,
                outage: Mutex::new(None),
            }),
        }
    }

    /// The runtime the requests run on.
    pub(super) fn runtime(&self) -> &Handle {
        &self.inner.runtime
    }

    /// Call `n` of attempt `attempt` of step `step_id`, once fleetd has the
    /// log up to `logged` (its `gateway_call_started`), until fleetd is
    /// reached. `waiting` hears `true` when the call first waits for the
    /// push or for an unreachable fleetd, and `false` once it is answered.
    /// An outage of `alert_after` raises `fleetd_unreachable`.
    pub(super) async fn call(
        &self,
        (step_id, attempt, n, logged): (Seq, u32, u32, Seq),
        call: &Call,
        alert_after: Duration,
        waiting: &(dyn Fn(bool) + Send + Sync),
    ) -> Reply<Answer> {
        let mut replicated = self.inner.replicated.clone();
        let pushed = *replicated.borrow() >= logged;
        if !pushed {
            waiting(true);
            // An error: the task stopped. fleetd decides then.
            let _ = replicated.wait_for(|seq| *seq >= logged).await;
        }
        let once = || async {
            let body = serde_json::to_vec(call).map_err(|e| e.to_string())?;
            let url = format!("{}{CALL_PATH}", self.inner.base);
            let req = self
                .named(self.inner.http.post(&url))
                .header(STEP, step_id.get())
                .header(ATTEMPT, attempt)
                .header(CALL, n)
                .header("content-type", "application/json");
            let req = machine_auth::sign(
                self.inner.signer.as_ref(),
                req,
                &reqwest::Method::POST,
                &url,
                &body,
            )
            .map_err(|e| e.to_string())?;
            let res = req
                .body(body)
                .send()
                .await
                .map_err(|e| e.without_url().to_string())?;
            classify(res).await
        };
        self.retry(alert_after, once, (!pushed, waiting)).await
    }

    /// `search_tools`: the search, until fleetd is reached. Blocks: call it
    /// from a tool's thread.
    pub(super) fn search(&self, search: &Search, alert_after: Duration) -> Reply<Found> {
        let once = || async {
            let mut url = reqwest::Url::parse(&format!("{}{SEARCH_PATH}", self.inner.base))
                .map_err(|e| format!("fleetd's URL {}: {e}", self.inner.base))?;
            url.query_pairs_mut()
                .append_pair("q", &search.q)
                .append_pair("limit", &search.limit().to_string());
            let text = url.as_str().to_owned();
            let get = self.named(self.inner.http.get(url));
            let get = machine_auth::sign(
                self.inner.signer.as_ref(),
                get,
                &reqwest::Method::GET,
                &text,
                b"",
            )
            .map_err(|e| e.to_string())?;
            let res = get.send().await.map_err(|e| e.without_url().to_string())?;
            classify(res).await
        };
        let fut = self.retry(alert_after, once, (false, &|_| {}));
        let rt = &self.inner.runtime;
        std::thread::scope(|s| match s.spawn(|| rt.block_on(fut)).join() {
            Ok(v) => v,
            Err(panic) => std::panic::resume_unwind(panic),
        })
    }

    /// `req` with `x-daffy-agent`, when the log named its agent.
    fn named(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match &self.inner.agent {
            Some(agent) => req.header(AGENT, agent),
            None => req,
        }
    }

    /// Runs `once` until fleetd is reached: 1 s, doubled each time, at most
    /// 60 s apart, no limit (`core/step.md`, "Calls to fleetd"). `waited`:
    /// `waiting` already heard `true`.
    async fn retry<T, F, Fut>(
        &self,
        alert_after: Duration,
        once: F,
        (mut waited, waiting): (bool, &(dyn Fn(bool) + Send + Sync)),
    ) -> Reply<T>
    where
        F: Fn() -> Fut,
        Fut: Future<Output = Try<T>>,
    {
        let mut pause = FIRST;
        loop {
            if let Ok(reply) = once().await {
                *self.outage() = None;
                if waited {
                    waiting(false);
                }
                return reply;
            }
            if !waited {
                waited = true;
                waiting(true);
            }
            self.unreachable(alert_after);
            self.inner.sleep.sleep(pause).await;
            pause = (pause * 2).min(CEILING);
        }
    }

    fn outage(&self) -> std::sync::MutexGuard<'_, Option<(Timestamp, bool)>> {
        self.inner.outage.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A failed try: raises `fleetd_unreachable` once the outage is
    /// `alert_after` long.
    fn unreachable(&self, alert_after: Duration) {
        let now = self.inner.clock.now();
        let alert = {
            let mut outage = self.outage();
            let (since, alerted) = outage.get_or_insert((now, false));
            if *alerted || now.saturating_since(*since) < alert_after {
                return;
            }
            *alerted = true;
            AlertRaised::fleetd_unreachable(*since)
        };
        let raised = match self.inner.store.lock() {
            Ok(mut store) => store.transaction(|tx| tx.raise(&alert)).map_err(|e| e.to_string()),
            Err(_) => Err("the store lock is poisoned".into()),
        };
        match raised {
            Ok(_) => (self.inner.stderr)(&alert.line()),
            Err(e) => (self.inner.stderr)(&format!("agentd: cannot raise {}: {e}", alert.line())),
        }
    }
}

/// The class of one answer: 200 is the value; a refusal; 502-504 and other
/// 5xx are an unreachable fleetd (503: the replica is behind); any other
/// status is rejected.
async fn classify<T: serde::de::DeserializeOwned>(res: reqwest::Response) -> Try<T> {
    let status = res.status().as_u16();
    let refused = res.headers().get(REFUSED).and_then(|v| v.to_str().ok()) == Some("1");
    let body = res.text().await.map_err(|e| format!("the answer broke: {e}"))?;
    if refused {
        return Ok(Reply::Refused(match ProviderError::refused(&body) {
            ProviderError::Refused { reason } => reason,
            other => other.to_string(),
        }));
    }
    match status {
        200 => serde_json::from_str(&body)
            .map(Reply::Ok)
            .map_err(|e| format!("fleetd's answer is not valid: {e}")),
        500..=599 => Err(format!("HTTP {status}")),
        _ => Ok(Reply::Rejected(format!("fleetd answered HTTP {status}: {}", clip(&body)))),
    }
}

fn clip(body: &str) -> &str {
    let mut end = body.len().min(MAX_BODY);
    while !body.is_char_boundary(end) {
        end -= 1;
    }
    body[..end].trim()
}

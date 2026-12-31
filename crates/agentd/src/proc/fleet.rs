//! fleetd's runner API as `agentd proc` reaches it (`fleetd/procedures.md`,
//! "Runner API"): [`Fleet`], and [`Http`] over the `fleetd` integration.
//! A request that does not reach fleetd, or gets a 5xx, is sent again (1 s,
//! doubled, at most 60 s apart): fleetd's answers are idempotent per pass.
//! Not reaching fleetd (or a 5xx from the integration in front of it) is
//! fleetd restarting, retried with no bound. A 5xx in fleetd's own
//! `{error, code, hint}` is a failure fleetd reports (its DB's, say):
//! after [`GIVE_UP`] of them in a row the request fails
//! [`Failure::Unavailable`], the pass stops, and once its heartbeats stop
//! fleetd loses it and its `on_lost` decides.

use std::time::{Duration, Instant};

use daffy_core::codemode::gateway::{self, CALL, CALL_PATH};
use daffy_core::procedure::wire::{
    CALLS_PATH, CallDone, Decided, END_PATH, Ended, HEARTBEAT_PATH, Heartbeat, LOGS_PATH, LogLine,
    Logs, RUN_PATH, Report, RunEnd, RunInfo, STOP_CODES,
};
use daffy_core::proxy::{AGENT, ATTEMPT, REFUSED, STEP};
use daffy_core::step::{CEILING, FIRST};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::machine_auth::{self, MachineSigner};

/// One request waits at most this long; a request cut here is sent again.
const TIMEOUT: Duration = Duration::from_mins(5);

/// How long fleetd may answer one request with its own 5xx before the
/// runner gives up on it (five times `daffy.fleet.proc.lostAfter`'s default).
pub const GIVE_UP: Duration = Duration::from_mins(5);

/// When [`Http`] sends a request again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Backoff {
    /// The first pause, doubled after each try.
    pub first: Duration,
    /// The longest pause.
    pub ceiling: Duration,
    /// fleetd's own 5xx for this long in a row: [`Failure::Unavailable`].
    pub give_up: Duration,
}

impl Default for Backoff {
    fn default() -> Self {
        Self { first: FIRST, ceiling: CEILING, give_up: GIVE_UP }
    }
}

/// Why a request to fleetd failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// 409 `stale_pass` or `run_ended`: the runner stops at once.
    Stop(String),
    /// Any other refusal: fleetd failed the run (`diverged`, `too_many`)
    /// or refused the request. The text.
    Refused(String),
    /// fleetd answered its own 5xx for [`Backoff::give_up`]: the runner
    /// stops as at `Stop`, and fleetd's `on_lost` decides. The text.
    Unavailable(String),
}

/// fleetd's runner API.
pub trait Fleet: Send + Sync {
    /// `GET /v1/proc/run`.
    ///
    /// # Errors
    ///
    /// [`Failure`].
    fn run(&self) -> Result<RunInfo, Failure>;

    /// `POST /v1/proc/heartbeat`.
    ///
    /// # Errors
    ///
    /// [`Failure`].
    fn heartbeat(&self, runtime: &str) -> Result<(), Failure>;

    /// `POST /v1/proc/calls/<n>`: the decision, committed.
    ///
    /// # Errors
    ///
    /// [`Failure`]; `Refused` when the decision fails the run.
    fn report(&self, n: u32, report: &Report) -> Result<Decided, Failure>;

    /// `POST /v1/proc/calls/<n>/done`: the run clock.
    ///
    /// # Errors
    ///
    /// [`Failure`].
    fn done(&self, n: u32, done: &CallDone) -> Result<Ended, Failure>;

    /// `POST /v1/proc/logs`.
    ///
    /// # Errors
    ///
    /// [`Failure`].
    fn logs(&self, lines: &[LogLine]) -> Result<(), Failure>;

    /// `POST /v1/proc/end`.
    ///
    /// # Errors
    ///
    /// [`Failure`].
    fn end(&self, end: &RunEnd) -> Result<(), Failure>;

    /// The script's `execute` of call `n` through the gateway, as
    /// `run-<id>`: fleetd's key is `run-<id>/<epoch>/0/<n>`.
    ///
    /// # Errors
    ///
    /// [`Failure`]; `Refused` with the gateway's refusal.
    fn execute(&self, run: u64, n: u32, call: &gateway::Call) -> Result<gateway::Answer, Failure>;
}

/// [`Fleet`] over HTTP. Its requests block: call it from plain threads.
pub struct Http {
    base: String,
    client: reqwest::Client,
    runtime: tokio::runtime::Runtime,
    backoff: Backoff,
    /// Signs `:8081` requests when `--machine-key` is set.
    signer: Option<MachineSigner>,
}

impl Http {
    /// fleetd at `base` (`https://fleetd.int.exe.xyz`).
    ///
    /// # Errors
    ///
    /// The runtime cannot start.
    pub fn new(base: &str) -> std::io::Result<Self> {
        Self::with_backoff(base, Backoff::default())
    }

    /// fleetd at `base`, sent again per `backoff`.
    ///
    /// # Errors
    ///
    /// The runtime cannot start.
    pub fn with_backoff(base: &str, backoff: Backoff) -> std::io::Result<Self> {
        let runtime =
            tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build()?;
        let http = reqwest::Client::builder()
            .timeout(TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_default();
        Ok(Self {
            base: base.trim_end_matches('/').to_owned(),
            client: http,
            runtime,
            backoff,
            signer: None,
        })
    }

    /// Signs `:8081` requests with `signer` when set; `None` keeps them
    /// unsigned.
    #[must_use]
    pub fn with_signer(mut self, signer: Option<MachineSigner>) -> Self {
        self.signer = signer;
        self
    }

    /// `req` with the five signed headers when a signer is configured.
    fn signed(
        &self,
        req: reqwest::RequestBuilder,
        method: &reqwest::Method,
        url: &str,
        body: &[u8],
    ) -> Result<reqwest::RequestBuilder, Failure> {
        machine_auth::sign(self.signer.as_ref(), req, method, url, body)
            .map_err(|e| Failure::Refused(e.to_string()))
    }

    fn post<B: Serialize, T: DeserializeOwned>(&self, path: &str, body: &B) -> Result<T, Failure> {
        let body = serde_json::to_vec(body).unwrap_or_default();
        let url = format!("{}{path}", self.base);
        self.send(|| {
            let req = self.client.post(&url).header("content-type", "application/json");
            let req = self.signed(req, &reqwest::Method::POST, &url, &body)?;
            Ok(req.body(body.clone()))
        })
    }

    /// Sends `req()` until fleetd answers anything but a 5xx, or its own
    /// 5xx for `give_up` in a row.
    fn send<T: DeserializeOwned>(
        &self,
        req: impl Fn() -> Result<reqwest::RequestBuilder, Failure>,
    ) -> Result<T, Failure> {
        let mut pause = self.backoff.first;
        let mut failing: Option<Instant> = None;
        loop {
            match self.runtime.block_on(once(req()?)) {
                Ok(out) => return out,
                Err(Retry::Away) => failing = None,
                Err(Retry::Failing(text)) => {
                    let since = *failing.get_or_insert_with(Instant::now);
                    if since.elapsed() >= self.backoff.give_up {
                        let secs = self.backoff.give_up.as_secs();
                        return Err(Failure::Unavailable(format!(
                            "fleetd kept failing for {secs}s: {text}"
                        )));
                    }
                }
            }
            std::thread::sleep(pause);
            pause = (pause * 2).min(self.backoff.ceiling);
        }
    }
}

/// Why a try is sent again.
enum Retry {
    /// fleetd was not reached, or the integration in front of it answered
    /// a 5xx: fleetd restarting.
    Away,
    /// fleetd answered its own 5xx; the text.
    Failing(String),
}

/// One try: `Err` when fleetd was not reached or answered 5xx.
async fn once<T: DeserializeOwned>(
    req: reqwest::RequestBuilder,
) -> Result<Result<T, Failure>, Retry> {
    let res = req.send().await.map_err(|_| Retry::Away)?;
    let status = res.status().as_u16();
    let refused = res.headers().get(REFUSED).and_then(|v| v.to_str().ok()) == Some("1");
    let body = res.text().await.map_err(|_| Retry::Away)?;
    if (500..=599).contains(&status) && !refused {
        // fleetd's own answer has its `code`; a proxy's has none.
        let own = serde_json::from_str::<serde_json::Value>(&body)
            .is_ok_and(|v| v.get("code").is_some_and(serde_json::Value::is_string));
        return Err(if own {
            Retry::Failing(format!("HTTP {status}: {}", body.trim()))
        } else {
            Retry::Away
        });
    }
    if status == 200 && !refused {
        let parsed = if body.trim().is_empty() {
            serde_json::from_str("null")
        } else {
            serde_json::from_str(&body)
        };
        return Ok(
            parsed.map_err(|e| Failure::Refused(format!("fleetd's answer is not valid: {e}")))
        );
    }
    let code = serde_json::from_str::<serde_json::Value>(&body)
        .ok()
        // fleetd's `{error, code, hint}`: the code is `code`.
        .and_then(|v| {
            let code = v.get("code").or_else(|| v.get("error"));
            code.and_then(|e| e.as_str().map(str::to_owned))
        })
        .unwrap_or_default();
    if STOP_CODES.contains(&code.as_str()) {
        return Ok(Err(Failure::Stop(code)));
    }
    Ok(Err(Failure::Refused(format!("fleetd answered HTTP {status}: {}", body.trim()))))
}

#[cfg(test)]
#[path = "fleet_tests.rs"]
mod tests;

impl Fleet for Http {
    fn run(&self) -> Result<RunInfo, Failure> {
        let url = format!("{}{RUN_PATH}", self.base);
        self.send(|| {
            let req = self.client.get(&url);
            self.signed(req, &reqwest::Method::GET, &url, b"")
        })
    }

    fn heartbeat(&self, runtime: &str) -> Result<(), Failure> {
        let _: serde_json::Value =
            self.post(HEARTBEAT_PATH, &Heartbeat { runtime: runtime.to_owned() })?;
        Ok(())
    }

    fn report(&self, n: u32, report: &Report) -> Result<Decided, Failure> {
        self.post(&format!("{CALLS_PATH}/{n}"), report)
    }

    fn done(&self, n: u32, done: &CallDone) -> Result<Ended, Failure> {
        self.post(&format!("{CALLS_PATH}/{n}/done"), done)
    }

    fn logs(&self, lines: &[LogLine]) -> Result<(), Failure> {
        let _: serde_json::Value = self.post(LOGS_PATH, &Logs { lines: lines.to_vec() })?;
        Ok(())
    }

    fn end(&self, end: &RunEnd) -> Result<(), Failure> {
        let _: serde_json::Value = self.post(END_PATH, end)?;
        Ok(())
    }

    fn execute(&self, run: u64, n: u32, call: &gateway::Call) -> Result<gateway::Answer, Failure> {
        let body = serde_json::to_vec(call).unwrap_or_default();
        let url = format!("{}{CALL_PATH}", self.base);
        self.send(|| {
            let req = self
                .client
                .post(&url)
                .header(AGENT, format!("run-{run}"))
                .header(STEP, 0)
                .header(ATTEMPT, 1)
                .header(CALL, n)
                .header("content-type", "application/json");
            let req = self.signed(req, &reqwest::Method::POST, &url, &body)?;
            Ok(req.body(body.clone()))
        })
    }
}

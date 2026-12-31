//! The replication task (`agentd/replication.md`, "The replication task in
//! agentd"): from startup step 8, it pushes every committed event to
//! fleetd, oldest first, through the `fleetd` peer integration. The
//! checks and the batches are `daffy_core::replica`'s; this module is the
//! HTTP, the wake, the backoff and the two alerts.
//!
//! It reads the log on its own connection and never writes it, except its
//! alerts. The commit path never waits for it: a commit only wakes it.

use std::path::Path;
use std::sync::{Arc, Weak};
use std::time::Duration;

use daffy_core::definition::Replication;
use daffy_core::hooks::Sink;
use daffy_core::log::payloads::{AlertCode, AlertRaised};
use daffy_core::log::{LogError, Store};
use daffy_core::proxy::AGENT;
use daffy_core::replica::{
    Accepted, After, Push, Refusal, Reject, State, batch, check_start, resume,
};
use daffy_core::{Clock, Seq};
use tokio::runtime::Handle;
use tokio::sync::{Notify, watch};

use crate::agent::Shared;
use crate::machine_auth::{self, MachineSigner};

/// Where fleetd's agent API is: the `fleetd` peer integration
/// (`https://fleetd.int.exe.xyz`), and the client that reaches it.
#[derive(Clone)]
pub struct Link {
    base: String,
    client: reqwest::Client,
    /// Signs every request to fleetd's `:8081` plane when `--machine-key` is set.
    signer: Option<MachineSigner>,
}

impl Link {
    /// `base` without a trailing `/`, for example `https://fleetd.int.exe.xyz`.
    #[must_use]
    pub fn new(base: &str) -> Self {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self::with_client(base, client)
    }

    /// With a client of the caller's: tests set the `X-Exedev-Source-Vm`
    /// header that the exe.dev edge adds.
    #[must_use]
    pub fn with_client(base: &str, client: reqwest::Client) -> Self {
        Self { base: base.trim_end_matches('/').to_owned(), client, signer: None }
    }

    /// Sets the machine signer for fleetd's `:8081` plane.
    #[must_use]
    pub fn with_signer(mut self, signer: Option<MachineSigner>) -> Self {
        self.signer = signer;
        self
    }

    fn url(&self, path: &str) -> String {
        format!("{}/v1/replica{path}", self.base)
    }

    /// fleetd's state of the replica of `agent` (`x-daffy-agent`): the
    /// agent's own, or a child's (`core/children.md`, "Log after the end").
    ///
    /// # Errors
    ///
    /// fleetd is unreachable or answers with an error.
    pub(crate) async fn state(&self, agent: &str) -> Result<State, String> {
        let url = self.url("/state");
        let req = self.client.get(url.as_str()).header(AGENT, agent);
        let req = machine_auth::sign(self.signer.as_ref(), req, &reqwest::Method::GET, &url, b"")
            .map_err(|e| e.to_string())?;
        let res = req.send().await;
        let res = res.map_err(|e| format!("fleetd is unreachable: {e}"))?;
        let status = res.status();
        let body = res.bytes().await.map_err(|e| format!("fleetd's answer broke off: {e}"))?;
        if !status.is_success() {
            return Err(format!("fleetd answered {status}: {}", String::from_utf8_lossy(&body)));
        }
        serde_json::from_slice(&body).map_err(|e| format!("fleetd's state: {e}"))
    }

    /// One `POST /v1/replica` of `push` as `agent` (`x-daffy-agent`).
    pub(crate) async fn push(&self, agent: &str, push: &Push) -> Result<Answer, String> {
        let body = serde_json::to_vec(push).map_err(|e| e.to_string())?;
        let url = self.url("");
        let req = self
            .client
            .post(url.as_str())
            .header(AGENT, agent)
            .header("content-type", "application/json");
        let req =
            machine_auth::sign(self.signer.as_ref(), req, &reqwest::Method::POST, &url, &body)
                .map_err(|e| e.to_string())?;
        let res = req.body(body).send().await;
        let res = res.map_err(|e| format!("fleetd is unreachable: {e}"))?;
        let status = res.status().as_u16();
        let body = res.bytes().await.map_err(|e| format!("fleetd's answer broke off: {e}"))?;
        let text = || String::from_utf8_lossy(&body).into_owned();
        match status {
            200 => serde_json::from_slice(&body).map(Answer::Accepted).map_err(|e| e.to_string()),
            409 => serde_json::from_slice(&body)
                .map(Answer::Refused)
                .map_err(|e| format!("fleetd answered 409: {}: {e}", text())),
            _ => Err(format!("fleetd answered {status}: {}", text())),
        }
    }

    /// Pushes the log `reader` of child `agent`, whose own task is gone
    /// (its unit ended or was lost), until fleetd has every event
    /// (`agentd/replication.md`, "A child's data directory"). One pass: a
    /// failure is the error, and the next clean tries again.
    ///
    /// # Errors
    ///
    /// fleetd is unreachable or refuses, the log was rejected before, or
    /// the log does not read.
    pub(crate) async fn drain(&self, agent: &str, reader: &Store) -> Result<(), String> {
        let broke = |e: LogError| format!("its log does not read: {e}");
        let last = reader.last_seq().map_err(broke)?;
        let state = self.state(agent).await?;
        if state.replicated_seq >= last {
            return Ok(());
        }
        if rejected_before(reader).map_err(broke)? {
            return Err("fleetd rejected its log before (replication_rejected)".to_owned());
        }
        let mut after = check_start(reader, &state)
            .map_err(broke)?
            .map_err(|why| format!("fleetd rejected its log: {why}"))?;
        while after.seq < last {
            let push = batch(reader, &after, TAIL_BATCH).map_err(broke)?;
            let next = match self.push(agent, &push).await? {
                Answer::Accepted(a) => After { seq: a.replicated_seq, hash: a.last_hash },
                Answer::Refused(r) if r.error == Reject::Behind => {
                    After { seq: r.replicated_seq, hash: r.last_hash }
                }
                Answer::Refused(r) => match resume(reader, &push.after, &r).map_err(broke)? {
                    Some(a) => a,
                    None => return Err(format!("fleetd rejected its log: {}", r.error.code())),
                },
            };
            if next.seq == after.seq {
                return Err(format!("fleetd stays at seq {} of {last}", after.seq));
            }
            after = next;
        }
        Ok(())
    }
}

/// The batch size of [`Link::drain`]: the default `replication.batch_bytes`.
const TAIL_BATCH: u64 = 1 << 20;

/// First wait after a failed request; it doubles up to [`BACKOFF_MAX`].
const BACKOFF_START: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(60);

/// What a request gave.
pub(crate) enum Answer {
    Accepted(Accepted),
    Refused(Refusal),
}

/// The task's parts.
struct Task {
    link: Link,
    /// `x-daffy-agent`: the log's agent (M7).
    agent: String,
    /// The agent, for the alerts only. The task ends once it is gone or
    /// stopping.
    shared: Weak<Shared>,
    clock: Arc<dyn Clock>,
    stderr: Sink,
    settings: Replication,
    /// The last seq fleetd accepted, for the gateway calls that wait for it
    /// (`codemode::Gateway`).
    acked: watch::Sender<Seq>,
}

/// Startup step 8: starts the task when agentd has a fleetd (`--fleetd`),
/// with the `[replication]` settings of the definition at this start.
/// Each commit on the agent's writer wakes it. `acked` hears each seq that
/// fleetd accepted; the task drops it when it ends.
///
/// The log is read here, not in the task: the last seq at step 8 is the
/// mark for the lag alert while fleetd has not answered. A task that runs
/// late would take later events as maybe on fleetd and never alert on them.
pub(crate) fn start(
    link: Option<Link>,
    data: &Path,
    shared: &Arc<Shared>,
    (clock, stderr): (&Arc<dyn Clock>, &Sink),
    settings: &Replication,
    (runtime, acked): (&Handle, watch::Sender<Seq>),
) {
    let Some(link) = link else { return };
    let db = data.join(crate::startup::DB);
    let reader = match Store::open(&db, clock.clone()) {
        Ok(r) => r,
        Err(e) => return stderr(&format!("replication: cannot read the log: {e}")),
    };
    let agent = match reader.agent() {
        Ok(a) => a.name,
        Err(e) => return stderr(&format!("replication: cannot read the log: {e}")),
    };
    let task = Task {
        link,
        agent,
        shared: Arc::downgrade(shared),
        clock: clock.clone(),
        stderr: stderr.clone(),
        settings: settings.clone(),
        acked,
    };
    let wake = Arc::new(Notify::new());
    let on = wake.clone();
    shared.write(|s| s.on_commit(Arc::new(move || on.notify_one())));
    // Until fleetd answers, the events after step 8 are surely not on it.
    let start = reader.last_seq().unwrap_or(Seq(0));
    runtime.spawn(task.run(reader, start, wake));
}

/// `replication_lag`: raised once when the time lag passes
/// `replication.lag_alert`, again only after it caught up.
#[derive(Default)]
struct Lag {
    raised: bool,
}

impl Task {
    /// `reader`: `<data>/agent.db`, opened again for reads at step 8, when
    /// its last seq was `start`.
    async fn run(self, mut reader: Store, start: Seq, wake: Arc<Notify>) {
        match rejected_before(&reader) {
            Ok(false) => {}
            Ok(true) => return,
            Err(e) => return self.line(&format!("replication: cannot read the log: {e}")),
        }
        let mut lag = Lag::default();
        let Some(mut after) = self.connect(&mut reader, start, &mut lag).await else { return };
        self.acked.send_replace(after.seq);
        let mut backoff = BACKOFF_START;
        while self.alive() {
            let push = match batch(&reader, &after, self.settings.batch_bytes.0) {
                Ok(p) => p,
                Err(e) => return self.line(&format!("replication: cannot read the log: {e}")),
            };
            let sent = push.events.len();
            match self.push(&push).await {
                Ok(Answer::Accepted(a)) => {
                    after = After { seq: a.replicated_seq, hash: a.last_hash };
                    self.acked.send_replace(after.seq);
                    backoff = BACKOFF_START;
                }
                Ok(Answer::Refused(r)) if r.error == Reject::Behind => {
                    after = After { seq: r.replicated_seq, hash: r.last_hash };
                    self.acked.send_replace(after.seq);
                    continue;
                }
                Ok(Answer::Refused(r)) => match resume(&reader, &push.after, &r) {
                    Ok(Some(a)) => {
                        after = a;
                        continue;
                    }
                    Ok(None) => return self.reject(&reader, r.error.code()),
                    Err(e) => return self.line(&format!("replication: cannot read the log: {e}")),
                },
                Err(e) => {
                    self.line(&format!("replication: {e}; retry in {}s", backoff.as_secs()));
                    self.check_lag(&reader, after.seq, &mut lag);
                    backoff = wait(backoff).await;
                    continue;
                }
            }
            self.check_lag(&reader, after.seq, &mut lag);
            if sent > 0 && push.agent_seq > after.seq {
                continue;
            }
            tokio::select! {
                () = wake.notified() => {}
                () = tokio::time::sleep(self.settings.heartbeat) => {}
            }
        }
    }

    /// Asks fleetd for its state until it answers, then checks it against
    /// the log; `start` is the last seq at step 8, for the lag alert until
    /// then. `None`: the task ends (stopped, rejected, or the log broke).
    async fn connect(&self, reader: &mut Store, start: Seq, lag: &mut Lag) -> Option<After> {
        let mut backoff = BACKOFF_START;
        let state = loop {
            if !self.alive() {
                return None;
            }
            match self.state().await {
                Ok(s) => break s,
                Err(e) => {
                    self.line(&format!("replication: {e}; retry in {}s", backoff.as_secs()));
                    self.check_lag(reader, start, lag);
                    backoff = wait(backoff).await;
                }
            }
        };
        match check_start(reader, &state) {
            Ok(Ok(a)) => Some(a),
            Ok(Err(why)) => {
                self.reject(reader, &why);
                None
            }
            Err(e) => {
                self.line(&format!("replication: cannot read the log: {e}"));
                None
            }
        }
    }

    /// Whether the agent still runs and no stop is asked for.
    fn alive(&self) -> bool {
        self.shared.upgrade().is_some_and(|s| !s.stopping())
    }

    async fn state(&self) -> Result<State, String> {
        self.link.state(&self.agent).await
    }

    async fn push(&self, push: &Push) -> Result<Answer, String> {
        self.link.push(&self.agent, push).await
    }

    /// `replication_lag` when the first event fleetd lacks is older than
    /// `replication.lag_alert`.
    fn check_lag(&self, reader: &Store, acked: Seq, lag: &mut Lag) {
        let last = reader.last_seq().unwrap_or(acked);
        if last <= acked {
            lag.raised = false;
            return;
        }
        let Ok(Some(first)) = reader.row(acked.next()) else { return };
        let behind = self.clock.now().saturating_since(first.ts);
        if lag.raised || behind <= self.settings.lag_alert {
            return;
        }
        lag.raised = true;
        let alert = AlertRaised::replication_lag(last.get() - acked.get(), behind);
        self.raise(&alert);
    }

    /// `replication_rejected`, then the task ends: it never sends again.
    fn reject(&self, reader: &Store, error: &str) {
        let name = reader.agent().map(|a| a.name).unwrap_or_default();
        self.raise(&AlertRaised::replication_rejected(error, &name));
    }

    fn raise(&self, alert: &AlertRaised) {
        let Some(shared) = self.shared.upgrade() else { return };
        let raised = shared.write(|s| s.transaction(|tx| tx.raise(alert)));
        match raised {
            Ok(_) => (self.stderr)(&alert.line()),
            Err(e) => self.line(&format!("{}; and the alert failed: {e}", alert.line())),
        }
    }

    fn line(&self, text: &str) {
        (self.stderr)(text);
    }
}

/// Sleeps `backoff`; returns the next one.
async fn wait(backoff: Duration) -> Duration {
    tokio::time::sleep(backoff).await;
    (backoff * 2).min(BACKOFF_MAX)
}

/// Whether this log already raised `replication_rejected`: then it stays
/// stopped across restarts until the operator restores (invariant 4).
fn rejected_before(store: &Store) -> Result<bool, LogError> {
    let alerts = store.db().query_row(
        "SELECT COUNT(*) FROM events WHERE kind = 'alert_raised'
         AND json_extract(payload, '$.code') = ?1",
        [AlertCode::ReplicationRejected.as_str()],
        |r| r.get::<_, i64>(0),
    )?;
    Ok(alerts > 0)
}

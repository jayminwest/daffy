//! The command task (`fleetd/supervision.md`, "Commands to agentd"):
//! fleetd cannot open a connection to an agent, so agentd holds one open.
//!
//! One task, started with the definition sync task (startup step 14) when
//! agentd has `--fleetd`. It long-polls `GET /v1/control?after=<id>` with
//! `wait` = `definition.sync_wait`, applies each command with
//! [`control::apply_command`] (a `pause` or `resume` by `fleetd` or by
//! `operator`) or, for `compact`, asks the loop for an `Operator`
//! compaction as `daffy compact` does, and acks it with the seq of its
//! effect. Each op sets a state, so a crash before
//! the ack applies it again. An unreachable fleetd is retried after
//! `definition.retry`, with no limit.
//!
//! A subagent's agentd polls for its own commands (daffy-acac): both
//! requests carry its path as `x-daffy-agent`, and it applies only
//! commands whose `agent` is that path. Any other answer is an error of the
//! poll, so a fleetd that ignores the header never hands it its parent's.

use std::sync::{Arc, Weak};
use std::time::Duration;

use daffy_core::Seq;
use daffy_core::control;
use daffy_core::definition::DefinitionSync;
use daffy_core::fleet::supervision::{COMPACT, Command};
use serde_json::json;

use super::Shared;
use crate::channels::cli::Control as _;
use crate::machine_auth::{self, MachineSigner};

/// Time a request may take past its `wait` before it counts as failed.
const POLL_MARGIN: Duration = Duration::from_secs(30);

/// Starts the task; it ends when the agent stops or is dropped. `child`
/// is a subagent's path, which it sends as `x-daffy-agent`.
pub(crate) fn spawn(
    shared: &Arc<Shared>,
    fleetd: &str,
    child: Option<String>,
    signer: Option<MachineSigner>,
) {
    let base = fleetd.trim_end_matches('/');
    let task = Task {
        shared: Arc::downgrade(shared),
        http: reqwest::Client::new(),
        poll: format!("{base}/v1/control"),
        ack: format!("{base}/v1/control/ack"),
        child,
        signer,
        after: 0,
        down: false,
    };
    tokio::spawn(task.run());
}

struct Task {
    shared: Weak<Shared>,
    http: reqwest::Client,
    poll: String,
    ack: String,
    /// `x-daffy-agent` of a subagent: its path.
    child: Option<String>,
    /// Signs fleetd `:8081` calls when `--machine-key` is set.
    signer: Option<MachineSigner>,
    /// The id of the last command applied and acked.
    after: u64,
    /// fleetd failed the last request (its line is on stderr once).
    down: bool,
}

impl Task {
    fn settings(&self) -> Option<DefinitionSync> {
        let shared = self.shared.upgrade()?;
        (!shared.stopping()).then(|| shared.current().def.definition)
    }

    fn line(&self, line: &str) {
        if let Some(shared) = self.shared.upgrade() {
            (shared.stderr)(line);
        }
    }

    async fn run(mut self) {
        while let Some(s) = self.settings() {
            let done = match self.get(s.sync_wait).await {
                Ok(cmds) => self.apply_all(cmds).await,
                Err(e) => Err(e),
            };
            match done {
                Ok(()) => self.down = false,
                Err(e) => {
                    if !self.down {
                        self.line(&format!(
                            "agentd: cannot get commands from fleetd: {e}. agentd retries"
                        ));
                    }
                    self.down = true;
                    tokio::time::sleep(s.retry).await;
                }
            }
        }
    }

    /// `req` with `x-daffy-agent` when this is a subagent.
    fn named(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match &self.child {
            Some(path) => req.header(daffy_core::proxy::AGENT, path.as_str()),
            None => req,
        }
    }

    async fn get(&self, wait: Duration) -> Result<Vec<Command>, String> {
        let url = format!("{}?after={}&wait={}", self.poll, self.after, wait.as_secs());
        let req = self.named(self.http.get(url.as_str()).timeout(wait + POLL_MARGIN));
        let req = machine_auth::sign(self.signer.as_ref(), req, &reqwest::Method::GET, &url, b"")
            .map_err(|e| e.to_string())?;
        let res = req.send().await.map_err(|e| e.to_string())?;
        let status = res.status().as_u16();
        let body = res.text().await.map_err(|e| e.to_string())?;
        match status {
            200 => {}
            204 => return Ok(Vec::new()),
            other => return Err(format!("fleetd answered {other}: {}", body.trim())),
        }
        let cmds: Vec<Command> =
            serde_json::from_str(&body).map_err(|e| format!("fleetd gave bad commands: {e}"))?;
        self.own(&cmds)?;
        Ok(cmds)
    }

    /// A subagent's commands must each be for its path: a fleetd that
    /// ignores `x-daffy-agent` sends the agent's.
    fn own(&self, cmds: &[Command]) -> Result<(), String> {
        let Some(path) = &self.child else { return Ok(()) };
        let Some(c) = cmds.iter().find(|c| c.agent.as_ref() != Some(path)) else { return Ok(()) };
        let (id, of) = (c.id, c.agent.as_deref().unwrap_or("no agent"));
        Err(format!("fleetd sent command {id} of {of}, not of {path}: is it older than agentd?"))
    }

    async fn apply_all(&mut self, cmds: Vec<Command>) -> Result<(), String> {
        for cmd in cmds {
            let Some(shared) = self.shared.upgrade() else { return Ok(()) };
            let seq = if cmd.op == COMPACT {
                shared.compact(false, &cmd.reason).map_err(|e| e.to_string())
            } else {
                let applied =
                    shared.write(|s| control::apply_command(s, &cmd.op, &cmd.by, &cmd.reason));
                shared.wake();
                applied.map_err(|e| e.to_string())
            }
            .map_err(|e| format!("cannot apply command {} ({}): {e}", cmd.id, cmd.op))?;
            drop(shared);
            self.send_ack(cmd.id, seq).await?;
            self.after = cmd.id;
        }
        Ok(())
    }

    async fn send_ack(&self, id: u64, seq: Seq) -> Result<(), String> {
        let body = json!({ "id": id, "seq": seq }).to_string();
        let req = self
            .http
            .post(self.ack.as_str())
            .header("content-type", "application/json")
            .timeout(POLL_MARGIN);
        let req = self.named(req);
        let req = machine_auth::sign(
            self.signer.as_ref(),
            req,
            &reqwest::Method::POST,
            &self.ack,
            body.as_bytes(),
        )
        .map_err(|e| e.to_string())?;
        let res = req.body(body).send().await.map_err(|e| e.to_string())?;
        match res.status().as_u16() {
            // 404: fleetd forgot the command (a rebuilt fleet.db); nothing to ack.
            200 | 404 => Ok(()),
            other => Err(format!("fleetd answered {other} to the ack of command {id}")),
        }
    }
}

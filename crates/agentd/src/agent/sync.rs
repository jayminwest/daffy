//! The definition sync task (`fleetd/definitions.md`, "The sync task in
//! agentd"): fleetd's version always wins.
//!
//! One task, started after `Inbox::open` (startup step 14) when agentd has
//! `--fleetd`. It long-polls `GET /v1/definition?after=<n>`, writes each
//! new text to `<data>/definition.toml` (temp file, `fsync`, rename,
//! `fsync` of `<data>`) and wakes the loop, which loads it at the next step
//! boundary. Each `definition.check_every` it hashes the file; a file that
//! is not fleetd's last text is written again with `definition_overwritten`.
//! The first request asks for the version in effect too (`after=<n-1>`), so
//! a file edited by hand before a restart is found at once, not only after
//! the next save.
//! An unreachable fleetd is retried after `definition.retry`, with no limit,
//! and the last file stays in use (O10). The task appends no other event.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write as _};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::Duration;

use daffy_core::Hash;
use daffy_core::children::Kind;
use daffy_core::definition::{self, DefinitionSync};
use daffy_core::log::payloads::AlertRaised;
use serde::Deserialize;
use tokio::time::Instant;

use super::Shared;
use crate::definition::FILE;
use crate::machine_auth::{self, MachineSigner};

/// Time a sync request may take past its `wait` before it counts as failed.
const POLL_MARGIN: Duration = Duration::from_secs(30);

/// A 200 answer: fleetd's latest version.
#[derive(Debug, Clone, Deserialize)]
struct Sent {
    version: u64,
    sha256: Hash,
    text: String,
}

/// Starts fleetd's two long-polls of an agent with `--fleetd`: this task
/// and the command task ([`super::commands`]). A subagent's agentd names
/// itself with `x-daffy-agent` on both: it gets its own definition and the
/// operator's commands to its path (daffy-acac) and its budget `resume`
/// (daffy-8771). fleetd's other commands are its parent's, which reach it
/// through the cascade (A13).
pub(crate) fn spawn_all(
    shared: &Arc<Shared>,
    data: &Path,
    fleetd: &str,
    text: &str,
    signer: Option<MachineSigner>,
) {
    let name = super::lock(&shared.store).agent().map(|a| a.name).unwrap_or_default();
    let child = (Kind::of(&name) == Kind::Subagent).then_some(name);
    spawn(shared, data, fleetd, text, child.clone(), signer.clone());
    super::commands::spawn(shared, fleetd, child, signer);
}

/// Starts the task for the agent whose definition in effect is `text`,
/// with `version` `n` (0 if none). It first asks for versions after `n-1`:
/// fleetd's text of `n` is what the file must hold, so it is checked as in
/// step 4. Later requests ask for versions after the last one sent, or
/// after `n` if fleetd had none to send. It ends
/// when the agent stops or is dropped.
fn spawn(
    shared: &Arc<Shared>,
    data: &Path,
    fleetd: &str,
    text: &str,
    child: Option<String>,
    signer: Option<MachineSigner>,
) {
    let running = definition::number(text).unwrap_or(0);
    let task = Task {
        shared: Arc::downgrade(shared),
        http: reqwest::Client::new(),
        child,
        signer,
        url: format!("{}/v1/definition", fleetd.trim_end_matches('/')),
        data: data.to_owned(),
        after: running.saturating_sub(1),
        running,
        sent: None,
        down: false,
    };
    tokio::spawn(task.run());
}

struct Task {
    shared: Weak<Shared>,
    http: reqwest::Client,
    /// `x-daffy-agent` of a subagent: its path.
    child: Option<String>,
    /// Signs fleetd `:8081` calls when `--machine-key` is set.
    signer: Option<MachineSigner>,
    url: String,
    data: PathBuf,
    /// The `version` of the last text fleetd sent, or one less than that of
    /// the definition at start.
    after: u64,
    /// The `version` of the definition at start (0 if none).
    running: u64,
    /// The last text fleetd sent: what the file must hold.
    sent: Option<Sent>,
    /// fleetd failed the last request (its line is on stderr once).
    down: bool,
}

impl Task {
    /// The current `[definition]` settings, or `None` once the agent stops.
    fn settings(&self) -> Option<DefinitionSync> {
        let shared = self.shared.upgrade()?;
        (!shared.stopping()).then(|| shared.current().def.definition)
    }

    async fn run(mut self) {
        let Some(mut every) = self.settings().map(|s| s.check_every) else { return };
        let mut check_at = Instant::now() + every;
        while let Some(settings) = self.settings() {
            let answer = {
                let http = (&self.http, self.child.as_deref(), self.signer.as_ref());
                let request = request(http, &self.url, self.after, &settings);
                tokio::pin!(request);
                loop {
                    tokio::select! {
                        answer = &mut request => break answer,
                        () = tokio::time::sleep_until(check_at) => {
                            self.check();
                            every = self.settings().map_or(every, |s| s.check_every);
                            check_at = Instant::now() + every;
                        }
                    }
                }
            };
            self.apply(answer);
        }
    }

    fn line(&self, line: &str) {
        if let Some(shared) = self.shared.upgrade() {
            (shared.stderr)(line);
        }
    }

    fn apply(&mut self, answer: Result<Option<Sent>, String>) {
        let sent = match answer {
            Ok(sent) => sent,
            Err(e) => {
                if !self.down {
                    self.line(&format!(
                        "agentd: cannot get the definition from fleetd: {e}. agentd keeps its definition and retries"
                    ));
                }
                self.down = true;
                return;
            }
        };
        self.down = false;
        let Some(sent) = sent else {
            // No version `n` (a restored fleetd with an older latest): ask
            // after `n` from now on, as without the first request.
            self.after = self.after.max(self.running);
            return;
        };
        self.after = sent.version;
        // fleetd's text of the version in effect at start: a file that
        // differs was edited by hand.
        let seed = self.sent.is_none() && self.running > 0 && sent.version == self.running;
        if seed {
            self.sent = Some(sent);
            self.check();
            return;
        }
        if let Err(e) = self.write_if_changed(&sent.text) {
            self.line(&format!("agentd: cannot write {FILE}: {e}"));
        }
        self.sent = Some(sent);
    }

    /// Writes `text` unless the file holds it; wakes the loop after a write.
    fn write_if_changed(&self, text: &str) -> io::Result<bool> {
        if fs::read(self.data.join(FILE)).is_ok_and(|b| b == text.as_bytes()) {
            return Ok(false);
        }
        write(&self.data, text)?;
        if let Some(shared) = self.shared.upgrade() {
            shared.wake();
        }
        Ok(true)
    }

    /// Step 4: the file must hash to fleetd's last text.
    fn check(&self) {
        let Some(sent) = &self.sent else { return };
        match self.write_if_changed(&sent.text) {
            Ok(false) => {}
            Ok(true) => {
                let alert = AlertRaised::definition_overwritten(&definition::version(&sent.text));
                let Some(shared) = self.shared.upgrade() else { return };
                match shared.write(|s| s.transaction(|tx| tx.raise(&alert))) {
                    Ok(_) => (shared.stderr)(&alert.line()),
                    Err(e) => {
                        (shared.stderr)(&format!("agentd: cannot raise {}: {e}", alert.line()));
                    }
                }
            }
            Err(e) => self.line(&format!("agentd: cannot write {FILE}: {e}")),
        }
    }
}

/// One sync request; a failure returns after `definition.retry`.
async fn request(
    http: (&reqwest::Client, Option<&str>, Option<&MachineSigner>),
    url: &str,
    after: u64,
    s: &DefinitionSync,
) -> Result<Option<Sent>, String> {
    let answer = get(http, url, after, s.sync_wait).await;
    if answer.is_err() {
        tokio::time::sleep(s.retry).await;
    }
    answer
}

async fn get(
    (http, child, signer): (&reqwest::Client, Option<&str>, Option<&MachineSigner>),
    url: &str,
    after: u64,
    wait: Duration,
) -> Result<Option<Sent>, String> {
    let url = format!("{url}?after={after}&wait={}", wait.as_secs());
    let mut get = http.get(url.as_str()).timeout(wait + POLL_MARGIN);
    if let Some(name) = child {
        get = get.header(daffy_core::proxy::AGENT, name);
    }
    let get = machine_auth::sign(signer, get, &reqwest::Method::GET, &url, b"")
        .map_err(|e| e.to_string())?;
    let res = get.send().await.map_err(|e| e.to_string())?;
    let status = res.status().as_u16();
    let body = res.text().await.map_err(|e| e.to_string())?;
    match status {
        200 => {
            let sent: Sent = serde_json::from_str(&body)
                .map_err(|e| format!("fleetd gave a bad definition: {e}"))?;
            if Hash::of(sent.text.as_bytes()) != sent.sha256 {
                return Err(format!(
                    "fleetd's text of version {} does not match its sha256",
                    sent.version
                ));
            }
            Ok(Some(sent))
        }
        204 => Ok(None),
        other => Err(format!("fleetd answered {other}: {}", body.trim())),
    }
}

/// `<data>/definition.toml` = `text`: a temp file in `<data>`, `fsync`,
/// rename, `fsync` of `<data>`. Mode 0640 (`agentd/vm.md`), set after the
/// open: the unit's `UMask=0077` would make it 0600, and a temp file left by
/// a crash keeps its old mode.
pub(crate) fn write(data: &Path, text: &str) -> io::Result<()> {
    let tmp = data.join(format!(".{FILE}.tmp"));
    let mut f =
        OpenOptions::new().write(true).create(true).truncate(true).mode(0o640).open(&tmp)?;
    f.set_permissions(fs::Permissions::from_mode(0o640))?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    fs::rename(&tmp, data.join(FILE))?;
    File::open(data)?.sync_all()
}

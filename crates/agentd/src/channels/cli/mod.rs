//! The `cli` channel and the control socket (`agentd/channels/cli.md`).
//!
//! [`CliChannel`] is the [`Channel`] adapter. Its `start` listens on
//! `<data>/agentd.sock` (mode `0660`, group from the unit, peer uid checked) and serves the
//! NDJSON ops of [`daffy_core::control::Request`]:
//!
//! - `send`: `InboxHandle::receive` of a `cli` item; `{seq}` after commit.
//! - `pause`, `resume`, `compact`: the [`Control`] the loop implements.
//! - `status`, `follow`: read on the socket's own connection, never
//!   through the writer, so they cannot delay a step.
//! - `link_send`, `link_verify`, `link_hold`: the parent link
//!   ([`crate::channels::link`]), from the other agentd on the VM. A peer
//!   with agentd's own uid gets these ops only.
//!
//! Outbound, the log is the medium: `send` to `cli` writes nothing and
//! returns the step id; a client sees the reply through `follow`. Call
//! [`CliChannel::committed`] after each commit to wake `follow` streams at
//! once; else they poll.

mod control;
mod follow;
mod server;
mod status;

use std::fs;
use std::io;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use daffy_core::channels::{
    AdapterError, Address, Channel, IdemKey, InboxHandle, Outgoing, SentId, VerifyResult,
};
use daffy_core::definition::Definition;
use daffy_core::timefmt::Zone;
use daffy_core::{Clock, Timestamp};
use serde_json::{Value, json};
use tokio::runtime::Handle;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

pub use control::{Control, ControlError, StoreControl, by_name};

/// How often a `follow` stream looks for new events when nothing wakes it.
pub const POLL: Duration = Duration::from_millis(200);

/// Where the socket is and who may use it.
#[derive(Debug, Clone)]
pub struct Config {
    /// `<data>/agentd.sock`.
    pub socket: PathBuf,
    /// `<data>/agent.db`, opened read-only by `status` and `follow`.
    pub db: PathBuf,
    /// The operator's uid (`--operator`). Only this uid gets an answer.
    pub operator_uid: u32,
    /// Version and commit, for `status`.
    pub binary: String,
    /// How often `follow` polls; [`POLL`] in agentd.
    pub poll: Duration,
}

impl Config {
    /// The socket and DB of the data directory `data`, for the operator's
    /// uid (`daffy_core::operator::uid`).
    #[must_use]
    pub fn of(data: &Path, binary: impl Into<String>, operator_uid: u32) -> Self {
        Self {
            socket: data.join(daffy_core::control::SOCKET),
            db: data.join("agent.db"),
            operator_uid,
            binary: binary.into(),
            poll: POLL,
        }
    }
}

/// The definition fields the channel reads, from the last boundary.
#[derive(Debug, Clone)]
pub(crate) struct Settings {
    /// The definition in effect: the parent link cuts with it.
    def: Arc<Definition>,
    max_text: usize,
    follow_buffer: usize,
    zone: Zone,
    timezone: String,
}

impl Settings {
    fn of(def: &Definition) -> Self {
        let cli = &def.channels.cli;
        Self {
            def: Arc::new(def.clone()),
            max_text: usize::try_from(cli.max_text.bytes()).unwrap_or(usize::MAX),
            follow_buffer: usize::try_from(cli.follow_buffer).unwrap_or(usize::MAX).max(1),
            zone: Zone::named(&def.timezone).unwrap_or_else(|_| Zone::utc()),
            timezone: def.timezone.clone(),
        }
    }
}

/// The `cli` adapter and its socket server.
pub struct CliChannel {
    config: Config,
    control: Arc<dyn Control>,
    clock: Arc<dyn Clock>,
    settings: Arc<RwLock<Settings>>,
    commits: Arc<Notify>,
    dropped: Arc<AtomicU64>,
    runtime: Handle,
    server: Mutex<Option<JoinHandle<()>>>,
}

impl CliChannel {
    /// The adapter; [`Channel::start`] listens. The server runs on `runtime`.
    #[must_use]
    pub fn new(
        config: Config,
        def: &Definition,
        control: Arc<dyn Control>,
        clock: Arc<dyn Clock>,
        runtime: Handle,
    ) -> Self {
        Self {
            config,
            control,
            clock,
            settings: Arc::new(RwLock::new(Settings::of(def))),
            commits: Arc::new(Notify::new()),
            dropped: Arc::new(AtomicU64::new(0)),
            runtime,
            server: Mutex::new(None),
        }
    }

    /// Takes the `cli` fields of the definition loaded at a step boundary.
    pub fn load(&self, def: &Definition) {
        let new = Settings::of(def);
        match self.settings.write() {
            Ok(mut s) => *s = new,
            Err(poisoned) => *poisoned.into_inner() = new,
        }
    }

    /// Wakes every `follow` stream: an event committed.
    pub fn committed(&self) {
        self.commits.notify_waiters();
    }

    /// How many `follow` clients were dropped for being slow.
    #[must_use]
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Stops listening, closes every connection and removes the socket.
    pub fn stop(&self) {
        let handle = match self.server.lock() {
            Ok(mut s) => s.take(),
            Err(poisoned) => poisoned.into_inner().take(),
        };
        if let Some(h) = handle {
            h.abort();
            let _ = fs::remove_file(&self.config.socket);
        }
    }

    fn settings(&self) -> Settings {
        match self.settings.read() {
            Ok(s) => s.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }
}

impl Drop for CliChannel {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Binds `path` with mode `0660`: its group is agentd's (`daffy-op` on a
/// VM, `agentd/vm.md`), and the peer check stops every uid but the
/// operator's. A socket file that no process listens on
/// is a leftover of a crash: it is removed.
fn bind(path: &Path) -> Result<UnixListener, String> {
    let shown = path.display();
    match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_socket() => {
            if UnixStream::connect(path).is_ok() {
                return Err(format!(
                    "another agentd listens on {shown}. Stop it, or give this one another --data"
                ));
            }
            fs::remove_file(path)
                .map_err(|e| format!("cannot remove the stale socket {shown}: {e}"))?;
        }
        Ok(_) => {
            return Err(format!(
                "{shown} exists and is not a socket. Move it away and start again"
            ));
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("cannot read {shown}: {e}")),
    }
    let listener =
        UnixListener::bind(path).map_err(|e| format!("cannot listen on {shown}: {e}"))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o660))
        .and_then(|()| listener.set_nonblocking(true))
        .map_err(|e| format!("cannot set up {shown}: {e}"))?;
    Ok(listener)
}

impl Channel for CliChannel {
    fn family(&self) -> &'static str {
        "cli"
    }

    fn start(&self, inbox: Arc<dyn InboxHandle>) -> Result<(), AdapterError> {
        self.stop();
        let listener = bind(&self.config.socket).map_err(AdapterError)?;
        let listener = {
            let _guard = self.runtime.enter();
            tokio::net::UnixListener::from_std(listener)
                .map_err(|e| AdapterError(format!("cannot listen on the socket: {e}")))?
        };
        let shared = Arc::new(server::Shared {
            control: self.control.clone(),
            inbox,
            db: self.config.db.clone(),
            clock: self.clock.clone(),
            settings: self.settings.clone(),
            uid: self.config.operator_uid,
            operator: server::operator_name(self.config.operator_uid),
            binary: self.config.binary.clone(),
            poll: self.config.poll,
            commits: self.commits.clone(),
            dropped: self.dropped.clone(),
        });
        let handle = self.runtime.spawn(server::serve(listener, shared));
        match self.server.lock() {
            Ok(mut s) => *s = Some(handle),
            Err(poisoned) => *poisoned.into_inner() = Some(handle),
        }
        Ok(())
    }

    /// The log holds the message (the step's input): nothing to write.
    fn send(&self, to: &Address, _msg: &Outgoing, key: &IdemKey) -> Result<SentId, AdapterError> {
        if to.detail().is_some() || to.thread().is_some() {
            return Err(AdapterError(format!(
                "cli has one address and no threads. Send to cli, not {to}"
            )));
        }
        Ok(SentId(key.step_id().to_string()))
    }

    /// Recovery verifies only a step whose `step_started` (the message) is
    /// in the log, so it happened.
    fn verify(&self, _: &Address, key: &IdemKey, _: Option<Timestamp>) -> VerifyResult {
        VerifyResult::Happened(SentId(key.step_id().to_string()))
    }

    fn meta_schema(&self) -> Value {
        json!({"type": "object", "properties": {}, "additionalProperties": false})
    }

    fn max_text(&self) -> usize {
        self.settings().max_text
    }
}

#[cfg(test)]
mod tests;

//! The parent link (`core/children.md`, "Parent link"): a subagent's
//! `send` to `parent`, and its parent's `send` to `subagent:<name>`, go to
//! the other agentd's control socket as one `link_send` line. Local only:
//! no fleetd hop. The other agentd's socket server answers it with
//! [`receive`]: one item, cut at `children.result_max` in the parent
//! (A22), deduped by the step's idempotency key.
//!
//! The parent pauses and resumes its subagents (by `Parent`, A13) on the
//! same socket with `link_hold` ([`hold`]).

use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use daffy_core::channels::{
    AdapterError, Address, Channel, IdemKey, InboxHandle, Outgoing, SentId, VerifyResult,
};
use daffy_core::children::subagent::{self, Linked, PARENT, SUBAGENT};
use daffy_core::children::{ChildPath, check_name};
use daffy_core::control::{ErrorBody, Request, SOCKET};
use daffy_core::definition::Definition;
use daffy_core::log::Store;
use daffy_core::{Seq, Timestamp};
use serde_json::{Value, json};

/// The largest text of one `send` over the link. The receiver cuts a
/// subagent's at `children.result_max` tokens.
pub const MAX_TEXT: usize = 256 * 1024;

/// How long one request on the other agentd's socket may take.
const TIMEOUT: Duration = Duration::from_secs(30);

/// One end of the link: the `parent` adapter of a subagent, or the
/// `subagent` adapter of an agent.
pub struct LinkChannel {
    family: &'static str,
    /// This agentd's data directory.
    data: PathBuf,
    /// The sender as the other end knows it: a subagent's `<name>`, or the
    /// parent's path.
    from: String,
}

impl LinkChannel {
    /// The `parent` adapter of the log named `me`, a subagent at
    /// `<root>/children/<name>`: its parent's socket is `<root>`'s.
    #[must_use]
    pub fn parent(data: &Path, me: &str) -> Self {
        let from = ChildPath::parse(me)
            .ok()
            .and_then(|p| p.subagent_name().map(str::to_owned))
            .unwrap_or_default();
        Self { family: PARENT, data: data.to_owned(), from }
    }

    /// The `subagent` adapter of the agent `me` at `data`: subagent
    /// `<name>`'s socket is in `<data>/children/<name>/`.
    #[must_use]
    pub fn subagent(data: &Path, me: &str) -> Self {
        Self { family: SUBAGENT, data: data.to_owned(), from: me.to_owned() }
    }

    /// The other agentd's socket, and the name its errors use.
    fn socket(&self, to: &Address) -> Result<(PathBuf, String), AdapterError> {
        if self.family == PARENT {
            if to.detail().is_some() {
                return Err(AdapterError(format!("{to}: send to parent")));
            }
            let root = self.data.parent().and_then(Path::parent).unwrap_or(&self.data);
            return Ok((root.join(SOCKET), "parent".into()));
        }
        let name = to.detail().filter(|n| to.thread().is_none() && check_name(n).is_ok());
        let Some(name) = name else {
            return Err(AdapterError(format!("{to}: send to subagent:<name>")));
        };
        Ok((child_socket(&self.data, name), format!("subagent {name}")))
    }
}

/// The socket of subagent `name` of the agent at `data`.
#[must_use]
pub fn child_socket(data: &Path, name: &str) -> PathBuf {
    data.join("children").join(name).join(SOCKET)
}

/// Why a request on the link failed.
#[derive(Debug)]
pub enum LinkError {
    /// No agentd listens: it is not running.
    Down(std::io::Error),
    /// It answered with an error, or broke off.
    Failed(String),
}

/// One request on the socket at `socket`, and its answer line.
///
/// # Errors
///
/// [`LinkError::Down`] when nothing listens; [`LinkError::Failed`] for an
/// error answer or a broken one.
pub fn call(socket: &Path, request: &Request) -> Result<Value, LinkError> {
    let stream = UnixStream::connect(socket).map_err(LinkError::Down)?;
    let failed = |e: std::io::Error| LinkError::Failed(e.to_string());
    stream.set_read_timeout(Some(TIMEOUT)).map_err(failed)?;
    stream.set_write_timeout(Some(TIMEOUT)).map_err(failed)?;
    let mut line = serde_json::to_string(request).map_err(|e| LinkError::Failed(e.to_string()))?;
    line.push('\n');
    (&stream).write_all(line.as_bytes()).map_err(failed)?;
    let mut answer = String::new();
    BufReader::new(&stream).read_line(&mut answer).map_err(failed)?;
    let v: Value = serde_json::from_str(&answer)
        .map_err(|e| LinkError::Failed(format!("a bad answer: {e}")))?;
    match ErrorBody::of(&v) {
        Some(e) => Err(LinkError::Failed(e.error)),
        None => Ok(v),
    }
}

/// The cascade (A13): pauses (`paused`) or resumes the subagent whose
/// socket is `socket`.
///
/// # Errors
///
/// The request failed.
pub fn hold(socket: &Path, paused: bool, reason: &str) -> Result<(), String> {
    let request = Request::LinkHold { paused, reason: reason.to_owned() };
    call(socket, &request).map(drop).map_err(|e| match e {
        LinkError::Down(e) => format!("not running ({e})"),
        LinkError::Failed(e) => e,
    })
}

impl Channel for LinkChannel {
    fn family(&self) -> &'static str {
        self.family
    }

    /// Its inbound side is the control socket.
    fn start(&self, _inbox: Arc<dyn InboxHandle>) -> Result<(), AdapterError> {
        Ok(())
    }

    fn send(&self, to: &Address, msg: &Outgoing, key: &IdemKey) -> Result<SentId, AdapterError> {
        let (socket, name) = self.socket(to)?;
        let request = Request::LinkSend {
            from: self.from.clone(),
            key: key.to_string(),
            step_id: key.step_id().get(),
            text: msg.text.clone(),
        };
        match call(&socket, &request) {
            Ok(v) => Ok(SentId(v.get("seq").map(ToString::to_string).unwrap_or_default())),
            Err(LinkError::Down(_)) => Err(AdapterError(format!("{name} is not running."))),
            Err(LinkError::Failed(e)) => Err(AdapterError(format!("{name}: {e}"))),
        }
    }

    fn verify(&self, to: &Address, key: &IdemKey, _started: Option<Timestamp>) -> VerifyResult {
        let Ok((socket, _)) = self.socket(to) else { return VerifyResult::CannotTell };
        let request = Request::LinkVerify { from: self.from.clone(), key: key.to_string() };
        match call(&socket, &request).map(|v| v.get("seq").and_then(Value::as_u64)) {
            Ok(Some(seq)) => VerifyResult::Happened(SentId(seq.to_string())),
            Ok(None) => VerifyResult::NotHappened,
            Err(_) => VerifyResult::CannotTell,
        }
    }

    fn meta_schema(&self) -> Value {
        let mut properties = json!({"step_id": {"type": "integer"}});
        if self.family == SUBAGENT {
            properties["name"] = json!({"type": "string"});
            properties["cut"] = json!({"type": "boolean"});
        }
        json!({"type": "object", "properties": properties, "required": ["step_id"]})
    }

    fn max_text(&self) -> usize {
        MAX_TEXT
    }
}

/// `link_send` on this agentd's socket: the item of `msg` in the log of
/// `reader`, received through `inbox` (deduped by its key).
///
/// # Errors
///
/// `not_allowed` for a sender that is not this log's subagent that runs or
/// its parent; the inbox's failure.
pub fn receive(
    reader: &Store,
    def: &Definition,
    inbox: &dyn InboxHandle,
    now: Timestamp,
    msg: &Linked<'_>,
) -> Result<Seq, ErrorBody> {
    let log = |e: daffy_core::log::LogError| ErrorBody::new(e.code(), e.to_string(), None);
    let me = reader.agent().map_err(log)?.name;
    let running = subagent::running(reader.db()).map_err(log)?;
    let item = subagent::link_item(&me, &running, msg, def, now)
        .map_err(|e| ErrorBody::new("not_allowed", e, None))?;
    inbox.receive(item).map_err(|e| ErrorBody::new(e.code(), e.to_string(), None))
}

/// `link_verify`: the seq of the item of `from`'s `send` with `key`.
///
/// # Errors
///
/// Log failures.
pub fn find(reader: &Store, from: &str, key: &str) -> Result<Option<Seq>, ErrorBody> {
    let log = |e: daffy_core::log::LogError| ErrorBody::new(e.code(), e.to_string(), None);
    let me = reader.agent().map_err(log)?.name;
    daffy_core::inbox::find(reader.db(), &subagent::link_source(&me, from), key).map_err(log)
}

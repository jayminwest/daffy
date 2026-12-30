//! The `web` channel (`agentd/channels/web.md`): daffy's own web chat on
//! fleetd (`fleetd/chat.md`).
//!
//! - Inbound ([`inbound`]): the shared dispatcher's task
//!   (`crate::channels::inbound`) gives the `chat` rows of fleetd's queue to
//!   this adapter's handler, which downloads each attachment to
//!   `<data>/chat-in/<msg>/` before `inbox::receive`. The task runs for
//!   every agent with `--fleetd`, whatever `channels.enabled` says.
//! - Outbound ([`Channel::send`]): upload each file (`POST /v1/chat/blob`),
//!   then `POST /v1/chat/send` with the step's idempotency key. `verify`
//!   asks `POST /v1/chat/verify`. Every call goes through the `fleetd` peer
//!   integration: the VM holds no chat credential (R1).

mod api;
mod inbound;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use daffy_core::Timestamp;
use daffy_core::channels::{
    AdapterError, Address, Attachment, Channel, IdemKey, InboxHandle, Outgoing, SentId,
    VerifyResult,
};
use daffy_core::definition::Definition;
use daffy_core::fleet::AgentName;
use daffy_core::fleet::chat::{FAMILY, RoomId};
use serde_json::Value;
use tokio::runtime::Handle;

use self::api::{Api, ApiError, Refusal};
use super::inbound::{Dispatcher, NO_INTEGRATION};

/// Why the adapter cannot start without fleetd.
pub const NO_FLEETD: &str = "web is in channels.enabled, but agentd has no --fleetd";

/// The definition fields the adapter reads, from the last boundary.
/// `channels.web.allow_from` is checked by `inbox::receive` from the
/// definition (`core/inbox.md`): the item's `meta.sender_kind` is `agent`
/// for a fleet agent, so `agents` matches every one.
#[derive(Debug, Clone)]
struct Settings {
    max_text: usize,
}

impl Settings {
    fn of(def: &Definition) -> Self {
        Self { max_text: usize::try_from(def.channels.web.max_text.bytes()).unwrap_or(usize::MAX) }
    }
}

/// The adapter's state, shared with its inbound handler.
struct Inner {
    agent: String,
    data: PathBuf,
    api: Api,
    runtime: Handle,
    settings: RwLock<Settings>,
}

/// The `web` adapter.
pub struct WebChatChannel {
    inner: Arc<Inner>,
    /// The inbound task shared with the other channels of fleetd's queue.
    dispatcher: Arc<Dispatcher>,
}

impl WebChatChannel {
    /// The adapter over `dispatcher`'s inbound task; [`Channel::start`]
    /// starts it.
    pub(crate) fn new(
        agent: &str,
        data: &Path,
        dispatcher: Arc<Dispatcher>,
        def: &Definition,
        runtime: Handle,
    ) -> Self {
        let inner = Arc::new(Inner {
            agent: agent.to_owned(),
            data: data.to_owned(),
            api: Api::new(dispatcher.fleetd()),
            runtime,
            settings: RwLock::new(Settings::of(def)),
        });
        dispatcher.add(inner.clone());
        Self { inner, dispatcher }
    }

    /// Takes the `web` fields of the definition loaded at a step boundary.
    pub(crate) fn load(&self, def: &Definition) {
        let new = Settings::of(def);
        match self.inner.settings.write() {
            Ok(mut s) => *s = new,
            Err(poisoned) => *poisoned.into_inner() = new,
        }
        self.dispatcher.load(def);
    }

    /// Starts the inbound task unless it runs. `false`: agentd has no
    /// `--fleetd`, so nothing comes in.
    pub(crate) fn inbound(&self, inbox: Arc<dyn InboxHandle>) -> bool {
        self.dispatcher.start(inbox)
    }

    /// Runs `fut` to its end on the runtime, from a sync caller: a tool
    /// thread or recovery, which may itself be inside the runtime.
    fn block<T: Send>(&self, fut: impl Future<Output = T> + Send) -> T {
        let rt = &self.inner.runtime;
        std::thread::scope(|s| match s.spawn(|| rt.block_on(fut)).join() {
            Ok(v) => v,
            Err(panic) => std::panic::resume_unwind(panic),
        })
    }
}

impl Inner {
    fn settings(&self) -> Settings {
        match self.settings.read() {
            Ok(s) => s.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    /// The fleetd conversation (`dm/<agent>` or `room/<slug>`) and thread
    /// root of `to` ("Addresses").
    fn place(&self, to: &Address) -> Result<(String, Option<i64>), AdapterError> {
        let Some(detail) = to.detail() else {
            return Err(AdapterError(format!(
                "{to} names no conversation. Send to chat:dm/<agent> or chat:<room>."
            )));
        };
        if let Some(agent) = detail.strip_prefix("dm/") {
            if to.thread().is_some() {
                return Err(AdapterError(format!("a DM has no threads. Send to chat:dm/{agent}.")));
            }
            if AgentName::parse(agent).is_err() {
                return Err(self.not_an_agent(to));
            }
            return Ok((format!("dm/{agent}"), None));
        }
        if detail == "dm" {
            return Err(self.not_an_agent(to));
        }
        if !RoomId::is_valid(detail) {
            return Err(AdapterError(format!(
                "{to} is not a room. A room's name is one or more of a-z, 0-9 and -, and not 'dm'."
            )));
        }
        let thread = match to.thread() {
            Some(t) => Some(t.parse::<i64>().map_err(|_| {
                AdapterError(format!(
                    "{to}: a thread is the id of the thread's root message. Send to \
                     chat:{detail} or chat:{detail}/<id>."
                ))
            })?),
            None => None,
        };
        Ok((format!("room/{detail}"), thread))
    }

    fn not_an_agent(&self, to: &Address) -> AdapterError {
        AdapterError(format!(
            "{to} names no agent. Send to chat:dm/{} or chat:<room>.",
            self.agent
        ))
    }

    /// `send`: the `max_text` check, each file uploaded (`POST
    /// /v1/chat/blob`), then `POST /v1/chat/send` with the step's key
    /// ("Outbound").
    async fn send(
        &self,
        to: &Address,
        msg: &Outgoing,
        key: &IdemKey,
    ) -> Result<SentId, AdapterError> {
        let (conv, thread) = self.place(to)?;
        let max = self.settings().max_text;
        if msg.text.len() > max {
            return Err(AdapterError(format!(
                "the text is {} bytes, over the limit of {max} bytes for web. Send it in parts \
                 of at most {max} bytes.",
                msg.text.len()
            )));
        }
        let mut hashes = Vec::new();
        for file in &msg.files {
            hashes.push(self.upload(file).await?);
        }
        let key = key.to_string();
        let id = self
            .api
            .send(&conv, thread, &msg.text, &hashes, &key)
            .await
            .map_err(|e| self.fail(to, e))?;
        Ok(SentId(format!("chat:{id}")))
    }

    /// Reads `file`, then `POST /v1/chat/blob`: its hash. A read error posts
    /// nothing.
    async fn upload(&self, file: &Attachment) -> Result<String, AdapterError> {
        let shown = file.path.display();
        let bytes = std::fs::read(&file.path)
            .map_err(|e| AdapterError(format!("cannot read {shown}: {e}. Nothing was posted.")))?;
        let mime = guess_mime(&file.name);
        match self.api.upload(&file.name, mime, &bytes).await {
            Ok(hash) => Ok(hash),
            Err(ApiError::NoIntegration) => Err(AdapterError(NO_INTEGRATION.to_owned())),
            Err(e) => Err(AdapterError(format!(
                "cannot upload {shown}: {}. Nothing was posted.",
                describe(e)
            ))),
        }
    }

    async fn verify(&self, key: &IdemKey) -> VerifyResult {
        match self.api.verify(&key.to_string()).await {
            Ok(Some(id)) => VerifyResult::Happened(SentId(format!("chat:{id}"))),
            Ok(None) => VerifyResult::NotHappened,
            Err(_) => VerifyResult::CannotTell,
        }
    }

    /// `e` as the text of a failure of a call about `to`.
    fn fail(&self, to: &Address, e: ApiError) -> AdapterError {
        match e {
            ApiError::Refused(r) => AdapterError(refusal_text(to, &r)),
            e => AdapterError(describe(e)),
        }
    }
}

/// `e` as the error text of a failed call.
fn describe(e: ApiError) -> String {
    match e {
        ApiError::NoIntegration => NO_INTEGRATION.to_owned(),
        ApiError::Refused(r) => hint_text(&r),
        ApiError::Other(text) => text,
    }
}

/// `r` as the error text of a refusal ("Outbound"): `unknown_room` names the
/// room and every room; another refusal is its error with its hint.
fn refusal_text(to: &Address, r: &Refusal) -> String {
    match r.code.as_str() {
        "unknown_room" => {
            let room = to.detail().unwrap_or_default();
            let hint = r.hint.as_deref().unwrap_or_default();
            let rooms = hint.strip_prefix("rooms: ").unwrap_or("none");
            format!("there is no room {room}. Rooms: {rooms}.")
        }
        "address_not_allowed" => {
            let hint = match r.hint.as_deref() {
                Some(h) => format!(" {h}"),
                None => String::new(),
            };
            format!("{to}: address_not_allowed: {}{hint}", r.error)
        }
        _ => hint_text(r),
    }
}

fn hint_text(r: &Refusal) -> String {
    match &r.hint {
        Some(hint) => format!("{} {hint}", r.error),
        None => r.error.clone(),
    }
}

/// The type of a file named `name`, from its extension, else
/// `application/octet-stream`.
fn guess_mime(name: &str) -> &'static str {
    let ext = name.rsplit_once('.').map(|(_, ext)| ext.to_ascii_lowercase());
    match ext.as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("pdf") => "application/pdf",
        Some("txt") => "text/plain",
        Some("md") => "text/markdown",
        Some("json") => "application/json",
        Some("csv") => "text/csv",
        Some("zip") => "application/zip",
        Some("svg") => "image/svg+xml",
        _ => "application/octet-stream",
    }
}

impl Channel for WebChatChannel {
    fn family(&self) -> &'static str {
        FAMILY
    }

    /// The `web` adapter serves `chat:<room>` and `chat:dm/<agent>`
    /// addresses (`agentd/channels/web.md`, "Addresses").
    fn address_family(&self) -> &'static str {
        "chat"
    }

    fn start(&self, inbox: Arc<dyn InboxHandle>) -> Result<(), AdapterError> {
        if self.inbound(inbox) { Ok(()) } else { Err(AdapterError(NO_FLEETD.into())) }
    }

    fn send(&self, to: &Address, msg: &Outgoing, key: &IdemKey) -> Result<SentId, AdapterError> {
        self.block(self.inner.send(to, msg, key))
    }

    fn verify(&self, _to: &Address, key: &IdemKey, _started: Option<Timestamp>) -> VerifyResult {
        self.block(self.inner.verify(key))
    }

    fn meta_schema(&self) -> Value {
        inbound::meta_schema()
    }

    fn max_text(&self) -> usize {
        self.inner.settings().max_text
    }

    /// `web` takes files: `POST /v1/chat/blob` ("Outbound").
    fn files(&self) -> bool {
        true
    }
}

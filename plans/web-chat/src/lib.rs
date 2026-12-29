//! web-chat, planned in fern.
//!
//! Replace Slack completely with daffy's own web UI on fleetd.
//!
//! Every declaration is specified (`djinn!`), delegated (`delegate!`) or
//! open (`open!`). `fern todo` says what is owed, and by whom.

use fern_macros::delegate;

mod delegated;

// ----------------------------------------------------------------
// decided
// ----------------------------------------------------------------

/// The messaging channels that remain once Slack is gone
///
/// 2026-12-29: Slack is removed completely (apps, OAuth, webhooks, `daffy slack`,
/// `slack-<agent>` integrations, `operator.slack`). Daffy's own web UI is the
/// primary human interface.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Channel {
    /// Local control socket on the agent VM
    Cli,
    /// Daffy's web UI on fleetd (port 8000)
    Web,
    /// Parent <-> subagent link on the same VM
    ChildLink,
}

/// What rides fleetd's inbound queue (`GET /v1/inbound`, `POST /v1/inbound/ack`)
///
/// 2026-12-29: decoupled from `features/slack` into its own transport. Every
/// item is deleted only when its agent acks it (R15).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InboundKind {
    Chat,
    ProcedureNotice,
}

/// Verified by fleetd from auth, never taken from message text (O15)
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Sender {
    Operator(OperatorId),
    Agent(Agent),
    External(ExternalId),
}

/// `<agent>/<epoch>/<step_id>`: retries never deliver a second message (O22)
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct IdemKey(());

/// Where a conversation happens
///
/// 2026-12-29: Option B — 1:1 DMs plus multi-agent rooms and threads. Every
/// conversation lives in fleetd's web UI, so operator visibility (P12) holds
/// by construction and no separate `agent` channel is needed.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Conversation {
    /// 1:1 with one agent (`chat:dm/<agent>`, also `operator` for that agent)
    Dm(Agent),
    /// Shared room with any set of member agents (`chat:<room>`)
    Room(RoomId),
}

/// A message target, optionally inside a thread
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Place {
    pub conversation: Conversation,
    pub thread: Option<MessageId>,
}

/// Why an agent received a message
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Addressed {
    Dm,
    Mention,
    Broadcast,
    Thread,
    /// Top-level room message not addressing the agent: enters inbox deferred (S3)
    Ambient,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Wake {
    Now,
    Defer,
}

/// One agent's delivery from `route`
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Delivery {
    pub agent: Agent,
    pub addressed: Addressed,
    pub wake: Wake,
}

/// Facts about one member agent relative to a room message
pub struct RoomContext<'a> {
    pub agent: &'a Agent,
    pub mentioned: bool,
    pub broadcast: bool,
    /// True when the message is in a thread and this agent already participated in it
    pub in_thread: bool,
}

/// Whether one member of a room receives a message, and whether it wakes them
pub fn room_delivery(
    sender: &Sender,
    has_thread: bool,
    ctx: RoomContext<'_>,
) -> Option<Delivery> {
    if matches!(sender, Sender::Agent(a) if a == ctx.agent) {
        return None;
    }
    let addressed = if ctx.mentioned {
        Addressed::Mention
    } else if ctx.broadcast {
        Addressed::Broadcast
    } else if has_thread && ctx.in_thread {
        Addressed::Thread
    } else if !has_thread {
        Addressed::Ambient
    } else {
        return None;
    };
    let wake = match addressed {
        Addressed::Ambient => Wake::Defer,
        Addressed::Dm | Addressed::Mention | Addressed::Broadcast | Addressed::Thread => Wake::Now,
    };
    Some(Delivery { agent: ctx.agent.clone(), addressed, wake })
}

/// Route a message to its recipient agents
pub fn route(place: &Place, sender: &Sender, room_members: &[RoomContext<'_>]) -> Vec<Delivery> {
    match &place.conversation {
        Conversation::Dm(agent) => {
            if matches!(sender, Sender::Agent(a) if a == agent) {
                Vec::new()
            } else {
                vec![Delivery {
                    agent: agent.clone(),
                    addressed: Addressed::Dm,
                    wake: Wake::Now,
                }]
            }
        }
        Conversation::Room(_) => room_members
            .iter()
            .filter_map(|m| {
                room_delivery(
                    sender,
                    place.thread.is_some(),
                    RoomContext {
                        agent: m.agent,
                        mentioned: m.mentioned,
                        broadcast: m.broadcast,
                        in_thread: m.in_thread,
                    },
                )
            })
            .collect(),
    }
}

/// Where chat history lives
///
/// 2026-12-29: Option A — `chat_*` tables live in `fleet.db` so storing a
/// message and enqueueing `inbound` rows commit in one transaction. Every
/// delivered item and agent `send` also remains in the agent's own log/replica.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ChatStore {
    FleetDb,
}

/// Stored body of a chat message; redaction overwrites text in place without
/// breaking thread parent references (mirrors `daffy purge`, O16)
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum StoredBody {
    Live(MessageBody),
    /// Clears `chat_messages` and unreferenced blobs in `fleet.db`; if a secret
    /// already reached an agent's log, `daffy purge` still clears the agent side
    Redacted { by: OperatorId, at: Time },
}

/// Why an operator redaction can fail
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RedactRefused {
    UnknownMessage,
    ReadOnlyOperator,
}

/// Message text and any attached blobs
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct MessageBody {
    pub text: String,
    pub blobs: Vec<BlobHash>,
}

/// Attachment limits (matches `core/channels.md` "send tool")
///
/// 2026-12-29: Option A — bidirectional attachments. Agents upload over the
/// `fleetd` peer integration (no external upload host, preserving P6); operators
/// upload via `multipart/form-data`. Content-addressed blobs live on `fleetd`
/// and serve same-origin at `/chat/blobs/<hash>` (CSP-safe). Inbound blobs are
/// fetched by `agentd` to the VM before `inbox::receive` so `read` sees them.
pub const MAX_ATTACHMENTS: usize = 10;
pub const MAX_BLOB_BYTES: u64 = 20 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BlobDisplay {
    /// PNG, JPEG, GIF, WebP: rendered inline as `<img>`
    InlineImage,
    /// Every other MIME type: download link with `Content-Disposition: attachment`
    Download,
}

pub fn blob_display(mime: &str) -> BlobDisplay {
    match mime {
        "image/png" | "image/jpeg" | "image/gif" | "image/webp" => BlobDisplay::InlineImage,
        _ => BlobDisplay::Download,
    }
}

/// Metadata stored with a message and passed in inbound item `meta`
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct AttachmentMeta {
    pub hash: BlobHash,
    pub name: String,
    pub mime: String,
    pub bytes: u64,
}

/// Check attachment counts and sizes before storing
pub fn check_attachments(sizes: &[u64]) -> Result<(), AttachRefused> {
    if sizes.len() > MAX_ATTACHMENTS {
        return Err(AttachRefused::TooManyFiles);
    }
    if sizes.iter().any(|&b| b > MAX_BLOB_BYTES) {
        return Err(AttachRefused::TooLarge);
    }
    Ok(())
}

/// Who may post to web chat
///
/// 2026-12-29: Option A — browser, `daffy-tui`, `daffy fleet send` (control
/// socket), and a host-agnostic HTTP chat endpoint (operator auth today,
/// `plans/self-hosted` `App` secrets once self-hosted auth lands).
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ChatCaller {
    Operator { id: OperatorId, read_only: bool },
    /// Local `daffy fleet send` over fleetd's control socket
    ControlSocket,
    /// Authenticated agent over `/v1/chat/send`
    Agent(Agent),
    /// External bot/script over HTTP (`plans/self-hosted` `App`, `Work` ceiling)
    ExternalApp { id: ExternalId, can_write: bool },
}

pub fn may_post(caller: &ChatCaller) -> Result<Sender, SendRefused> {
    match caller {
        ChatCaller::Operator { read_only: true, .. }
        | ChatCaller::ExternalApp { can_write: false, .. } => Err(SendRefused::ReadOnlyOperator),
        ChatCaller::Operator { id, read_only: false } => Ok(Sender::Operator(id.clone())),
        ChatCaller::ControlSocket => Ok(Sender::Operator(OperatorId)),
        ChatCaller::Agent(agent) => Ok(Sender::Agent(agent.clone())),
        ChatCaller::ExternalApp { id, can_write: true } => Ok(Sender::External(id.clone())),
    }
}

/// Web UI routes for chat, built from `dashboard/ui` components
///
/// 2026-12-29: Option A — stay consistent with the existing dashboard: server-
/// rendered HTML, SSE patches, `dashboard-design.md` tokens, `check:dash-ui`,
/// CSP-safe, no-JS baseline, and `daffy-tui` compatible, with small progressive
/// `dash.js` ergonomics (Cmd/Ctrl+Enter, non-reloading submit, image paste).
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ChatRoute {
    /// `/chat`: DM list, rooms list with unread counts, create/manage rooms
    Index,
    /// `/chat/dm/<agent>`: 1:1 DM with one agent
    Dm(Agent),
    /// `/chat/rooms/<room>`: top-level room feed and composer
    Room(RoomId),
    /// `/chat/rooms/<room>/<thread>`: one thread inside a room
    Thread { room: RoomId, root: MessageId },
    /// `/chat/blobs/<hash>`: same-origin attachment download / inline `<img>`
    Blob(BlobHash),
}

/// How message text renders in HTML (strictly server-side, zero raw HTML)
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TextRender {
    /// Safe Markdown subset (paragraphs, headings, lists, code blocks, links);
    /// unclamped in `/chat/*` feeds
    SafeMarkdown,
}

/// Two-release cutover (`spec/decisions.md` O13)
///
/// 2026-12-29: Option A — expand then contract. Release 1 ships web chat and
/// decouples `inbound` while still parsing legacy Slack definition fields so
/// live agents never fail startup; Release 2 deletes Slack completely.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Release {
    /// Decouple `inbound`, ship `/chat/*`, tolerate legacy `slack` config during cutover
    Expand,
    /// Remove Slack crates, routes, CLI, Nix options, tests, and schema fields
    Contract,
}

pub fn tolerates_legacy_slack(release: Release) -> bool {
    match release {
        Release::Expand => true,
        Release::Contract => false,
    }
}

/// What remains mounted on fleetd's public listener (port 8001)
///
/// 2026-12-29: Option A — keep port 8001 for `POST /proc/<name>` (K14, Q9) and
/// simply unmount `/slack/*` in `Release::Contract`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PublicPortRoute {
    SlackEvents,
    SlackOauth,
    ProcTrigger,
}

pub fn public_port_routes(release: Release) -> &'static [PublicPortRoute] {
    match release {
        Release::Expand => &[
            PublicPortRoute::SlackEvents,
            PublicPortRoute::SlackOauth,
            PublicPortRoute::ProcTrigger,
        ],
        Release::Contract => &[PublicPortRoute::ProcTrigger],
    }
}

/// Procedure trigger kinds that remain once `trigger.slack` is removed
///
/// 2026-12-29: Option B — drop `trigger.slack` with no `trigger.chat` yet.
/// None of `procedures/*.js` uses chat triggers, and agents can call `fleet.proc_run`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ProcedureTrigger {
    Manual,
    Schedule,
    Agent,
    Url,
    Fleet,
}

/// How an operator learns about a new chat message
///
/// 2026-12-29: do not couple chat to exe.dev's `notify` integration; we are
/// moving to self-hosted (`plans/self-hosted`). Unread badges and live SSE in
/// the web UI for now; host-agnostic push (e.g. Web Push) comes later.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ChatNotice {
    UnreadBadge,
}

/// Why a send from an agent or operator cannot happen
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SendRefused {
    ChannelDisabled,
    AddressNotAllowed,
    UnknownTarget,
    Empty,
    TooLong,
    AttachmentRefused(AttachRefused),
    ReadOnlyOperator,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AttachRefused {
    TooManyFiles,
    TooLarge,
    UnsupportedType,
    MissingOrUnreadable,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RoomRefused {
    InvalidSlug,
    AlreadyExists,
    UnknownRoom,
    UnknownAgent,
    ReadOnlyOperator,
}

// ----------------------------------------------------------------
// placeholders
// ----------------------------------------------------------------

/// An agent's name
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Agent;
/// A room slug (`[a-z0-9-]+`, e.g. `daffy`, `ops`)
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RoomId;
/// An authenticated dashboard operator
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct OperatorId;
/// A non-browser caller (e.g. CLI, assistant bot) if enabled
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ExternalId;
/// Stored message id
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct MessageId;
/// One uploaded file or image
pub struct Blob;
/// Content hash of a stored blob
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct BlobHash;
/// When something happened
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Time;

// ----------------------------------------------------------------
// agreed, not built
// ----------------------------------------------------------------

delegate! {
    /// Post a message to a DM, room, or thread; stores `chat_messages` and
    /// enqueues `inbound` rows for `route(...)` in one `fleet.db` transaction.
    /// Idempotent on `key`.
    pub fn post(
        place: &Place,
        caller: &ChatCaller,
        body: MessageBody,
        key: IdemKey,
        at: Time,
    ) -> Result<MessageId, SendRefused>;

    /// `Channel::verify` for web chat: did `key` already commit in `fleet.db`?
    pub fn verify(key: &IdemKey) -> bool;

    /// Create a room and its initial agent membership
    pub fn create_room(
        slug: RoomId,
        members: Vec<Agent>,
        caller: &ChatCaller,
    ) -> Result<(), RoomRefused>;

    /// Replace a room's member agents
    pub fn set_room_members(
        room: &RoomId,
        members: Vec<Agent>,
        caller: &ChatCaller,
    ) -> Result<(), RoomRefused>;

    /// Advance an operator's read cursor for a DM or room
    pub fn mark_read(operator: &OperatorId, conversation: &Conversation, through: &MessageId);

    /// Store a content-addressed attachment on fleetd; `check_attachments` first
    pub fn store_blob(caller: &ChatCaller, blob: Blob) -> Result<AttachmentMeta, AttachRefused>;

    /// Fetch a stored attachment (same-origin `/chat/blobs/<hash>` or agent VM download)
    pub fn fetch_blob(hash: &BlobHash) -> Option<Blob>;

    /// Operator redacts a message's body in `fleet.db` and drops unreferenced blobs
    pub fn redact(
        message: &MessageId,
        by: &OperatorId,
        at: Time,
    ) -> Result<(), RedactRefused>;
}

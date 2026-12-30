//! Chat's feature (`fleetd/chat.md`): the operator's DMs and rooms with the
//! fleet's agents, the agents' own sends, and the attachments both carry.
//!
//! The rules and the tables are `daffy_core::fleet::chat`'s; this module is
//! the IO around them, one file per caller:
//!
//! - `agent`: `/v1/chat/send`, `/v1/chat/verify`, `POST /v1/chat/blob` and
//!   `GET /v1/chat/blob/<hash>`, for an agent the edge names
//!   (`X-Exedev-Source-Vm`, `fleetd/auth.md`, "Caller").
//! - `api`: the operator's HTTP API behind auth: a send, the rooms and their
//!   members, a page of a conversation, the read cursor and a redaction.
//! - `blobs`: `/chat/blobs/<hash>` (same-origin, with the headers
//!   `blob_display` gives) and the operator's upload.
//! - `control`: the control socket's `chat_send` and `chat_redact`, for
//!   `daffy fleet send` on the fleet VM; the socket serves only the
//!   operator's uid (`fleetd/supervision.md`).
//! - `wire`: what a route or an op takes, and the JSON it answers.
//!
//! A message and the `inbound` rows it queues commit in one transaction
//! (`chat::post`, invariant 1), and the polls of the agents it delivers to
//! are woken after it ([`crate::features::inbound::wake`]).
//!
//! The `/chat/*` pages are the dashboard's (`daffy-e7d9a4`); this feature
//! serves the JSON API and the blobs those pages, `daffy-tui` and
//! `daffy fleet send` use.

mod agent;
pub(crate) mod api;
mod blobs;
mod control;
pub(crate) mod refuse;
pub(crate) mod wire;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::routing::{get, post};
use daffy_core::Timestamp;
use daffy_core::control::ErrorBody;
use daffy_core::fleet::chat::{
    self, ChatCaller, Conversation, IdemKey, MessageBody, MessageId, Place, RoomId, SendRefused,
    Sender,
};
use daffy_core::fleet::{AgentName, FleetDb, FleetError, definitions};

use crate::features::inbound;
use crate::fleet::error_body;
use crate::{Feature, Fleet, Parts, blocking, no_recover};

pub const FEATURE: Feature = Feature { schema: chat::SCHEMA, recover: no_recover, mount };

/// The most messages one listing gives.
const PAGE: u32 = 100;

/// The most bytes of one upload's body: [`MAX_BLOB_BYTES`] and room for a
/// multipart form's headers and boundaries. `store_blob` checks the file
/// itself, and refuses one over the limit.
///
/// [`MAX_BLOB_BYTES`]: daffy_core::fleet::chat::MAX_BLOB_BYTES
const UPLOAD: usize = 24 * 1024 * 1024;

/// The feature's state, shared by its routes and its ops.
#[derive(Clone)]
pub(crate) struct Chat {
    fleet: Fleet,
}

/// What a send's target check found.
enum Target {
    /// The caller may post there.
    Ok,
    /// No such room, with every room for the hint.
    NoRoom(Vec<RoomId>),
    /// No such thread root in the conversation.
    NoThread,
    /// The agent is no member of the room, with the rooms it is in.
    NotMember(Vec<RoomId>),
    /// No such agent: a DM names one of the fleet's.
    NoAgent(AgentName),
    /// A DM that is not the caller's own.
    NotAddress,
}

impl Chat {
    /// The fleet, for the checks another feature's routes share.
    fn fleet(&self) -> &Fleet {
        &self.fleet
    }

    fn now(&self) -> Timestamp {
        self.fleet.clock().now()
    }

    /// `f` on a connection of its own, off the async threads, so a read
    /// never waits for the writer.
    async fn read<T: Send + 'static>(
        &self,
        f: impl FnOnce(&FleetDb) -> Result<T, FleetError> + Send + 'static,
    ) -> Result<T, ErrorBody> {
        let fleet = self.fleet.clone();
        blocking(move || {
            let db = fleet.reader().map_err(|e| error_body(&e))?;
            f(&db).map_err(|e| error_body(&e))
        })
        .await
    }

    /// `f` in one transaction on the writer, off the async threads.
    async fn write<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut FleetDb) -> Result<T, FleetError> + Send + 'static,
    ) -> Result<T, ErrorBody> {
        let fleet = self.fleet.clone();
        blocking(move || fleet.write(f).map_err(|e| error_body(&e))).await
    }

    /// `chat::post` in one transaction, then the wake of the agents it
    /// delivers to. A refusal is its body; nothing was stored.
    async fn post(
        &self,
        place: &Place,
        caller: &ChatCaller,
        body: &MessageBody,
        key: &IdemKey,
    ) -> Result<MessageId, ErrorBody> {
        let now = self.now();
        let (here, who, sent, idem) = (place.clone(), caller.clone(), body.clone(), key.clone());
        let fleet = self.fleet.clone();
        let posted = blocking(move || {
            fleet
                .write(|db| Ok(chat::post(db, &here, &who, &sent, &idem, now)))
                .map_err(|e| error_body(&e))
        })
        .await?;
        match posted {
            Ok(id) => {
                inbound::wake(&self.fleet);
                Ok(id)
            }
            Err(e) => Err(refuse::send_error(&e)),
        }
    }

    /// The refusal of a send to `place` by `agent`, or `Ok(())`.
    async fn target(&self, place: &Place, agent: Option<&AgentName>) -> Result<(), ErrorBody> {
        let key = place.conversation.key();
        let slug = place.conversation.room_id().map(ToString::to_string);
        let (here, who) = (place.clone(), agent.cloned());
        let found = self.read(move |db| target(db, &here, who.as_ref())).await?;
        match found {
            Target::Ok => Ok(()),
            Target::NoRoom(rooms) => {
                Err(refuse::no_room(slug.as_deref().unwrap_or_default(), &rooms))
            }
            Target::NoThread => Err(refuse::no_thread(&key, place.thread)),
            Target::NotMember(rooms) => Err(refuse::not_member(&key, &rooms)),
            Target::NoAgent(agent) => Err(refuse::no_agent(agent.as_str())),
            Target::NotAddress => Err(refuse::send_refused(SendRefused::AddressNotAllowed)),
        }
    }

    /// The place `to` names: an explicit `dm/…`, `room/…` or
    /// `room:<slug>/<thread>`, else a bare agent's DM or a room's name.
    async fn place(&self, to: &str) -> Result<Place, ErrorBody> {
        if let Some(place) = wire::place(to) {
            return Ok(place);
        }
        Ok(Place::top(self.resolve(to).await?))
    }

    /// The conversation `to` names: `dm/…` or `room/…` (with `:` for `/`),
    /// else an agent's DM when the fleet has that agent, else a room.
    async fn resolve(&self, to: &str) -> Result<Conversation, ErrorBody> {
        if let Some(conv) = wire::conversation(to) {
            return Ok(conv);
        }
        let name = to.trim().to_owned();
        let (agent, room) = (AgentName::parse(&name).ok(), RoomId::parse(&name).ok());
        let who = agent.clone();
        let found = self
            .read(move |db| {
                let known = match &who {
                    Some(a) => is_agent(db, a)?,
                    None => false,
                };
                Ok((known, chat::list_rooms(db)?))
            })
            .await?;
        match (found, agent, room) {
            ((true, _), Some(agent), _) => Ok(Conversation::Dm(agent)),
            ((_, rooms), _, Some(room)) if rooms.contains(&room) => Ok(Conversation::Room(room)),
            ((_, rooms), _, _) => Err(refuse::no_room(&name, &rooms)),
        }
    }

    /// Every room's slug.
    async fn rooms(&self) -> Result<Vec<RoomId>, ErrorBody> {
        self.read(chat::list_rooms).await
    }

    /// The agents of room `room`.
    async fn room_members(&self, room: &RoomId) -> Result<Vec<AgentName>, ErrorBody> {
        let room = room.clone();
        self.read(move |db| chat::room_members(db, &room)).await
    }

    /// How many messages of `conv` `operator` has not read.
    async fn unread(&self, operator: &str, conv: &Conversation) -> Result<u64, ErrorBody> {
        let (who, here) = (operator.to_owned(), conv.clone());
        self.read(move |db| chat::unread_count(db, &who, &here)).await
    }

    /// The agents a message of `conv` by `sender` reached: the room's
    /// members or the DM's agent, never the agent that wrote it.
    async fn receivers(
        &self,
        conv: &Conversation,
        sender: &Sender,
    ) -> Result<Vec<AgentName>, ErrorBody> {
        let mut agents = match conv {
            Conversation::Room(room) => self.room_members(room).await?,
            Conversation::Dm(agent) => vec![agent.clone()],
        };
        if let Sender::Agent(own) = sender {
            agents.retain(|a| a != own);
        }
        Ok(agents)
    }
}

fn mount(fleet: &Fleet) -> Parts {
    let chat = Chat { fleet: fleet.clone() };
    let agents = Router::new()
        .route("/chat/send", post(agent::send))
        .route("/chat/verify", post(agent::verify))
        .route("/chat/blob", post(agent::upload))
        .route("/chat/blob/{hash}", get(agent::download))
        .layer(DefaultBodyLimit::max(UPLOAD))
        .with_state(chat.clone());
    let operator = Router::new()
        .route("/chat/send", post(api::send))
        .route("/chat/api/rooms", get(api::rooms).post(api::create))
        .route("/chat/api/rooms/{room}/members", post(api::members))
        .route("/chat/api/messages", get(api::messages))
        .route("/chat/api/read", post(api::read))
        .route("/chat/api/redact", post(api::redact))
        .route("/chat/blobs/{hash}", get(blobs::serve))
        .route("/chat/dm/{agent}/blob", post(blobs::upload_dm))
        .route("/chat/rooms/{room}/blob", post(blobs::upload_room))
        .layer(DefaultBodyLimit::max(UPLOAD))
        .with_state(chat.clone());
    let (send, redact) = (chat.clone(), chat);
    Parts::new()
        .agent(agents)
        .dashboard(operator)
        .op("chat_send", move |v| control::send(send.clone(), v))
        .op("chat_redact", move |v| control::redact(redact.clone(), v))
}

/// The check of `place` before a send by `who`: the room is there, the
/// thread's root is a top-level message of the conversation, and an agent
/// posts only to its own DM and to the rooms it is in.
fn target(db: &FleetDb, place: &Place, who: Option<&AgentName>) -> Result<Target, FleetError> {
    let Conversation::Room(room) = &place.conversation else {
        return dm_target(db, place, who);
    };
    if let Some(root) = place.thread {
        let top = chat::get_message(db, root)?;
        let here = top.is_some_and(|m| m.conversation == place.conversation && m.thread.is_none());
        if !here {
            return Ok(Target::NoThread);
        }
    }
    let rooms = chat::list_rooms(db)?;
    if !rooms.contains(room) {
        return Ok(Target::NoRoom(rooms));
    }
    let Some(agent) = who else { return Ok(Target::Ok) };
    if chat::room_members(db, room)?.contains(agent) {
        return Ok(Target::Ok);
    }
    Ok(Target::NotMember(member_rooms(db, agent)?))
}

/// The check of a DM: the agent is one of the fleet's, the caller is the
/// agent it is with, and a DM has no threads (`agentd/channels/web.md`,
/// "Addresses").
fn dm_target(db: &FleetDb, place: &Place, who: Option<&AgentName>) -> Result<Target, FleetError> {
    let Conversation::Dm(agent) = &place.conversation else { return Ok(Target::Ok) };
    if let Some(me) = who
        && me != agent
    {
        return Ok(Target::NotAddress);
    }
    if place.thread.is_some() {
        return Ok(Target::NoThread);
    }
    if !is_agent(db, agent)? {
        return Ok(Target::NoAgent(agent.clone()));
    }
    Ok(Target::Ok)
}

/// Whether `agent` is registered in `agents`, mapping `DefError` into `FleetError`.
pub(super) fn is_agent(db: &FleetDb, agent: &AgentName) -> Result<bool, FleetError> {
    definitions::is_agent(db.db(), agent).map_err(|e| match e {
        definitions::DefError::Fleet(f) => f,
        other => FleetError::Storage { detail: other.to_string() },
    })
}

/// The rooms `agent` is a member of.
fn member_rooms(db: &FleetDb, agent: &AgentName) -> Result<Vec<RoomId>, FleetError> {
    let mut mine = Vec::new();
    for room in chat::list_rooms(db)? {
        if chat::room_members(db, &room)?.contains(agent) {
            mine.push(room);
        }
    }
    Ok(mine)
}

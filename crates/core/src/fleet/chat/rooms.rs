//! The rooms (`chat_rooms`, `chat_members`): create one, replace its agents,
//! and read them back.
//!
//! A room's slug is a [`RoomId`], so a room that exists is one the web UI
//! can serve; its members are agent names, checked here because a room's
//! list is what `route` delivers to.

use rusqlite::{Connection, OptionalExtension, params};

use super::policy::{ChatCaller, RoomRefused, may_post};
use super::types::RoomId;
use crate::Timestamp;
use crate::fleet::{AgentName, FleetDb, FleetError};

/// Why a room change did not happen.
#[derive(Debug, thiserror::Error)]
pub enum RoomError {
    /// Chat refuses it.
    #[error(transparent)]
    Refused(#[from] RoomRefused),
    /// `fleet.db` failed; nothing changed.
    #[error(transparent)]
    Db(#[from] FleetError),
}

/// Creates room `slug` with `members` as its agents, in one transaction.
///
/// # Errors
///
/// [`RoomRefused::AlreadyExists`] when the room is there already,
/// [`RoomRefused::UnknownAgent`] for a name that is not an agent's,
/// [`RoomRefused::ReadOnlyOperator`] for a caller that may not write, and
/// `fleet.db` failures.
pub fn create_room(
    db: &mut FleetDb,
    slug: &RoomId,
    members: &[String],
    caller: &ChatCaller,
    now: Timestamp,
) -> Result<(), RoomError> {
    if !may_write(caller) {
        return Err(RoomRefused::ReadOnlyOperator.into());
    }
    let agents = agents(members)?;
    let created = db.transaction(|tx| {
        if room_exists(tx.db(), slug)? {
            return Ok(false);
        }
        tx.db().execute(
            "INSERT INTO chat_rooms (slug, created_at) VALUES (?1, ?2)",
            params![slug.as_str(), now.as_millis()],
        )?;
        insert_members(tx.db(), slug, &agents)?;
        Ok(true)
    })?;
    if created { Ok(()) } else { Err(RoomRefused::AlreadyExists.into()) }
}

/// Replaces the agents of room `room` with `members`, in one transaction.
///
/// # Errors
///
/// [`RoomRefused::UnknownRoom`] when the room is not there,
/// [`RoomRefused::UnknownAgent`] for a name that is not an agent's,
/// [`RoomRefused::ReadOnlyOperator`] for a caller that may not write, and
/// `fleet.db` failures.
pub fn set_room_members(
    db: &mut FleetDb,
    room: &RoomId,
    members: &[String],
    caller: &ChatCaller,
) -> Result<(), RoomError> {
    if !may_write(caller) {
        return Err(RoomRefused::ReadOnlyOperator.into());
    }
    let agents = agents(members)?;
    let known = db.transaction(|tx| {
        if !room_exists(tx.db(), room)? {
            return Ok(false);
        }
        tx.db().execute("DELETE FROM chat_members WHERE room = ?1", [room.as_str()])?;
        insert_members(tx.db(), room, &agents)?;
        Ok(true)
    })?;
    if known { Ok(()) } else { Err(RoomRefused::UnknownRoom.into()) }
}

/// Every room's slug, in order.
///
/// # Errors
///
/// `fleet.db` failures, and a slug in the table that is not one.
pub fn list_rooms(db: &FleetDb) -> Result<Vec<RoomId>, FleetError> {
    let mut stmt = db.db().prepare_cached("SELECT slug FROM chat_rooms ORDER BY slug")?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    let mut rooms = Vec::new();
    for row in rows {
        let slug = row?;
        rooms.push(RoomId::parse(&slug).map_err(|_| bad(&slug))?);
    }
    Ok(rooms)
}

/// The agents of room `room`: empty when there is no such room.
///
/// # Errors
///
/// `fleet.db` failures, and a member name in the table that is not an
/// agent's.
pub fn room_members(db: &FleetDb, room: &RoomId) -> Result<Vec<AgentName>, FleetError> {
    members(db.db(), room)
}

/// The agents of room `room` on `db`, for a transaction's own reads.
///
/// # Errors
///
/// As [`room_members`].
pub(super) fn members(db: &Connection, room: &RoomId) -> Result<Vec<AgentName>, FleetError> {
    let mut stmt =
        db.prepare_cached("SELECT agent FROM chat_members WHERE room = ?1 ORDER BY agent")?;
    let rows = stmt.query_map([room.as_str()], |r| r.get::<_, String>(0))?;
    let mut agents = Vec::new();
    for row in rows {
        let name = row?;
        agents.push(AgentName::parse(&name).map_err(|_| bad(&name))?);
    }
    Ok(agents)
}

/// Whether room `room` exists.
///
/// # Errors
///
/// SQLite failures.
pub(super) fn room_exists(db: &Connection, room: &RoomId) -> Result<bool, FleetError> {
    let found: Option<i64> = db
        .query_row("SELECT 1 FROM chat_rooms WHERE slug = ?1", [room.as_str()], |r| r.get(0))
        .optional()?;
    Ok(found.is_some())
}

/// Whether `caller` may change a room: a read-only operator and an app
/// without write may not.
#[must_use]
fn may_write(caller: &ChatCaller) -> bool {
    may_post(caller).is_ok()
}

/// The agent names of `members`.
///
/// # Errors
///
/// [`RoomRefused::UnknownAgent`] for the first name that is not an agent's.
fn agents(members: &[String]) -> Result<Vec<AgentName>, RoomRefused> {
    members
        .iter()
        .map(|name| {
            AgentName::parse(name).map_err(|_| RoomRefused::UnknownAgent { name: name.clone() })
        })
        .collect()
}

/// Adds `agents` to `room`, keeping the ones already there.
///
/// # Errors
///
/// SQLite failures.
fn insert_members(
    db: &Connection,
    room: &RoomId,
    agents: &[AgentName],
) -> Result<(), FleetError> {
    let mut stmt =
        db.prepare_cached("INSERT OR IGNORE INTO chat_members (room, agent) VALUES (?1, ?2)")?;
    for agent in agents {
        stmt.execute(params![room.as_str(), agent.as_str()])?;
    }
    Ok(())
}

/// The storage error of a name in a table that its own type refuses.
fn bad(name: &str) -> FleetError {
    FleetError::Storage { detail: format!("chat: {name:?} is not a slug or an agent's name") }
}

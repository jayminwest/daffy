//! The machine registry's operator ops (`fleetd/self-hosted.md`, "Machine
//! registry schema"): `machine_invite`, `machine_ls` and `machine_revoke`
//! on fleetd's control socket, behind `daffy machine`. Only `machine_invite`
//! returns a join token, and only once: `fleet.db` keeps its SHA-256, and
//! `machine_ls` never shows it.

use base64::Engine as _;
use daffy_core::control::ErrorBody;
use daffy_core::fleet::AgentName;
use daffy_core::fleet::machines::{
    self, DEFAULT_AGENT_JOIN_TTL, DEFAULT_PASS_JOIN_TTL, EnrollError, MachineKind, MachineRecord,
    MachineStanding,
};
use ring::rand::{SecureRandom, SystemRandom};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::now_seconds;
use crate::fleet::error_body;
use crate::{Fleet, Parts, blocking};

/// The ops of the machines feature: `machine_invite`, `machine_ls` and
/// `machine_revoke`.
pub(super) fn parts(fleet: &Fleet) -> Parts {
    let (invite, list, revoke) = (fleet.clone(), fleet.clone(), fleet.clone());
    Parts::new()
        .op("machine_invite", move |v| {
            let fleet = invite.clone();
            async move { blocking(move || invite_op(&fleet, v)).await }
        })
        .op("machine_ls", move |v| {
            let fleet = list.clone();
            async move { blocking(move || list_op(&fleet, v)).await }
        })
        .op("machine_revoke", move |v| {
            let fleet = revoke.clone();
            async move { blocking(move || revoke_op(&fleet, v)).await }
        })
}

fn args<T: DeserializeOwned>(v: Value) -> Result<T, ErrorBody> {
    serde_json::from_value(v).map_err(|e| {
        ErrorBody::new(
            "invalid",
            format!("bad request: {e}"),
            Some("see 'daffy machine --help'".into()),
        )
    })
}

#[derive(Deserialize)]
struct Invite {
    name: String,
    kind: String,
    #[serde(default)]
    ttl_seconds: Option<i64>,
}

#[derive(Deserialize)]
struct Ls {
    #[serde(default)]
    standing: Option<String>,
    #[serde(default)]
    kind: Option<String>,
}

#[derive(Deserialize)]
struct Revoke {
    name: String,
}

fn kind_of(s: &str) -> Result<MachineKind, ErrorBody> {
    MachineKind::parse(s).ok_or_else(|| {
        let hint = Some("use --kind agent or --kind pass".into());
        ErrorBody::new("invalid", format!("kind {s:?} is not agent or pass"), hint)
    })
}

fn standing_of(s: &str) -> Result<MachineStanding, ErrorBody> {
    MachineStanding::parse(s).ok_or_else(|| {
        let hint = Some("use --standing invited, enrolled or revoked".into());
        ErrorBody::new(
            "invalid",
            format!("standing {s:?} is not invited, enrolled or revoked"),
            hint,
        )
    })
}

/// `machine_invite`: `{name, kind, ttl_seconds?}` in, a new join token and
/// its expiry out. The plaintext token is never stored or logged.
fn invite_op(fleet: &Fleet, v: Value) -> Result<Value, ErrorBody> {
    let Invite { name, kind, ttl_seconds } = args(v)?;
    if !AgentName::is_valid(&name) {
        let hint = Some("a machine name is one or more of a-z, 0-9 and -".into());
        return Err(ErrorBody::new("invalid", format!("machine name {name:?} is not valid"), hint));
    }
    let kind = kind_of(&kind)?;
    let ttl = match ttl_seconds {
        Some(ttl) if ttl <= 0 => {
            let hint = Some("give a positive number of seconds".into());
            return Err(ErrorBody::new("invalid", "ttl_seconds must be positive", hint));
        }
        Some(ttl) => ttl,
        None if kind == MachineKind::Pass => DEFAULT_PASS_JOIN_TTL,
        None => DEFAULT_AGENT_JOIN_TTL,
    };
    let now = now_seconds(fleet);
    let Some(expires_at) = now.checked_add(ttl) else {
        return Err(ErrorBody::new("invalid", "ttl_seconds is too large", None));
    };
    let join_token = new_join_token()?;
    let invited = fleet.write(|db| {
        Ok(machines::invite_machine(db, &name, kind, &join_token, expires_at, now))
    });
    match invited {
        Ok(Ok(())) => {}
        Ok(Err(e)) => return Err(invite_refused(&e)),
        Err(e) => return Err(error_body(&e)),
    }
    Ok(json!({ "name": name, "kind": kind, "join_token": join_token, "expires_at": expires_at }))
}

/// The `{error, code, hint}` answer of an [`EnrollError`] from an invite:
/// `invalid` for a bad request and `conflict` for a machine that cannot be
/// invited again.
fn invite_refused(e: &EnrollError) -> ErrorBody {
    let (code, hint) = match e {
        EnrollError::InvalidRequest(_) => ("invalid", None),
        EnrollError::AlreadyEnrolled => {
            ("conflict", Some("the machine is enrolled already; invite a new name".into()))
        }
        EnrollError::Revoked => {
            ("conflict", Some("a revoked machine cannot enroll again; invite a new name".into()))
        }
        other => (other.code(), other.hint()),
    };
    ErrorBody::new(code, e.to_string(), hint)
}

/// 32 random bytes as 43 base64url characters, the join token of a machine.
fn new_join_token() -> Result<String, ErrorBody> {
    let mut bytes = [0_u8; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| ErrorBody::new("internal", "the system's random source failed", None))?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes.as_slice()))
}

/// `machine_ls`: `{standing?, kind?}` in, every matching machine out,
/// ordered by name, without any join token hash.
fn list_op(fleet: &Fleet, v: Value) -> Result<Value, ErrorBody> {
    let Ls { standing, kind } = args(v)?;
    let standing = standing.as_deref().map(standing_of).transpose()?;
    let kind = kind.as_deref().map(kind_of).transpose()?;
    let db = fleet.reader().map_err(|e| error_body(&e))?;
    let rows = machines::list_machines(&db).map_err(|e| error_body(&e))?;
    let mut machines = Vec::new();
    for m in &rows {
        if standing.is_none_or(|s| m.standing == s) && kind.is_none_or(|k| m.kind == k) {
            machines.push(machine_json(m));
        }
    }
    Ok(json!({ "machines": machines }))
}

/// One `machines` row for `machine_ls`, without its join token hash.
fn machine_json(m: &MachineRecord) -> Value {
    let public_key = m.public_key.as_deref().map(machines::hex_encode);
    json!({
        "name": &m.name,
        "kind": m.kind,
        "standing": m.standing,
        "public_key": public_key,
        "created_at": m.created_at,
        "expires_at": m.join_expires,
        "consumed_at": m.consumed_at,
        "revoked_at": m.revoked_at,
    })
}

/// `machine_revoke`: `{name}` in; `{name, revoked: true}`, or `not_found`
/// when no machine has that name.
fn revoke_op(fleet: &Fleet, v: Value) -> Result<Value, ErrorBody> {
    let Revoke { name } = args(v)?;
    let now = now_seconds(fleet);
    let changed = fleet
        .write(|db| machines::revoke_machine(db, &name, now))
        .map_err(|e| error_body(&e))?;
    if !changed {
        let hint = Some("see 'daffy machine ls'".into());
        return Err(ErrorBody::new("not_found", format!("no machine named {name}"), hint));
    }
    Ok(json!({ "name": name, "revoked": true }))
}

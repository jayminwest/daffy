//! The agents' git through fleetd (`fleetd/github-app.md`, "Tables" and
//! "Path (option B)"): which repos each VM's agent may fetch from or push
//! to (`git_grants`), the decision for one request ([`git_access`]), the
//! ref updates of a push ([`receive_pack_commands`]) and the
//! `fleet_events` kinds `git_granted`, `git_revoked` and `git_pushed`.
//! fleetd's `git` feature owns the IO: the route, the token and the
//! forward to GitHub.
//!
//! A repo is stored and compared in lowercase: GitHub's names are not
//! case-sensitive, so `O/R` and `o/r` are one grant.

mod pack;
mod rows;
#[cfg(test)]
mod tests;

use std::fmt;

use serde::{Deserialize, Serialize};

use super::{FleetError, FleetKind, Schema};
use crate::Timestamp;
use crate::relay::Service;

pub use pack::{COMMANDS_MAX, PackError, RefUpdate, receive_pack_commands};
pub use rows::{grant, grants, revoke, row};

/// The git feature's one table.
pub const SCHEMA: Schema = Schema {
    feature: "git",
    migrations: &[
        // 1: fleetd/github-app.md, "Tables".
        "CREATE TABLE git_grants (
           agent       TEXT NOT NULL,
           repo        TEXT NOT NULL,
           access      TEXT NOT NULL,
           granted_at  INTEGER NOT NULL,
           granted_by  TEXT NOT NULL,
           revoked_at  INTEGER,
           revoked_by  TEXT,
           reason      TEXT,
           PRIMARY KEY (agent, repo)
         );",
    ],
};

/// What a grant lets the agent's git do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Access {
    /// Clone and fetch (`git-upload-pack`).
    Read,
    /// Push too (`git-receive-pack`).
    Write,
}

impl Access {
    /// The `access` column.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s {
            "read" => Some(Self::Read),
            "write" => Some(Self::Write),
            _ => None,
        }
    }

    /// What `service` needs: `read` for upload-pack, `write` for
    /// receive-pack, its `info/refs` included.
    #[must_use]
    pub const fn of(service: Service) -> Self {
        match service {
            Service::UploadPack => Self::Read,
            Service::ReceivePack => Self::Write,
        }
    }
}

impl fmt::Display for Access {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The revoke of a grant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Revoked {
    pub at: Timestamp,
    pub by: String,
    pub reason: String,
}

/// One `git_grants` row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GrantRow {
    pub agent: String,
    /// `<owner>/<repo>`, lowercase.
    pub repo: String,
    pub access: Access,
    pub granted_at: Timestamp,
    pub granted_by: String,
    /// Set while the grant is revoked; a new grant clears it.
    pub revoked: Option<Revoked>,
}

/// The decision for one git request ([`git_access`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitAccess {
    /// It goes to GitHub with a token of this access: `read` for
    /// upload-pack even under a `write` grant.
    Allowed(Access),
    /// No row for the agent and repo.
    NotGranted,
    /// The row is revoked.
    Revoked(Revoked),
    /// A push under a `read` grant.
    ReadOnly,
}

/// The decision for `agent`'s `service` request on `repo`, from the
/// agent's rows: allowed only with a live row, and a push only with
/// `write` (invariant 4). Pure.
#[must_use]
pub fn git_access(rows: &[GrantRow], agent: &str, repo: &str, service: Service) -> GitAccess {
    let repo = repo.to_ascii_lowercase();
    let Some(row) = rows.iter().find(|r| r.agent == agent && r.repo == repo) else {
        return GitAccess::NotGranted;
    };
    if let Some(revoked) = &row.revoked {
        return GitAccess::Revoked(revoked.clone());
    }
    let need = Access::of(service);
    if need > row.access { GitAccess::ReadOnly } else { GitAccess::Allowed(need) }
}

impl GitAccess {
    /// The `403` body of a refusal, one line that names the command that
    /// grants it ("Failures"); `None` when allowed.
    #[must_use]
    pub fn refusal(&self, agent: &str, repo: &str) -> Option<String> {
        let fix = format!("On the fleet VM: daffy git grant {agent} {repo}");
        Some(match self {
            Self::Allowed(_) => return None,
            Self::NotGranted => format!("daffy: {agent} has no git grant for {repo}. {fix}\n"),
            Self::Revoked(r) => format!(
                "daffy: {agent} has no git grant for {repo}: revoked by {} ({}). {fix}\n",
                r.by, r.reason
            ),
            Self::ReadOnly => format!(
                "daffy: {agent} has a read-only git grant for {repo}: a push needs write. {fix}\n"
            ),
        })
    }
}

/// Why a grant or revoke is refused.
#[derive(Debug, thiserror::Error)]
pub enum GitError {
    #[error("no agent {agent}. Agents: {}.", names(agents))]
    NoAgent { agent: String, agents: Vec<String> },
    /// A bad repo or reason.
    #[error("{message}")]
    Invalid { message: String, hint: String },
    #[error(transparent)]
    Fleet(#[from] FleetError),
}

impl From<rusqlite::Error> for GitError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Fleet(e.into())
    }
}

impl GitError {
    /// Stable machine-readable code. Never rename one.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::NoAgent { .. } => "not_found",
            Self::Invalid { .. } => "invalid",
            Self::Fleet(e) => e.code(),
        }
    }

    /// What the operator can do about it.
    #[must_use]
    pub fn hint(&self) -> Option<String> {
        match self {
            Self::NoAgent { agent, .. } => {
                Some(format!("add it with 'daffy def add {agent} <file>'"))
            }
            Self::Invalid { hint, .. } => Some(hint.clone()),
            Self::Fleet(e) => e.hint().map(str::to_owned),
        }
    }
}

/// Kind `git_granted`: the row's agent may fetch `repo`, and push with
/// `write`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitGranted {
    pub agent: String,
    pub repo: String,
    pub access: Access,
}

impl FleetKind for GitGranted {
    const KIND: &'static str = "git_granted";
    const V: u32 = 1;
}

/// Kind `git_revoked`: the row's agent's git no longer reaches `repo`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitRevoked {
    pub agent: String,
    pub repo: String,
    /// The access the grant had.
    pub access: Access,
    pub reason: String,
}

impl FleetKind for GitRevoked {
    const KIND: &'static str = "git_revoked";
    const V: u32 = 1;
}

/// Kind `git_pushed`: one push that fleetd sent to GitHub, by the agent of
/// the row (invariant 5). `status` is GitHub's HTTP status, or fleetd's
/// `502` when GitHub gave no answer; a ref GitHub refused (`GH013`) is in
/// the answer's report, not here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitPushed {
    pub agent: String,
    pub repo: String,
    pub refs: Vec<RefUpdate>,
    pub status: u16,
}

impl FleetKind for GitPushed {
    const KIND: &'static str = "git_pushed";
    const V: u32 = 1;
}

/// `a, b, c`; `none` for no name.
fn names(all: &[String]) -> String {
    if all.is_empty() { "none".to_owned() } else { all.join(", ") }
}

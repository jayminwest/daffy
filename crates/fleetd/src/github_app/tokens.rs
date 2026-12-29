//! Installation tokens in memory (`fleetd/github-app.md`, "Tokens"): one per
//! [`Scope`], used while it has more than `github.refresh_before` left. The
//! mint of one scope is single-flight: requests that find no fresh token
//! wait for one mint. A failed mint is remembered for [`FAIL_TTL`], so a
//! scope GitHub refuses costs one call per TTL, not one per request. A
//! restart drops every token and every failure.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use daffy_core::{Clock, Timestamp};
use serde::{Deserialize, Serialize};

use super::MintError;
use crate::feature::BoxFuture;

/// How long a failed mint is remembered for its scope: a repo the App
/// cannot see costs one GitHub call and one `github_mint_failed` row per
/// TTL, not one per request.
pub const FAIL_TTL: Duration = Duration::from_secs(30);

/// What a token is for: the `use` of `github_token_minted`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Use {
    /// An agent's git, through `/v1/git`.
    Git,
    /// The gateway's `github` backend.
    Gateway,
}

/// What a token reaches: the cache key.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Scope {
    /// The installation's account.
    pub owner: String,
    /// Repo names under `owner`, sorted; empty: every repo of the
    /// installation.
    pub repositories: Vec<String>,
    /// GitHub permission name to `read` or `write`.
    pub permissions: BTreeMap<String, String>,
}

impl Scope {
    /// A git token for `repo` (`<owner>/<repo>`): `contents` read or write,
    /// `metadata` read. `None` when `repo` is not `<owner>/<repo>`.
    #[must_use]
    pub fn git(repo: &str, write: bool) -> Option<Self> {
        let (owner, name) = repo.split_once('/')?;
        if owner.is_empty() || name.is_empty() || name.contains('/') {
            return None;
        }
        let contents = if write { "write" } else { "read" };
        Some(Self {
            owner: owner.to_owned(),
            repositories: vec![name.to_owned()],
            permissions: perms(&[("contents", contents), ("metadata", "read")]),
        })
    }

    /// The gateway's token: every repo of `owner`'s installation, with
    /// `permissions` (`github.gateway_permissions`).
    #[must_use]
    pub fn gateway(owner: &str, permissions: &BTreeMap<String, String>) -> Self {
        Self { owner: owner.to_owned(), repositories: Vec::new(), permissions: permissions.clone() }
    }

    /// The repos as `<owner>/<repo>`, for a `fleet_events` row.
    #[must_use]
    pub fn full_names(&self) -> Vec<String> {
        self.repositories.iter().map(|r| format!("{}/{r}", self.owner)).collect()
    }
}

/// `pairs` as a permissions map.
#[must_use]
pub fn perms(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
}

/// One installation token. `Debug` shows no byte of it.
#[derive(Clone, PartialEq, Eq)]
pub struct Token {
    secret: String,
    /// GitHub's `expires_at`.
    pub expires_at: Timestamp,
}

impl Token {
    #[must_use]
    pub fn new(secret: String, expires_at: Timestamp) -> Self {
        Self { secret, expires_at }
    }

    /// The token itself: for an `Authorization` header only.
    #[must_use]
    pub fn secret(&self) -> &str {
        &self.secret
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Token")
            .field("secret", &"<redacted>")
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// A source of new tokens: GitHub, or a fake in tests.
pub trait Mint: Send + Sync + 'static {
    /// A new token for `scope`.
    fn mint(&self, what: Use, scope: &Scope) -> BoxFuture<Result<Token, MintError>>;
}

/// One scope's token, behind the lock its mint holds.
type Slot = Arc<tokio::sync::Mutex<Option<Token>>>;

/// A failed mint and the time it stops counting.
type Failure = (MintError, Timestamp);

/// The cache in front of a [`Mint`].
pub struct Tokens<M> {
    mint: M,
    clock: Arc<dyn Clock>,
    refresh_before: Duration,
    slots: Mutex<HashMap<Scope, Slot>>,
    /// Failed mints, until their `Timestamp`: a short negative cache.
    failures: Mutex<HashMap<Scope, Failure>>,
}

impl<M: Mint> Tokens<M> {
    #[must_use]
    pub fn new(mint: M, clock: Arc<dyn Clock>, refresh_before: Duration) -> Self {
        Self { mint, clock, refresh_before, slots: Mutex::default(), failures: Mutex::default() }
    }

    /// A token for `scope` with more than `refresh_before` left: the
    /// cached one, else a new one (invariant 3). A mint that failed is
    /// remembered for [`FAIL_TTL`]: its error, not another call.
    ///
    /// # Errors
    ///
    /// The mint's, when it had to mint, or the failure remembered for
    /// `scope`. The cached token stays until then.
    pub async fn get(&self, what: Use, scope: &Scope) -> Result<Token, MintError> {
        let slot = self.slot(scope);
        let mut held = slot.lock().await;
        if let Some(token) = held.as_ref().filter(|t| self.fresh(t)) {
            return Ok(token.clone());
        }
        if let Some(error) = self.cached_failure(scope) {
            return Err(error);
        }
        match self.mint.mint(what, scope).await {
            Ok(token) => {
                *held = Some(token.clone());
                drop(held);
                self.forget_failure(scope);
                Ok(token)
            }
            Err(error) => {
                self.remember_failure(scope, &error);
                drop(held);
                Err(error)
            }
        }
    }

    /// Each scope with a token and its `expires_at`, in scope order. A
    /// scope whose mint runs now is left out.
    #[must_use]
    pub fn cached(&self) -> Vec<(Scope, Timestamp)> {
        let slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        let mut all: Vec<(Scope, Timestamp)> = slots
            .iter()
            .filter_map(|(scope, slot)| {
                let held = slot.try_lock().ok()?;
                held.as_ref().map(|t| (scope.clone(), t.expires_at))
            })
            .collect();
        drop(slots);
        all.sort();
        all
    }

    /// The mint behind the cache.
    #[must_use]
    pub fn source(&self) -> &M {
        &self.mint
    }

    fn slot(&self, scope: &Scope) -> Slot {
        let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        slots.entry(scope.clone()).or_default().clone()
    }

    /// The failure remembered for `scope`, while its TTL has not elapsed.
    fn cached_failure(&self, scope: &Scope) -> Option<MintError> {
        let now = self.clock.now().as_millis();
        let mut failures = self.failures.lock().unwrap_or_else(PoisonError::into_inner);
        let (error, until) = failures.get(scope)?;
        if until.as_millis() > now {
            return Some(error.clone());
        }
        failures.remove(scope);
        None
    }

    /// Remembers `error` for `scope` for [`FAIL_TTL`], dropping the
    /// failures that have elapsed.
    fn remember_failure(&self, scope: &Scope, error: &MintError) {
        let now = self.clock.now();
        let until = now.saturating_add(FAIL_TTL);
        let mut failures = self.failures.lock().unwrap_or_else(PoisonError::into_inner);
        failures.retain(|_, (_, until)| until.as_millis() > now.as_millis());
        failures.insert(scope.clone(), (error.clone(), until));
    }

    /// Forgets any failure of `scope`: its mint just succeeded.
    fn forget_failure(&self, scope: &Scope) {
        let mut failures = self.failures.lock().unwrap_or_else(PoisonError::into_inner);
        failures.remove(scope);
    }

    fn fresh(&self, token: &Token) -> bool {
        let left = token.expires_at.as_millis() - self.clock.now().as_millis();
        i128::from(left) > i128::try_from(self.refresh_before.as_millis()).unwrap_or(i128::MAX)
    }
}

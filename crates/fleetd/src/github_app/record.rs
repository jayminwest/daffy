//! [`App`]: the mint as fleetd uses it (`fleetd/github-app.md`, "Tables"
//! and "Failures"). Each real mint is a `fleet_events` row,
//! `github_token_minted` (never the token) or `github_mint_failed`; the
//! first failure of an outage raises `github_app_down`, and the next good
//! mint ends the outage.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use daffy_core::Timestamp;
use daffy_core::fleet::supervision::alerts;
use daffy_core::fleet::{Actor, FleetKind};
use serde::{Deserialize, Serialize};

use super::{Config, GitHub, Key, Mint, MintError, Scope, Token, Tokens, Use};
use crate::feature::BoxFuture;
use crate::fleet::error_body;
use crate::{Fleet, blocking};

/// The text of alert `github_app_no_key` ("Failures").
pub const NO_KEY: &str = "no GitHub App key at /etc/daffy/github-app.pem. Copy it there \
                          (root, 0600) and restart fleetd.";

/// Kind `github_token_minted`: a token fleetd minted. Never the token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubTokenMinted {
    #[serde(rename = "use")]
    pub what: Use,
    /// The installation's account.
    pub owner: String,
    /// `<owner>/<repo>` each; empty: every repo of the installation.
    pub repositories: Vec<String>,
    pub permissions: BTreeMap<String, String>,
    pub expires_at: Timestamp,
}

impl FleetKind for GithubTokenMinted {
    const KIND: &'static str = "github_token_minted";
    const V: u32 = 1;
}

/// Kind `github_mint_failed`: GitHub's status (none: no answer) and message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubMintFailed {
    #[serde(rename = "use")]
    pub what: Use,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    pub message: String,
}

impl FleetKind for GithubMintFailed {
    const KIND: &'static str = "github_mint_failed";
    const V: u32 = 1;
}

/// The fleet's App: cached, single-flight, recorded mints.
pub struct App {
    tokens: Tokens<Recorded<GitHub>>,
    config: Config,
}

impl App {
    /// The App of `config`, signing with `key`.
    #[must_use]
    pub fn new(fleet: &Fleet, config: &Config, key: Key) -> Self {
        let github = GitHub::new(&config.api_url, config.app_id, key, fleet.clock().clone());
        let source = Recorded::new(github, fleet.clone());
        let tokens = Tokens::new(source, fleet.clock().clone(), config.refresh_before);
        Self { tokens, config: config.clone() }
    }

    /// A token for `scope`, with at least `refresh_before` left.
    ///
    /// # Errors
    ///
    /// The mint's.
    pub async fn mint(&self, what: Use, scope: &Scope) -> Result<Token, MintError> {
        self.tokens.get(what, scope).await
    }

    /// The gateway's token for `owner`'s installation.
    ///
    /// # Errors
    ///
    /// The mint's.
    pub async fn gateway(&self, owner: &str) -> Result<Token, MintError> {
        let scope = Scope::gateway(owner, &self.config.gateway_permissions);
        self.mint(Use::Gateway, &scope).await
    }

    /// The gateway's token for the App's one installation: the token of a
    /// `github-app` tool backend, cached as [`App::mint`] is.
    ///
    /// # Errors
    ///
    /// No installation, more than one, or the mint's.
    pub async fn gateway_token(&self) -> Result<Token, MintError> {
        let owner = self.tokens.source().inner().sole_owner().await?;
        self.gateway(&owner).await
    }

    #[must_use]
    pub fn config(&self) -> &Config {
        &self.config
    }

    #[must_use]
    pub fn tokens(&self) -> &Tokens<Recorded<GitHub>> {
        &self.tokens
    }
}

/// A [`Mint`] whose every mint is a `fleet_events` row.
pub struct Recorded<M> {
    inner: Arc<M>,
    fleet: Fleet,
    /// True from a failed mint to the next good one: one alert an outage.
    down: Arc<AtomicBool>,
}

impl<M: Mint> Recorded<M> {
    #[must_use]
    pub fn new(inner: M, fleet: Fleet) -> Self {
        Self { inner: Arc::new(inner), fleet, down: Arc::default() }
    }

    /// The mint behind the record.
    #[must_use]
    pub fn inner(&self) -> &M {
        &self.inner
    }
}

impl<M: Mint> Mint for Recorded<M> {
    fn mint(&self, what: Use, scope: &Scope) -> BoxFuture<Result<Token, MintError>> {
        let (inner, fleet, down) = (self.inner.clone(), self.fleet.clone(), self.down.clone());
        let scope = scope.clone();
        Box::pin(async move {
            let minted = inner.mint(what, &scope).await;
            record(&fleet, &down, what, &scope, &minted).await;
            minted
        })
    }
}

/// Writes the row of one mint and, on the first failure of an outage, the
/// alert. A failed write loses the row, never the token.
async fn record(
    fleet: &Fleet,
    down: &AtomicBool,
    what: Use,
    scope: &Scope,
    minted: &Result<Token, MintError>,
) {
    let f = fleet.clone();
    match minted {
        Ok(token) => {
            down.store(false, Ordering::SeqCst);
            let row = GithubTokenMinted {
                what,
                owner: scope.owner.clone(),
                repositories: scope.full_names(),
                permissions: scope.permissions.clone(),
                expires_at: token.expires_at,
            };
            let _ = blocking(move || {
                f.write(|db| db.append(&Actor::Fleetd, None, &row)).map_err(|e| error_body(&e))
            })
            .await;
        }
        Err(e) => {
            let row = GithubMintFailed { what, status: e.status, message: e.message.clone() };
            let alert = (!down.swap(true, Ordering::SeqCst)).then(|| down_text(e));
            let _ = blocking(move || {
                f.write(|db| {
                    db.append(&Actor::Fleetd, None, &row)?;
                    if let Some(text) = &alert {
                        alerts::raise(db, None, "github_app_down", text)?;
                    }
                    Ok(())
                })
                .map_err(|e| error_body(&e))
            })
            .await;
        }
    }
}

/// The text of alert `github_app_down` for `e`.
#[must_use]
pub fn down_text(e: &MintError) -> String {
    let skew = if e.clock_skew() { " Check the fleet VM's clock." } else { "" };
    format!("the GitHub App cannot mint a token: {e}.{skew}")
}

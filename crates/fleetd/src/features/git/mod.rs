//! The agents' git through fleetd (`fleetd/github-app.md`, option B):
//! `GET` and `POST /v1/git/<owner>/<repo>.git/...` on port 8000
//! ([`proxy`]), and the operator's ops behind `daffy git`, each by
//! `operator`. The table, the decision and the texts are
//! `daffy_core::fleet::git`'s; this module is their IO.
//!
//! - `git_grants`: the rows of one agent or of all.
//! - `git_grant`: with the App's key loaded, the repo's owner must have
//!   the App installed (else `invalid`, exit 5, with the install hint);
//!   then the row and its `git_granted`.
//! - `git_revoke`: the revoke and its `git_revoked`; the next request of
//!   the agent's git is refused.

mod body;
#[cfg(test)]
mod idle_tests;
mod proxy;
#[cfg(test)]
mod tests;

use axum::Router;
use axum::routing::any;
use daffy_core::control::ErrorBody;
use daffy_core::fleet::git::{self, Access, GitError};
use daffy_core::fleet::{Actor, FleetDb};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::github;
use crate::fleet::error_body;
use crate::{Feature, Fleet, Parts, blocking, no_recover};

pub const FEATURE: Feature = Feature { schema: git::SCHEMA, recover: no_recover, mount };

fn mount(fleet: &Fleet) -> Parts {
    let routes = Router::new()
        .route("/git/{*path}", any(proxy::git))
        .with_state(proxy::GitProxy::new(fleet));
    let (read, grant_fleet, write) = (fleet.clone(), fleet.clone(), fleet.clone());
    Parts::new()
        .agent(routes)
        .op("git_grants", move |v| {
            let fleet = read.clone();
            async move { blocking(move || grants(&fleet, v)).await }
        })
        .op("git_grant", move |v| grant(grant_fleet.clone(), v))
        .op("git_revoke", move |v| {
            let fleet = write.clone();
            async move {
                blocking(move || fleet.write(|db| Ok(revoke(db, v))).map_err(|e| error_body(&e))?)
                    .await
            }
        })
}

fn args<T: DeserializeOwned>(v: Value) -> Result<T, ErrorBody> {
    serde_json::from_value(v).map_err(|e| {
        ErrorBody::new(
            "invalid",
            format!("bad request: {e}"),
            Some("see 'daffy git --help'".into()),
        )
    })
}

fn body(e: &GitError) -> ErrorBody {
    ErrorBody::new(e.code(), e.to_string(), e.hint())
}

#[derive(Deserialize)]
struct Grants {
    #[serde(default)]
    agent: Option<String>,
}

fn grants(fleet: &Fleet, v: Value) -> Result<Value, ErrorBody> {
    let Grants { agent } = args(v)?;
    let db = fleet.reader().map_err(|e| error_body(&e))?;
    let rows = git::grants(db.db(), agent.as_deref()).map_err(|e| error_body(&e))?;
    Ok(json!({ "grants": rows }))
}

#[derive(Deserialize)]
struct Grant {
    agent: String,
    repo: String,
    #[serde(default)]
    readonly: bool,
}

/// The grant, once the App's installation on the repo's owner is found.
async fn grant(fleet: Fleet, v: Value) -> Result<Value, ErrorBody> {
    let Grant { agent, repo, readonly } = args(v)?;
    installed(&fleet, &repo).await?;
    let access = if readonly { Access::Read } else { Access::Write };
    let (a, r) = (agent.clone(), repo.clone());
    let changed = blocking(move || {
        fleet
            .write(|db| Ok(git::grant(db, &a, &r, access, &Actor::Operator)))
            .map_err(|e| error_body(&e))?
            .map_err(|e| body(&e))
    })
    .await?;
    let repo = repo.to_ascii_lowercase();
    Ok(json!({ "agent": agent, "repo": repo, "access": access, "changed": changed }))
}

/// With the App's key loaded: the App is installed on `repo`'s owner.
/// Without it there is nothing to ask, and the grant waits for the key.
async fn installed(fleet: &Fleet, repo: &str) -> Result<(), ErrorBody> {
    let (Some(app), Some((owner, _))) = (github::app(fleet), repo.split_once('/')) else {
        return Ok(());
    };
    match app.tokens().source().inner().installation(owner).await {
        Ok(_) => Ok(()),
        Err(e) if e.status == Some(404) => Err(ErrorBody::new(
            "invalid",
            format!("the GitHub App is not installed on {owner}, so it cannot reach {repo}"),
            Some(format!(
                "install it: the App's page on GitHub, Install App, {owner}, then the repo; \
                 then run 'daffy git grant' again"
            )),
        )),
        Err(e) => Err(ErrorBody::new(
            "github",
            format!("cannot ask GitHub for the App's installation on {owner}: {e}"),
            Some("retry; if it lasts, see alert github_app_down".into()),
        )),
    }
}

#[derive(Deserialize)]
struct Revoke {
    agent: String,
    repo: String,
    #[serde(default)]
    reason: String,
}

fn revoke(db: &mut FleetDb, v: Value) -> Result<Value, ErrorBody> {
    let Revoke { agent, repo, reason } = args(v)?;
    let changed =
        git::revoke(db, &agent, &repo, &Actor::Operator, &reason).map_err(|e| body(&e))?;
    Ok(json!({ "agent": agent, "repo": repo.to_ascii_lowercase(), "changed": changed }))
}

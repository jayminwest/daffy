//! Backends over time (`fleetd/gateway.md`, "Refresh", "Commands"): the
//! URL check of each [`Auth`] (`gateway.backend_hosts`, or
//! `github.mcp_hosts` for `github-app`), add-then-refresh, `backend set`,
//! the refresh of one or every backend with its `tool_backend_down`
//! alert, and the task that refreshes each backend every
//! `gateway.refresh_every`. The control ops and the dashboard call these;
//! the rules are `daffy_core::fleet::gateway::{backends, catalog}`.

use std::collections::HashMap;
use std::time::Duration;

use daffy_core::Timestamp;
use daffy_core::codemode::grants::is_backend;
use daffy_core::control::ErrorBody;
use daffy_core::fleet::Actor;
use daffy_core::fleet::gateway::backends::{
    self, Auth, NO_APP_HINT, not_allowed, not_allowed_hint,
};
use daffy_core::fleet::gateway::builtin;
use daffy_core::fleet::gateway::catalog::{self, Counts};

use super::{auth, backend};
use crate::features::supervision;
use crate::fleet::error_body;
use crate::{Fleet, blocking};

/// The alert of a refresh that failed after one that did not.
pub const TOOL_BACKEND_DOWN: &str = "tool_backend_down";

/// How often the refresh task looks for a backend that is due.
const TICK: Duration = Duration::from_mins(1);

/// `url` fits `auth` (`fleetd/github-app.md`, invariant 7): an
/// `integration` URL passes `gateway.backend_hosts`; a `github-app` URL,
/// on a fleetd with a GitHub App, `github.mcp_hosts` and `https`
/// ([`auth::refusal`]). A `gateway.backend_hosts` without the default
/// `*.int.exe.xyz` refuses with host-agnostic wording ([`not_allowed`]).
///
/// # Errors
///
/// `invalid`, with the hint of the rule it fails.
pub fn check_url(fleet: &Fleet, url: &str, auth: Auth) -> Result<(), ErrorBody> {
    let refused =
        |text: String, hint: &str| Err(ErrorBody::new("invalid", text, Some(hint.into())));
    match auth {
        Auth::Integration if backends::allowed(url, &fleet.settings().backend_hosts) => Ok(()),
        Auth::Integration => {
            let hosts = &fleet.settings().backend_hosts;
            refused(not_allowed(url, hosts), not_allowed_hint(hosts))
        }
        Auth::GithubApp => match &fleet.settings().github {
            None => refused(format!("{url}: {}", auth::NO_APP), NO_APP_HINT),
            Some(app) => auth::refusal(url, &app.mcp_hosts)
                .map_or(Ok(()), |(text, hint)| refused(text, hint)),
        },
    }
}

/// The error of a backend's failed `tools/list`.
fn failed(name: &str, why: &str) -> ErrorBody {
    ErrorBody::new("backend", format!("backend {name}: {why}"), None)
}

/// `backend add` (`fleetd/gateway.md`, "Commands"): checks `name` and
/// `url`, lists the backend's tools, and only then adds it with its
/// catalog by `actor`, in one transaction. A first refresh that fails
/// keeps nothing and raises no alert: the caller sees the error. A new
/// backend is an `integration`; [`set`] switches it.
///
/// # Errors
///
/// `invalid` for a bad name or a URL that fails [`check_url`];
/// `conflict` for a name in use; `backend` with the list's error; a DB
/// failure.
pub async fn add(fleet: &Fleet, name: &str, url: &str, actor: Actor) -> Result<Counts, ErrorBody> {
    if name == builtin::NAME {
        return Err(builtin_name());
    }
    if !is_backend(name) {
        let hint = "a backend name is [a-z0-9-]+, the prefix of its tools";
        let text = format!("invalid backend name {name:?}");
        return Err(ErrorBody::new("invalid", text, Some(hint.into())));
    }
    check_url(fleet, url, Auth::Integration)?;
    let in_use = || {
        let hint = "daffy tools backends lists them; remove it first with daffy tools backend rm";
        ErrorBody::new("conflict", format!("tool backend {name} exists"), Some(hint.into()))
    };
    if url_of(fleet, name).await?.is_some() {
        return Err(in_use());
    }
    let tools = backend(fleet).list(url.into()).await.map_err(|why| failed(name, &why))?;
    let (f, n, u) = (fleet.clone(), name.to_owned(), url.to_owned());
    let added = blocking(move || {
        f.write(|db| {
            db.transaction(|tx| {
                if catalog::url(tx.db(), &n)?.is_some() {
                    return Ok(None);
                }
                catalog::add_backend(tx, &n, &u, &actor)?;
                catalog::refreshed(tx, &n, &tools, &actor).map(Some)
            })
        })
        .map_err(|e| error_body(&e))
    })
    .await?;
    added.ok_or_else(in_use)
}

/// `backend set` (`fleetd/github-app.md`, "Commands"): checks `url` for
/// `auth`, lists the backend's tools there with that auth, and only then
/// sets its URL and auth by `actor`, with the list as a refresh, in one
/// transaction. Its name, catalog and grants stay; a failed list keeps the
/// backend as it was.
///
/// # Errors
///
/// `invalid` for a URL that fails [`check_url`]; `not_found` for no such
/// backend; `backend` with the token's or the list's error; a DB failure.
pub async fn set(
    fleet: &Fleet,
    name: &str,
    url: &str,
    auth: Auth,
    actor: Actor,
) -> Result<Counts, ErrorBody> {
    if name == builtin::NAME {
        return Err(builtin_name());
    }
    check_url(fleet, url, auth)?;
    if url_of(fleet, name).await?.is_none() {
        return Err(no_backend(name));
    }
    let at = auth::endpoint(fleet, url, auth).await.map_err(|why| failed(name, &why))?;
    let tools = backend(fleet).list(at).await.map_err(|why| failed(name, &why))?;
    let (f, n, u) = (fleet.clone(), name.to_owned(), url.to_owned());
    let set = blocking(move || {
        f.write(|db| {
            db.transaction(|tx| {
                if catalog::url(tx.db(), &n)?.is_none() {
                    return Ok(None);
                }
                catalog::set_backend(tx, &n, &u, auth, &actor)?;
                catalog::refreshed(tx, &n, &tools, &actor).map(Some)
            })
        })
        .map_err(|e| error_body(&e))
    })
    .await?;
    set.ok_or_else(|| no_backend(name))
}

/// The refusal of `backend add fleet` and `backend set fleet`.
fn builtin_name() -> ErrorBody {
    let hint = "its tools are in every catalog (daffy tools list fleet); pick another name";
    ErrorBody::new("conflict", "fleet is fleetd's built-in backend", Some(hint.into()))
}

fn no_backend(name: &str) -> ErrorBody {
    ErrorBody::new(
        "not_found",
        format!("no tool backend {name}"),
        Some("daffy tools backends lists them".into()),
    )
}

async fn url_of(fleet: &Fleet, name: &str) -> Result<Option<String>, ErrorBody> {
    Ok(endpoint_of(fleet, name).await?.map(|(url, _)| url))
}

async fn endpoint_of(fleet: &Fleet, name: &str) -> Result<Option<(String, Auth)>, ErrorBody> {
    let (f, n) = (fleet.clone(), name.to_owned());
    blocking(move || {
        let db = f.reader().map_err(|e| error_body(&e))?;
        catalog::endpoint(db.db(), &n).map_err(|e| error_body(&e))
    })
    .await
}

/// `refresh(backend)` (`fleetd/gateway.md`, "Refresh"): its `tools/list`
/// into the catalog by `actor`. A failure sets `tool_backends.error`,
/// leaves the catalog as it was, and raises `tool_backend_down` when the
/// backend had no error before (once per outage). A `github-app` backend
/// with no token, or a URL that fails [`auth::refusal`], fails so too and
/// sends nothing. The alert's hint names the credential that `auth` uses:
/// an exe.dev integration, or for `github-app` the App's key and
/// installation (`daffy github status`). The built-in backend `fleet`
/// lists nothing: its refresh writes this binary's compiled list, and
/// cannot fail as a backend's.
///
/// # Errors
///
/// `not_found` for no such backend; `backend` with the list's error;
/// a DB failure.
pub async fn refresh(fleet: &Fleet, name: &str, actor: Actor) -> Result<Counts, ErrorBody> {
    if name == builtin::NAME {
        let f = fleet.clone();
        return blocking(move || {
            f.write(|db| db.transaction(|tx| builtin::refresh(tx, &actor)))
                .map_err(|e| error_body(&e))
        })
        .await;
    }
    let (url, how) = endpoint_of(fleet, name).await?.ok_or_else(|| no_backend(name))?;
    let listed = match auth::endpoint(fleet, &url, how).await {
        Ok(at) => backend(fleet).list(at).await,
        Err(why) => Err(why),
    };
    let (f, n) = (fleet.clone(), name.to_owned());
    let why = match listed {
        Ok(tools) => {
            return blocking(move || {
                f.write(|db| db.transaction(|tx| catalog::refreshed(tx, &n, &tools, &actor)))
                    .map_err(|e| error_body(&e))
            })
            .await;
        }
        Err(why) => why,
    };
    let w = why.clone();
    let first = blocking(move || {
        f.write(|db| backends::failed(db.db(), &n, &w)).map_err(|e| error_body(&e))
    })
    .await?;
    if first {
        let text = format!(
            "backend {name} failed its refresh: {why}. Its catalog stays as it was. {}",
            down_hint(name, how)
        );
        let quiet = fleet.settings().alert_quiet;
        supervision::raise_every(fleet, None, TOOL_BACKEND_DOWN, text, quiet).await;
    }
    Err(ErrorBody::new("backend", format!("backend {name}: {why}"), None))
}

/// The hint of a [`TOOL_BACKEND_DOWN`] alert: where to look for the
/// credential that `auth` uses, then the refresh that clears the error.
fn down_hint(name: &str, auth: Auth) -> String {
    match auth {
        Auth::Integration => format!(
            "Check its integration on the fleet VM (exe.dev integrations), then run daffy tools \
             refresh {name}."
        ),
        Auth::GithubApp => format!(
            "Check its GitHub App auth on the fleet VM: the App key and installation \
             (daffy.fleet.githubApp.appId, daffy github status), then run daffy tools \
             refresh {name}."
        ),
    }
}

/// [`refresh`] of every backend, in name order (`daffy tools refresh`
/// with no backend).
///
/// # Errors
///
/// A DB failure reading the backends; each backend's own error is in its
/// entry.
pub async fn refresh_all(
    fleet: &Fleet,
    actor: &Actor,
) -> Result<Vec<(String, Result<Counts, ErrorBody>)>, ErrorBody> {
    let f = fleet.clone();
    let names = blocking(move || {
        let db = f.reader().map_err(|e| error_body(&e))?;
        catalog::backends(db.db()).map_err(|e| error_body(&e))
    })
    .await?;
    let mut out = Vec::with_capacity(names.len());
    for name in names {
        let counts = refresh(fleet, &name, actor.clone()).await;
        out.push((name, counts));
    }
    Ok(out)
}

/// The refresh task: every [`TICK`], [`refresh_due`].
pub(super) async fn run(fleet: Fleet) {
    let mut tried = HashMap::new();
    loop {
        tokio::time::sleep(TICK).await;
        refresh_due(&fleet, &mut tried).await;
    }
}

/// Refreshes, by fleetd, each backend with no good refresh and no try
/// within `gateway.refresh_every`; `tried` holds this fleetd's tries, so
/// a backend that is down is tried again after `refresh_every`, not at
/// each look.
async fn refresh_due(fleet: &Fleet, tried: &mut HashMap<String, Timestamp>) {
    let now = fleet.clock().now();
    let every = i64::try_from(fleet.settings().refresh_every.as_millis()).unwrap_or(i64::MAX);
    let before = Timestamp(now.as_millis().saturating_sub(every));
    let f = fleet.clone();
    let due = blocking(move || {
        let db = f.reader().map_err(|e| error_body(&e))?;
        backends::due(db.db(), before).map_err(|e| error_body(&e))
    })
    .await;
    for name in due.unwrap_or_default() {
        if tried.get(&name).is_some_and(|at| *at > before) {
            continue;
        }
        tried.insert(name.clone(), now);
        let _ = refresh(fleet, &name, Actor::Fleetd).await;
    }
}

#[cfg(test)]
mod tests;

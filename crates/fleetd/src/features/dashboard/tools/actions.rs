//! The Tools pages' actions (`fleetd/dashboard.md`, "Actions"): Add
//! backend, Remove backend, Refresh, Grant and Revoke, each by the
//! operator's actor (`dashboard:<email>`). Each calls what `daffy tools`
//! calls: fleetd's `gateway::backends` (add, refresh) or the core's
//! `gateway::admin` (remove, grant, revoke), so both refuse alike.
//!
//! A success answers 303 to the form's `back`; a refusal 409, the page of
//! what the action is on (the Tools page or the agent's tools page), read
//! now, with the error box under its title; an agent not in `agents` the
//! 404 page; a failed `fleet.db` the 500 page. A write wakes the open
//! pages through `fleet.db`'s watch, as every write does.

use axum::extract::{Path, State};
use axum::response::Response;
use daffy_core::control::ErrorBody;
use daffy_core::fleet::dashboard::charts::Range;
use daffy_core::fleet::gateway::admin::{self, GatewayError};
use daffy_core::fleet::{AgentName, FleetDb, FleetError};

use super::super::post::{Post, conflict, see_other};
use super::super::{Dash, agent, error_box, not_found};
use super::{TOOLS, agent_main, agent_tools, main, refusal};
use crate::Fleet;
use crate::features::dashboard::blocking;
use crate::features::gateway::backends;
use crate::fleet::error_body;

/// Why an action did not happen.
enum No {
    /// The action refused: 409.
    Refused(ErrorBody),
    /// `fleet.db` failed: 500.
    Failed(ErrorBody),
}

/// What an action is on: the page a refusal shows.
enum On {
    Tools,
    Agent(AgentName),
}

impl From<GatewayError> for No {
    fn from(e: GatewayError) -> Self {
        match e {
            GatewayError::Fleet(e) => Self::Failed(error_body(&e)),
            e => Self::Refused(refusal(&e)),
        }
    }
}

/// An answer of fleetd's `backends` in the dashboard's words: the codes it
/// refuses with are 409, any other a failure.
fn backend_no(mut e: ErrorBody) -> No {
    match e.code.as_str() {
        "conflict" => {
            e.hint = Some("Remove it on this page first, or pick another name.".into());
            No::Refused(e)
        }
        "not_found" => {
            e.hint = Some("The Tools page lists the backends.".into());
            No::Refused(e)
        }
        "invalid" | "backend" => No::Refused(e),
        _ => No::Failed(e),
    }
}

/// `f` on the one writer, off the async threads.
async fn write<T: Send + 'static>(
    fleet: &Fleet,
    f: impl FnOnce(&mut FleetDb) -> Result<T, GatewayError> + Send + 'static,
) -> Result<T, No> {
    let fleet = fleet.clone();
    let done =
        blocking(move || fleet.write(|db| Ok::<_, FleetError>(f(db))).map_err(|e| error_body(&e)))
            .await;
    match done {
        Ok(Ok(t)) => Ok(t),
        Ok(Err(e)) => Err(e.into()),
        Err(e) => Err(No::Failed(e)),
    }
}

/// 303 to `back` on success, else the refusal or the 500 page.
async fn answer(d: &Dash, p: &Post, on: On, done: Result<(), No>) -> Response {
    let default = match &on {
        On::Tools => TOOLS.to_owned(),
        On::Agent(a) => agent_tools(a.as_str()),
    };
    let back = p.back(default);
    let e = match done {
        Ok(()) => return see_other(&back),
        Err(No::Failed(e)) => return d.failed(&p.user, &p.headers, &back, &e).await,
        Err(No::Refused(e)) => e,
    };
    let boxes = error_box(&e);
    let (fleet, top) = (d.fleet.clone(), boxes.clone());
    let title = match &on {
        On::Tools => "Tools".to_owned(),
        On::Agent(a) => format!("{a} tools"),
    };
    let main = blocking(move || {
        let db = fleet.reader().map_err(|e| error_body(&e))?;
        match &on {
            On::Tools => main(&fleet, &db, "", &top),
            On::Agent(name) => {
                let subject = super::super::primitives::subject(name);
                Ok(agent_main(&fleet, &db, &subject, Range::default(), &top)?.unwrap_or_default())
            }
        }
    })
    .await;
    conflict(d, (&p.user, &p.headers), &back, &title, &boxes, main).await
}

/// The agent `name` names, if it is in `agents`.
async fn known(d: &Dash, name: String) -> Result<Option<AgentName>, ErrorBody> {
    agent::known(&d.fleet, name, |_, _, name| Ok(name.clone())).await
}

/// The 404 page of an agent not in `agents`, or the 500 page of `e`.
async fn no_agent(d: &Dash, p: &Post, e: Option<ErrorBody>) -> Response {
    match e {
        None => not_found(&d.fleet, &p.user, &p.headers, &p.uri).await,
        Some(e) => d.failed(&p.user, &p.headers, p.uri.path(), &e).await,
    }
}

/// `POST /tools/backends {name, url}`: as `daffy tools backend add`.
pub(super) async fn add(State(d): State<Dash>, p: Post) -> Response {
    let (name, url) = (p.field("name"), p.field("url"));
    let done = backends::add(&d.fleet, &name, &url, p.user.actor()).await;
    answer(&d, &p, On::Tools, done.map(drop).map_err(backend_no)).await
}

/// `POST /tools/backends/<b>/remove`: as `daffy tools backend rm`.
pub(super) async fn remove(State(d): State<Dash>, Path(name): Path<String>, p: Post) -> Response {
    let by = p.user.actor();
    let done = write(&d.fleet, move |db| admin::remove(db, &name, &by)).await;
    answer(&d, &p, On::Tools, done.map(drop)).await
}

/// `POST /tools/backends/<b>/refresh`: as `daffy tools refresh <b>`.
pub(super) async fn refresh(State(d): State<Dash>, Path(name): Path<String>, p: Post) -> Response {
    let done = backends::refresh(&d.fleet, &name, p.user.actor()).await;
    answer(&d, &p, On::Tools, done.map(drop).map_err(backend_no)).await
}

/// `POST /agents/<a>/tools/grant {pattern}`: as `daffy tools grant`.
pub(super) async fn grant(State(d): State<Dash>, Path(agent): Path<String>, p: Post) -> Response {
    let name = match known(&d, agent).await {
        Ok(Some(name)) => name,
        other => return no_agent(&d, &p, other.err()).await,
    };
    let (a, pattern, by) = (name.clone(), p.field("pattern"), p.user.actor());
    let done = write(&d.fleet, move |db| admin::grant(db, a.as_str(), &pattern, &by)).await;
    answer(&d, &p, On::Agent(name), done.map(drop)).await
}

/// `POST /agents/<a>/tools/revoke {pattern, reason}`: as `daffy tools
/// revoke`. Refused with no reason, and when the pattern is not granted.
pub(super) async fn revoke(State(d): State<Dash>, Path(agent): Path<String>, p: Post) -> Response {
    let name = match known(&d, agent).await {
        Ok(Some(name)) => name,
        other => return no_agent(&d, &p, other.err()).await,
    };
    let (pattern, reason) = (p.field("pattern"), p.field("reason"));
    let done = if reason.is_empty() {
        let hint = "Give a reason, then revoke: the agent sees it when it calls the tool.";
        Err(No::Refused(ErrorBody::new("invalid", "a revoke needs a reason", Some(hint.into()))))
    } else {
        let (a, pat, by) = (name.clone(), pattern.clone(), p.user.actor());
        let changed = write(&d.fleet, move |db| admin::revoke(db, a.as_str(), &pat, &by, &reason));
        match changed.await {
            Ok(true) => Ok(()),
            Ok(false) => Err(No::Refused(ErrorBody::new(
                "conflict",
                format!("{pattern} is not granted to {name}: nothing to revoke"),
                Some("The Grants table lists what is granted.".into()),
            ))),
            Err(no) => Err(no),
        }
    };
    answer(&d, &p, On::Agent(name), done).await
}

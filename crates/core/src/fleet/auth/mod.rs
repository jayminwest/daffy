//! Who may use fleetd's port 8000 (`fleetd/auth.md`): the [`Caller`] of a
//! request from its exe.dev headers, and whether it may use a path
//! ([`allow`]). An agent gets `/v1/…` only; a person gets the dashboard
//! only, and only with an exe.dev login among the [`Operators`]: the
//! [`OPERATORS_FILE`] on the fleet VM and `daffy.fleet.operators`, both
//! together, each id with its [`Role`].
//!
//! - A request with `X-Exedev-Source-Vm` needs the edge secret first
//!   ([`edge`], [`edge_check`]): from any peer address, loopback included.
//! - `X-Exedev-Source-Vm` decides first, so an agent VM never reaches the
//!   dashboard, even when its owner is an operator. A run's VM
//!   ([`Caller::Run`]) gets [`RUN_PATHS`] only.
//! - A header the exe.dev proxy sets once but that arrives twice is
//!   ambiguous (one may be forged): it counts as absent, as
//!   [`super::caller`] does for the source VM.
//! - The dashboard's built-in files under [`STATIC`] and the theme link
//!   ([`THEME`]) are open to every person, login or not: they hold no fleet
//!   data, and the 401 and 403 pages need the stylesheet and have the link.
//! - A write (any method but `GET` and `HEAD`) needs the dashboard's own
//!   `Origin`: every `*.exe.xyz` host is one site to a browser, so a page on
//!   another VM could post a form with the operator's cookie.
//! - A read-only operator (`"<id> ro"`) may send `GET` and `HEAD` to every
//!   dashboard path; any other method is [`Refusal::ReadOnly`] before the
//!   `Origin` check runs.
//! - [`refused`] appends `login_refused` at most once per user and code per
//!   `alert_quiet`, so refused requests cannot grow `fleet.db` without bound.
//!   A read-only operator's refusal is no refused login and writes no row.

use std::time::Duration;

use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::{Actor, AgentName, CallerError, FleetDb, FleetKind, Result, SOURCE_VM, caller};
use crate::Seq;
use crate::procedure::journal::RunId;
use crate::procedure::vms::parse_name;

pub mod edge;
mod operators;
pub mod proxy;

pub use operators::{EntryError, OPERATORS_FILE, Operators, Role};

/// The exe.dev user id of the login (or of a VM token).
pub const USER_ID: &str = "x-exedev-userid";
/// The login's email; may be absent.
pub const USER_EMAIL: &str = "x-exedev-email";
/// The browser's origin of a request; the write check compares it.
pub const ORIGIN: &str = "origin";
/// `same-origin`, `same-site`, `cross-site` or `none`, from the browser.
pub const SEC_FETCH_SITE: &str = "sec-fetch-site";

/// The path prefix of the dashboard's built-in files (`/static/daffy.css`):
/// a person reads them with no login.
pub const STATIC: &str = "/static/";

/// The theme link's path: it sets the `theme` cookie, and a person may use
/// it with no login.
pub const THEME: &str = "/theme";

/// The longest `path` a `login_refused` row keeps, in bytes.
pub const PATH_MAX: usize = 256;

/// A person with an exe.dev login.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct User {
    /// `X-Exedev-Userid`.
    pub id: String,
    /// `X-Exedev-Email`; `""` if not sent.
    pub email: String,
    /// `true` when the operator is listed as `"<id> ro"`: they may read every
    /// dashboard path and make no change (`fleetd/auth.md`, "Writes").
    #[serde(default)]
    pub read_only: bool,
}

impl User {
    /// The actor of a change from the dashboard: `dashboard:<email>`, or
    /// `dashboard:<id>` if the email is empty.
    #[must_use]
    pub fn actor(&self) -> Actor {
        let who = if self.email.is_empty() { &self.id } else { &self.email };
        Actor::Dashboard(who.clone())
    }
}

/// Who sent a request on port 8000.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Caller {
    /// `X-Exedev-Source-Vm` is the VM of `pass` of procedure run `run`: a
    /// name of [`vm_name`](crate::procedure::vms::vm_name)'s form for this fleet VM (`fleetd/procedures.md`,
    /// "Runner API"). Whether the pass is live is fleetd's check.
    Run { run: RunId, pass: u32 },
    /// `X-Exedev-Source-Vm` is set: a peer request from an agent VM. `Err`
    /// when the value names no agent (no single value, or not
    /// `[a-z0-9-]+`).
    Agent(std::result::Result<AgentName, CallerError>),
    /// A login among the operators.
    Operator(User),
    /// A login not in the list.
    Stranger(User),
    /// No login.
    Anonymous,
}

/// The headers [`caller`], [`allow`] and [`proxy`] read, each with all its
/// values.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Headers<'a> {
    pub source_vm: Vec<&'a [u8]>,
    pub user_id: Vec<&'a [u8]>,
    pub email: Vec<&'a [u8]>,
    pub origin: Vec<&'a [u8]>,
    pub sec_fetch_site: Vec<&'a [u8]>,
    /// For the edge secret ([`edge`]): only on a request with a source VM.
    pub authorization: Vec<&'a [u8]>,
    /// For proxy operator auth ([`proxy`]): `X-Daffy-Proxy-Secret`.
    pub proxy_secret: Vec<&'a [u8]>,
    /// For proxy operator auth ([`proxy`]): `X-Daffy-Operator-Id`.
    pub operator_id: Vec<&'a [u8]>,
    /// For proxy operator auth ([`proxy`]): `X-Daffy-Operator-Email`.
    pub operator_email: Vec<&'a [u8]>,
}

impl<'a> Headers<'a> {
    /// The auth headers among `(name, value)` pairs; names match in any case.
    pub fn new(pairs: impl IntoIterator<Item = (&'a str, &'a [u8])>) -> Self {
        let mut h = Self::default();
        for (name, value) in pairs {
            let list = match name.to_ascii_lowercase().as_str() {
                SOURCE_VM => &mut h.source_vm,
                USER_ID => &mut h.user_id,
                USER_EMAIL => &mut h.email,
                ORIGIN => &mut h.origin,
                SEC_FETCH_SITE => &mut h.sec_fetch_site,
                edge::AUTHORIZATION => &mut h.authorization,
                proxy::HEADER_SECRET => &mut h.proxy_secret,
                proxy::HEADER_OPERATOR_ID => &mut h.operator_id,
                proxy::HEADER_OPERATOR_EMAIL => &mut h.operator_email,
                _ => continue,
            };
            list.push(value);
        }
        h
    }
}

/// The one value of a header as trimmed UTF-8; `None` for none, more than
/// one, not UTF-8, or empty.
fn one<'a>(values: &[&'a [u8]]) -> Option<&'a str> {
    let [raw] = values else { return None };
    let s = std::str::from_utf8(raw).ok()?.trim();
    (!s.is_empty()).then_some(s)
}

/// The caller of a request ("Caller" in `fleetd/auth.md`): the source VM
/// first, a run's VM before an agent's, then the user id against
/// `operators`. `fleet_vm` is `daffy.fleetVm`, the prefix of a run VM's
/// name; empty (procedures off): no request is a run's.
#[must_use]
pub fn caller_of(headers: &Headers<'_>, operators: &Operators, fleet_vm: &str) -> Caller {
    if !headers.source_vm.is_empty() {
        let vm = caller(headers.source_vm.iter().copied());
        let run = vm.as_ref().ok().filter(|_| !fleet_vm.is_empty());
        if let Some((run, pass)) = run.and_then(|n| parse_name(fleet_vm, n.as_str())) {
            return Caller::Run { run, pass };
        }
        return Caller::Agent(vm);
    }
    let Some(id) = one(&headers.user_id) else { return Caller::Anonymous };
    let user = User {
        id: id.to_owned(),
        email: one(&headers.email).unwrap_or("").to_owned(),
        read_only: operators.read_only(id),
    };
    if operators.contains(id) { Caller::Operator(user) } else { Caller::Stranger(user) }
}

/// The edge check of a request ("Edge secret" in `fleetd/auth.md`): `None`
/// when it has no `X-Exedev-Source-Vm`, which the check leaves alone; else
/// the verdict on its `Authorization` values against `secrets`. Under
/// enforce a refused one gets [`Refusal::EdgeSecret`] before any route.
#[must_use]
pub fn edge_check(headers: &Headers<'_>, secrets: &edge::EdgeSecrets) -> Option<edge::EdgeCheck> {
    (!headers.source_vm.is_empty()).then(|| secrets.check(&headers.authorization))
}

/// Why a request may not use a path.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    /// A request with `X-Exedev-Source-Vm` without the right edge secret,
    /// under enforce ([`edge`]).
    #[error("{}", edge::REFUSED)]
    EdgeSecret(edge::EdgeReason),
    /// A `/v1/…` path without an agent: `fleetd/model-proxy.md`, check 1.
    #[error(transparent)]
    NotAgent(CallerError),
    /// An agent VM asked for a dashboard path.
    #[error("an agent VM cannot use the dashboard")]
    AgentNotAllowed,
    /// A run's VM asked for a `/v1/…` path outside [`RUN_PATHS`].
    #[error("a procedure run's VM cannot use {path}")]
    RunNotAllowed { path: String },
    /// No exe.dev login.
    #[error("No exe.dev login. Open {dashboard}/ in a browser that is logged in to exe.dev.")]
    NoLogin { dashboard: String },
    /// A login that is not among the operators.
    #[error("{}", not_operator(.0))]
    NotOperator(User),
    /// A read-only operator asked for a change (`fleetd/auth.md`, "Writes").
    #[error("{}", read_only(.0))]
    ReadOnly(User),
    /// A write without the dashboard's own `Origin`.
    #[error("this request did not come from the dashboard's own page")]
    CrossSite,
}

impl Refusal {
    /// Stable machine-readable code. Never rename one.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::EdgeSecret(_) => "edge_secret",
            Self::NotAgent(e) => e.code(),
            Self::AgentNotAllowed => "agent_not_allowed",
            Self::RunNotAllowed { .. } => "run_not_allowed",
            Self::NoLogin { .. } => "no_login",
            Self::NotOperator(_) => "not_operator",
            Self::ReadOnly(_) => "read_only",
            Self::CrossSite => "cross_site",
        }
    }

    /// The HTTP status: 401 for no caller or no edge secret, 404 for a VM
    /// that is no agent, else 403.
    #[must_use]
    pub fn status(&self) -> u16 {
        match self {
            Self::NotAgent(CallerError::NotAnAgent { .. }) => 404,
            Self::EdgeSecret(_) | Self::NotAgent(CallerError::NoCaller) | Self::NoLogin { .. } => {
                401
            }
            Self::AgentNotAllowed
            | Self::RunNotAllowed { .. }
            | Self::NotOperator(_)
            | Self::ReadOnly(_)
            | Self::CrossSite => 403,
        }
    }

    /// What the caller can do about it.
    #[must_use]
    pub fn hint(&self) -> &'static str {
        match self {
            Self::EdgeSecret(_) => {
                "the fleetd peer integration must add the fleet VM's edge secret as its bearer \
                 (docs/runbooks/edge-secret.md)"
            }
            Self::NotAgent(e) => e.hint(),
            Self::AgentNotAllowed => "use the dashboard from a browser, not from an agent VM",
            Self::RunNotAllowed { .. } => {
                "a run's VM may use /v1/proc/…, /v1/replica…, /v1/messages and /v1/tools/… only"
            }
            Self::NoLogin { .. } => "log in to exe.dev in this browser",
            Self::NotOperator(_) => "ask the operator to add your exe.dev user id",
            Self::ReadOnly(_) => {
                "ask the operator to list your exe.dev user id without \" ro\" to make changes"
            }
            Self::CrossSite => "use the forms of the dashboard itself; reload the page and retry",
        }
    }

    /// `true` when the answer is the 401 or 403 page (a person's browser),
    /// `false` for an `{error, code, hint}` body.
    #[must_use]
    pub fn is_page(&self) -> bool {
        matches!(self, Self::NoLogin { .. } | Self::NotOperator(_) | Self::ReadOnly(_))
    }

    /// The user id of a refused login (`""` for none), for `login_refused`;
    /// `None` for a refusal that is not about a login, a read-only
    /// operator's among them: it writes no row.
    #[must_use]
    pub fn login(&self) -> Option<&str> {
        match self {
            Self::NoLogin { .. } => Some(""),
            Self::NotOperator(u) => Some(&u.id),
            Self::EdgeSecret(_)
            | Self::NotAgent(_)
            | Self::AgentNotAllowed
            | Self::RunNotAllowed { .. }
            | Self::ReadOnly(_)
            | Self::CrossSite => None,
        }
    }
}

fn not_operator(u: &User) -> String {
    let email = if u.email.is_empty() { String::new() } else { format!(" ({})", u.email) };
    format!(
        "exe.dev user {}{email} is not a daffy operator. To allow this user, add \"{}\" to \
         /var/lib/fleetd/{OPERATORS_FILE} on the fleet VM and restart fleetd.",
        u.id, u.id
    )
}

fn read_only(u: &User) -> String {
    let email = if u.email.is_empty() { String::new() } else { format!(" ({})", u.email) };
    format!("exe.dev user {}{email} is a read-only daffy operator and cannot make changes.", u.id)
}

/// `true` for the agent API's paths, `/v1` and `/v1/…`; every other path
/// on port 8000 is the dashboard's.
#[must_use]
pub fn is_agent_path(path: &str) -> bool {
    path == "/v1" || path.starts_with("/v1/")
}

/// The agent API paths a run's VM may use (`fleetd/procedures.md`,
/// "Runner API"): a prefix ending in `/` covers the paths under it;
/// `/v1/replica` covers `/v1/replica/…` too.
pub const RUN_PATHS: [&str; 4] = ["/v1/proc/", "/v1/replica", "/v1/messages", "/v1/tools/"];

/// Whether a run's VM may use `path`, one of the agent API's.
#[must_use]
pub fn is_run_path(path: &str) -> bool {
    RUN_PATHS.iter().any(|p| {
        path.strip_prefix(p)
            .is_some_and(|rest| p.ends_with('/') || rest.is_empty() || rest.starts_with('/'))
    })
}

/// The origin (`scheme://host[:port]`, lowercase, no default port) of a
/// URL such as `daffy.fleet.dashboardUrl`, as WHATWG URL parsing reads
/// it; `https` when it names no scheme. `None` when it is not an `http` or
/// `https` URL with a host: no request's `Origin` matches it.
#[must_use]
pub fn origin(url: &str) -> Option<String> {
    let url = url.trim();
    let url = if url.contains("://") { url.to_owned() } else { format!("https://{url}") };
    let url = reqwest::Url::parse(&url).ok()?;
    (matches!(url.scheme(), "http" | "https") && url.host().is_some())
        .then(|| url.origin().ascii_serialization())
}

/// Whether `caller` may send `method` to `path` ("Answers" and "Writes" in
/// `fleetd/auth.md`). `dashboard` is `daffy.fleet.dashboardUrl`.
///
/// # Errors
///
/// The [`Refusal`]: a person on `/v1/…`, an agent on a dashboard path, a
/// login not in the list or none (except a read of a [`STATIC`] file or of
/// [`THEME`]), a write from a read-only operator (before the `Origin`
/// check), and a write from another origin.
pub fn allow(
    caller: &Caller,
    path: &str,
    method: &str,
    headers: &Headers<'_>,
    dashboard: &str,
) -> std::result::Result<(), Refusal> {
    if is_agent_path(path) {
        return match caller {
            Caller::Run { .. } if is_run_path(path) => Ok(()),
            Caller::Run { .. } => Err(Refusal::RunNotAllowed { path: path.to_owned() }),
            Caller::Agent(Ok(_)) => Ok(()),
            Caller::Agent(Err(e)) => Err(Refusal::NotAgent(e.clone())),
            _ => Err(Refusal::NotAgent(CallerError::NoCaller)),
        };
    }
    let read = method == "GET" || method == "HEAD";
    match caller {
        Caller::Agent(_) | Caller::Run { .. } => Err(Refusal::AgentNotAllowed),
        Caller::Anonymous | Caller::Stranger(_)
            if read && (path.starts_with(STATIC) || path == THEME) =>
        {
            Ok(())
        }
        Caller::Anonymous => {
            Err(Refusal::NoLogin { dashboard: dashboard.trim().trim_end_matches('/').to_owned() })
        }
        Caller::Stranger(user) => Err(Refusal::NotOperator(user.clone())),
        Caller::Operator(_) if read => Ok(()),
        Caller::Operator(user) if user.read_only => Err(Refusal::ReadOnly(user.clone())),
        Caller::Operator(_) => {
            let same = one(&headers.origin)
                .zip(origin(dashboard))
                .is_some_and(|(o, d)| o.eq_ignore_ascii_case(&d));
            let site_ok = headers.sec_fetch_site.is_empty()
                || one(&headers.sec_fetch_site)
                    .is_some_and(|s| s.eq_ignore_ascii_case("same-origin"));
            if same && site_ok { Ok(()) } else { Err(Refusal::CrossSite) }
        }
    }
}

/// Kind `login_refused`: a person without a login, or not an operator, was
/// refused. One row per user and code per `alert_quiet` ([`refused`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginRefused {
    /// The exe.dev user id; `""` for no login.
    pub user: String,
    /// [`Refusal::code`]: `no_login` or `not_operator`.
    pub code: String,
    /// The path asked for, at most [`PATH_MAX`] bytes.
    pub path: String,
}

impl FleetKind for LoginRefused {
    const KIND: &'static str = "login_refused";
    const V: u32 = 1;
}

/// Appends `login_refused` for `refusal` of a request for `path`, unless
/// it is not about a login or a row of the same user and code is newer
/// than `quiet`. `None` when nothing was written.
///
/// # Errors
///
/// SQLite failures.
pub fn refused(
    db: &mut FleetDb,
    refusal: &Refusal,
    path: &str,
    quiet: Duration,
) -> Result<Option<Seq>> {
    let Some(user) = refusal.login() else { return Ok(None) };
    let code = refusal.code();
    let since = db.clock().now().as_millis() - i64::try_from(quiet.as_millis()).unwrap_or(i64::MAX);
    let recent: Option<i64> = db
        .db()
        .query_row(
            "SELECT 1 FROM fleet_events WHERE kind = ?1 AND ts > ?2
             AND json_extract(payload, '$.user') = ?3 AND json_extract(payload, '$.code') = ?4
             LIMIT 1",
            params![LoginRefused::KIND, since, user, code],
            |r| r.get(0),
        )
        .optional()?;
    if recent.is_some() {
        return Ok(None);
    }
    let mut end = path.len().min(PATH_MAX);
    while !path.is_char_boundary(end) {
        end -= 1;
    }
    let row =
        LoginRefused { user: user.to_owned(), code: code.to_owned(), path: path[..end].into() };
    db.append(&Actor::Fleetd, None, &row).map(Some)
}

#[cfg(test)]
mod tests;

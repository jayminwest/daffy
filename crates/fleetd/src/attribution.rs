//! `x-daffy-agent` (`core/children.md`, "Attribution"; model proxy check
//! 1): which log of the calling VM a request belongs to. fleetd takes the
//! VM's agent or a descendant of it, and refuses any other value
//! `wrong_agent`. The header records who made a call; it proves nothing:
//! the edge vouches for the VM only, and every child shares the VM (A10,
//! A11). The forms of a path are the core's [`ChildPath`].
//!
//! [`who`] is check 1 of the model proxy and the gateway for either VM: an
//! agent's ([`path`]), or a procedure run's, whose paths are
//! `run-<id>` and `run-<id>/c<n>-<k>` (`run-<id>/e<epoch>-c<n>-<k>` from
//! epoch 2; [`attribution::check`],
//! `fleetd/procedures.md`, "Model proxy and gateway").

use axum::Json;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use daffy_core::children::ChildPath;
use daffy_core::control::ErrorBody;
use daffy_core::fleet::AgentName;
use daffy_core::procedure::attribution::{self, RunCaller, RunRefused};
use daffy_core::proxy::{AGENT, Code, REFUSED, Refusal};

use crate::features::definitions;
use crate::fleet::error_body;
use crate::http::{Vm, error};
use crate::{Fleet, blocking};

/// The one `x-daffy-agent` of a request, trimmed; `None` without one.
///
/// # Errors
///
/// The text of a `wrong_agent` refusal: the header twice.
pub fn header(headers: &HeaderMap) -> Result<Option<&str>, String> {
    let mut values = headers.get_all(AGENT).iter();
    match (values.next(), values.next()) {
        (None, _) => Ok(None),
        (Some(v), None) => Ok(Some(v.to_str().map(str::trim).unwrap_or_default())),
        (Some(_), Some(_)) => Err(format!("{AGENT} is sent twice. Report this as a bug.")),
    }
}

/// The caller's path of a request from VM `vm`: `vm` without the header.
///
/// # Errors
///
/// The text of a `wrong_agent` refusal (after its code): a path of
/// another VM's agent, a value that is no path, or the header twice.
pub fn path(vm: &AgentName, headers: &HeaderMap) -> Result<ChildPath, String> {
    let Some(raw) = header(headers)? else { return Ok(ChildPath::agent(vm.clone())) };
    let first = raw.split('/').next().unwrap_or_default();
    if AgentName::parse(first).is_ok_and(|a| &a != vm) {
        return Err(format!(
            "{AGENT} is {raw}, but this VM's agent is {vm}. A child's path starts with its VM's agent. Report this as a bug."
        ));
    }
    ChildPath::parse(raw)
        .map_err(|e| format!("{AGENT} is not a path of agent {vm}: {e}. Report this as a bug."))
}

/// Whom a model or gateway request is for: check 1 passed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Who {
    /// An agent's VM: the VM's agent and the caller's path.
    Agent { vm: AgentName, path: String },
    /// A procedure run's pass: its verified path, procedure and epoch.
    Run(RunCaller),
}

impl Who {
    /// The caller's path: the rows' `agent`, the key's first part.
    #[must_use]
    pub fn path(&self) -> String {
        match self {
            Self::Agent { path, .. } => path.clone(),
            Self::Run(r) => r.path.to_string(),
        }
    }

    /// The run, for a run's request.
    #[must_use]
    pub fn run(&self) -> Option<&RunCaller> {
        match self {
            Self::Run(r) => Some(r),
            Self::Agent { .. } => None,
        }
    }
}

/// The 403 of a refusal (`fleetd/model-proxy.md`, "Refusal"): the
/// Anthropic error shape and `x-daffy-refused: 1`.
#[must_use]
pub fn refused(r: &Refusal) -> Response {
    let mut res = (StatusCode::FORBIDDEN, Json(r.body())).into_response();
    res.headers_mut().insert(REFUSED, HeaderValue::from_static("1"));
    res
}

/// The 409 `stale_pass` of a run's pass that is not its live current one.
#[must_use]
pub fn stale(text: String) -> Response {
    let hint = "the runner of an old pass stops; fleetd's sweep removes its VM";
    error(StatusCode::CONFLICT, &ErrorBody::new(RunRefused::STALE, text, Some(hint.into())))
}

/// Check 1 of the model proxy and the gateway. An agent's VM: it is in
/// `agents` (404) and `x-daffy-agent` is a path of its agent (403
/// `wrong_agent`). A run's VM: [`attribution::check`], 409 `stale_pass`
/// or 403 `run_ended` / `wrong_agent`; the script's own path passes only
/// with `script` (the gateway).
///
/// # Errors
///
/// The answer to send instead; 503 when `fleet.db` cannot be read.
pub async fn who(
    fleet: &Fleet,
    vm: &Vm,
    headers: &HeaderMap,
    script: bool,
) -> Result<Who, Box<Response>> {
    let wrong = |text| Box::new(refused(&Refusal::new(Code::WrongAgent, text)));
    let run = match vm {
        Vm::Agent(name) => {
            if let Some(refused) = definitions::unknown(fleet, name).await {
                return Err(Box::new(refused));
            }
            let path = path(name, headers).map_err(wrong)?;
            return Ok(Who::Agent { vm: name.clone(), path: path.to_string() });
        }
        Vm::Run(run) => *run,
    };
    let raw = header(headers).map_err(wrong)?.map(str::to_owned);
    let f = fleet.clone();
    let checked = blocking(move || {
        let db = f.reader().map_err(|e| error_body(&e))?;
        attribution::check(db.db(), run.run, run.pass, raw.as_deref(), script)
            .map_err(|e| error_body(&e))
    })
    .await;
    match checked {
        Ok(Ok(caller)) => Ok(Who::Run(caller)),
        Ok(Err(RunRefused::Refused(r))) => Err(Box::new(refused(&r))),
        Ok(Err(RunRefused::Stale(text))) => Err(Box::new(stale(text))),
        Err(e) => Err(Box::new(error(StatusCode::SERVICE_UNAVAILABLE, &e))),
    }
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    fn of(values: &[&[u8]]) -> Result<String, String> {
        let mut h = HeaderMap::new();
        for v in values {
            h.append(AGENT, HeaderValue::from_bytes(v).unwrap());
        }
        path(&AgentName::parse("pm").unwrap(), &h).map(|p| p.to_string())
    }

    #[test]
    fn the_vm_agent_and_its_descendants_pass() {
        assert_eq!(of(&[]).unwrap(), "pm");
        for p in ["pm", "pm/lead", "pm/sub-12", "pm/lead/sub-3"] {
            assert_eq!(of(&[p.as_bytes()]).unwrap(), p);
        }
    }

    #[test]
    fn another_vms_agent_and_what_is_no_path_are_wrong() {
        let other = of(&[b"qa/sub-12"]).unwrap_err();
        assert_eq!(
            other,
            "x-daffy-agent is qa/sub-12, but this VM's agent is pm. A child's path starts with its VM's agent. Report this as a bug."
        );
        for bad in [
            &b""[..],
            b"pm/",
            b"pm//x",
            b"PM",
            b"pm/Lead",
            b"pm/a/b",
            b"pm/sub-1/x",
            b"pm/sub-1/sub-2",
            b"pm/a/sub-1/sub-2",
            b"pm/a/sub-x",
            b"pm/sub-0",
            b"pm/sub-012",
            b"/pm",
            b"pm\xff",
        ] {
            let e = of(&[bad]).unwrap_err();
            assert!(e.contains("not a path of agent pm"), "{bad:?}: {e}");
        }
        assert!(of(&[b"pm", b"pm"]).unwrap_err().contains("twice"));
    }
}

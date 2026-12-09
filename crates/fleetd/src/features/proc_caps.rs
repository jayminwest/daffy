//! The operator's caps of each procedure (`fleetd/procedures.md`, "Data",
//! "Budgets"): the `procedure_caps` table and the socket op behind
//! `daffy proc cap`. The rows and the checks are
//! `daffy_core::fleet::procedures::caps`; the model proxy reads them.
//!
//! Its own feature, after `procedures` (`procedure_caps.procedure`
//! refers to `procedures(name)`). Only the socket's peer, the operator,
//! sets caps (invariant 8).

use daffy_core::control::ErrorBody;
use daffy_core::fleet::Actor;
use daffy_core::fleet::procedures::{self as procs, CapChange, ProcedureError, caps};
use daffy_core::units::Usd;
use serde::Deserialize;
use serde_json::Value;

use crate::fleet::error_body;
use crate::{Feature, Fleet, Parts, blocking, no_recover};

pub const FEATURE: Feature = Feature { schema: caps::SCHEMA, recover: no_recover, mount };

fn mount(fleet: &Fleet) -> Parts {
    let fleet = fleet.clone();
    Parts::new().op("proc_cap", move |v| {
        let fleet = fleet.clone();
        async move { blocking(move || cap(&fleet, v)).await }
    })
}

/// `proc_cap`: `daily` is USD (`"5"`, `"12.50"`) or `"off"`, `models`
/// ids or `["any"]`; a field left out stays as it is.
#[derive(Deserialize)]
struct CapArgs {
    name: String,
    #[serde(default)]
    daily: Option<String>,
    #[serde(default)]
    models: Option<Vec<String>>,
}

fn invalid(message: String, hint: &str) -> ErrorBody {
    ErrorBody::new("invalid", message, Some(hint.into()))
}

fn body(e: &ProcedureError) -> ErrorBody {
    ErrorBody::new(e.code(), e.to_string(), e.hint())
}

/// The change of `daily` and `models` as `proc_cap` takes them; the
/// dashboard's caps form sets them through it too.
pub(crate) fn change(
    daily: Option<&str>,
    models: Option<&[String]>,
) -> Result<CapChange, ErrorBody> {
    let daily = match daily {
        None => None,
        Some("off") => Some(None),
        Some(s) => Some(Some(Usd::parse(s).map_err(|e| {
            invalid(format!("daily: {e}"), "give dollars, for example 5 or 12.50, or off")
        })?)),
    };
    let models = match models {
        None => None,
        Some([any]) if any == "any" => Some(None),
        Some(list) => {
            let ids: Vec<String> =
                list.iter().map(|m| m.trim().to_owned()).filter(|m| !m.is_empty()).collect();
            if ids.is_empty() || ids.iter().any(|m| m == "any") {
                let hint = "give model ids separated by commas, or any";
                return Err(invalid("models names no model".into(), hint));
            }
            Some(Some(ids))
        }
    };
    Ok(CapChange { daily_cost: daily, models })
}

/// Op `proc_cap`: sets the caps, or with no field reads them;
/// `{procedure, daily_cost, models}`.
fn cap(fleet: &Fleet, v: Value) -> Result<Value, ErrorBody> {
    let a: CapArgs = serde_json::from_value(v)
        .map_err(|e| invalid(format!("bad request: {e}"), "see 'daffy proc cap --help'"))?;
    let change = change(a.daily.as_deref(), a.models.as_deref())?;
    let caps = if change == CapChange::default() {
        let db = fleet.reader().map_err(|e| error_body(&e))?;
        procs::caps(db.db(), &a.name)
    } else {
        let done = fleet.write(|db| Ok(procs::set_caps(db, &a.name, &change, &Actor::Operator)));
        done.map_err(|e| error_body(&e))?
    };
    let caps = caps.map_err(|e| body(&e))?;
    Ok(serde_json::to_value(caps.row(&a.name)).unwrap_or_default())
}

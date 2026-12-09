//! The reads of an agent's primitive pages (`fleetd/dashboard.md`,
//! "Primitive pages"), for the page modules: the subject's replica and its
//! effective definition ([`open`]), the five views ([`all`]) that the
//! Overview's cells come from, and each page's "Definition fields"
//! ([`fields`], a `ui` key-value list). The reads are `daffy_core::fleet::dashboard`'s; this
//! module only opens their handles and renders their errors.

use daffy_core::Timestamp;
use daffy_core::control::ErrorBody;
use daffy_core::fleet::dashboard::{
    self as core, ContextView, Effective, HarnessView, ModelView, Overview, Primitive, Subject,
    ToolsView, TriggerView, ViewError, Views,
};
use daffy_core::fleet::definitions;
use daffy_core::fleet::supervision::Status;
use daffy_core::fleet::{AgentName, FleetDb};
use daffy_core::log::Store;

use super::ui::block::{folded, h2};
use super::ui::kv::{Item, KeyValues};
use super::ui::{Html, Kind};
use crate::Fleet;

/// A subject's replica, open for reads, and its effective definition.
pub(super) struct Opened {
    pub subject: Subject,
    pub store: Store,
    pub effective: Effective,
}

/// The five views of one subject, at one replica seq.
pub(super) struct All {
    pub context: ContextView,
    pub model: ModelView,
    pub trigger: TriggerView,
    pub tools: ToolsView,
    pub harness: HarnessView,
}

impl All {
    /// The Overview's cells, from these views (invariant 13).
    pub fn overview(&self) -> Overview {
        core::overview(Views {
            context: &self.context,
            model: &self.model,
            trigger: &self.trigger,
            tools: &self.tools,
            harness: &self.harness,
        })
    }
}

/// A view's failure as an error box's body.
pub(super) fn view_body(e: &ViewError) -> ErrorBody {
    ErrorBody::new(e.code(), e.to_string(), None)
}

/// The pages of the agent `name`.
pub(super) fn subject(name: &AgentName) -> Subject {
    Subject { agent: name.clone(), child: None }
}

/// `subject`'s replica and effective definition. `None` before both are
/// there: no replica yet, or no definition loaded in it.
pub(super) fn open(fleet: &Fleet, subject: Subject) -> Result<Option<Opened>, ErrorBody> {
    let log = |e: daffy_core::log::LogError| view_body(&e.into());
    let Some(effective) = core::effective(&subject, fleet.data()).map_err(log)? else {
        return Ok(None);
    };
    let path = subject.replica(fleet.data());
    if !path.exists() {
        return Ok(None);
    }
    let store = Store::open(&path, fleet.clock().clone()).map_err(log)?;
    Ok(Some(Opened { subject, store, effective }))
}

/// The five views of `o`, from its replica and `db`; `status` is the one
/// fleetd gives the subject.
pub(super) fn all(
    db: &FleetDb,
    o: &Opened,
    status: Option<Status>,
    now: Timestamp,
) -> Result<All, ErrorBody> {
    let (store, db, s, def) = (&o.store, db.db(), &o.subject, &o.effective.def);
    let read = || -> Result<All, ViewError> {
        Ok(All {
            context: core::context_view(store, def)?,
            model: core::model_view(store, db, s, def, now)?,
            trigger: core::trigger_view(store, db, s, def)?,
            tools: core::tools_view(store, db, s, def, now)?,
            harness: core::harness_view(store, db, s, &o.effective, status, now)?,
        })
    };
    read().map_err(|e| view_body(&e))
}

/// The "Definition fields" of `primitive` (a key-value list, id
/// `fields`): each of its fields with the running value, its owner spec
/// and `default` as notes, and the latest saved value amber under it when
/// it differs. A long value is clamped. With no definition loaded, a line
/// that says so.
pub(super) fn fields(
    db: &FleetDb,
    o: Option<&Opened>,
    primitive: Primitive,
) -> Result<Html, ErrorBody> {
    let head = h2("Definition fields");
    let list = KeyValues::new(Some("fields")).empty("No definition loaded yet.");
    let Some(o) = o else {
        return Ok(head.then(&list.render()));
    };
    // A subsession has no versions of its own: its definition is the
    // parent's at the spawn step.
    // A subagent without saved versions of its own shows its running one.
    let latest = if o.effective.base.is_some() {
        None
    } else {
        match definitions::latest(db.db(), o.subject.path()) {
            Ok(v) => Some(v),
            Err(e) if o.subject.child.is_some() && e.code() == "not_found" => None,
            Err(e) => return Err(ErrorBody::new(e.code(), e.to_string(), e.hint())),
        }
    };
    let latest = latest.as_ref().map(|v| (v.meta.version, v.text.as_str()));
    let rows = core::fields(&o.effective.text, latest, primitive);
    let changed = rows.iter().any(|r| r.latest.is_some());
    let shown = match rows.len() {
        1 => "show the 1 field".to_owned(),
        n => format!("show the {n} fields"),
    };
    let items = rows.iter().map(|r| {
        let mut item = Item::new(&r.field, Kind::Code, r.value.as_deref()).note(r.owner);
        if r.default && r.value.is_some() {
            item = item.note("default");
        }
        if let Some((n, v)) = &r.latest {
            item = item.changed(format!("v{n}: {}", v.as_deref().unwrap_or("-")));
        }
        item
    });
    let list = list.items(items).render();
    // Closed: a reference most readers skip, so it is one line until asked
    // for; open when a saved value is not loaded yet.
    Ok(head.then(&folded(&shown, changed, &list)))
}

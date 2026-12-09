//! A child's Harness page (`fleetd/dashboard.md`, "Child pages"; artboard
//! `ChildHarness`), read only. A subsession has no definition of its
//! own: its page shows the fields the spawn narrowed against the parent's
//! version, the effective definition as TOML and what Permit refuses in
//! it. A subagent's shows its running definition. Both show the runtime,
//! the loop, the hooks and the plug-ins with no form, and the line to the
//! agent's Harness, which edits the agent's definition. One column, the
//! runtime first, as the agent's.

use daffy_core::children::{ChildPath, Kind, permit_child, permit_send};
use daffy_core::control::ErrorBody;
use daffy_core::fleet::FleetDb;
use daffy_core::fleet::dashboard::{self as core, Base, Effective, Primitive, Subject};
use daffy_core::fleet::supervision::children::Child;

use super::super::heads::Tab;
use super::super::pages::{AgentPage, Pairs};
use super::super::ui::block::{Show, h2, section};
use super::super::ui::inline::{self, Tone};
use super::super::ui::kv::{Item, KeyValues};
use super::super::ui::notice::Line;
use super::super::ui::table::{Row, Table};
use super::super::ui::{self, Html, Kind as Content};
use super::super::{charts, harness, primitives, who};
use super::row;
use crate::Fleet;

/// `/agents/<a>/children/<c>/harness`.
pub(in super::super) const HARNESS: AgentPage = AgentPage {
    tab: Tab::Harness,
    main,
    parts: &[
        "harness-note",
        "narrowed",
        "permit",
        "effective",
        "harness-runtime",
        "harness-loop",
        "harness-hooks",
        "harness-plugins",
        "fields",
    ],
    controls: false,
    follow: None,
};

/// The note at the top (`harness-note`): what the definition is, and the
/// line to the agent's Harness.
fn note(s: &Subject, e: &Effective) -> String {
    let a = s.agent.as_str();
    let what = format!("{a}'s Harness edits {a}'s definition.");
    let mut line = Line::new();
    if let (Some(base), Some(step)) = (&e.base, s.child.as_ref().and_then(ChildPath::step_id)) {
        let parent = Subject::of(base.parent.clone());
        line = line
            .text("A subsession has no definition of its own. It runs on ")
            .bold(&label(base))
            .text(&format!(", {}'s running version at spawn step ", base.parent))
            .markup(&who::event(&parent, step))
            .text(", narrowed by the spawn's input. ");
    }
    let line = line.markup(&who::read_only(s, Tab::Harness, &what));
    ui::notice::note(Some("harness-note"), &line).into_string()
}

/// `pm v14`, or `pm` with no version.
fn label(base: &Base) -> String {
    match base.version {
        Some(v) => format!("{} v{v}", base.parent),
        None => base.parent.to_string(),
    }
}

/// "Narrowed by the spawn" (`narrowed`): Field | <parent> v<N> | this
/// subsession.
fn narrowed(e: &Effective) -> Html {
    let Some(base) = &e.base else { return Html::default() };
    let block =
        |body: &Html| h2("Narrowed by the spawn").then(&section(Some("narrowed"), Show::All, body));
    if e.narrowed.is_empty() {
        return block(&ui::empty(None, "The spawn narrowed no field."));
    }
    let rows = e
        .narrowed
        .iter()
        .map(|n| Row::new().cell(n.field).cell(n.base.as_deref()).cell(n.value.as_deref()));
    let table = Table::new(None)
        .col("Field", Content::Ident)
        .wide_col(&label(base), Content::Code)
        .col("this subsession", Content::Code)
        .rows(rows);
    block(&table.render())
}

/// The tools Permit checks in a child, in groups that share a refusal.
const GROUPS: [&[&str]; 5] = [
    &["spawn_subagent"],
    &["spawn_subsession", "end_child", "list_children"],
    &["set_timer", "cancel_timer"],
    &["send"],
    &["codemode"],
];

/// "Permit in a subsession" or "in a subagent" (`permit`): each group
/// of tools and what `daffy_core::children`'s permit does with it here.
fn permit(kind: Kind) -> Html {
    let rows = GROUPS.iter().map(|tools| {
        let here = match (permit_child(kind, tools[0]), tools[0]) {
            (Err(why), _) => inline::tone(&format!("refused: {why}"), Tone::Red),
            (Ok(()), "send") => match permit_send(kind, "") {
                Err(why) => inline::tone(&why, Tone::Amber),
                Ok(()) => Html::text("allowed"),
            },
            (Ok(()), "codemode") if kind == Kind::Subsession => {
                inline::tone("gateway reads only (A19)", Tone::Amber)
            }
            (Ok(()), _) => Html::text("allowed"),
        };
        Row::new().cell(tools.join(", ")).cell(here)
    });
    let table = Table::new(Some("permit"))
        .stack()
        .col("Tool", Content::Code)
        .col("Here", Content::Prose)
        .rows(rows);
    h2(&format!("Permit in a {kind}")).then(&table.render())
}

/// The definition as TOML (`effective`), read only.
fn effective(kind: Kind, e: &Effective) -> Html {
    let title =
        if kind == Kind::Subsession { "Effective definition" } else { "Running definition" };
    h2(&format!("{title} (read only)")).then(&section(
        Some("effective"),
        Show::All,
        &ui::text::code(&e.text),
    ))
}

/// "Runtime" (`harness-runtime`): the child's status, its steps, the
/// definition it runs and its replication.
fn runtime(c: &Child, h: &core::HarnessView, e: &Effective) -> Html {
    let replication = h
        .replication
        .map_or_else(|| "-".to_owned(), |(replicated, agent)| format!("{replicated} of {agent}"));
    let def = match (&e.base, e.version()) {
        (Some(base), _) => format!("{} (its parent's)", label(base)),
        (None, Some(v)) => format!("v{v}"),
        (None, None) => "-".into(),
    };
    let list = KeyValues::new(Some("harness-runtime")).items([
        Item::new("Status", Content::Prose, format!("{}, {} steps", c.status, c.steps)),
        Item::new("Replication", Content::Ident, replication),
        Item::new("Definition", Content::Ident, def),
    ]);
    h2("Runtime").then(&list.render())
}

fn main(
    fleet: &Fleet,
    db: &FleetDb,
    s: &Subject,
    query: &Pairs,
) -> Result<Option<String>, ErrorBody> {
    let Some((_, c, under)) = row(fleet, db, s)? else { return Ok(None) };
    let mut main = who::child_head(fleet, &c, &under, Tab::Harness)?;
    let opened = primitives::open(fleet, s.clone())?;
    let fields = primitives::fields(db, opened.as_ref(), Primitive::Harness)?;
    let Some(o) = opened else {
        main.push_str(who::read_only(s, Tab::Harness, "").as_str());
        main.push_str(ui::empty(Some("harness-runtime"), "No definition loaded yet.").as_str());
        main.push_str(fields.as_str());
        return Ok(Some(main));
    };
    let now = fleet.clock().now();
    let h = core::harness_view(&o.store, db.db(), &o.subject, &o.effective, None, now)
        .map_err(|e| primitives::view_body(&e))?;
    let kind = s.kind();
    main.push_str(&note(s, &o.effective));
    let (replica, range) = (o.store.db(), (Tab::Harness, charts::range_of(query)));
    main.push_str(&charts::primitive(fleet, db, s, replica, range, |ranged| {
        charts::harness::rows(replica, &who::base(s), ranged)
    })?);
    // One column, Runtime first: a short block beside the long ones
    // would leave a void as tall as the difference, as on the agent's.
    let body = runtime(&c, &h, &o.effective)
        .then(&narrowed(&o.effective))
        .then(&permit(kind))
        .then(&effective(kind, &o.effective))
        .then(&harness::body(s, &h, &o.effective.def, now))
        .then(&fields);
    main.push_str(body.as_str());
    Ok(Some(main))
}

//! `/procedures/<name>`: the procedure's versioned editor, as the
//! definition editor (`fleetd/dashboard.md`, "Definition editor"), and
//! its state, triggers, meta and actions.
//!
//! - `POST /procedures/<name>/validate {text, comment, base}`: the save's
//!   checks, no row; the page with the draft and what a save would add.
//! - `POST /procedures/<name>/save {text, comment, base}`: the next
//!   version, only while `base` is the latest; else 409 with the draft
//!   kept and the diff from `base` to the latest. 303 to the page.
//! - `POST /procedures/<name>/revert {version}`: that version's text as
//!   the next version.
//! - `POST /procedures/<name>/enable`, `/disable`, `/delete`: as
//!   `daffy proc enable|disable|rm`. Delete goes to `/procedures`.
//! - `POST /procedures/<name>/caps`: the caps (`super::caps`).
//!
//! Each saves by the operator's actor (`dashboard:<email>`); a refusal is
//! 409 with its box above the editor. The live updates replace the
//! summary, the actions, the versions and the triggers, never the draft.

use axum::Router;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::post;
use daffy_core::control::ErrorBody;
use daffy_core::fleet::definitions::line_diff;
use daffy_core::fleet::procedures::{self as procs, Listed, ProcedureError, Saved};
use daffy_core::fleet::{Actor, FleetDb};
use daffy_core::timefmt::{self, Zone};

use super::{Tab, body, head, href};
use crate::Fleet;
use crate::features::dashboard::lists::when_html;
use crate::features::dashboard::post::{Post, see_other};
use crate::features::dashboard::ui;
use crate::features::dashboard::ui::Html;
use crate::features::dashboard::ui::block::{Show, h2, section};
use crate::features::dashboard::ui::control::{Button, Input, labelled};
use crate::features::dashboard::ui::fields::{self, Form as FormLook, Validated};
use crate::features::dashboard::ui::log::{self, Mark};
use crate::features::dashboard::ui::notice::{Line, Look, para};
use crate::features::dashboard::{Dash, not_found};
use crate::fleet::error_body;

pub(super) fn routes() -> Router<Dash> {
    Router::new()
        .route("/procedures/{name}/validate", post(validate))
        .route("/procedures/{name}/save", post(save))
        .route("/procedures/{name}/revert", post(revert))
        .route("/procedures/{name}/enable", post(enable))
        .route("/procedures/{name}/disable", post(disable))
        .route("/procedures/{name}/delete", post(delete))
}

/// The editor's text, as sent.
pub(super) struct Draft {
    pub text: String,
    pub comment: String,
    /// The version it was made from; `None`: the latest.
    pub base: Option<u64>,
}

/// What the page says above or under the editor.
#[derive(Default)]
pub(super) enum Note {
    #[default]
    None,
    /// Validate passed: the version a save adds, `None` when the text is
    /// the latest's.
    Valid(Option<u64>),
    Refused(ErrorBody),
}

/// The page's state beyond the reads: a draft, a note, a diff's base.
#[derive(Default)]
pub(super) struct Form {
    pub draft: Option<Draft>,
    pub note: Note,
    /// Show the diff from this version to the latest.
    pub from: Option<u64>,
    /// The page of versions: those before this one; `None`: the newest.
    pub before: Option<u64>,
}

/// The page's `<main>`; `None` for no such procedure, or a deleted one.
pub(super) fn main(
    fleet: &Fleet,
    db: &FleetDb,
    name: &str,
    f: &Form,
) -> Result<Option<String>, ErrorBody> {
    let now = fleet.clock().now();
    let listed = procs::procedures(db.db(), now).map_err(|e| body(&e))?;
    let Some(p) = listed.into_iter().find(|p| p.name == name) else { return Ok(None) };
    let latest = procs::latest(db.db(), name).map_err(|e| body(&e))?;
    let versions = procs::list(db.db(), name).map_err(|e| body(&e))?;
    let base = f.draft.as_ref().and_then(|d| d.base).unwrap_or(p.version.version);
    let text = f.draft.as_ref().map_or(latest.text.as_str(), |d| d.text.as_str());
    let comment = f.draft.as_ref().map_or("", |d| d.comment.as_str());
    let path = href(name);
    let mut main = head(name, &p.description, Tab::Editor, None);
    if let Note::Refused(e) = &f.note {
        main.push_str(&crate::features::dashboard::definition::refusal(e));
    }
    main.push_str(&summary(&p, now));
    let mut left = actions(&p);
    let form = fields::draft(&fields::Draft {
        editor: "text",
        hint: Line::new().text("Checked on Validate and on Save."),
        text,
        comment,
        base,
        next: p.version.version + 1,
        save: &format!("{path}/save"),
        validate: &format!("{path}/validate"),
        valid: if let Note::Valid(v) = &f.note { (*v).into() } else { Validated::Not },
    });
    let heading = if ui::limits::writes() {
        format!("{name}.js (draft of v{base})")
    } else {
        format!("{name}.js (v{base})")
    };
    left.push(&h2(&heading));
    left.push(&form);
    left.push(&Html::text("\n"));
    if let Some(from) = f.from.and_then(|v| procs::get(db.db(), name, v).ok()) {
        left.push(&diff(&from, &latest));
    }
    let rows = ui::page_rows(fleet.settings()) as usize;
    left.push(&super::versions::section(&path, &versions, (f.before, rows)));
    let right: Html = [
        triggers(&latest.meta, &p, now),
        super::tokens::section(db, name, now),
        super::caps::section(name, procs::caps(db.db(), name).ok()),
        meta(&latest.meta),
    ]
    .into_iter()
    .collect();
    main.push_str(ui::two_pane(&left, &right).as_str());
    Ok(Some(main))
}

/// The status line under the notices (`proc-summary`): the latest
/// version, whether the procedure is enabled, its next fire and last run.
fn summary(p: &Listed, now: daffy_core::Timestamp) -> String {
    let state = if p.enabled {
        ui::Html::text("enabled")
    } else {
        ui::inline::tone("disabled", ui::inline::Tone::Amber)
    };
    let mut line = Line::new()
        .text("The latest is ")
        .bold(&p.label)
        .text(&format!(
            ", saved {} by {}; the procedure is ",
            timefmt::absolute(p.version.saved_at, &Zone::utc()),
            p.version.saved_by,
        ))
        .markup(&state)
        .text(".");
    if let Some(t) = p.next_fire {
        line = line.text(" Next fire ").markup(&when_html(t, now)).text(".");
    }
    line = match &p.last_run {
        None => line.text(" No run yet."),
        Some(r) => line
            .text(" Last run ")
            .link(&format!("/runs/{}", r.run), &format!("#{}", r.run))
            .text(" ")
            .markup(&super::status_cell(&r.status))
            .text("."),
    };
    ui::notice::status(Some("proc-summary"), &line.text(" A run runs the latest version."))
        .into_string()
}

/// Enable or Disable, Delete and Run.
fn actions(p: &Listed) -> Html {
    // Run, Enable or Disable, and Delete: none for a read-only operator
    // (`fleetd/auth.md`, "Writes").
    if !ui::limits::writes() {
        return Html::default();
    }
    let path = href(&p.name);
    let (to, label) = if p.enabled { ("disable", "Disable") } else { ("enable", "Enable") };
    let args = labelled("Args (JSON)", Input::text("args").size(28).placeholder("{}"))
        .then(&Html::text(" "))
        .then(&Button::new("Run").strong().submit().html());
    let toggle = Button::new(label).submit().html();
    let delete = Button::new("Delete").danger().submit().title("Its versions and runs stay").html();
    let form =
        |to: &str, body: &Html| fields::post(None, FormLook::Action, &format!("{path}/{to}"), body);
    // Delete on a line of its own, apart from the actions that undo.
    let safe = fields::bar(None, &form("run", &args).then(&form(to, &toggle)));
    let danger = fields::bar(None, &form("delete", &delete));
    section(Some("proc-actions"), Show::All, &safe.then(&danger))
}

fn diff(from: &procs::Version, latest: &procs::Version) -> Html {
    let fields = procs::meta_fields(&from.meta, &latest.meta);
    let meta = Line::new().text("Meta fields: ");
    let meta =
        if fields.is_empty() { meta.markup(&ui::absent()) } else { meta.text(&fields.join(", ")) };
    let text = line_diff(&from.text, &latest.text);
    let lines = text.lines().map(|line| {
        let mark = match line.as_bytes().first() {
            Some(b'+') => Mark::Add,
            Some(b'-') => Mark::Del,
            _ => Mark::Gray,
        };
        (mark, line)
    });
    h2(&format!("Changes v{} \u{2192} v{}", from.head.version, latest.head.version))
        .then(&para(None, Look::Hint, &meta))
        .then(&log::plain("proc-diff", "Diff", false, lines))
}

/// The triggers (each schedule entry with its next fire) and the latest
/// version's meta with its defaults.
fn triggers(meta: &daffy_core::procedure::Meta, p: &Listed, now: daffy_core::Timestamp) -> Html {
    let mut items = vec![Line::new().text("manual (Run, ").code("daffy proc run").text(")")];
    for s in &meta.trigger.schedule {
        let next = if p.enabled {
            procs::next_fire(&single(meta, s), true, now)
                .map_or_else(ui::absent, |t| when_html(t, now))
        } else {
            ui::absent().then(&Html::text(" (disabled)"))
        };
        let item = Line::new().text("schedule ").code(&s.cron).text(&format!(" {}: next ", s.tz));
        items.push(item.markup(&next));
    }
    items.extend(p.triggers.iter().filter(|t| *t != "schedule").map(|t| Line::new().text(t)));
    let body = Html::from(Line::new().items(None, items));
    h2("Triggers").then(&section(Some("proc-triggers"), Show::All, &body))
}

/// The latest version's meta with its defaults (`proc-meta`), closed: the
/// triggers, tokens and caps above it say what it sets, and the source
/// says it again.
fn meta(meta: &daffy_core::procedure::Meta) -> Html {
    let v = serde_json::to_value(meta).unwrap_or_default();
    let bytes = serde_json::to_string(&v).map_or(0, |s| s.len());
    let summary = Html::text(&format!("export const meta ({})", ui::size(bytes)));
    let body = ui::inline::opens(&summary, &ui::json::view(&v));
    h2("Meta").then(&section(Some("proc-meta"), Show::All, &body))
}

/// `meta` with only the schedule entry `s`: its own next fire.
fn single(
    meta: &daffy_core::procedure::Meta,
    s: &daffy_core::procedure::Schedule,
) -> daffy_core::procedure::Meta {
    let mut one = meta.clone();
    one.trigger.schedule = vec![s.clone()];
    one
}

/// The draft of a post: CRLF as LF, as a browser sends a text area.
fn draft(p: &Post) -> Draft {
    Draft {
        text: p.raw("text").replace("\r\n", "\n"),
        comment: p.field("comment"),
        base: Some(p.number("base")),
    }
}

/// The page with `form` at `status`; the 404 page for no procedure.
async fn page(d: &Dash, p: &Post, name: &str, status: StatusCode, form: Form) -> Response {
    let (fleet, n) = (d.fleet.clone(), name.to_owned());
    let main = crate::features::dashboard::blocking(move || {
        let db = fleet.reader().map_err(|e| error_body(&e))?;
        main(&fleet, &db, &n, &form)
    })
    .await;
    let path = href(name);
    match main {
        Ok(Some(main)) => {
            d.page(&p.user, &p.headers, &path, status, &format!("{name}: procedure"), &main).await
        }
        Ok(None) => not_found(&d.fleet, &p.user, &p.headers, &p.uri).await,
        Err(e) => d.failed(&p.user, &p.headers, &path, &e).await,
    }
}

/// `f` on the writer, off the async threads.
pub(super) async fn write<T: Send + 'static>(
    d: &Dash,
    f: impl FnOnce(&mut FleetDb) -> Result<T, ProcedureError> + Send + 'static,
) -> Result<T, ErrorBody> {
    let fleet = d.fleet.clone();
    crate::features::dashboard::blocking(move || {
        let done = fleet.write(|db| Ok(f(db))).map_err(|e| error_body(&e))?;
        done.map_err(|e| body(&e))
    })
    .await
}

/// A write's answer: 303 to `to`, the 404 page, or 409 with `form` and
/// the refusal.
pub(super) async fn answer<T>(
    d: &Dash,
    p: &Post,
    name: &str,
    done: Result<T, ErrorBody>,
    to: &str,
    mut form: Form,
) -> Response {
    match done {
        Ok(_) => see_other(to),
        Err(e) if e.code == "not_found" => not_found(&d.fleet, &p.user, &p.headers, &p.uri).await,
        Err(e) => {
            form.note = Note::Refused(e);
            page(d, p, name, StatusCode::CONFLICT, form).await
        }
    }
}

async fn validate(State(d): State<Dash>, Path(name): Path<String>, p: Post) -> Response {
    let draft = draft(&p);
    let (fleet, n, text) = (d.fleet.clone(), name.clone(), draft.text.clone());
    let checked = crate::features::dashboard::blocking(move || {
        let db = fleet.reader().map_err(|e| error_body(&e))?;
        let rules = fleet.settings().proc.rules();
        procs::check(db.db(), &n, &text, &rules).map_err(|e| body(&e))?;
        let latest = procs::latest(db.db(), &n).map_err(|e| body(&e))?;
        Ok((latest.text != text).then_some(latest.head.version + 1))
    })
    .await;
    let note = match checked {
        Ok(n) => Note::Valid(n),
        Err(e) if e.code == "not_found" => {
            return not_found(&d.fleet, &p.user, &p.headers, &p.uri).await;
        }
        Err(e) => Note::Refused(e),
    };
    page(&d, &p, &name, StatusCode::OK, Form { draft: Some(draft), note, ..Form::default() }).await
}

async fn save(State(d): State<Dash>, Path(name): Path<String>, p: Post) -> Response {
    let mut draft = draft(&p);
    let base = draft.base.unwrap_or(0);
    let (n, text, comment, by) =
        (name.clone(), draft.text.clone(), draft.comment.clone(), p.user.actor());
    let rules = d.fleet.settings().proc.rules();
    let saved =
        write(&d, move |db| Ok(procs::save_on(db, &n, base, &text, &by, &comment, &rules))).await;
    // A stale base: the draft is now on the latest, with the diff from its base.
    let (done, from) = match saved {
        Ok(Err(stale @ ProcedureError::Stale { base, .. })) => {
            draft.base = None;
            (Err(body(&stale)), Some(base))
        }
        Ok(r) => (r.map(|_: Saved| ()).map_err(|e| body(&e)), None),
        Err(e) => (Err(e), None),
    };
    let to = href(&name);
    let form = Form { draft: Some(draft), from, ..Form::default() };
    answer(&d, &p, &name, done, &to, form).await
}

async fn revert(State(d): State<Dash>, Path(name): Path<String>, p: Post) -> Response {
    let (n, version, by) = (name.clone(), p.number("version"), p.user.actor());
    let rules = d.fleet.settings().proc.rules();
    let saved = write(&d, move |db| procs::revert(db, &n, version, &by, "", &rules)).await;
    answer(&d, &p, &name, saved, &href(&name), Form::default()).await
}

async fn set(d: &Dash, name: &str, p: &Post, on: bool) -> Response {
    let (n, by): (String, Actor) = (name.to_owned(), p.user.actor());
    let done = write(d, move |db| procs::set_enabled(db, &n, on, &by)).await;
    answer(d, p, name, done, &p.back(href(name)), Form::default()).await
}

async fn enable(State(d): State<Dash>, Path(name): Path<String>, p: Post) -> Response {
    set(&d, &name, &p, true).await
}

async fn disable(State(d): State<Dash>, Path(name): Path<String>, p: Post) -> Response {
    set(&d, &name, &p, false).await
}

async fn delete(State(d): State<Dash>, Path(name): Path<String>, p: Post) -> Response {
    let (n, by) = (name.clone(), p.user.actor());
    let done = write(&d, move |db| procs::remove(db, &n, &by)).await;
    answer(&d, &p, &name, done, "/procedures", Form::default()).await
}

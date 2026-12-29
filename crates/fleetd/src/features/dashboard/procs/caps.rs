//! A procedure's caps on its page (`fleetd/dashboard.md`, "Procedures
//! (M10)"): what `daffy proc cap` prints, and its form.
//!
//! - `POST /procedures/<name>/caps {daily, models, back?}`: as
//!   `daffy proc cap <name> --daily <daily> --models <models>`, through the
//!   same parse (`proc_caps::change`) and core `set_caps`, by the
//!   operator's actor (`dashboard:<email>`). `daily` is USD or `off`,
//!   `models` ids separated by commas or `any`; an empty field leaves
//!   that cap as it is, an unchanged one writes nothing. 303 to `back`,
//!   else the page; a refusal 409 with its box above the editor; an
//!   unknown procedure the 404 page.

use axum::Router;
use axum::extract::{Path, State};
use axum::response::Response;
use axum::routing::post;
use daffy_core::fleet::procedures::{self as procs, Caps};

use super::editor::{Form, answer, write};
use super::href;
use crate::features::dashboard::Dash;
use crate::features::dashboard::post::Post;
use crate::features::dashboard::ui;
use crate::features::dashboard::ui::Html;
use crate::features::dashboard::ui::block::h2;
use crate::features::dashboard::ui::control::{Button, Input, labelled};
use crate::features::dashboard::ui::fields::{self, Form as FormLook};
use crate::features::dashboard::ui::notice::{Line, Look, para};
use crate::features::proc_caps::change;

pub(super) fn routes() -> Router<Dash> {
    Router::new().route("/procedures/{name}/caps", post(set))
}

/// The caps of procedure `name` and the form that sets them; nothing
/// without the caps' table. The live updates replace `proc-caps`, never
/// the form.
pub(super) fn section(name: &str, caps: Option<Caps>) -> Html {
    let Some(c) = caps else { return Html::default() };
    let cost = c.daily_cost.map_or_else(|| "none".to_owned(), |usd| format!("${usd} a day"));
    let models = c.models.as_ref().map_or_else(|| "any".to_owned(), |m| m.join(", "));
    let now = Line::new().text(&format!("Cost: {cost}. Models: {models}."));
    let head = h2("Caps").then(&para(Some("proc-caps"), Look::Plain, &now));
    // The form that sets them: none for a read-only operator
    // (`fleetd/auth.md`, "Writes").
    if !ui::limits::writes() {
        return head;
    }
    let daily = c.daily_cost.map_or_else(|| "off".to_owned(), |usd| usd.to_string());
    let ids = c.models.map_or_else(|| "any".to_owned(), |m| m.join(","));
    // A bar: it wraps between its labels, never inside one.
    let body = labelled("Daily (USD or off)", Input::text("daily").value(daily).size(8))
        .then(&labelled("Models (ids or any)", Input::text("models").value(ids).size(36)))
        .then(&Button::new("Set caps").submit().html());
    let how = Line::new().text("As ").code("daffy proc cap").text(".");
    head.then(&fields::post(Some("caps"), FormLook::Bar, &format!("{}/caps", href(name)), &body))
        .then(&Html::text("\n"))
        .then(&para(None, Look::Hint, &how))
}

/// The form's field `name`; `None` when empty.
fn given(p: &Post, name: &str) -> Option<String> {
    Some(p.field(name)).filter(|v| !v.is_empty())
}

async fn set(State(d): State<Dash>, Path(name): Path<String>, p: Post) -> Response {
    let models: Option<Vec<String>> =
        given(&p, "models").map(|m| m.split(',').map(str::to_owned).collect());
    let done = match change(given(&p, "daily").as_deref(), models.as_deref()) {
        Ok(change) => {
            let (n, by) = (name.clone(), p.user.actor());
            write(&d, move |db| procs::set_caps(db, &n, &change, &by)).await
        }
        Err(e) => Err(e),
    };
    answer(&d, &p, &name, done, &p.back(href(&name)), Form::default()).await
}

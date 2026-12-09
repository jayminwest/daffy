//! One `POST` of a dashboard action (`fleetd/dashboard.md`, "Actions"),
//! and its two answers. Any dashboard form can use them.
//!
//! - [`Post`] extracts the operator (auth has passed) and the form, a plain
//!   `application/x-www-form-urlencoded` body (also when the post names no
//!   Content-Type). A checkbox field repeats, so the fields stay a list.
//! - [`see_other`]: a success, 303 to the page the form is on.
//! - [`conflict`]: a refusal, 409: the page with the error box.

use axum::extract::{Form, FromRequest, FromRequestParts, Request};
use axum::http::header::{CONTENT_TYPE, LOCATION};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use daffy_core::control::ErrorBody;
use daffy_core::fleet::auth::User;

use super::ui::block;
use super::ui::notice::{Line, Look, para};
use super::{Dash, error_box};
use crate::features::auth::Operator;

/// One post: who sent it, and its form fields in order.
pub(super) struct Post {
    pub user: User,
    pub headers: HeaderMap,
    pub uri: Uri,
    fields: Vec<(String, String)>,
}

impl<S: Send + Sync> FromRequest<S> for Post {
    type Rejection = Response;

    async fn from_request(req: Request, state: &S) -> Result<Self, Response> {
        let (mut parts, body) = req.into_parts();
        let Operator(user) = Operator::from_request_parts(&mut parts, state).await?;
        // A post with no Content-Type (a script's bare POST) is a form,
        // most likely empty, so it gets the action's own answer, not 415.
        if !parts.headers.contains_key(CONTENT_TYPE) {
            let form = HeaderValue::from_static("application/x-www-form-urlencoded");
            parts.headers.insert(CONTENT_TYPE, form);
        }
        let (headers, uri) = (parts.headers.clone(), parts.uri.clone());
        let req = Request::from_parts(parts, body);
        let Form(fields) = Form::<Vec<(String, String)>>::from_request(req, state)
            .await
            .map_err(IntoResponse::into_response)?;
        Ok(Self { user, headers, uri, fields })
    }
}

impl Post {
    /// The first value of field `name`, trimmed; `""` if none.
    pub(super) fn field(&self, name: &str) -> String {
        self.raw(name).trim().to_owned()
    }

    /// The first value of field `name` as sent (a text area's text); `""`
    /// if none.
    pub(super) fn raw(&self, name: &str) -> &str {
        self.fields.iter().find(|(n, _)| n == name).map_or("", |(_, v)| v.as_str())
    }

    /// Field `name` as a number; 0 if none or not a number.
    pub(super) fn number(&self, name: &str) -> u64 {
        self.field(name).parse().unwrap_or(0)
    }

    /// Every value of field `name` (checkboxes).
    pub(super) fn all(&self, name: &str) -> Vec<String> {
        self.fields.iter().filter(|(n, _)| n == name).map(|(_, v)| v.clone()).collect()
    }

    /// The page to go back to: the `back` field if it is a path of this
    /// origin, else `default`.
    pub(super) fn back(&self, default: String) -> String {
        let b = self.field("back");
        if is_local(&b) { b } else { default }
    }
}

/// Whether `path` is a path of this origin that a `Location` can hold.
pub(super) fn is_local(path: &str) -> bool {
    path.starts_with('/')
        && !path.starts_with("//")
        && !path.contains('\\')
        && HeaderValue::from_str(path).is_ok()
}

/// 303 to `back`, a path of this origin ([`is_local`]); `/` if it is not.
pub(super) fn see_other(back: &str) -> Response {
    let to = HeaderValue::from_str(back).ok().filter(|_| is_local(back));
    let to = to.unwrap_or(HeaderValue::from_static("/"));
    (StatusCode::SEE_OTHER, [(LOCATION, to)]).into_response()
}

/// The 409 page of a refused action for `user`: `main`, the page `title`
/// with the error boxes in it. If the page could not be read (`Err`):
/// `title`, `boxes` (the error boxes, HTML), the read's error and a link
/// back to `back`.
pub(super) async fn conflict(
    dash: &Dash,
    (user, headers): (&User, &HeaderMap),
    back: &str,
    title: &str,
    boxes: &str,
    main: Result<String, ErrorBody>,
) -> Response {
    let main = main.unwrap_or_else(|e| refused(title, &format!("{boxes}{}", error_box(&e)), back));
    dash.page(user, headers, back, StatusCode::CONFLICT, title, &main).await
}

/// A refused action's page with nothing else to show: the `title`, the
/// error `boxes` (HTML) and a link back to `back`.
pub(super) fn refused(title: &str, boxes: &str, back: &str) -> String {
    let back = Line::new().link(back, "Back");
    format!("{}{boxes}{}", block::h1(title), para(None, Look::Plain, &back))
}

/// A reason from the form, or `default` when empty.
pub(super) fn reason_or(p: &Post, default: &str) -> String {
    let r = p.field("reason");
    if r.is_empty() { default.to_owned() } else { r }
}

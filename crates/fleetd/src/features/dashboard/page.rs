//! A dashboard page's request (`fleetd/dashboard.md`, "Pages" and
//! "Look"): its theme ([`Theme`], the `theme` cookie), the header's part
//! ([`Head`]) and the operator's ([`Nav`]), and the answer ([`html`]).
//! The frame's markup is the `ui` module's (`ui::frame`); pages render
//! only their `<main>` and [`render`] puts it under the site bar. An
//! agent's pages start their `<main>` with `heads::agent_head` (the title
//! line and tabs), a child's with `heads::child_head`.
//!
//! A refused page (401, 403) has the same header with no menu and no
//! `live`: it holds no fleet data. Its theme link goes back to `/`, so the
//! page does not repeat the path it was asked for.

use std::fmt::Write as _;

use axum::http::header::{CONTENT_TYPE, COOKIE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use daffy_core::Timestamp;
use daffy_core::fleet::auth::User;
use daffy_core::fleet::dashboard::Counts;

pub(crate) use super::ui::frame::{login, render};
use crate::Settings;

/// The stylesheet's path (`fleetd/dashboard.md`, "Theme and layout").
pub(crate) const CSS: &str = "/static/daffy.css";

/// The one script: it applies the live updates (`fleetd/dashboard.md`,
/// "Live updates"). Only the operator's pages load it.
pub(crate) const SCRIPT: &str = "/static/dash.js";

/// Cross-project version badge (`<semver>-YYYY-Mon-DD`, `daffy-60985b`).
pub(crate) const VERSION_BADGE: &str =
    concat!(env!("CARGO_PKG_VERSION"), "-", env!("DAFFY_BUILD_DATE"));

/// The cookie that holds the theme, and nothing else.
const THEME_COOKIE: &str = "theme";

/// The page's colors: `dark` unless the `theme` cookie says `light`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Theme {
    Dark,
    Light,
}

impl Theme {
    /// `light` is light; any other value is the default, dark.
    pub(crate) fn parse(s: &str) -> Self {
        if s.trim() == "light" { Self::Light } else { Self::Dark }
    }

    /// The theme the request's `theme` cookie names.
    pub(crate) fn of(headers: &HeaderMap) -> Self {
        let cookies = headers.get_all(COOKIE).into_iter().filter_map(|v| v.to_str().ok());
        cookies
            .flat_map(|line| line.split(';'))
            .filter_map(|pair| pair.trim().split_once('='))
            .find(|(name, _)| *name == THEME_COOKIE)
            .map_or(Self::Dark, |(_, value)| Self::parse(value))
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }

    pub(crate) fn other(self) -> Self {
        match self {
            Self::Dark => Self::Light,
            Self::Light => Self::Dark,
        }
    }
}

/// The header's part for one request: what every page, refused or not, shows.
pub(crate) struct Head<'a> {
    pub settings: &'a Settings,
    pub now: Timestamp,
    pub theme: Theme,
    /// The person, if the request has a login.
    pub user: Option<&'a User>,
}

/// The operator's part: the menu, `live` and the theme link.
pub(crate) struct Nav<'a> {
    /// The page's path and query, for the theme link's way back.
    pub path: &'a str,
    /// `None` when they could not be read: the menu shows `?`.
    pub counts: Option<Counts>,
    /// The operator's unread chat messages (`chat_reads`); `None` when a
    /// live stream's render has no operator, or the read failed: the menu
    /// leaves its badge out.
    pub chat: Option<u64>,
}

/// `s` as one query value: every byte but `A-Z a-z 0-9 - . _ ~ /` as `%XX`.
pub(crate) fn query_value(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// `body` as an HTML answer with `status`.
pub(crate) fn html(status: StatusCode, body: String) -> Response {
    let ty = HeaderValue::from_static("text/html; charset=utf-8");
    (status, [(CONTENT_TYPE, ty)], body).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_theme_is_the_cookies_or_dark() {
        let of = |cookies: &[&str]| {
            let mut h = HeaderMap::new();
            for c in cookies {
                h.append(COOKIE, HeaderValue::from_str(c).unwrap());
            }
            Theme::of(&h)
        };
        assert_eq!(of(&[]), Theme::Dark);
        assert_eq!(of(&["a=b; theme=light"]), Theme::Light);
        assert_eq!(of(&["a=b", "theme=light"]), Theme::Light);
        assert_eq!(of(&["theme=blue"]), Theme::Dark);
        assert_eq!(of(&["mytheme=light"]), Theme::Dark);
    }
}

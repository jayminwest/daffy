//! The frame of every dashboard page (`fleetd/dashboard-design.md`, "Page
//! frame"; `fleetd/dashboard.md`, "Pages"): three layers, each with its
//! own look, so that no two mark "you are here" the same way.
//!
//! - The site bar ([`render`] puts every page's `<main>` under it): the
//!   fleet name, the menu, then the host, time, `live`, theme link, user
//!   and sign out. The menu item of the page shown is bold, not a link; a
//!   page with tabs (an agent's, a child's, a procedure's) marks none.
//! - The title line ([`title`]): the breadcrumb, the name of the thing,
//!   its status and its role.
//! - The tabs ([`tabs`]): the pages of one agent, child or procedure; the
//!   one shown is `cur`.
//!
//! A count is a badge ([`count`]), gone at zero; a value that is not a
//! count (a version) is gray text ([`note`]). Each keeps its `id` either
//! way, so a live patch finds it. The request's part (`Head`, `Nav`,
//! `Theme`) is `page`'s.

use std::fmt::Write as _;

use daffy_core::fleet::auth::proxy::OperatorAuth;
use daffy_core::timefmt::{self, Zone};

use super::super::page::{CSS, Head, Nav, SCRIPT, VERSION_BADGE, query_value};
use super::Html;
use super::feedback;
use super::notice::Line;
use crate::html::escape;

/// The menu: path and label.
const MENU: [(&str, &str); 9] = [
    ("/", "Fleet"),
    ("/chat", "Chat"),
    ("/inbox", "Inbox"),
    ("/alerts", "Alerts"),
    ("/events", "Events"),
    ("/definitions", "Definitions"),
    ("/procedures", "Procedures"),
    ("/tools", "Tools"),
    ("/releases", "Releases"),
];

/// `(fleet name, host)` of `daffy.fleet.dashboardUrl`: the host with its
/// port, and its first label (`https://my-fleet.exe.xyz:8000` gives
/// `my-fleet`).
fn names(dashboard_url: &str) -> (&str, &str) {
    let rest = dashboard_url.split_once("://").map_or(dashboard_url, |(_, r)| r);
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let fleet = host.split(['.', ':']).next().unwrap_or("");
    (fleet, host)
}

/// The site bar: the fleet name (a link to `/`), the menu with `nav`,
/// then the gray group: host, time, `live` and the theme link back to
/// the page with `nav`, the user and sign out.
fn header(head: &Head<'_>, nav: Option<&Nav<'_>>) -> String {
    let (fleet, host) = names(&head.settings.dashboard_url);
    let mut h = format!(
        "<header id=\"top\" class=\"hd\"><span class=\"hd-brand\"><b><a href=\"/\">{}</a></b>\
         <span id=\"version\" class=\"ver\" title=\"Daffy version\">{}</span></span>\n",
        escape(fleet),
        escape(VERSION_BADGE),
    );
    if let Some(nav) = nav {
        h.push_str(&menu(nav));
    }
    let _ = write!(
        h,
        "<span class=\"meta\"><span class=\"wide\">{}</span> <time class=\"wide\">{}</time>",
        escape(host),
        timefmt::long(head.now, &Zone::utc()),
    );
    let other = head.theme.other().as_str();
    let mut href = format!("/theme?set={other}");
    if let Some(nav) = nav {
        let _ = write!(
            h,
            " <span id=\"live\" class=\"gray\" data-ping-ms=\"{}\">live: off</span>",
            head.settings.ping.as_millis(),
        );
        let _ = write!(href, "&back={}", query_value(nav.path));
    }
    let _ = write!(h, " <span>[<a id=\"theme\" href=\"{}\">{other}</a>]</span>", escape(&href));
    let read_only = head.user.is_some_and(|u| u.read_only);
    if nav.is_some() && !read_only {
        let _ = write!(h, " {}", feedback::button());
    }
    if let Some(user) = head.user {
        let who = if user.email.is_empty() { &user.id } else { &user.email };
        // A read-only operator is marked beside the name (`fleetd/auth.md`,
        // "Writes"); it keeps the sign-out form when one is configured.
        let role = if user.read_only { " (read-only)" } else { "" };
        let logout = match head.settings.proxy.operator_auth {
            OperatorAuth::ExeDev => Some("/__exe.dev/logout"),
            OperatorAuth::Proxy => {
                head.settings.proxy.logout_url.as_deref().map(str::trim).filter(|s| !s.is_empty())
            }
        };
        if let Some(action) = logout {
            let _ = write!(
                h,
                " <span>{}{role} [<form method=\"post\" action=\"{}\">\
                 <button>sign out</button></form>]</span>",
                escape(who),
                escape(action)
            );
        } else {
            let _ = write!(h, " <span>{}{role}</span>", escape(who));
        }
    }
    h.push_str("</span></header>\n");
    h
}

/// The menu: each item a plain link, the page's own bold and not a link
/// (only a page of the menu itself, and a page of `/chat/*` marks Chat: a
/// page under an agent, a procedure or a run marks none, as its tabs mark
/// it); Chat, Inbox and Alerts with their counts as badges.
fn menu(nav: &Nav<'_>) -> String {
    let here = nav.path.split('?').next().unwrap_or("");
    let in_chat = here == "/chat" || here.starts_with("/chat/");
    let mut out = String::from("<nav id=\"menu\" class=\"menu\">");
    for (path, label) in MENU {
        let badge = match path {
            "/chat" => nav.chat.map_or_else(Html::default, |n| count("chat-count", Some(n))),
            "/inbox" => count("inbox-count", nav.counts.map(|c| c.inbox)),
            "/alerts" => count("alert-count", nav.counts.map(|c| c.alerts)),
            _ => Html::default(),
        };
        if here == path || (path == "/chat" && in_chat) {
            let _ = write!(out, "<span><b aria-current=\"page\">{label}</b>{badge}</span>");
        } else {
            let _ = write!(out, "<span><a href=\"{path}\">{label}</a>{badge}</span>");
        }
    }
    out.push_str("</nav>\n");
    out
}

/// A count beside its link (`fleetd/dashboard-design.md`, "Page frame"):
/// a badge, none at zero, `?` when it could not be read. The element
/// `id` is there either way, for a live patch.
pub(in super::super) fn count(id: &str, n: Option<u64>) -> Html {
    let id = escape(id);
    match n {
        Some(0) => Html(format!("<span id=\"{id}\"></span>")),
        Some(n) => Html(format!("<span id=\"{id}\" class=\"count\">{n}</span>")),
        None => Html(format!("<span id=\"{id}\" class=\"count\">?</span>")),
    }
}

/// A value beside a link that is not a count (a version): gray text, and
/// with no text the empty element `id`, for a live patch to fill.
pub(in super::super) fn note(id: &str, text: &str) -> Html {
    let id = escape(id);
    if text.is_empty() {
        Html(format!("<span id=\"{id}\"></span>"))
    } else {
        Html(format!("<span id=\"{id}\" class=\"gray\">{}</span>", escape(text)))
    }
}

/// The color of a status: plain, quiet (idle), busy (working), warn
/// (paused, held, stopped) or bad (failed, down).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tone {
    Plain,
    Quiet,
    Busy,
    Warn,
    Bad,
}

impl Tone {
    fn class(self) -> &'static str {
        match self {
            Self::Plain => "st",
            Self::Quiet => "st gray",
            Self::Busy => "st blu",
            Self::Warn => "st amb",
            Self::Bad => "st redb",
        }
    }
}

/// A part of the title line after the name: its text, and the `id` a live
/// patch replaces it by.
#[derive(Debug, Clone, Copy)]
pub(in super::super) struct Part<'a> {
    pub id: Option<&'static str>,
    pub text: &'a str,
}

/// The title line of a page under the menu: `crumbs` (each `(href,
/// text)`, the href escaped already) after Fleet, then `name` in bold,
/// its `status` in its tone and its `role` after a dash. A role with no
/// text is its empty element, for a live patch to fill.
pub(in super::super) struct Title<'a> {
    pub crumbs: &'a [(String, String)],
    pub name: &'a str,
    pub status: Option<(Part<'a>, Tone)>,
    pub role: Option<Part<'a>>,
}

/// ` id="…"`, or nothing.
fn id_of(part: &Part<'_>) -> String {
    part.id.map(|id| format!(" id=\"{id}\"")).unwrap_or_default()
}

/// The title line (`h1`): the breadcrumb in normal weight, the name bold,
/// the status and the role small.
pub(in super::super) fn title(t: &Title<'_>) -> Html {
    let mut h = String::from("<h1><span class=\"crumb\"><a href=\"/\">Fleet</a> &gt; ");
    for (href, text) in t.crumbs {
        let _ = write!(h, "<a href=\"{href}\">{}</a> &gt; ", escape(text));
    }
    let _ = write!(h, "</span>{}", escape(t.name));
    if let Some((s, tone)) = &t.status {
        let _ =
            write!(h, " <span{} class=\"{}\">{}</span>", id_of(s), tone.class(), escape(s.text));
    }
    if let Some(r) = &t.role {
        let text = if r.text.is_empty() {
            String::new()
        } else {
            format!(" <span class=\"gray\">&#8212; {}</span>", escape(r.text))
        };
        let _ = write!(h, "<span{}>{text}</span>", id_of(r));
    }
    h.push_str("</h1>\n");
    Html(h)
}

/// One tab: its label, its link (escaped already), whether it is the page
/// shown, and what follows the label (a [`count`] or a [`note`]).
pub(in super::super) struct TabLink<'a> {
    pub label: &'a str,
    pub href: String,
    pub cur: bool,
    pub badge: Html,
}

/// The tabs: boxed, on a rule; the page shown (`cur`) bold and not a link.
/// `id` is the strip's, for the page's tests and links.
pub(in super::super) fn tabs(id: &str, tabs: &[TabLink<'_>]) -> Html {
    let mut h = format!("<nav id=\"{}\" class=\"tabs\">", escape(id));
    for t in tabs {
        let label = escape(t.label);
        if t.cur {
            let _ = write!(
                h,
                "<span class=\"tab cur\" aria-current=\"page\">{label}{}</span>",
                t.badge
            );
        } else {
            let _ = write!(h, "<a class=\"tab\" href=\"{}\">{label}{}</a>", t.href, t.badge);
        }
    }
    h.push_str("</nav>\n");
    Html(h)
}

/// The 401 and 403 pages' box (artboard `Login`), centered under the site
/// bar: `legend` over what fleetd asks for, then an alert with `lead` in
/// red and `why`.
pub(crate) fn login(legend: &str, lead: &str, why: &str) -> Html {
    let about = Line::new()
        .text("This page is served by fleetd. Every request needs an exe.dev login that is in ")
        .code("/var/lib/fleetd/operators")
        .text(" or ")
        .code("daffy.fleet.operators")
        .text(". Without one, fleetd answers ")
        .code("401")
        .text(" or ")
        .code("403")
        .text(" and sends no fleet data.");
    let about = super::notice::para(None, super::notice::Look::Plain, &about);
    let alert = super::notice::alert(Some("refused"), &Line::new().lead(lead).text(" ").text(why));
    Html(format!(
        "<div class=\"login\">\n<fieldset><legend>{}</legend>\n{about}</fieldset>\n{alert}</div>\n",
        escape(legend),
    ))
}

/// A whole page: the site bar over `main` (HTML the page escaped). With
/// `nav`, the operator's menu, `live` and script, and a theme link back to
/// this page.
pub(crate) fn render(head: &Head<'_>, nav: Option<&Nav<'_>>, title: &str, main: &str) -> String {
    let (fleet, _) = names(&head.settings.dashboard_url);
    let read_only = head.user.is_some_and(|u| u.read_only);
    let modal = if read_only {
        String::new()
    } else {
        nav.map_or_else(String::new, |n| feedback::modal(n.path, VERSION_BADGE))
    };
    format!(
        "<!doctype html>\n<html lang=\"en\" data-theme=\"{}\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
         <title>{} - daffy {}</title><link rel=\"stylesheet\" href=\"{CSS}\">{}</head>\n<body>\n\
         {}<main>\n{main}</main>\n{modal}</body></html>\n",
        head.theme.as_str(),
        escape(title),
        escape(fleet),
        if nav.is_some() {
            format!("<script src=\"{SCRIPT}\" defer></script>")
        } else {
            String::new()
        },
        header(head, nav),
    )
}

#[cfg(test)]
mod tests {
    use daffy_core::Timestamp;
    use daffy_core::fleet::auth::User;
    use daffy_core::fleet::dashboard::Counts;

    use super::super::super::page::Theme;
    use super::*;
    use crate::Settings;

    fn settings() -> Settings {
        Settings::new("https://my-fleet.exe.xyz")
    }

    #[test]
    fn the_names_come_from_the_dashboard_url() {
        assert_eq!(names("https://my-fleet.exe.xyz:8000"), ("my-fleet", "my-fleet.exe.xyz:8000"));
        assert_eq!(names("http://127.0.0.1:8000/x"), ("127", "127.0.0.1:8000"));
        assert_eq!(names("fleet"), ("fleet", "fleet"));
    }

    #[test]
    fn the_site_bar_has_the_fleet_the_menu_with_badges_and_the_gray_group() {
        let s = settings();
        let user = User { id: "usr-op".into(), email: "<op>@x.y".into(), read_only: false };
        let head = Head { settings: &s, now: Timestamp(0), theme: Theme::Dark, user: Some(&user) };
        let nav = Nav {
            path: "/agents/pm?q=a b&x=<",
            counts: Some(Counts { inbox: 3, alerts: 0 }),
            chat: Some(2),
        };
        let page = render(&head, Some(&nav), "Fleet <1>", "<p>hi</p>");
        for part in [
            "<html lang=\"en\" data-theme=\"dark\">",
            "<title>Fleet &lt;1&gt; - daffy my-fleet</title>",
            "<link rel=\"stylesheet\" href=\"/static/daffy.css\"><script src=\"/static/dash.js\" defer></script></head>",
            format!(
                "<header id=\"top\" class=\"hd\"><span class=\"hd-brand\"><b><a href=\"/\">my-fleet</a></b>\
                 <span id=\"version\" class=\"ver\" title=\"Daffy version\">{VERSION_BADGE}</span></span>\n\
                 <nav id=\"menu\" class=\"menu\"><span><a href=\"/\">Fleet</a></span>\
                 <span><a href=\"/chat\">Chat</a><span id=\"chat-count\" class=\"count\">2</span></span>\
                 <span><a href=\"/inbox\">Inbox</a><span id=\"inbox-count\" class=\"count\">3</span></span>\
                 <span><a href=\"/alerts\">Alerts</a><span id=\"alert-count\"></span></span>"
            )
            .as_str(),
            "<span><a href=\"/tools\">Tools</a></span>\
             <span><a href=\"/releases\">Releases</a></span></nav>\n<span class=\"meta\">\
             <span class=\"wide\">my-fleet.exe.xyz:8000</span> \
             <time class=\"wide\">Thu 1 Jan 1970 00:00:00 UTC</time>",
            "<span id=\"live\" class=\"gray\" data-ping-ms=\"15000\">live: off</span>",
            "[<a id=\"theme\" href=\"/theme?set=light&amp;back=/agents/pm%3Fq%3Da%20b%26x%3D%3C\">light</a>]",
            "<span>&lt;op&gt;@x.y [<form method=\"post\" action=\"/__exe.dev/logout\">\
             <button>sign out</button></form>]</span></span></header>",
            "<main>\n<p>hi</p></main>",
        ] {
            assert!(page.contains(part), "{part}\n{page}");
        }
        // A page under an agent marks no menu item: its tabs do.
        assert!(!page.contains("aria-current"), "{page}");
        let nav = Nav { path: "/inbox", counts: None, chat: None };
        let head = Head { theme: Theme::Light, ..head };
        let page = render(&head, Some(&nav), "Inbox", "");
        assert!(page.contains("data-theme=\"light\""), "{page}");
        assert!(page.contains("href=\"/theme?set=dark&amp;back=/inbox\">dark</a>"), "{page}");
        assert!(
            page.contains(
                "<span><b aria-current=\"page\">Inbox</b><span id=\"inbox-count\" class=\"count\">?</span></span>"
            ),
            "{page}"
        );
        // A page of `/chat/*` marks Chat; its badge is left out when the
        // unread count could not be read.
        let nav = Nav { path: "/chat/dm/pm", counts: None, chat: None };
        let page = render(&head, Some(&nav), "Chat", "");
        assert!(page.contains("<span><b aria-current=\"page\">Chat</b></span>"), "{page}");
        assert!(!page.contains("<span><a href=\"/chat\">Chat</a></span>"), "{page}");
        let nav = Nav { path: "/chat", counts: None, chat: Some(1) };
        let page = render(&head, Some(&nav), "Chat", "");
        assert!(
            page.contains(
                "<span><b aria-current=\"page\">Chat</b><span id=\"chat-count\" class=\"count\">1</span></span>"
            ),
            "{page}"
        );
        for here in ["/agents/pm/harness", "/agents/pm/tools", "/procedures/x", "/runs/4"] {
            let page = render(&head, Some(&Nav { path: here, counts: None, chat: None }), "pm", "");
            assert!(!page.contains("aria-current"), "{here}: {page}");
        }
        let head = Head { user: None, ..head };
        let page = render(&head, None, "401", "<p>no</p>");
        for absent in ["<nav", "id=\"live\"", "back=", "sign out", "<script"] {
            assert!(!page.contains(absent), "{absent}\n{page}");
        }
        assert!(
            page.contains(
                "<span>[<a id=\"theme\" href=\"/theme?set=dark\">dark</a>]</span></span></header>"
            ),
            "{page}"
        );
    }

    #[test]
    fn a_read_only_operator_is_marked_beside_the_name_and_keeps_sign_out() {
        let s = settings();
        let user = User { id: "usr-ro".into(), email: String::new(), read_only: true };
        let head = Head { settings: &s, now: Timestamp(0), theme: Theme::Dark, user: Some(&user) };
        let page = render(&head, None, "Fleet", "<p>hi</p>");
        assert!(
            page.contains(
                "<span>usr-ro (read-only) [<form method=\"post\" action=\"/__exe.dev/logout\">\
                 <button>sign out</button></form>]</span>"
            ),
            "{page}"
        );
        let nav = Nav { path: "/events", counts: None, chat: None };
        let readonly_page = render(&head, Some(&nav), "Events", "<p>hi</p>");
        assert!(!readonly_page.contains("feedback-open"), "{readonly_page}");
        assert!(!readonly_page.contains("feedback-modal"), "{readonly_page}");
        assert_eq!(readonly_page.matches("method=\"post\"").count(), 1, "{readonly_page}");
        let full = User { id: "usr-ro".into(), email: String::new(), read_only: false };
        let head = Head { settings: &s, now: Timestamp(0), theme: Theme::Dark, user: Some(&full) };
        let page = render(&head, None, "Fleet", "<p>hi</p>");
        assert!(page.contains("<span>usr-ro [<form"), "{page}");
        assert!(!page.contains("(read-only)"), "{page}");
        let writable_page = render(&head, Some(&nav), "Events", "<p>hi</p>");
        assert!(writable_page.contains("feedback-open"), "{writable_page}");
        assert!(writable_page.contains("feedback-modal"), "{writable_page}");
    }

    #[test]
    fn a_count_is_a_badge_gone_at_zero_and_a_note_is_gray_text() {
        assert_eq!(count("n", Some(0)).as_str(), "<span id=\"n\"></span>");
        assert_eq!(count("n", Some(12)).as_str(), "<span id=\"n\" class=\"count\">12</span>");
        assert_eq!(count("n", None).as_str(), "<span id=\"n\" class=\"count\">?</span>");
        assert_eq!(note("v", "").as_str(), "<span id=\"v\"></span>");
        assert_eq!(note("v", "v<3").as_str(), "<span id=\"v\" class=\"gray\">v&lt;3</span>");
    }

    #[test]
    fn the_title_line_is_the_crumb_the_name_the_status_and_the_role() {
        let crumbs = [("/agents/pm".to_owned(), "p<m".to_owned())];
        let t = Title {
            crumbs: &crumbs,
            name: "event <7>",
            status: Some((Part { id: Some("st"), text: "IDLE" }, Tone::Quiet)),
            role: Some(Part { id: Some("role"), text: "a <b>" }),
        };
        assert_eq!(
            title(&t).as_str(),
            "<h1><span class=\"crumb\"><a href=\"/\">Fleet</a> &gt; <a href=\"/agents/pm\">p&lt;m</a> &gt; \
             </span>event &lt;7&gt; <span id=\"st\" class=\"st gray\">IDLE</span>\
             <span id=\"role\"> <span class=\"gray\">&#8212; a &lt;b&gt;</span></span></h1>\n"
        );
        let t = Title {
            crumbs: &[],
            name: "pm",
            status: None,
            role: Some(Part { id: None, text: "" }),
        };
        assert_eq!(
            title(&t).as_str(),
            "<h1><span class=\"crumb\"><a href=\"/\">Fleet</a> &gt; </span>pm<span></span></h1>\n"
        );
    }

    #[test]
    fn the_tab_shown_is_cur_and_not_a_link() {
        let strip = tabs(
            "m",
            &[
                TabLink { label: "Log", href: "/a".into(), cur: true, badge: Html::default() },
                TabLink {
                    label: "Trigger",
                    href: "/b".into(),
                    cur: false,
                    badge: count("c", Some(2)),
                },
            ],
        );
        assert_eq!(
            strip.as_str(),
            "<nav id=\"m\" class=\"tabs\"><span class=\"tab cur\" aria-current=\"page\">Log</span>\
             <a class=\"tab\" href=\"/b\">Trigger<span id=\"c\" class=\"count\">2</span></a></nav>\n"
        );
    }

    #[test]
    fn proxy_mode_omits_exe_dev_logout_or_uses_configured_logout_url() {
        let user = User { id: "usr-op".into(), email: "op@x.y".into(), read_only: false };
        let mut s = settings();
        s.proxy.operator_auth = OperatorAuth::Proxy;
        let head = Head { settings: &s, now: Timestamp(0), theme: Theme::Dark, user: Some(&user) };
        let page = render(&head, None, "Fleet", "<p>hi</p>");
        assert!(page.contains("<span>op@x.y</span></span></header>"), "{page}");
        assert!(!page.contains("/__exe.dev/logout"), "{page}");
        assert!(!page.contains("sign out"), "{page}");

        let ro = User { id: "usr-ro".into(), email: String::new(), read_only: true };
        let ro_head = Head { settings: &s, now: Timestamp(0), theme: Theme::Dark, user: Some(&ro) };
        let ro_page = render(&ro_head, None, "Fleet", "<p>hi</p>");
        assert!(ro_page.contains("<span>usr-ro (read-only)</span></span></header>"), "{ro_page}");
        assert!(!ro_page.contains("sign out"), "{ro_page}");

        s.proxy.logout_url = Some("   ".into());
        let blank_head =
            Head { settings: &s, now: Timestamp(0), theme: Theme::Dark, user: Some(&user) };
        let blank_page = render(&blank_head, None, "Fleet", "<p>hi</p>");
        assert!(!blank_page.contains("sign out"), "{blank_page}");

        s.proxy.logout_url = Some(" https://sso.example/logout?a=1&b=2 ".into());
        let url_head =
            Head { settings: &s, now: Timestamp(0), theme: Theme::Dark, user: Some(&user) };
        let url_page = render(&url_head, None, "Fleet", "<p>hi</p>");
        assert!(
            url_page.contains(
                "<span>op@x.y [<form method=\"post\" \
                 action=\"https://sso.example/logout?a=1&amp;b=2\">\
                 <button>sign out</button></form>]</span>"
            ),
            "{url_page}"
        );
        assert!(!url_page.contains("/__exe.dev/logout"), "{url_page}");
    }
}

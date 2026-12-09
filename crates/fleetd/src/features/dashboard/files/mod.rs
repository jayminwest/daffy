//! `GET /agents/<a>/context/files?path=<p>` (`fleetd/dashboard.md`,
//! "Files"; under Context since M9, was `/files`): a directory index or a
//! file's text on the agent's VM, as user `agent` sees it, read only. No
//! form on it writes.
//!
//! - `run`: `daffy files` through `daffy-exe-api`.
//! - The agent's side, from its replica ([`daffy_core::files::context`]):
//!   the last view of each file in its context, shown as `current` or
//!   `stale`, and the shortcuts (`tools.workdir`, `state.md`, the files in
//!   its context, the Harness page).
//! - With no `path`, the page shows `tools.workdir` (`~` before the agent
//!   loaded a definition).
//! - A failure is an error box with its code and hint: `exe_api_down`,
//!   `vm_<state>`, or `daffy files`'s own. Other pages do not depend on it.

mod run;

use std::fmt::Write as _;

use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use axum::routing::get;
use daffy_core::Timestamp;
use daffy_core::control::ErrorBody;
use daffy_core::files::{self, Content, Context, Kind, Listing};
use daffy_core::fleet::auth::User;
use daffy_core::fleet::dashboard::Subject;
use daffy_core::replica;
use daffy_core::timefmt::{self, Zone};
use serde::Deserialize;

use self::run::Found;
use super::agent::known;
use super::heads::Tab;
use super::page::query_value;
use super::ui::block::{self, Show};
use super::ui::fields;
use super::ui::inline::{self, Tone};
use super::ui::kv::{Item, KeyValues};
use super::ui::log::{self, Mark};
use super::ui::notice::{Line, Look, para, phrase};
use super::ui::table::{Row, Table};
use super::ui::{self, Html, Kind as Shown, Value};
use super::{Dash, alert_box, error_box, who};
use crate::Fleet;
pub(super) use crate::exe_api::ExeApi;
use crate::features::auth::Operator;
use crate::features::dashboard::blocking;
use crate::html::escape;

#[derive(Clone)]
struct Files {
    dash: Dash,
    exe: ExeApi,
}

/// The files page's route, on its own state.
pub(super) fn routes(fleet: &Fleet) -> Router {
    let f = Files {
        dash: Dash { fleet: fleet.clone() },
        exe: ExeApi::new(&fleet.settings().exe_api_url),
    };
    Router::new().route("/agents/{agent}/context/files", get(page)).with_state(f)
}

#[derive(Deserialize)]
struct FilesQuery {
    #[serde(default)]
    path: String,
}

/// `<base>/context/files?path=<p>`: the files page of the agent or child
/// whose pages are under `base` (escaped already): `/agents/<a>` or
/// `/agents/<a>/children/<c>`.
pub(super) fn href_at(base: &str, path: &str) -> String {
    format!("{base}{}?path={}", Tab::Files.path(), escape(&query_value(path)))
}

async fn page(
    State(f): State<Files>,
    Operator(user): Operator,
    Path(agent): Path<String>,
    Query(q): Query<FilesQuery>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let Ok(name) = daffy_core::fleet::AgentName::parse(&agent) else {
        return super::not_found(&f.dash.fleet, &user, &headers, &uri).await;
    };
    let s = Subject { agent: name, child: None };
    show(&f.dash, &f.exe, (&user, &headers, &uri), s, &q.path).await
}

/// The files page of `s`, an agent or a child (on its agent's VM, with
/// the marks of its own replica), at `path` (empty: the workdir).
pub(super) async fn show(
    d: &Dash,
    exe: &ExeApi,
    (user, headers, uri): (&User, &HeaderMap, &Uri),
    s: Subject,
    path: &str,
) -> Response {
    let here = uri.path_and_query().map_or(uri.path(), |p| p.as_str()).to_owned();
    // The heading is no reason to fail the page: without it, a bare one.
    let at = s.clone();
    let read = known(&d.fleet, s.agent.to_string(), move |fleet, db, _| {
        Ok(who::head(fleet, db, &at, Tab::Files).unwrap_or_else(|_| Some(String::new())))
    });
    let head = match read.await {
        Ok(Some(Some(h))) => h,
        Ok(_) => return super::not_found(&d.fleet, user, headers, uri).await,
        Err(e) => return d.failed(user, headers, &here, &e).await,
    };
    let file = replica::file(d.fleet.data(), &s.path().to_string());
    let ctx = blocking(move || {
        files::context(&file).map_err(|e| ErrorBody::new("error", e.to_string(), None))
    })
    .await;
    let (ctx, unread) = match ctx {
        Ok(c) => (c, None),
        Err(e) => (Context::default(), Some(e)),
    };
    let path = match path.trim() {
        "" => ctx.workdir.clone().unwrap_or_else(|| "~".into()),
        p => p.to_owned(),
    };
    let found = run::look(exe, d.fleet.settings(), &s.agent, &path).await;
    let base = who::base(&s);
    let mut main = head;
    let shown = match &found {
        Ok(Found::Dir(l)) => crumbs(&base, &l.path),
        Ok(Found::File(c)) => crumbs(&base, &c.path),
        Err(_) => Line::new().text(&path),
    };
    main.push_str(&bar(&base, &shown, &ctx));
    if let Some(e) = unread {
        let what = format!("The replica cannot be read ({}): no view marks.", e.error);
        main.push_str(&alert_box(&Line::new().text(&what)));
    }
    let status = match &found {
        Ok(Found::Dir(l)) => {
            main.push_str(&listing(&base, l, &ctx, d.fleet.settings().dir_max));
            StatusCode::OK
        }
        Ok(Found::File(c)) => {
            main.push_str(&content(c, &ctx));
            StatusCode::OK
        }
        Err(e) => {
            main.push_str(&error_box(e));
            run::status_of(e)
        }
    };
    main.push_str(&in_context(&base, &ctx));
    let title = format!("{}: files", s.path());
    d.page(user, headers, &here, status, &title, &main).await
}

/// The bar above the index or the file (artboard `Files`): the path
/// (`shown`), then the shortcuts: `state.md`, the Harness page, the
/// workdir, and a link to the files in the context. It has no input: no
/// form is on the page.
fn bar(base: &str, shown: &Line, ctx: &Context) -> String {
    let workdir = ctx.workdir.as_deref().unwrap_or("~");
    let mut each = Vec::new();
    if let Some(state) = &ctx.state {
        each.push(Line::new().link(&href_at(base, state), "state.md"));
    }
    each.push(Line::new().link(&format!("{base}{}", Tab::Harness.path()), "Harness"));
    each.push(Line::new().link(&href_at(base, workdir), "workdir"));
    if !ctx.views.is_empty() {
        let n = ctx.views.len();
        each.push(Line::new().link("#context-files", &format!("files in context ({n})")));
    }
    let links = each.into_iter().reduce(|a, b| a.text(", ").then(&b)).unwrap_or_default();
    // Two groups that wrap apart: where the page is, and where it goes.
    let path = phrase(None, Look::Plain, &Line::new().text("Path: ").code_of(Some("path"), shown));
    let go = phrase(None, Look::Plain, &Line::new().text("Go to: ").then(&links));
    let body = path.then(&go).then(&inline::tone("Read only.", Tone::Gray));
    format!("{}\n", fields::bar(Some("shortcuts"), &body))
}

/// The files in the agent's context, a table of their paths, each a link;
/// nothing when there are none.
fn in_context(base: &str, ctx: &Context) -> String {
    if ctx.views.is_empty() {
        return String::new();
    }
    let head = Line::new().text(&format!("Files in context ({})", ctx.views.len()));
    let rows = ctx.views.keys().map(|p| Row::new().cell(inline::link(&href_at(base, p), p)));
    let table = Table::new(None).col("Path", Shown::Code).rows(rows);
    let heading = block::heading(Some("context-files"), Show::All, &head);
    heading.then(&table.render()).into_string()
}

/// The path, each ancestor a link.
fn crumbs(base: &str, path: &str) -> Line {
    let mut out = Line::new().link(&href_at(base, "/"), "/");
    let mut at = String::new();
    for (i, part) in path.split('/').filter(|p| !p.is_empty()).enumerate() {
        if i > 0 {
            out = out.text("/");
        }
        at.push('/');
        at.push_str(part);
        out = out.link(&href_at(base, &at), part);
    }
    out
}

fn time(mtime_ns: i64) -> String {
    timefmt::absolute(Timestamp(mtime_ns / 1_000_000), &Zone::utc())
}

/// A size as the index shows it: bytes below 1 KiB, else one decimal of
/// `K`, `M` or `G` (1024 based): `512`, `6.1K`.
fn short_size(bytes: u64) -> String {
    let mut n = bytes;
    let mut unit = "";
    let mut tenths = 0;
    for u in ["K", "M", "G"] {
        if n < 1024 {
            break;
        }
        tenths = (n % 1024) * 10 / 1024;
        n /= 1024;
        unit = u;
    }
    if unit.is_empty() { n.to_string() } else { format!("{n}.{tenths}{unit}") }
}

/// `n` with a comma every three digits: `14,902`.
pub(super) fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// The agent's view of a file: `current` green, `stale` amber, else empty.
fn mark(m: Option<files::Mark>) -> Value {
    m.map_or_else(
        || Value::from(""),
        |m| {
            let tone = match m {
                files::Mark::Current => Tone::Green,
                files::Mark::Stale => Tone::Amber,
            };
            inline::tone(m.as_str(), tone).into()
        },
    )
}

/// What an entry is: `dir` blue, `link` and `other` gray, `file` plain.
fn kind(k: Kind) -> Value {
    match k {
        Kind::Dir => inline::tone("dir", Tone::Blue).into(),
        Kind::Symlink => inline::tone("link", Tone::Gray).into(),
        Kind::Other => inline::tone("other", Tone::Gray).into(),
        Kind::File => Value::from("file"),
    }
}

/// The directory index (artboard `Files`): a grid table, `../` first,
/// then the directories, then the rest.
fn listing(base: &str, l: &Listing, ctx: &Context, dir_max: u32) -> String {
    let dir = if l.path.ends_with('/') { l.path.clone() } else { format!("{}/", l.path) };
    let mut rows = Vec::new();
    let parent = std::path::Path::new(&l.path).parent();
    if let Some(up) = parent.and_then(|p| p.to_str()) {
        let up = inline::link(&href_at(base, up), "../");
        rows.push(Row::new().cell(up).cell(kind(Kind::Dir)).cell(None::<&str>));
    }
    // Directories first, then the rest, each by name as listed.
    let mut entries: Vec<_> = l.entries.iter().collect();
    entries.sort_by_key(|e| e.kind != Kind::Dir);
    let mut marks = false;
    for e in entries {
        let full =
            if l.path == "/" { format!("/{}", e.name) } else { format!("{}/{}", l.path, e.name) };
        let (shown, size) = match (e.kind, &e.target) {
            (Kind::Dir, _) => (format!("{}/", e.name), None),
            (_, Some(t)) => (format!("{} -> {t}", e.name), Some(short_size(e.size))),
            _ => (e.name.clone(), Some(short_size(e.size))),
        };
        let view = (e.kind == Kind::File)
            .then(|| ctx.views.get(&full).map(|v| files::mark(v, e.size, e.mtime, None)))
            .flatten();
        marks |= view.is_some();
        rows.push(
            Row::new()
                .cell(inline::link(&href_at(base, &full), &shown))
                .cell(kind(e.kind))
                .cell(size)
                .cell(time(e.mtime))
                .cell(e.mode.as_str())
                .cell(mark(view)),
        );
    }
    let table = Table::new(Some("files"))
        .stack()
        .col("Name", Shown::Ident)
        .col("Type", Shown::Status)
        .col("Size", Shown::Num)
        .col("Modified", Shown::Time)
        .wide_col("Mode", Shown::Ident);
    // The agent's view only when it saw a file here: else a column of blanks.
    let table = if marks { table.col("In context", Shown::Status) } else { table };
    let table = table.empty("Empty.").rows(rows);
    let mut out = format!("{}{}", block::h2(&format!("Index of {dir}")), table.render());
    if l.entries.is_empty() && parent.is_some() {
        out.push_str(ui::empty(None, "Empty.").as_str());
    }
    let n = l.entries.len();
    let how = format!(
        "Listing via fleetd over exe.dev ssh, as the agent user. {n} {}.",
        if n == 1 { "entry" } else { "entries" }
    );
    out.push_str(para(None, Look::Hint, &Line::new().text(&how)).as_str());
    if l.truncated {
        let warn = format!("truncated: the first {dir_max} entries by name (dashboard.dir_max).");
        out.push_str(para(Some("truncated"), Look::Warn, &Line::new().text(&warn)).as_str());
    }
    out
}

/// A file (artboard `Files`): its details as a key-value list, then its text
/// with line numbers in a log block.
fn content(c: &Content, ctx: &Context) -> String {
    let name = c.path.rsplit('/').next().filter(|n| !n.is_empty()).unwrap_or(&c.path);
    let view = ctx.views.get(&c.path).map(|v| files::mark(v, c.size, c.mtime, Some(&c.sha256)));
    let mut size = format!("{} bytes", grouped(c.size));
    if let (Some(text), false) = (&c.text, c.truncated) {
        let n = text.lines().count();
        let _ = write!(size, ", {} line{}", grouped(n as u64), if n == 1 { "" } else { "s" });
    }
    let git = c.git.as_ref().map(|g| {
        let short = g.commit.get(..7).unwrap_or(&g.commit);
        format!("commit {short}, {}", if g.dirty { "dirty" } else { "clean" })
    });
    let seen = match view {
        Some(m) => {
            let (tone, what) = match m {
                files::Mark::Current => (Tone::Green, ": as the agent last saw it"),
                files::Mark::Stale => (Tone::Amber, ": changed since the agent saw it"),
            };
            inline::tone(m.as_str(), tone).then(&Html::text(what))
        }
        None => inline::tone("not in its context", Tone::Gray),
    };
    let details = KeyValues::new(Some("file-meta")).items([
        Item::new("Path", Shown::Code, c.path.as_str()),
        Item::new("Size", Shown::Status, size),
        Item::new("Modified", Shown::Time, time(c.mtime)),
        Item::new("sha256", Shown::Code, c.sha256.as_str()),
        Item::new("Git", Shown::Status, git),
        Item::new("Agent's view", Shown::Prose, seen),
    ]);
    let mut out = format!("{}{}", block::h2(name), details.render());
    if c.truncated {
        let shown = c.text.as_ref().map_or(0, String::len);
        let warn =
            format!("truncated: the first {shown} of {} bytes (dashboard.file_max).", c.size);
        out.push_str(para(Some("truncated"), Look::Warn, &Line::new().text(&warn)).as_str());
    }
    if let Some(text) = &c.text {
        let lines = text.lines().map(|l| (Mark::Plain, l));
        out.push_str(log::plain("file-text", "File content", true, lines).as_str());
    } else {
        let line = Line::new().text("A binary file: no text.");
        out.push_str(ui::notice::note(Some("file-text"), &line).as_str());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_are_short_and_byte_counts_grouped() {
        let cases = [(0, "0"), (1023, "1023"), (1024, "1.0K"), (6246, "6.0K"), (14_950, "14.5K")];
        for (n, want) in cases {
            assert_eq!(short_size(n), want, "{n}");
        }
        assert_eq!(short_size(3 * 1024 * 1024 + 512 * 1024), "3.5M");
        assert_eq!(short_size(5 << 40), "5120.0G");
        for (n, want) in [(0, "0"), (999, "999"), (14_902, "14,902"), (1_234_567, "1,234,567")] {
            assert_eq!(grouped(n), want, "{n}");
        }
    }

    #[test]
    fn a_file_shows_its_lines_numbered_its_git_commit_and_no_view() {
        let c = Content {
            path: "/w/a.md".into(),
            size: 14_902,
            mtime: 0,
            sha256: daffy_core::Hash::of(b"x"),
            git: Some(daffy_core::tools::GitInfo { commit: "fdc6eda91".into(), dirty: false }),
            binary: false,
            truncated: false,
            text: Some("# a\n\n<b>\n".into()),
        };
        let html = content(&c, &Context::default());
        for part in [
            "<h2>a.md</h2>",
            "<dt>Size</dt><dd class=\"st\">14,902 bytes, 3 lines</dd>",
            "<dt>Git</dt><dd class=\"st\">commit fdc6eda, clean</dd>",
            "<span class=\"gray\">not in its context</span>",
            "<div class=\"ln\"><span class=\"gray\">   2  </span></div>\n\
             <div class=\"ln\"><span class=\"gray\">   3  </span>&lt;b&gt;</div>",
        ] {
            assert!(html.contains(part), "{part}\n{html}");
        }
        assert!(!html.contains("truncated"), "{html}");
        let binary = Content { binary: true, text: None, git: None, ..c };
        let html = content(&binary, &Context::default());
        assert!(html.contains("<dd class=\"st\">14,902 bytes</dd>"), "{html}");
        assert!(
            html.contains("<div id=\"file-text\" class=\"box note\">A binary file: no text.</div>")
        );
        assert!(
            html.contains("<dt>Git</dt><dd class=\"st\"><span class=\"gray\">-</span></dd>"),
            "{html}"
        );
    }

    #[test]
    fn crumbs_link_each_ancestor() {
        let crumbs = |b, p| Html::from(crumbs(b, p)).into_string();
        assert_eq!(crumbs("/agents/pm", "/"), "<a href=\"/agents/pm/context/files?path=/\">/</a>");
        assert_eq!(
            crumbs("/agents/pm", "/w/a b"),
            "<a href=\"/agents/pm/context/files?path=/\">/</a>\
             <a href=\"/agents/pm/context/files?path=/w\">w</a>/\
             <a href=\"/agents/pm/context/files?path=/w/a%20b\">a b</a>"
        );
    }
}

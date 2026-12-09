//! The agent's Context page (`fleetd/dashboard.md`, "Context page"),
//! `GET /agents/<a>/context?before=<seq>` (artboard `Context`): what the
//! model gets in its next request, and how full it is. The reads are
//! `daffy_core::fleet::dashboard::context_view` and `tail`: the request now
//! by part (a context function's system blocks as their own rows), the
//! tail's blocks (`before` pages back), compaction, the prefix inputs the
//! next compaction changes, `state.md` from the replica, the files in view,
//! and the "Definition fields" of Context. Each is a part of the page's
//! stream. The files page (`files`) is under it.

use daffy_core::control::ErrorBody;
use daffy_core::fleet::FleetDb;
use daffy_core::fleet::dashboard::{self as core, ContextView, Primitive, Subject, TailBlock};
use daffy_core::tools::FileView;
use daffy_core::{Seq, Timestamp, timefmt};

use super::charts;
use super::files::{grouped, href_at as file_href};
use super::heads::Tab;
use super::overview::cells::{size, tokens};
use super::pages::{AgentPage, Pairs};
use super::primitives::{self, Opened};
use super::ui::block::{Show, folded, h2, section};
use super::ui::inline::{self, Tone, link, tone};
use super::ui::kv::{Item, KeyValues};
use super::ui::notice::{Line, Look, para};
use super::ui::table::{Row, Table};
use super::ui::{self, Html, Kind, Value};
use super::who;
use crate::Fleet;

/// The Context page.
pub(super) const PAGE: AgentPage = AgentPage {
    tab: Tab::Context,
    main,
    parts: &["context-note", "request", "tail", "compaction", "next", "state", "in-view", "fields"],
    controls: false,
    follow: None,
};

/// The width of the tail's first line, in characters.
const FIRST_LINE: usize = 120;
/// The longest part text the Request table shows as it is, unclosed.
const SHORT_PART: usize = 60;

/// The files "Files in view" lists before the rest are folded: the side
/// pane's block stays under a screen.
const IN_VIEW: usize = 10;

fn main(fleet: &Fleet, db: &FleetDb, s: &Subject, q: &Pairs) -> Result<Option<String>, ErrorBody> {
    let Some(mut main) = who::head(fleet, db, s, Tab::Context)? else { return Ok(None) };
    let opened = primitives::open(fleet, s.clone())?;
    let before = q.iter().find(|(k, _)| k == "before").and_then(|(_, v)| v.parse().ok()).map(Seq);
    let page = ui::page_rows(fleet.settings());
    let fields = primitives::fields(db, opened.as_ref(), Primitive::Context)?;
    let Some(o) = &opened else {
        let line = Line::new().text("No definition loaded yet.");
        main.push_str(ui::notice::status(Some("context-note"), &line).as_str());
        main.push_str(fields.as_str());
        return Ok(Some(main));
    };
    // No head yet: no request, so no tail to render.
    let read = || {
        let def = &o.effective.def;
        let v = core::context_view(&o.store, def)?;
        let tail = match v.start {
            Some(_) => core::tail(&o.store, def, before, page)?,
            None => Vec::new(),
        };
        Ok::<_, core::ViewError>((v, tail))
    };
    match read() {
        Ok((v, tail)) => {
            let at = At { s, now: fleet.clock().now(), running: o.effective.version() };
            let replica = o.store.db();
            let range = (Tab::Context, charts::range_of(q));
            let rows = charts::primitive(fleet, db, s, replica, range, |r| {
                charts::context::rows(replica, &v, r)
            })?;
            let tail = Tail { blocks: &tail, before, page };
            main.push_str(&page_body(&at, o, &v, &tail, (&rows, &fields)));
        }
        Err(e) => {
            let note = ui::notice::refusal(Some("context-note"), &primitives::view_body(&e));
            main.push_str(note.as_str());
            main.push_str(fields.as_str());
        }
    }
    Ok(Some(main))
}

/// What every part needs: whose page, the time, its running version.
struct At<'a> {
    s: &'a Subject,
    now: Timestamp,
    running: Option<u64>,
}

impl At<'_> {
    /// A link to the subject's event `seq`.
    fn event(&self, seq: Seq) -> Html {
        link(&format!("{}/events/{seq}", who::base(self.s)), &seq.to_string())
    }
}

/// One page of the tail's blocks.
struct Tail<'a> {
    blocks: &'a [TailBlock],
    before: Option<Seq>,
    page: u32,
}

/// The page below the menu: the note and the charts, then the request,
/// the tail, `state.md` and `fields` (each can be longer than a screen:
/// an identity can be kilobytes) beside the short ones: compaction, the
/// next compaction and the files in view (artboard `Context`).
fn page_body(
    at: &At<'_>,
    o: &Opened,
    v: &ContextView,
    tail: &Tail<'_>,
    (charts, fields): (&str, &Html),
) -> String {
    let mut out = note(at, v);
    out.push_str(charts);
    let workdir = o.effective.def.tools.workdir.to_string_lossy();
    let left: Html =
        [request(v), tail_log(at, tail), state(at, v), fields.clone()].into_iter().collect();
    let right = compaction(at, v).then(&next(at, v)).then(&in_view(at.s, v, &workdir));
    out.push_str(ui::two_pane(&left, &right).as_str());
    out
}

fn note(at: &At<'_>, v: &ContextView) -> String {
    let mut line = Line::new().text(&format!("What {}'s next request sends: ", who::name(at.s)));
    line = match &v.start {
        Some(s) => line
            .code("build")
            .text(" at the replica's head (seq ")
            .link(&format!("{}/events/{}", who::base(at.s), s.seq), &s.seq.to_string())
            .text(")"),
        None => line.text("nothing yet: no compaction has set a head"),
    };
    line = line
        .text(", read only. No model call. Tokens are estimates (")
        .code("bytes / provider.bytes_per_token")
        .text("); the total is ")
        .code("context::size()")
        .text(", the number compaction checks.");
    if v.function {
        line = line
            .text(" The system blocks are the context function's (")
            .code("context.js")
            .text("), rendered at the head's compaction.");
    }
    ui::notice::status(Some("context-note"), &line).into_string()
}

/// "Request now": one row per part, each opening to its text, then the
/// total. On a phone: Part, Tokens and Text.
fn request(v: &ContextView) -> Html {
    let ttl = v.cache_ttl.as_deref().unwrap_or("-");
    let mut breakpoints = 0;
    let mut rows: Vec<Row> = v
        .parts
        .iter()
        .map(|p| {
            let system = !matches!(p.name.as_str(), "tools" | "tail" | "envelope");
            let mut name = Html::text(&p.name);
            if v.function && system {
                name = name.then(&inline::tone(" (context.js)", Tone::Gray));
            }
            let breakpoint = p.breakpoint.then(|| {
                breakpoints += 1;
                let rolling = if p.name == "tail" { ", rolling" } else { "" };
                format!("{breakpoints} ({ttl}{rolling})")
            });
            let (changes, text) = match p.name.as_str() {
                "tail" => ("each step appends", inline::link("#tail", "the blocks below")),
                "envelope" if p.text.is_empty() => {
                    ("each delivery", inline::tone("none pending", Tone::Gray))
                }
                "envelope" => ("each delivery", part_text(&p.text)),
                _ => ("compaction only", part_text(&p.text)),
            };
            Row::new()
                .cell(name)
                .cell(grouped(p.bytes))
                .cell(tokens(p.tokens))
                .cell(breakpoint.unwrap_or_default())
                .cell(changes)
                .cell(text)
        })
        .collect();
    rows.push(Row::new().cell("total").cell("").cell(tokens(v.tokens)));
    let table = Table::new(Some("request"))
        .col("Part", Kind::Ident)
        .wide_col("Bytes", Kind::Num)
        .col("Tokens", Kind::Num)
        .wide_col("Breakpoint", Kind::Status)
        .wide_col("Changes when", Kind::Status)
        .col("Text", Kind::Code)
        .rows(rows);
    h2("Request now").then(&table.render())
}

/// A part's text as the Text cell shows it: one line of at most
/// [`SHORT_PART`] characters as it is (`(state.md is empty)`), since a
/// `show` over it would only add a line (daffy-2bacd4); else closed
/// behind `show`.
fn part_text(text: &str) -> Html {
    if text.chars().count() <= SHORT_PART && !text.contains('\n') {
        Html::text(text)
    } else {
        ui::json::stored_closed(text)
    }
}

/// "Tail": its blocks newest first, one line each, with paging.
fn tail_log(at: &At<'_>, t: &Tail<'_>) -> Html {
    let mut out = h2("Tail");
    if t.blocks.is_empty() && t.before.is_none() {
        return out.then(&ui::empty(Some("tail"), "The tail is empty."));
    }
    let base = who::base(at.s);
    let rows = t.blocks.iter().map(|b| {
        let line: String = b.first_line.chars().take(FIRST_LINE).collect();
        Row::new()
            .cell(link(&format!("{base}/events/{}", b.seq), &b.seq.to_string()))
            .cell(format!("{:?}", b.role).to_lowercase())
            .cell(b.block.clone())
            .cell(tokens(b.tokens))
            .cell(line)
    });
    let table = Table::new(Some("tail"))
        .stack()
        .col("Seq", Kind::Ident)
        .wide_col("Role", Kind::Ident)
        .col("Block", Kind::Ident)
        .wide_col("Tokens", Kind::Num)
        .col("First line", Kind::Code)
        .empty("No older blocks.")
        .rows(rows)
        .render();
    out.push(&table);
    let here = who::href(at.s, Tab::Context);
    let older = t.blocks.last().filter(|_| t.blocks.len() >= t.page as usize);
    let older = older.map(|last| format!("{here}?before={}", last.seq));
    let newest = t.before.is_some().then_some(here.as_str());
    out.then(&ui::pager_links(newest, older.as_deref()))
}

/// "Compaction": tokens now against the thresholds, the head, failures
/// since and a running compaction.
fn compaction(at: &At<'_>, v: &ContextView) -> Html {
    let percent = (v.tokens * 100).checked_div(v.compact_at).unwrap_or(0);
    let head = v.start.as_ref().map_or_else(
        || tone("none: no compaction yet", Tone::Gray),
        |h| {
            let age = timefmt::relative(h.ts, at.now);
            let moved = h.tokens.map_or_else(String::new, |t| {
                format!(", {} \u{2192} {}", tokens(t.before), tokens(t.after))
            });
            at.event(h.seq).then(&Html::text(&format!(", {}, {age}{moved}", h.reason)))
        },
    );
    let failures: Value = match v.failures {
        0 => "0".into(),
        n => tone(&n.to_string(), Tone::Red).into(),
    };
    let running = v.running.map_or_else(
        || tone("no", Tone::Gray),
        |s| tone("started at", Tone::Amber).then(&Html::text(" ")).then(&at.event(s)),
    );
    let now = format!(
        "{} of compact_at {} ({percent}%), max {}",
        tokens(v.tokens),
        tokens(v.compact_at),
        tokens(v.max_tokens)
    );
    let list = KeyValues::new(Some("compaction")).items([
        Item::new("Tokens now", Kind::Prose, now),
        Item::new("Head", Kind::Prose, head),
        Item::new("keep_tokens", Kind::Status, tokens(v.keep_tokens)),
        Item::new("Failures since", Kind::Status, failures),
        Item::new("Running", Kind::Status, running),
    ]);
    h2("Compaction").then(&list.render())
}

/// "Next compaction" (`next`): each prefix input the running definition
/// changes, its value in the prefix and, amber under it, the value the next
/// compaction writes; both clamped (an identity can be kilobytes). A
/// subsession's seeded prefix has no version: its parent rendered it.
fn next(at: &At<'_>, v: &ContextView) -> Html {
    let from = match v.prefix_version.as_deref() {
        None => "prefix of -".to_owned(),
        Some("") => "prefix seeded by the parent".to_owned(),
        Some(version) => format!("prefix of {version}"),
    };
    let to = at.running.map_or_else(|| "-".to_owned(), |n| format!("v{n}"));
    let items = v.next.iter().map(|n| {
        Item::new(n.input, Kind::Prose, n.head.as_str())
            .note(format!("{from}, running {to}"))
            .changed(n.next.as_str())
    });
    let list = KeyValues::new(Some("next")).empty("The prefix is up to date.").items(items);
    h2("Next compaction").then(&list.render())
}

/// `state.md`: its path, size against `limits.state_bytes`, last change
/// and a preview of its text (the whole is a click away, and its file a
/// link), from the replica.
fn state(at: &At<'_>, v: &ContextView) -> Html {
    let state = |body: &Html| h2("state.md").then(&section(Some("state"), Show::All, body));
    let Some(s) = &v.state else {
        let line = Line::new().code(&v.state_path).text(": no version yet.");
        return state(&para(None, Look::Hint, &line));
    };
    let bytes = format!("{} of state_bytes {}", size(s.size), size(s.limit));
    let bytes = if s.size > s.limit {
        Line::new().tone(&bytes, Tone::Red)
    } else {
        Line::new().text(&bytes)
    };
    let mut line = Line::new()
        .code(&v.state_path)
        .text(", ")
        .then(&bytes)
        .text(", changed at seq ")
        .markup(&at.event(s.seq))
        .text(&format!(" ({}) {}.", s.cause, timefmt::relative(s.ts, at.now)));
    if who::has_files(at.s) {
        line = line.text(" ").link(&file_href(&who::base(at.s), &v.state_path), "Open in Files");
    }
    let line = para(None, Look::Small, &line);
    // An empty state.md has no text to preview: no empty box under its line.
    if s.text.is_empty() {
        return state(&line);
    }
    state(&line.then(&ui::text::code_preview(&s.text)))
}

/// "Files in view": each file of the context with the seq of its view and
/// its size then, and the link to browse the workdir. Whether a file is
/// `current` or `stale` needs the VM: the files page shows it. A call
/// has no files page (its VM is gone): its paths are text. A side block:
/// the first [`IN_VIEW`] files, the rest folded under them.
fn in_view(s: &Subject, v: &ContextView, workdir: &str) -> Html {
    let base = who::base(s);
    let files = who::has_files(s);
    let browse = Line::new()
        .link(&file_href(&base, workdir), &format!("browse {workdir}"))
        .text("; the files page marks each ")
        .code("current")
        .text(" or ")
        .code("stale")
        .text(".");
    if v.views.is_empty() {
        let mut line = Line::new().tone("None.", Tone::Gray);
        if files {
            line = line.text(" ").then(&browse);
        }
        return h2("Files in view").then(&para(Some("in-view"), Look::Plain, &line));
    }
    let table = |id: Option<&str>, views: &[(&String, &FileView)]| {
        let rows = views.iter().map(|(path, view)| {
            let seen = v
                .seen
                .get(*path)
                .map(|seq| link(&format!("{base}/events/{seq}"), &seq.to_string()));
            let path_cell =
                if files { link(&file_href(&base, path), path) } else { Html::text(path) };
            Row::new().cell(path_cell).cell(seen).cell(size(view.size))
        });
        Table::new(id)
            .col("Path", Kind::Code)
            .col("View", Kind::Ident)
            .col("Size", Kind::Num)
            .rows(rows)
            .render()
    };
    let all: Vec<_> = v.views.iter().collect();
    let (shown, rest) = all.split_at(all.len().min(IN_VIEW));
    let mut out = h2("Files in view").then(&table(Some("in-view"), shown));
    if !rest.is_empty() {
        out.push(&folded(&format!("{} more files", rest.len()), false, &table(None, rest)));
    }
    let browse = if files { para(None, Look::Plain, &browse) } else { Html::default() };
    out.then(&browse)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use daffy_core::Hash;
    use daffy_core::log::payloads::FileHash;

    use super::*;

    fn pm() -> Subject {
        Subject { agent: daffy_core::fleet::AgentName::parse("pm").unwrap(), child: None }
    }

    /// A Context page's data with `n` files in view.
    fn viewing(n: u64) -> ContextView {
        let path = |i: u64| format!("/w/f{i:02}.rs");
        let view = |i: u64| FileView {
            path: PathBuf::from(path(i)),
            hash: FileHash::Content(Hash::of(b"x")),
            size: 1,
            mtime: 0,
            git: None,
        };
        ContextView {
            head: Seq(1),
            start: None,
            parts: Vec::new(),
            function: false,
            cache_ttl: None,
            tokens: 0,
            compact_at: 0,
            max_tokens: 0,
            keep_tokens: 0,
            failures: 0,
            running: None,
            prefix_version: None,
            next: Vec::new(),
            state: None,
            state_path: "~/state.md".into(),
            views: (1..=n).map(|i| (path(i), view(i))).collect(),
            seen: (1..=n).map(|i| (path(i), Seq(i))).collect::<BTreeMap<_, _>>(),
        }
    }

    #[test]
    fn files_in_view_lists_ten_and_folds_the_rest_under_them() {
        let html = in_view(&pm(), &viewing(12), "/w").into_string();
        let (shown, rest) = html.split_once("<details class=\"more\">").unwrap();
        assert_eq!(shown.matches("<tr>").count(), 11, "a head and ten files: {shown}");
        assert!(shown.contains("f10.rs") && !shown.contains("f11.rs"), "{shown}");
        assert!(rest.starts_with("<summary>2 more files</summary>"), "{rest}");
        assert!(rest.contains("f11.rs") && rest.contains("f12.rs"), "nothing is left out");
        assert!(html.ends_with("browse /w</a>; the files page marks each <code>current</code> or <code>stale</code>.</p>\n"), "{html}");
        let ten = in_view(&pm(), &viewing(10), "/w").into_string();
        assert!(!ten.contains("<details"), "{ten}");
    }

    #[test]
    fn a_path_in_view_is_code_so_it_wraps_in_a_narrow_pane() {
        let html = in_view(&pm(), &viewing(12), "/w").into_string();
        assert_eq!(html.matches("<td class=\"code\"><a href=").count(), 12, "{html}");
        assert!(!html.contains("<td class=\"id\"><a href=\"/agents/pm/context/files"), "{html}");
    }
}

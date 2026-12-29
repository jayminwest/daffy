//! `GET /releases`: the changelog, for people (`fleetd/dashboard.md`,
//! "Pages"). The build fleetd runs, the build each agent last started
//! with, then every release of the repository's `CHANGELOG.md`, which
//! `include_str!` builds into fleetd. Its `##` headings are a release (its
//! version and date), its `###` headings a category (`Added`, `Fixed`, …)
//! and its bullets the items, a bullet's indented lines joined to it.
//! Bold, code and links of an item are read as such, and every text goes
//! through `html::escape` (`ui::notice::Line`): the page holds no markup
//! of the changelog's. A read-only page: no form, no post. `/changelog`
//! is its alias (`moved`).

use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::Response;
use daffy_core::control::ErrorBody;
use daffy_core::fleet::definitions as defs;
use daffy_core::fleet::supervision as sup;
use daffy_core::fleet::{AgentName, FleetDb};
use daffy_core::replica;

use super::ui::block::{Show, h1, h2, heading, list, section};
use super::ui::inline::{Tone, link, tone};
use super::ui::kv::{Item, KeyValues};
use super::ui::notice::{Line, Look, para};
use super::ui::table::{Row, RowState, Table};
use super::ui::{Html, Kind};
use super::{Dash, agent_href, views};
use crate::Fleet;
use crate::features::auth::Operator;
use crate::fleet::error_body;

/// The repository's changelog, built into fleetd: this file is five
/// directories below the repository's root.
const CHANGELOG: &str = include_str!("../../../../../CHANGELOG.md");

/// The changelog: its intro's paragraphs, then its releases, newest first.
#[derive(Debug, Default)]
struct Changelog {
    intro: Vec<String>,
    releases: Vec<Release>,
}

/// One release: `Unreleased`, or a version and the date it was cut.
#[derive(Debug)]
struct Release {
    version: String,
    date: Option<String>,
    sections: Vec<Category>,
}

/// One category of a release (`Added`, `Changed`, `Fixed`, `Security`, …)
/// and its items.
#[derive(Debug, Default)]
struct Category {
    name: String,
    items: Vec<String>,
}

impl Release {
    /// The release a `## ` heading names: `[Unreleased]`, or
    /// `[0.1.0] - 2026-12-04` with its date.
    fn new(heading: &str) -> Self {
        let heading = heading.trim();
        let (version, rest) = match heading.strip_prefix('[').and_then(|h| h.split_once(']')) {
            Some((version, rest)) => (version.trim(), rest.trim()),
            None => (heading, ""),
        };
        let date = rest.strip_prefix('-').map(str::trim).filter(|d| !d.is_empty());
        Self { version: version.to_owned(), date: date.map(str::to_owned), sections: Vec::new() }
    }
}

/// The changelog `md` names: its intro, and its releases with their
/// categories and items.
fn parse(md: &str) -> Changelog {
    let mut parser = Parser::default();
    for line in md.lines() {
        parser.line(line);
    }
    parser.finish();
    parser.changelog
}

/// The parser's state between two lines: the release, the category and the
/// item under way, and the intro paragraph being read.
#[derive(Debug, Default)]
struct Parser {
    changelog: Changelog,
    release: Option<Release>,
    category: Option<Category>,
    item: Option<String>,
    intro: String,
}

impl Parser {
    /// One line of the markdown: a heading starts a release or a category,
    /// a bullet an item, an indented line continues the item, and a line
    /// before the first release is the intro's.
    fn line(&mut self, raw: &str) {
        let line = raw.trim_end();
        if let Some(title) = line.strip_prefix("## ") {
            self.start_release(title);
        } else if let Some(title) = line.strip_prefix("### ") {
            self.start_category(title);
        } else if let Some(text) = line.strip_prefix("- ") {
            self.start_item(text);
        } else if line.trim().is_empty() || line.starts_with("# ") {
            self.end_item();
            self.end_intro();
        } else if raw.starts_with(' ') {
            self.continue_item(line);
        } else {
            self.intro_line(line);
        }
    }

    /// A `## ` heading: the release it names starts.
    fn start_release(&mut self, title: &str) {
        self.finish();
        self.release = Some(Release::new(title));
    }

    /// A `### ` heading: a category of the release under way starts.
    fn start_category(&mut self, title: &str) {
        self.end_item();
        self.end_category();
        if self.release.is_some() {
            let name = title.trim().to_owned();
            self.category = Some(Category { name, items: Vec::new() });
        }
    }

    /// A `- ` bullet: the item it starts, in a category of the release
    /// under way.
    fn start_item(&mut self, text: &str) {
        self.end_item();
        if self.release.is_some() {
            self.category.get_or_insert_with(Category::default);
            self.item = Some(text.trim().to_owned());
        }
    }

    /// An indented line: the rest of the item under way.
    fn continue_item(&mut self, line: &str) {
        if let Some(item) = &mut self.item {
            item.push(' ');
            item.push_str(line.trim());
        }
    }

    /// A line before the first release: the rest of the intro paragraph
    /// under way.
    fn intro_line(&mut self, line: &str) {
        if self.release.is_some() {
            return;
        }
        if !self.intro.is_empty() {
            self.intro.push(' ');
        }
        self.intro.push_str(line.trim());
    }

    /// The end of the document: the item, the category, the release and the
    /// intro paragraph under way.
    fn finish(&mut self) {
        self.end_item();
        self.end_category();
        self.end_release();
        self.end_intro();
    }

    /// The item under way, added to its category.
    fn end_item(&mut self) {
        if let (Some(text), Some(category)) = (self.item.take(), self.category.as_mut()) {
            category.items.push(text);
        }
    }

    /// The category under way, added to its release.
    fn end_category(&mut self) {
        if let Some(category) = self.category.take()
            && let Some(release) = self.release.as_mut()
        {
            release.sections.push(category);
        }
    }

    /// The release under way, added to the changelog.
    fn end_release(&mut self) {
        if let Some(release) = self.release.take() {
            self.changelog.releases.push(release);
        }
    }

    /// The intro paragraph under way, if it has text.
    fn end_intro(&mut self) {
        if !self.intro.is_empty() {
            self.changelog.intro.push(std::mem::take(&mut self.intro));
        }
    }
}

/// One run of a line of an item: its text, bold, code or link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Run<'a> {
    Text(&'a str),
    Bold(&'a str),
    Code(&'a str),
    Link { text: &'a str, href: &'a str },
}

/// The runs of `md`: `**bold**`, `` `code` `` and `[text](href)`, and the
/// text between them. A marker with no pair is text, as written.
fn runs(md: &str) -> Vec<Run<'_>> {
    let mut out = Vec::new();
    let mut rest = md;
    while let Some(at) = rest.find(['*', '`', '[']) {
        if at > 0 {
            out.push(Run::Text(&rest[..at]));
        }
        let (run, after) = run_at(&rest[at..]);
        out.push(run);
        rest = after;
    }
    if !rest.is_empty() {
        out.push(Run::Text(rest));
    }
    out
}

/// The run at the start of `s`, which starts with a marker, and what
/// follows it. It takes the marker, so [`runs`] moves on.
fn run_at(s: &str) -> (Run<'_>, &str) {
    let Some(c) = s.chars().next() else {
        return (Run::Text(""), "");
    };
    let tail = &s[c.len_utf8()..];
    if c == '*' {
        return bold_at(tail);
    }
    if c == '`' {
        return code_at(tail);
    }
    match link_at(tail) {
        Some((text, href, after)) => (Run::Link { text, href }, after),
        None => (Run::Text("["), tail),
    }
}

/// The bold run after a `*` (`tail` is what follows it): its inner text and
/// what follows it, or the `*` as text.
fn bold_at(tail: &str) -> (Run<'_>, &str) {
    let Some((inner, after)) = tail.strip_prefix('*').and_then(|t| t.split_once("**")) else {
        return (Run::Text("*"), tail);
    };
    (Run::Bold(inner), after)
}

/// The code run after a backtick (`tail` is what follows it): its inner
/// text and what follows it, or the backtick as text.
fn code_at(tail: &str) -> (Run<'_>, &str) {
    let Some((inner, after)) = tail.split_once('`') else {
        return (Run::Text("`"), tail);
    };
    (Run::Code(inner), after)
}

/// `text](href)` after a `[`: the link's text, its href, and what follows.
fn link_at(s: &str) -> Option<(&str, &str, &str)> {
    let (text, after) = s.split_once(']')?;
    let (href, rest) = after.strip_prefix('(')?.split_once(')')?;
    Some((text, href, rest))
}

/// One line of an item as a `Line`: its bold, code and links read as such,
/// every text escaped by [`Line`].
fn inline_line(md: &str) -> Line {
    runs(md).into_iter().fold(Line::new(), |line, run| match run {
        Run::Text(s) => line.text(s),
        Run::Bold(s) => bold(line, s),
        Run::Code(s) => line.code(s),
        Run::Link { text, href } => line.link(href, text),
    })
}

/// `line`, then `inner` in bold: a code span in it stays code, as `Line`
/// has no bold code.
fn bold(mut line: Line, inner: &str) -> Line {
    for (i, part) in inner.split('`').enumerate() {
        if part.is_empty() {
            continue;
        }
        line = if i % 2 == 1 { line.code(part) } else { line.bold(part) };
    }
    line
}

/// How an agent's build compares with fleetd's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Against {
    /// The same version, release or pre-release.
    Same,
    /// An older version: a definition field it does not know fails there.
    Older,
    /// A newer version, as while a deploy rolls out.
    Newer,
    /// No `agentd_started` yet, or a binary with no version in it.
    Unknown,
}

/// One agent's build: its name, the binary it last started with, and how
/// that compares with fleetd's.
#[derive(Debug)]
struct AgentBuild {
    agent: String,
    binary: Option<String>,
    against: Against,
}

/// How `binary` (such as `agentd 0.1.0 (a1b2c3d4e5f6)`) compares with
/// `ours`, fleetd's: by version, as a push's warning does.
fn compare(binary: Option<&str>, ours: Option<(u64, u64, u64, bool)>) -> Against {
    match (binary.and_then(defs::semver), ours) {
        (Some(theirs), Some(ours)) if theirs < ours => Against::Older,
        (Some(theirs), Some(ours)) if theirs > ours => Against::Newer,
        (Some(_), Some(_)) => Against::Same,
        _ => Against::Unknown,
    }
}

/// Every agent's build, from its replica.
fn builds(fleet: &Fleet, db: &FleetDb) -> Result<Vec<AgentBuild>, ErrorBody> {
    let ours = defs::semver(crate::BINARY);
    let names = sup::agents(db.db()).map_err(|e| error_body(&e))?;
    let mut out = Vec::with_capacity(names.len());
    for name in names.iter().filter_map(|n| AgentName::parse(n).ok()) {
        let agent = name.as_str();
        let path = replica::file(fleet.data(), agent);
        let binary = replica::binary(&path).map_err(|e| views::replica_body(agent, &e))?;
        let against = compare(binary.as_deref(), ours);
        out.push(AgentBuild { agent: agent.to_owned(), binary, against });
    }
    Ok(out)
}

/// The page's lead: what it shows, and the build fleetd runs.
fn lead() -> Line {
    Line::new()
        .text("fleetd runs ")
        .code(crate::VERSION)
        .text(". The build each agent last started with, then every release from the repository's ")
        .code("CHANGELOG.md")
        .text(".")
}

/// How many of `builds` compare with fleetd's as `against` says.
fn count_of(builds: &[AgentBuild], against: Against) -> String {
    builds.iter().filter(|b| b.against == against).count().to_string()
}

/// The running build: fleetd's version, and how many agents are on it.
fn running(builds: &[AgentBuild]) -> Html {
    let items = [
        Item::new("fleetd", Kind::Ident, crate::VERSION),
        Item::new("Agents", Kind::Num, builds.len().to_string()),
        Item::new("Same version", Kind::Num, count_of(builds, Against::Same)),
        Item::new("Older version", Kind::Num, count_of(builds, Against::Older)),
        Item::new("Newer version", Kind::Num, count_of(builds, Against::Newer)),
        Item::new("No build seen", Kind::Num, count_of(builds, Against::Unknown)),
    ];
    KeyValues::new(Some("releases-build")).items(items).render()
}

/// Each agent's build (`releases-agents`): its name, the binary it last
/// started with and whether that is older than fleetd's, its row amber.
fn builds_table(builds: &[AgentBuild]) -> Html {
    let rows = builds.iter().map(|b| {
        let (text, colour) = match b.against {
            Against::Same => ("same as fleetd", Tone::Green),
            Against::Older => ("older than fleetd", Tone::Amber),
            Against::Newer => ("newer than fleetd", Tone::Blue),
            Against::Unknown => ("-", Tone::Gray),
        };
        Row::new()
            .id(format!("build-{}", b.agent))
            .state((b.against == Against::Older).then_some(RowState::Warn))
            .cell(link(&agent_href(&b.agent), &b.agent))
            .cell(b.binary.as_deref())
            .cell(tone(text, colour))
    });
    Table::new(Some("releases-agents"))
        .stack()
        .col("Agent", Kind::Ident)
        .col("Build", Kind::Ident)
        .col("Against fleetd", Kind::Status)
        .empty("No agents.")
        .rows(rows)
        .render()
}

/// One release as a section: its version and date as the heading
/// (`release-<version>`), then each category's items.
fn card(release: &Release) -> Html {
    let id = format!("release-{}", release.version.to_lowercase());
    let mut title = Line::new().text(&release.version);
    if let Some(date) = &release.date {
        title = title.text(" ").gray(&Line::new().text(date));
    }
    let mut body = heading(Some(id.as_str()), Show::All, &title);
    for category in &release.sections {
        if !category.name.is_empty() {
            body.push(&para(None, Look::Plain, &Line::new().bold(&category.name)));
        }
        let items = category.items.iter().map(|item| inline_line(item.as_str()));
        body.push(&list(None, items));
    }
    section(None, Show::All, &body)
}

/// `GET /releases`'s `<main>`: the running build, the agents' builds, and
/// the changelog.
pub(super) fn main(fleet: &Fleet, db: &FleetDb) -> Result<String, ErrorBody> {
    let changelog = parse(CHANGELOG);
    let agent_builds = builds(fleet, db)?;
    let mut main = format!("{}{}", h1("Releases"), para(None, Look::Gray, &lead()));
    for paragraph in &changelog.intro {
        main.push_str(para(None, Look::Gray, &inline_line(paragraph)).as_str());
    }
    main.push_str(h2("Running build").then(&running(&agent_builds)).as_str());
    main.push_str(h2("Agent builds").then(&builds_table(&agent_builds)).as_str());
    for release in &changelog.releases {
        main.push_str(card(release).as_str());
    }
    Ok(main)
}

/// `GET /releases`.
pub(super) async fn page(
    State(d): State<Dash>,
    Operator(user): Operator,
    headers: HeaderMap,
) -> Response {
    d.list(&user, &headers, "/releases", "Releases", main).await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small changelog of every shape the parser reads.
    const SMALL: &str = "# Changelog

All notable changes are here. The format follows
[Keep a Changelog](https://keepachangelog.com/).

Entries lead with the area.

## [Unreleased]

### Added

- **fleetd**: a thing with `code` and a <tag>.
- second item, its text
  continued on a second line

### Fixed

- **dashboard**: a fix.

## [0.1.0] - 2026-12-04

### Security

- **vm**: nothing.
";

    /// The names of `release`'s categories, in order.
    fn sections(release: &Release) -> Vec<&str> {
        release.sections.iter().map(|c| c.name.as_str()).collect()
    }

    /// `release`'s category `name`, which every changelog here has.
    fn category<'a>(release: &'a Release, name: &str) -> &'a Category {
        release.sections.iter().find(|c| c.name == name).unwrap()
    }

    #[test]
    fn a_heading_or_a_bullet_before_the_first_release_is_no_release() {
        let changelog = parse(
            "# Changelog

Intro.

### Added

- early

## [0.1.0] - 2026-12-04

A paragraph in a release.

### Fixed

- one
",
        );
        assert_eq!(changelog.intro, ["Intro."]);
        assert_eq!(changelog.releases.len(), 1);
        assert_eq!(sections(&changelog.releases[0]), ["Fixed"]);
        assert_eq!(category(&changelog.releases[0], "Fixed").items, ["one"]);
    }

    #[test]
    fn the_changelog_parses_into_an_intro_releases_categories_and_items() {
        let changelog = parse(SMALL);
        assert_eq!(
            changelog.intro,
            [
                "All notable changes are here. The format follows \
                 [Keep a Changelog](https://keepachangelog.com/).",
                "Entries lead with the area.",
            ]
        );
        let versions: Vec<&str> = changelog.releases.iter().map(|r| r.version.as_str()).collect();
        assert_eq!(versions, ["Unreleased", "0.1.0"]);
        assert_eq!(changelog.releases[0].date, None);
        assert_eq!(changelog.releases[1].date.as_deref(), Some("2026-12-04"));
        assert_eq!(sections(&changelog.releases[0]), ["Added", "Fixed"]);
        assert_eq!(sections(&changelog.releases[1]), ["Security"]);
        let added = category(&changelog.releases[0], "Added");
        assert_eq!(added.items.len(), 2);
        assert_eq!(added.items[0], "**fleetd**: a thing with `code` and a <tag>.");
        // A bullet's indented lines are one item.
        assert_eq!(added.items[1], "second item, its text continued on a second line");
        assert_eq!(category(&changelog.releases[0], "Fixed").items, ["**dashboard**: a fix."]);
    }

    #[test]
    fn the_changelog_built_into_fleetd_parses() {
        let changelog = parse(CHANGELOG);
        assert_eq!(changelog.releases[0].version, "Unreleased");
        assert_eq!(changelog.releases[0].date, None);
        assert!(changelog.releases.len() > 1, "a dated release too");
        assert!(changelog.releases.iter().any(|r| r.date.is_some()), "a release with a date");
        assert!(!changelog.intro.is_empty(), "the intro's paragraphs");
        // One item a bullet: a bullet's continuation lines are joined to it,
        // never items of their own.
        let bullets = CHANGELOG.lines().filter(|l| l.starts_with("- ")).count();
        let mut items: Vec<&String> = Vec::new();
        for release in &changelog.releases {
            for category in &release.sections {
                assert!(!category.name.is_empty(), "a category with no name");
                items.extend(&category.items);
            }
        }
        assert_eq!(items.len(), bullets);
        assert!(bullets > 100, "{bullets} bullets");
        for item in items {
            assert!(!item.is_empty() && item.trim() == item.as_str(), "{item}");
            assert!(!item.starts_with('-'), "{item}");
        }
    }

    #[test]
    fn a_lines_bold_code_and_links_read_as_such_and_its_text_is_escaped() {
        let line = inline_line("**a** `b` [c](https://x.y/z?q=1&r=2) <d> & 'e'");
        assert_eq!(
            Html::from(line).as_str(),
            "<b>a</b> <code>b</code> <a href=\"https://x.y/z?q=1&amp;r=2\">c</a> \
             &lt;d&gt; &amp; &#39;e&#39;"
        );
    }

    #[test]
    fn a_marker_with_no_pair_is_text_and_a_code_span_in_bold_stays_code() {
        assert_eq!(Html::from(inline_line("**a and `b`")).as_str(), "**a and <code>b</code>");
        assert_eq!(Html::from(inline_line("`a")).as_str(), "`a");
        assert_eq!(
            Html::from(inline_line("[a] and [b](c)")).as_str(),
            "[a] and <a href=\"c\">b</a>"
        );
        assert_eq!(
            Html::from(inline_line("**a `b` c**")).as_str(),
            "<b>a </b><code>b</code><b> c</b>"
        );
    }

    #[test]
    fn a_build_is_compared_with_fleetds_by_version() {
        let ours = defs::semver("fleetd 0.1.0 (a1b2c3d4e5f6)");
        assert_eq!(ours, Some((0, 1, 0, true)));
        assert_eq!(compare(Some("agentd 0.1.0 (ffff)"), ours), Against::Same);
        assert_eq!(compare(Some("agentd 0.0.9 (ffff)"), ours), Against::Older);
        assert_eq!(compare(Some("agentd 0.2.0 (ffff)"), ours), Against::Newer);
        assert_eq!(compare(Some("agentd 0.2.0-rc.1"), ours), Against::Newer);
        assert_eq!(compare(Some("agentd 0.1.0-rc.1"), ours), Against::Older);
        assert_eq!(compare(Some("no version here"), ours), Against::Unknown);
        assert_eq!(compare(None, ours), Against::Unknown);
        assert_eq!(compare(Some("agentd 0.1.0"), None), Against::Unknown);
    }

    #[test]
    fn a_release_card_is_its_version_and_date_then_a_list_an_item() {
        let changelog = parse(SMALL);
        let html = card(&changelog.releases[1]).into_string();
        assert_eq!(
            html,
            "<div>\n<h2 id=\"release-0.1.0\">0.1.0 <span class=\"gray\">2026-12-04</span></h2>\n\
             <p><b>Security</b></p>\n<ul>\n<li><b>vm</b>: nothing.</li>\n</ul>\n</div>\n"
        );
        let html = card(&changelog.releases[0]).into_string();
        assert!(html.contains("<h2 id=\"release-unreleased\">Unreleased</h2>"), "{html}");
        assert!(html.contains("<p><b>Added</b></p>"), "{html}");
        assert!(html.contains("<li><b>fleetd</b>: a thing with <code>code</code>"), "{html}");
        assert!(html.contains("and a &lt;tag&gt;.</li>"), "{html}");
    }

    #[test]
    fn the_running_build_lists_fleetds_version_and_counts_the_agents() {
        let builds = [
            AgentBuild { agent: "a".into(), binary: Some("x".into()), against: Against::Same },
            AgentBuild { agent: "b".into(), binary: None, against: Against::Unknown },
        ];
        let html = running(&builds).into_string();
        assert!(
            html.starts_with("<dl class=\"kv\" id=\"releases-build\" data-label=\"16\">"),
            "{html}"
        );
        assert!(html.contains("<dt>fleetd</dt><dd class=\"id\">"), "{html}");
        assert!(html.contains(crate::VERSION), "{html}");
        assert!(html.contains("<dt>Agents</dt><dd class=\"num\">2</dd>"), "{html}");
        assert!(html.contains("<dt>Same version</dt><dd class=\"num\">1</dd>"), "{html}");
        assert!(html.contains("<dt>No build seen</dt><dd class=\"num\">1</dd>"), "{html}");
    }

    #[test]
    fn an_agents_build_row_links_the_agent_and_is_amber_when_older() {
        let builds = [
            AgentBuild {
                agent: "pm".into(),
                binary: Some("agentd 0.0.9 (ffff)".into()),
                against: Against::Older,
            },
            AgentBuild { agent: "ops".into(), binary: None, against: Against::Unknown },
        ];
        let html = builds_table(&builds).into_string();
        assert!(html.contains("<tr id=\"build-pm\" class=\"warn\">"), "{html}");
        assert!(html.contains("<td class=\"id\"><a href=\"/agents/pm\">pm</a></td>"), "{html}");
        assert!(html.contains("data-head=\"Build\">agentd 0.0.9 (ffff)</td>"), "{html}");
        assert!(html.contains("<span class=\"amb\">older than fleetd</span>"), "{html}");
        // No build seen: the absent mark, in gray.
        assert!(html.contains("<tr id=\"build-ops\">"), "{html}");
        assert!(html.contains("data-head=\"Build\"><span class=\"gray\">-</span>"), "{html}");
        assert_eq!(
            builds_table(&[]).as_str(),
            "<p id=\"releases-agents\" class=\"gray\">No agents.</p>\n"
        );
    }
}

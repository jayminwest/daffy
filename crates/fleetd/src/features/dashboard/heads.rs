//! The start of an agent's pages (`fleetd/dashboard.md`, "Pages";
//! `fleetd/dashboard-design.md`, "Page frame"): [`agent_head`] gives the
//! title line (the breadcrumb, the agent, its status and role) and the
//! agent's tabs; [`child_head`] a child's, under the agent's Children.
//! The markup is `ui::frame`'s; [`page`](super::page) puts the `<main>`
//! they start in the frame. [`Tab`] is the one place that knows each
//! page's path under `/agents/<a>`.

use daffy_core::fleet::dashboard::AgentHead;
use daffy_core::fleet::supervision::Status;

use super::fleet_page;
use super::ui::Html;
use super::ui::frame::{self, Part, TabLink, Title, Tone};
use crate::html::escape;

/// Which of an agent's pages: its path, its item in the menu and its
/// breadcrumb.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tab {
    Overview,
    Context,
    /// The files page, under Context.
    Files,
    Model,
    Trigger,
    Tools,
    Harness,
    Log,
    /// One event of the log, by seq.
    Event(u64),
    Children,
}

impl Tab {
    /// The menu's pages, in its order (M9, "Primitive pages").
    const MENU: [Self; 8] = [
        Self::Overview,
        Self::Context,
        Self::Model,
        Self::Trigger,
        Self::Tools,
        Self::Harness,
        Self::Log,
        Self::Children,
    ];

    /// The page's path after `/agents/<a>`: `""` for the Overview.
    pub(crate) fn path(self) -> String {
        match self {
            Self::Overview => String::new(),
            Self::Files => "/context/files".into(),
            Self::Event(seq) => format!("/events/{seq}"),
            other => format!("/{}", other.title().to_ascii_lowercase()),
        }
    }

    /// Its name in the menu and the breadcrumb.
    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Context => "Context",
            Self::Files => "Files",
            Self::Model => "Model",
            Self::Trigger => "Trigger",
            Self::Tools => "Tools",
            Self::Harness => "Harness",
            Self::Log | Self::Event(_) => "Log",
            Self::Children => "Children",
        }
    }

    /// The tab shown on this page: the files page is Context's, an event
    /// the Log's.
    fn item(self) -> Self {
        match self {
            Self::Files => Self::Context,
            Self::Event(_) => Self::Log,
            other => other,
        }
    }

    /// What the title line names after the subject (`href` its path): the
    /// tab's page and the thing on it, for the files page and an event;
    /// `None` on any other page, which names the subject itself.
    fn trail(self, href: &str) -> Option<((String, String), String)> {
        match self {
            Self::Files => Some(((format!("{href}/context"), "Context".into()), "files".into())),
            Self::Event(seq) => {
                Some(((format!("{href}/log"), "Log".into()), format!("event {seq}")))
            }
            _ => None,
        }
    }
}

/// `/agents/<a><tab's path>`, escaped for an attribute.
pub(crate) fn href(agent: &str, tab: Tab) -> String {
    format!("/agents/{}{}", escape(agent), tab.path())
}

/// The title line's status: in capitals, in its row's tone on the Fleet
/// page (`fleet_page::tone`).
fn tone(status: &Status) -> Tone {
    use super::ui::inline::Tone as Word;
    match fleet_page::tone(status).1 {
        Word::Amber => Tone::Warn,
        Word::Blue => Tone::Busy,
        Word::RedBold => Tone::Bad,
        _ => Tone::Quiet,
    }
}

/// The title line and the tabs under `base` (the subject's path):
/// `crumbs` above the subject `name`, then, on the files page and an event
/// page, the subject and the tab's page with the thing shown as the name.
fn start(
    mut crumbs: Vec<(String, String)>,
    (name, base): (&str, &str),
    (status, tone): (&str, Tone),
    role: Part<'_>,
    menu: &Html,
    tab: Tab,
) -> String {
    let name = match tab.trail(base) {
        Some((page, thing)) => {
            crumbs.push((base.to_owned(), name.to_owned()));
            crumbs.push(page);
            thing
        }
        None => name.to_owned(),
    };
    let title = frame::title(&Title {
        crumbs: &crumbs,
        name: &name,
        status: Some((Part { id: Some(HEAD_STATUS), text: status }, tone)),
        role: Some(role),
    });
    format!("{title}{menu}")
}

/// The start of `agent`'s pages (artboard `Overview`): the title line
/// (Fleet, the agent, its `status`, the running definition's role) and the
/// tabs Overview | Context | Model | Trigger (n) | Tools | Harness vN | Log |
/// Children (n), `tab`'s `cur`. The status, the role, the counts and the
/// version are each in a part of their own ([`LIVE`]), there and empty
/// when the running definition has no role or version.
pub(crate) fn agent_head(agent: &str, head: &AgentHead, status: &Status, tab: Tab) -> String {
    let home = href(agent, Tab::Overview);
    let st = status.to_string().to_uppercase();
    let menu = menu(&home, head, tab.item(), Some(&href(agent, Tab::Children)));
    let role = Part { id: Some(AGENT_ROLE), text: &head.role };
    start(Vec::new(), (agent, &home), (&st, tone(status)), role, &menu, tab)
}

/// The start of the pages of `agent`'s child `child` (`<name>`,
/// `sub-<step_id>` or `<name>/sub-<step_id>`), on its page `tab`
/// (`fleetd/dashboard.md`, "Child pages"): the title line (Fleet, `<a>`,
/// Children, each segment of `<c>` above the last, then the last with the
/// child's `status` and `what`, its kind, where an agent has its role),
/// and the child's own tabs: an agent's but Children, which a subagent has
/// as its running subsessions, a link to its rows of the agent's Children
/// page.
pub(crate) fn child_head(
    agent: &str,
    child: &str,
    head: &AgentHead,
    (status, what): (&str, &str),
    tab: Tab,
) -> String {
    let (a, c) = (escape(agent), escape(child));
    let home = format!("/agents/{a}");
    let base = child_href(agent, child);
    let mut crumbs =
        vec![(home.clone(), agent.to_owned()), (format!("{home}/children"), "Children".to_owned())];
    let segments: Vec<&str> = child.split('/').collect();
    let (last, above) = segments.split_last().unwrap_or((&"", &[]));
    for (i, s) in above.iter().enumerate() {
        let at = escape(&segments[..=i].join("/"));
        crumbs.push((format!("{home}/children/{at}"), (*s).to_owned()));
    }
    // A subagent's Children: its rows on the agent's Children page.
    let children = (!child.contains('/') && !child.starts_with("sub-"))
        .then(|| format!("{home}/children#{c}"));
    let menu = menu(&base, head, tab.item(), children.as_deref());
    let st = status.to_uppercase();
    let role = Part { id: None, text: what };
    start(crumbs, (last, &base), (&st, Tone::Plain), role, &menu, tab)
}

/// `/agents/<a>/children/<c>`, escaped for an attribute: a child's
/// Overview, the base of its pages' paths.
pub(crate) fn child_href(agent: &str, child: &str) -> String {
    format!("/agents/{}/children/{}", escape(agent), escape(child))
}

/// The ids of the title line's status and role, and of the counts and the
/// running version in an agent's tabs.
const HEAD_STATUS: &str = "head-status";
const AGENT_ROLE: &str = "agent-role";
const AGENT_TRIGGER: &str = "agent-trigger-count";
const AGENT_VERSION: &str = "agent-running-version";
const AGENT_CHILDREN: &str = "agent-children-count";

/// The parts of an agent's title line and tabs that the streams replace,
/// in the page's order: the same on each of the agent's pages. A child's
/// title line has no role.
pub(super) const LIVE: [&str; 5] =
    [HEAD_STATUS, AGENT_ROLE, AGENT_TRIGGER, AGENT_VERSION, AGENT_CHILDREN];

/// The tabs of the pages under `base` (an agent's or a child's path), with
/// `cur` the page shown; Children links to `children`, and is not
/// there without it.
fn menu(base: &str, head: &AgentHead, cur: Tab, children: Option<&str>) -> Html {
    let version = head.running.map(|v| format!("v{v}")).unwrap_or_default();
    let links: Vec<TabLink<'_>> = Tab::MENU
        .iter()
        .filter(|t| **t != Tab::Children || children.is_some())
        .map(|&t| TabLink {
            label: t.title(),
            href: match t {
                Tab::Children => children.unwrap_or_default().to_owned(),
                t => format!("{base}{}", t.path()),
            },
            cur: t == cur,
            badge: match t {
                Tab::Trigger => frame::count(AGENT_TRIGGER, Some(head.inbox)),
                Tab::Harness => frame::note(AGENT_VERSION, &version),
                Tab::Children => frame::count(AGENT_CHILDREN, Some(head.children)),
                _ => Html::default(),
            },
        })
        .collect();
    frame::tabs("agent-menu", &links)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_agents_head_is_its_title_line_and_the_tabs_of_its_pages() {
        let head = AgentHead {
            role: "project <manager>".into(),
            running: Some(14),
            state: Some("/w/state.md".into()),
            inbox: 2,
            children: 0,
        };
        let page = agent_head("pm", &head, &Status::Idle, Tab::Overview);
        assert_eq!(
            page,
            "<h1><span class=\"crumb\"><a href=\"/\">Fleet</a> &gt; </span>pm \
             <span id=\"head-status\" class=\"st gray\">IDLE</span><span id=\"agent-role\"> \
             <span class=\"gray\">&#8212; project &lt;manager&gt;</span></span></h1>\n\
             <nav id=\"agent-menu\" class=\"tabs\"><span class=\"tab cur\" aria-current=\"page\">Overview</span>\
             <a class=\"tab\" href=\"/agents/pm/context\">Context</a>\
             <a class=\"tab\" href=\"/agents/pm/model\">Model</a>\
             <a class=\"tab\" href=\"/agents/pm/trigger\">Trigger<span id=\"agent-trigger-count\" class=\"count\">2</span></a>\
             <a class=\"tab\" href=\"/agents/pm/tools\">Tools</a>\
             <a class=\"tab\" href=\"/agents/pm/harness\">Harness<span id=\"agent-running-version\" class=\"gray\">v14</span></a>\
             <a class=\"tab\" href=\"/agents/pm/log\">Log</a>\
             <a class=\"tab\" href=\"/agents/pm/children\">Children<span id=\"agent-children-count\"></span></a></nav>\n"
        );
        // An event: under the agent and its Log, the Log's tab shown.
        let page = agent_head("pm", &head, &Status::Paused, Tab::Event(7));
        let title = "<a href=\"/agents/pm\">pm</a> &gt; <a href=\"/agents/pm/log\">Log</a> &gt; \
                     </span>event 7 <span id=\"head-status\" class=\"st amb\">PAUSED</span>";
        assert!(page.contains(title), "{page}");
        assert!(page.contains("aria-current=\"page\">Log</span>"), "{page}");
        assert_eq!(page.matches(" cur\"").count(), 1, "{page}");
        let page = agent_head("pm", &head, &Status::Working, Tab::Files);
        assert!(
            page.contains("<a href=\"/agents/pm/context\">Context</a> &gt; </span>files <span")
        );
        assert!(page.contains("aria-current=\"page\">Context</span>"), "{page}");
        // No definition loaded yet: no role, no version, but their parts
        // are there for a stream to fill.
        let page = agent_head("pm", &AgentHead::default(), &Status::Failed, Tab::Harness);
        assert!(
            page.contains("class=\"st redb\">FAILED</span><span id=\"agent-role\"></span></h1>")
        );
        let none = "aria-current=\"page\">Harness<span id=\"agent-running-version\"></span></span>";
        assert!(page.contains(none), "{page}");
        assert!(page.contains("Trigger<span id=\"agent-trigger-count\"></span></a>"), "{page}");
    }

    #[test]
    fn each_tab_has_its_path_under_the_agent() {
        let paths: Vec<String> = Tab::MENU.iter().map(|t| href("pm", *t)).collect();
        assert_eq!(
            paths,
            [
                "/agents/pm",
                "/agents/pm/context",
                "/agents/pm/model",
                "/agents/pm/trigger",
                "/agents/pm/tools",
                "/agents/pm/harness",
                "/agents/pm/log",
                "/agents/pm/children"
            ]
        );
        assert_eq!(href("a&b", Tab::Files), "/agents/a&amp;b/context/files");
        assert_eq!(href("pm", Tab::Event(4)), "/agents/pm/events/4");
    }

    #[test]
    fn a_childs_head_is_under_the_agents_children_with_its_own_tabs() {
        let head = AgentHead { inbox: 1, running: Some(3), children: 2, ..AgentHead::default() };
        let page =
            child_head("pm", "lead/sub-4", &head, ("running", "subsession, fork"), Tab::Overview);
        let base = "/agents/pm/children/lead/sub-4";
        assert_eq!(
            page,
            format!(
                "<h1><span class=\"crumb\"><a href=\"/\">Fleet</a> &gt; <a href=\"/agents/pm\">pm</a> \
                 &gt; <a href=\"/agents/pm/children\">Children</a> \
                 &gt; <a href=\"/agents/pm/children/lead\">lead</a> &gt; </span>sub-4 \
                 <span id=\"head-status\" class=\"st\">RUNNING</span>\
                 <span> <span class=\"gray\">&#8212; subsession, fork</span></span></h1>\n\
                 <nav id=\"agent-menu\" class=\"tabs\"><span class=\"tab cur\" aria-current=\"page\">Overview</span>\
                 <a class=\"tab\" href=\"{base}/context\">Context</a>\
                 <a class=\"tab\" href=\"{base}/model\">Model</a>\
                 <a class=\"tab\" href=\"{base}/trigger\">Trigger<span id=\"agent-trigger-count\" class=\"count\">1</span></a>\
                 <a class=\"tab\" href=\"{base}/tools\">Tools</a>\
                 <a class=\"tab\" href=\"{base}/harness\">Harness<span id=\"agent-running-version\" class=\"gray\">v3</span></a>\
                 <a class=\"tab\" href=\"{base}/log\">Log</a></nav>\n"
            )
        );
        let page = child_head("pm", "sub-4", &head, ("done", "subsession, fresh"), Tab::Event(9));
        assert!(
            page.contains(
                "&gt; <a href=\"/agents/pm/children/sub-4\">sub-4</a> &gt; \
                 <a href=\"/agents/pm/children/sub-4/log\">Log</a> &gt; </span>event 9 <span"
            ),
            "{page}"
        );
        // A subagent's Children are its rows on the agent's Children page.
        let page = child_head("pm", "lead", &head, ("running", "subagent"), Tab::Harness);
        assert!(
            page.contains("<a href=\"/agents/pm/children\">Children</a> &gt; </span>lead <span")
        );
        assert!(page.contains("aria-current=\"page\">Harness<span"), "{page}");
        assert!(
            page.contains(
                "<a class=\"tab\" href=\"/agents/pm/children#lead\">Children\
                 <span id=\"agent-children-count\" class=\"count\">2</span></a></nav>"
            ),
            "{page}"
        );
    }
}

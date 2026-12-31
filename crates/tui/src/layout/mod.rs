//! A page's markup as lines of styled text, for a terminal `width` columns
//! wide. The dashboard's `ui` module writes every page from one set of
//! components (`fleetd/dashboard-design.md`, "Components"), so this module
//! lays out components, not pages: a page the dashboard gains is shown
//! with no change here.
//!
//! - this file: the flow of blocks, and the plain ones (headings, lists,
//!   key-value lists, `details`, boxes, fieldsets, the editor);
//! - `inline`: text and controls in a line, and how a line wraps;
//! - `table`: the data table (in columns, or stacked when narrow) and the
//!   heatmap;
//! - `grid`: what stands side by side (tiles, chart rows, cells, panes),
//!   the plots with their axes, and the log's lines.
//!
//! The layout also lists the page's focus targets ([`Focus`]): the links
//! and controls a key can reach, each by the key of its element.

mod columns;
mod grid;
pub mod hint;
mod inline;
mod packing;
mod plots;
mod records;
pub use records::Pin;
mod table;
#[cfg(test)]
mod tests;
pub mod workspace;

use std::collections::{HashMap, HashSet};

use self::inline::{Tok, wrap};
use crate::html::{self, Element, Node};
use crate::style::{Color, Line, Span, Style, beside, indent};

/// From this width the page is laid out as on a desktop (`.wide` shown,
/// `.narrow` hidden, tables in columns); below it as on a phone.
pub const WIDE: usize = 100;

/// What the reader changed on the page, by element key: nothing of it is
/// in the markup.
#[derive(Debug, Default, Clone)]
pub struct View {
    /// The `details` toggled: open if the page has them closed, and closed
    /// if it has them open.
    pub toggled: HashSet<String>,
    /// Every `details` is open.
    pub open_all: bool,
    /// The text typed into an input or an editor.
    pub values: HashMap<String, String>,
    /// Optimistic version of each local draft, not the latest reload.
    pub draft_bases: HashMap<String, String>,
    /// The checkboxes set or cleared.
    pub checks: HashMap<String, bool>,
    /// Every link and control has its key hint beside it (`hint`).
    pub hints: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Link,
    Details,
    /// A one-line input.
    Text,
    /// The editor (`textarea`).
    Area,
    Check,
    Button,
}

/// Something a key can reach.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Focus {
    /// The key of its element (`html::key`).
    pub key: String,
    pub kind: Kind,
    /// What the status line says of it: a link's address, an input's name.
    pub hint: String,
}

#[derive(Debug, Default)]
pub struct Layout {
    pub lines: Vec<Line>,
    pub focus: Vec<Focus>,
    /// The first line of each focus target.
    pub rows: Vec<usize>,
    /// The letters of each target's key hint; 0 with no hints.
    pub hint: usize,
    /// In a collection the cursor addresses records, not wrapped text.
    pub records: Vec<records::Record>,
    pub head: Line,
    pub headers: Vec<String>,
}

/// Lays `dom` out in `width` columns as `view` has it.
pub fn layout(dom: &[Node], width: usize, view: &View) -> Layout {
    let width = width.max(20);
    compose(view, Surface::Print(width), |lay| lay.blocks(dom, &Cx::root(width)))
}

fn compose(view: &View, surface: Surface, draw: impl Fn(&mut Lay) -> Vec<Line>) -> Layout {
    let mut lay = Lay { view, focus: Vec::new(), surface, hint: usize::from(view.hints) };
    let mut lines = draw(&mut lay);
    while lay.hint > 0 && hint::length(lay.focus.len()) > lay.hint {
        lay.hint = hint::length(lay.focus.len());
        lay.focus.clear();
        lines = draw(&mut lay);
    }
    let mut rows = vec![0; lay.focus.len()];
    let mut seen = vec![false; lay.focus.len()];
    for (at, line) in lines.iter().enumerate() {
        for f in line.iter().filter_map(|s| s.focus) {
            if !seen[f] {
                seen[f] = true;
                rows[f] = at;
            }
        }
    }
    Layout { lines, hint: lay.hint, focus: lay.focus, rows, ..Layout::default() }
}

/// What an element's layout inherits from the elements around it.
#[derive(Debug, Clone)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each is one independent fact an element inherits, not a state"
)]
struct Cx {
    width: usize,
    style: Style,
    key: String,
    /// White space is kept (`.prose`, `.code`, `pre`).
    pre: bool,
    /// The spaces between the children: they stand apart (a bar, a menu,
    /// the tabs).
    gap: usize,
    /// In a chart's legend: an ~svg~ is a swatch.
    legend: bool,
    bullets: bool,
    /// In a small chart (`.mini`).
    mini: bool,
    /// The focus target the text belongs to.
    focus: Option<usize>,
}

/// The classes whose text keeps its white space.
const PRE: [&str; 3] = ["prose", "code", "raw"];
/// The classes whose children stand apart.
const GAP: [&str; 7] = ["menu", "tabs", "bar", "filters", "legend", "meta", "ramp"];

impl Cx {
    fn root(width: usize) -> Self {
        Self {
            width,
            style: Style::default(),
            key: String::new(),
            pre: false,
            gap: 0,
            legend: false,
            bullets: true,
            mini: false,
            focus: None,
        }
    }

    /// The context of child `index`, `el`.
    fn child(&self, el: &Element, index: usize) -> Self {
        // A row's and a log line's tone is a mark beside it, not its text's.
        let marked = el.tag == "tr" || el.has_class("ln");
        Self {
            width: self.width,
            style: if marked { self.style } else { self.style.of(el) },
            key: html::key(&self.key, index, el),
            pre: self.pre || el.class_of(&PRE).is_some() || el.tag == "pre",
            gap: 2 * usize::from(el.class_of(&GAP).is_some()),
            legend: self.legend || el.has_class("legend"),
            bullets: self.bullets && !el.has_class("json"),
            mini: self.mini || el.has_class("mini"),
            focus: self.focus,
        }
    }

    fn at(&self, width: usize) -> Self {
        Self { width: width.max(1), ..self.clone() }
    }

    fn narrow(&self, by: usize) -> Self {
        self.at(self.width.saturating_sub(by))
    }
}

const BLOCK: [&str; 31] = [
    "html",
    "body",
    "main",
    "header",
    "nav",
    "aside",
    "section",
    "div",
    "p",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "ul",
    "ol",
    "li",
    "dl",
    "dt",
    "dd",
    "table",
    "thead",
    "tbody",
    "tr",
    "pre",
    "figure",
    "figcaption",
    "fieldset",
    "details",
    "textarea",
];

/// Whether `el` starts a line of its own.
fn is_block(el: &Element) -> bool {
    let tag = el.tag.as_str();
    BLOCK.contains(&tag)
        || (matches!(tag, "form" | "label" | "span" | "a")
            && el.elements().any(|c| BLOCK.contains(&c.tag.as_str())))
}

/// Without the spacing at its start and end, and with one line of spacing
/// where blocks left several.
fn tidy(lines: Vec<Line>) -> Vec<Line> {
    let mut out: Vec<Line> = Vec::with_capacity(lines.len());
    for line in lines {
        if line.is_empty() && out.last().is_none_or(Vec::is_empty) {
            continue;
        }
        out.push(line);
    }
    if out.last().is_some_and(Vec::is_empty) {
        out.pop();
    }
    out
}

/// `lines` with a line of spacing before and after.
fn spaced(lines: Vec<Line>) -> Vec<Line> {
    let mut out = vec![Line::new()];
    out.extend(lines);
    out.push(Line::new());
    out
}

#[derive(Clone, Copy)]
enum Surface<'a> {
    Print(usize),
    /// Keys moved into independent buffers or the navigator.
    Terminal(&'a [String]),
    /// Vertical plot resolution for a full-width chart buffer.
    Deck(usize),
}

struct Lay<'v> {
    view: &'v View,
    surface: Surface<'v>,
    focus: Vec<Focus>,
    /// The letters of a key hint; 0 for none.
    hint: usize,
}

impl Lay<'_> {
    fn terminal(&self) -> bool {
        !matches!(self.surface, Surface::Print(_))
    }

    fn wide(&self) -> bool {
        !matches!(self.surface, Surface::Print(w) if w < WIDE)
    }

    /// Not shown: what a browser hides, what only a script uses, and the
    /// parts their parent lays out itself.
    fn hidden(&self, el: &Element) -> bool {
        const NEVER: [&str; 9] =
            ["head", "script", "style", "title", "datalist", "option", "summary", "legend", "text"];
        NEVER.contains(&el.tag.as_str())
            || el.has("hidden")
            || el.has("data-follow-button")
            || (el.tag == "dialog" && !el.has("open"))
            || (el.tag == "input" && el.attr("type") == Some("hidden"))
            || el.has_class(if self.wide() { "narrow" } else { "wide" })
    }

    /// A new focus target; its index.
    fn target(&mut self, key: &str, kind: Kind, hint: &str) -> usize {
        self.focus.push(Focus { key: key.to_owned(), kind, hint: hint.to_owned() });
        self.focus.len() - 1
    }

    /// The key hint of target `at`, to stand before it.
    fn label(&self, at: usize) -> Option<Span> {
        let style = Style::fg(Color::Yellow);
        (self.hint > 0).then(|| Span {
            text: format!("[{}]", hint::label(at, self.hint)),
            style,
            focus: Some(at),
        })
    }

    fn blocks(&mut self, nodes: &[Node], cx: &Cx) -> Vec<Line> {
        if self.terminal()
            && cx.width >= 115
            && let Some(alerts) = self.alert_group(nodes, cx)
        {
            return alerts;
        }
        self.flow(nodes.iter().enumerate(), cx)
    }

    /// The nodes one under the other: each block on lines of its own, the
    /// text and inline elements between two blocks wrapped as one paragraph.
    fn flow<'a>(&mut self, nodes: impl Iterator<Item = (usize, &'a Node)>, cx: &Cx) -> Vec<Line> {
        let mut out = Vec::new();
        let mut run: Vec<Tok<'a>> = Vec::new();
        let mut charts = Vec::new();
        for (i, node) in nodes {
            if self.terminal()
                && let Node::Element(el) = node
                && el.has_class("row")
                && !self.hidden(el)
            {
                out.extend(wrap(std::mem::take(&mut run), cx.width, cx.pre));
                charts.extend(self.items(el, &cx.child(el, i)));
                continue;
            }
            if !charts.is_empty() {
                if matches!(node, Node::Text(t) if t.trim().is_empty()) {
                    continue;
                }
                out.extend(self.charts(std::mem::take(&mut charts), cx.width));
            }
            match node {
                Node::Element(el) if self.hidden(el) => {}
                Node::Element(el) if is_block(el) => {
                    out.extend(wrap(std::mem::take(&mut run), cx.width, cx.pre));
                    out.extend(self.block(el, &cx.child(el, i)));
                }
                _ => self.node(node, i, cx, &mut run),
            }
        }
        if !charts.is_empty() {
            out.extend(self.charts(charts, cx.width));
        }
        out.extend(wrap(run, cx.width, cx.pre));
        tidy(out)
    }

    /// One block; `cx` is its own context.
    fn block(&mut self, el: &Element, cx: &Cx) -> Vec<Line> {
        const OWN: [&str; 12] = [
            "tiles", "tile", "row", "cells", "cols", "plot", "box", "ln", "raw", "tabs", "range",
            "meters",
        ];
        if let Surface::Terminal(skip) = self.surface
            && skip.contains(&cx.key)
        {
            return Vec::new();
        }
        match el.class_of(&OWN) {
            Some("tabs" | "range") => spaced(self.blocks(&el.children, cx)),
            Some("tiles") => self.tiles(el, cx),
            Some("tile") => self.tile(el, cx),
            Some("row") => self.row(el, cx),
            Some("cells") => spaced(self.cells(el, cx)),
            Some("cols") => spaced(self.cols(el, cx)),
            Some("plot") if el.tag == "div" => self.plot(el, cx),
            Some("box") => self.boxed(el, cx),
            Some("ln") => self.log_line(el, cx),
            Some("meters") => grid::meters(el, cx),
            Some("raw") if el.tag == "div" => {
                let bar = Span::new("│ ", Style::fg(Color::Gray));
                indent(self.blocks(&el.children, &cx.narrow(2)), &bar, &bar)
            }
            _ => self.by_tag(el, cx),
        }
    }

    fn by_tag(&mut self, el: &Element, cx: &Cx) -> Vec<Line> {
        match el.tag.as_str() {
            "h1" | "header" => spaced(self.blocks(&el.children, cx)),
            "h2" | "h3" | "h4" | "h5" | "h6" | "figure" => {
                let mut out = vec![Line::new()];
                out.extend(self.blocks(&el.children, cx));
                out
            }
            "table" => self.table(el, cx),
            "details" => self.details(el, cx),
            "li" => {
                let first = Span::new(if cx.bullets { "• " } else { "  " }, Style::fg(Color::Gray));
                indent(self.blocks(&el.children, &cx.narrow(2)), &first, &Span::plain("  "))
            }
            "dl" if self.terminal() => self.facts(el, cx),
            "dl" => self.kv(el, cx),
            "textarea" => self.area(el, cx),
            "fieldset" => self.fieldset(el, cx),
            _ => self.blocks(&el.children, cx),
        }
    }

    /// `details`: its summary as a toggle, its content under it when open.
    fn details(&mut self, el: &Element, cx: &Cx) -> Vec<Line> {
        let open = (self.view.open_all || el.has("open")) != self.view.toggled.contains(&cx.key);
        let at = self.target(&cx.key, Kind::Details, if open { "close" } else { "open" });
        let mut link = cx.clone();
        link.focus = Some(at);
        link.style.fg = Color::Blue;
        let mark = Span {
            text: (if open { "▾" } else { "▸" }).into(),
            style: link.style,
            focus: Some(at),
        };
        let mut toks: Vec<Tok> = self.label(at).into_iter().map(Tok::Tag).collect();
        toks.extend([Tok::Word(mark), Tok::Space(Span::plain(" "))]);
        match el.elements().find(|e| e.tag == "summary") {
            Some(summary) => self.inline(&summary.children, &link, &mut toks),
            None => toks.push(Tok::Word(Span {
                text: "details".into(),
                style: link.style,
                focus: Some(at),
            })),
        }
        let mut out = wrap(toks, cx.width, false);
        if open {
            let pad = Span::plain("  ");
            out.extend(indent(self.blocks(&el.children, &cx.narrow(2)), &pad, &pad));
        }
        out
    }

    /// A key-value list: each value beside its label when both fit.
    fn kv(&mut self, el: &Element, cx: &Cx) -> Vec<Line> {
        let label = el.attr("data-label").and_then(|n| n.parse().ok()).unwrap_or(12_usize);
        let side = cx.width >= label + 24;
        let value = if side { cx.width - label - 1 } else { cx.width.saturating_sub(2) };
        let pad = Span::plain(" ".repeat(if side { label + 1 } else { 2 }));
        let mut out = Vec::new();
        let mut term: Option<Vec<Line>> = None;
        for (i, node) in el.children.iter().enumerate() {
            let Node::Element(e) = node else { continue };
            if self.hidden(e) {
                continue;
            }
            let c = cx.child(e, i);
            if e.tag == "dt" {
                out.extend(term.take().unwrap_or_default());
                let mut c = c.at(if side { label } else { cx.width });
                c.style.fg = Color::Gray;
                term = Some(self.blocks(&e.children, &c));
                continue;
            }
            let lines = self.blocks(&e.children, &c.at(value));
            match term.take() {
                Some(t) if side => out.extend(beside(vec![(label, t), (value, lines)], 1)),
                t => {
                    out.extend(t.unwrap_or_default());
                    out.extend(indent(lines, &pad, &pad));
                }
            }
        }
        out.extend(term.unwrap_or_default());
        out
    }

    /// A box: its content beside a bar, red for an alert.
    fn boxed(&mut self, el: &Element, cx: &Cx) -> Vec<Line> {
        let bar = if el.has_class("alert") {
            Span::new("┃ ", Style::fg(Color::Red))
        } else {
            Span::new("│ ", Style::fg(Color::Gray))
        };
        let lines = indent(self.blocks(&el.children, &cx.narrow(2)), &bar, &bar);
        if self.terminal() && el.has_class("alert") { lines } else { spaced(lines) }
    }

    fn fieldset(&mut self, el: &Element, cx: &Cx) -> Vec<Line> {
        let gray = Style::fg(Color::Gray);
        let legend =
            el.elements().find(|e| e.tag == "legend").map(Element::text).unwrap_or_default();
        let bar = Span::new("│ ", gray);
        let mut out = vec![
            Line::new(),
            vec![Span::new("┌ ", gray), Span::new(legend.trim(), Style::default().bold())],
        ];
        out.extend(indent(self.blocks(&el.children, &cx.narrow(2)), &bar, &bar));
        out.push(Line::new());
        out
    }

    /// The editor: the start of its text, and the target that opens it.
    fn area(&mut self, el: &Element, cx: &Cx) -> Vec<Line> {
        const SHOWN: usize = 12;
        let gray = Style::fg(Color::Gray);
        let text = self.view.values.get(&cx.key).cloned().unwrap_or_else(|| el.text());
        let total = text.lines().count();
        let room = cx.width.saturating_sub(2);
        let mut out: Vec<Line> = text
            .lines()
            .take(SHOWN)
            .map(|l| {
                let shown: String = l.chars().take(room).collect();
                vec![Span::new("│ ", gray), Span::new(shown, cx.style)]
            })
            .collect();
        if total > SHOWN {
            out.push(vec![Span::new(format!("│ … {} more lines", total - SHOWN), gray)]);
        }
        let at = self.target(&cx.key, Kind::Area, el.attr("name").unwrap_or_default());
        let edit =
            Span { text: "[ edit ]".into(), style: Style::default().bold(), focus: Some(at) };
        out.push(self.label(at).into_iter().chain([edit]).collect());
        out
    }
}

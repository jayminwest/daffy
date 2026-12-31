//! Translate fleetd's component vocabulary into terminal destinations. A
//! collection is an independent buffer, never a run of lines in Overview.
//! Keep original element keys so a form can span several buffers.

pub use super::plots::CHARTS;
use super::{Cx, Layout, View, compose, plots, records};
use crate::html::{Element, Node};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Destination {
    Route(String),
    Sheet(String),
    Here,
}

#[derive(Debug)]
pub struct Entry {
    pub label: String,
    pub to: Destination,
}

#[derive(Debug, Default)]
pub struct Workspace {
    pub routes: Vec<Entry>,
    pub menu_len: usize,
    pub sheets: Vec<Entry>,
    pub selected: usize,
    pub live: String,
    pub stats: String,
    pub layout: Layout,
    pub shelf: plots::Shelf,
    pub has_charts: bool,
}

impl Workspace {
    pub fn entries(&self) -> impl Iterator<Item = &Entry> {
        self.sheets.iter().chain(&self.routes)
    }

    pub fn key(&self) -> Option<&str> {
        match &self.sheets.get(self.selected)?.to {
            Destination::Sheet(key) => Some(key),
            _ => None,
        }
    }
}

#[derive(Default)]
struct Index<'a> {
    space: Workspace,
    collections: Vec<(&'a Element, Cx)>,
    figures: Vec<(&'a Element, Cx)>,
    breakdown: plots::Breakdown,
    skip: Vec<String>,
    account: Option<(&'a Element, Cx)>,
    prefer_overview: bool,
    heading: String,
    current: String,
}

impl<'a> Index<'a> {
    fn scan(&mut self, nodes: &'a [Node], parent: &Cx) {
        for (i, node) in nodes.iter().enumerate() {
            let Node::Element(el) = node else { continue };
            if el.has("hidden") || el.has_class("narrow") {
                continue;
            }
            let cx = parent.child(el, i);
            match el.tag.as_str() {
                "head" | "script" | "style" | "details" | "svg" => {}
                "dialog" if !el.has("open") => {}
                "figure" => self.figures.push((el, cx)),
                "h2" | "h3" => el.text().trim().clone_into(&mut self.heading),
                "header" => {
                    self.skip.push(cx.key.clone());
                    self.scan(&el.children, &cx);
                }
                "nav" if el.class_of(&["menu", "tabs"]).is_some() => {
                    self.skip.push(cx.key);
                    self.navigation(el);
                }
                "span" if el.has_class("meta") => {
                    if let Some(live) = el.find(&|e| e.attr("id") == Some("live")) {
                        self.space.live = live.text();
                    }
                    if el.find(&|e| e.tag == "form" || e.tag == "a").is_some() {
                        self.account = Some((el, cx));
                    }
                }
                _ if el.has_class("tiles") => self.stats(el),
                _ if el.has_class("log") || (el.tag == "table" && !el.has_class("heat")) => {
                    self.collection(el, cx);
                }
                _ => {
                    self.prefer_overview |= el.has_class("alert") || el.has_class("cells");
                    self.scan(&el.children, &cx);
                }
            }
        }
    }

    fn stats(&mut self, el: &Element) {
        let stats = el.elements().filter_map(|tile| {
            let stat = tile.elements().next()?;
            let label = stat.elements().next()?.text();
            let value = stat.find(&|e| e.tag == "b")?.text();
            Some(format!("{} {value}", label.split(',').next()?))
        });
        self.space.stats = stats.collect::<Vec<_>>().join("  ·  ");
        self.prefer_overview |= el.find(&|e| e.tag == "details" && e.has("open")).is_some();
    }

    fn navigation(&mut self, el: &Element) {
        for item in el.elements() {
            let link = item.find(&|e| e.tag == "a");
            let label = item
                .children
                .iter()
                .map(|n| match n {
                    Node::Element(e) if e.has_class("count") => format!(" ({})", e.text()),
                    Node::Element(e) if e.has_class("gray") => format!(" {}", e.text()),
                    Node::Element(e) => e.text(),
                    Node::Text(t) => t.clone(),
                })
                .collect::<String>();
            let to = link
                .and_then(|e| e.attr("href"))
                .map_or(Destination::Here, |href| Destination::Route(href.into()));
            if to == Destination::Here {
                self.current = label.split(" (").next().unwrap_or_default().to_lowercase();
            }
            self.space.routes.push(Entry { label, to });
        }
        if el.has_class("menu") {
            self.space.menu_len = self.space.routes.len();
        }
    }

    fn collection(&mut self, el: &'a Element, cx: Cx) {
        if el.has_class("log") {
            self.breakdown.log(el);
        } else {
            self.breakdown.table(el);
        }
        let mut label = std::mem::take(&mut self.heading);
        if label.is_empty() {
            let first = el.find(&|e| e.tag == "th" && !e.text().is_empty()).map(Element::text);
            let fallback = if el.has_class("log") { "Log" } else { "Rows" };
            label = el.attr("id").or(first.as_deref()).unwrap_or(fallback).replace('-', " ");
            if let Some(c) = label.get_mut(..1) {
                c.make_ascii_uppercase();
            }
        }
        self.skip.push(cx.key.clone());
        self.space.sheets.push(Entry { label, to: Destination::Sheet(cx.key.clone()) });
        self.collections.push((el, cx));
    }
}

/// Available columns for the list and for the full values in the inspector.
/// Narrow terminals use the whole pane for either, never a phone layout.
pub fn split(width: usize) -> (usize, usize) {
    if width < 90 {
        return (width, 0);
    }
    let detail = (width / 3).clamp(34, 64);
    (width - detail - 2, detail)
}

pub fn build(
    dom: &[Node],
    view: &View,
    wanted: Option<&str>,
    (width, height): (usize, usize),
    zoom: bool,
    pin: Option<&super::Pin>,
) -> Workspace {
    let root = Cx::root(width);
    let mut index = Index::default();
    index.scan(dom, &root);
    let mut space = index.space;
    space
        .sheets
        .insert(0, Entry { label: "Overview".into(), to: Destination::Sheet(String::new()) });
    space.has_charts = !index.figures.is_empty() || index.breakdown.present();
    if space.has_charts {
        space.sheets.push(Entry { label: "Charts".into(), to: Destination::Sheet(CHARTS.into()) });
    }
    if let Some((_, cx)) = &index.account {
        space
            .sheets
            .push(Entry { label: "Account".into(), to: Destination::Sheet(cx.key.clone()) });
    }
    space.selected = match wanted {
        Some(key) => space
            .sheets
            .iter()
            .position(|s| matches!(&s.to, Destination::Sheet(k) if k == key))
            .unwrap_or(0),
        None => index
            .collections
            .iter()
            .position(|(el, _)| {
                el.attr("id").is_some_and(|id| id.eq_ignore_ascii_case(&index.current))
                    || (el.has_class("log") && index.current == "log")
            })
            .map_or_else(
                || usize::from(!index.prefer_overview && !index.collections.is_empty()),
                |i| i + 1,
            ),
    };
    space.layout = if space.selected == 0 {
        compose(view, super::Surface::Terminal(&index.skip), |lay| lay.blocks(dom, &root))
    } else if let Some((el, cx)) = index.collections.get(space.selected - 1) {
        let (list, detail) = split(width);
        if space.has_charts && !zoom {
            space.shelf = plots::Shelf::new(&index.figures, &index.breakdown, list, detail);
        }
        let detail = if zoom || detail == 0 { width } else { detail };
        records::collect(el, cx, view, list, detail, pin)
    } else if space.key() == Some(CHARTS) {
        plots::deck(view, &index.figures, &index.breakdown, width, height)
    } else if let Some((el, cx)) = index.account {
        compose(view, super::Surface::Terminal(&[]), |lay| lay.blocks(&el.children, &cx))
    } else {
        Layout::default()
    };
    space
}

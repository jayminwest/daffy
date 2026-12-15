//! Resolve editor buffers from component data, never from rendered lines.
//! A snapshot has no form key: even a forced local write cannot be posted.

use super::{App, Effect, Nav};
use crate::html::{Element, Node};
use crate::layout::Kind;
use crate::page::{Page, Request, resolve};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Document {
    pub key: Option<String>,
    pub name: String,
    pub text: String,
    pub line: usize,
    pub nvim: bool,
}

impl Document {
    fn snapshot(name: &str, text: String, line: usize) -> Self {
        Self { key: None, name: name.into(), text, line, nvim: true }
    }
}

/// Context includes a short preview followed by the full copy inside a
/// disclosure. Never concatenate the two or fall back to just the prefix.
fn state(el: &Element) -> Option<Document> {
    let mut blocks = Vec::new();
    el.all(&|e| e.tag == "pre", &mut blocks);
    let text = blocks.last()?.text();
    Some(Document::snapshot("state.md", text, 1))
}

/// Numbered plain logs put the gutter in a child span. Text nodes are
/// the actual source, including leading whitespace and blank lines.
fn plain_log(el: &Element) -> String {
    let mut text = String::new();
    for row in el.elements().filter(|e| e.has_class("ln")) {
        for node in &row.children {
            if let Node::Text(s) = node {
                text.push_str(s);
            }
        }
        text.push('\n');
    }
    text
}

fn file(page: &Page, el: &Element, line: usize) -> Document {
    let filename = page
        .element("#file-meta")
        .and_then(|meta| meta.find(&|e| e.tag == "dd" && e.has_class("code")))
        .map(Element::text)
        .unwrap_or_default();
    let leaf = filename.rsplit('/').next().unwrap_or_default();
    let safe = !leaf.is_empty()
        && leaf.len() <= 120
        && !leaf.starts_with(['.', '-'])
        && leaf.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
    let mut name = if safe { leaf.to_owned() } else { "file.txt".into() };
    if page.element("#truncated").is_some() {
        name.insert_str(0, "TRUNCATED-");
    }
    Document::snapshot(&name, plain_log(el), line)
}

impl App {
    fn area(&self, key: &str, el: &Element, readonly: bool, nvim: bool) -> Document {
        let name = match (el.attr("id"), el.attr("name")) {
            (Some("toml"), _) | (_, Some("toml")) => "agent.toml",
            (Some("text"), _) if el.has_class("editor") => "procedure.js",
            _ => "message.txt",
        };
        let readonly = readonly
            || el.has("disabled")
            || el.has("readonly")
            || self.page.as_ref().is_some_and(Page::read_only);
        let text = self.view.values.get(key).cloned().unwrap_or_else(|| el.text());
        Document {
            key: (!readonly).then(|| key.to_owned()),
            name: name.into(),
            text,
            line: 1,
            nvim: nvim || readonly,
        }
    }

    pub(super) fn edit_area(&self, key: &str, el: &Element) -> Vec<Effect> {
        vec![Effect::Edit(self.area(key, el, false, false))]
    }

    fn document(&self, page: &Page, readonly: bool) -> Option<Document> {
        let line = if self.space.key() == Some("#file-text") { self.place.cursor + 1 } else { 1 };
        if let Some(el) = page.element("#file-text") {
            return el.has_class("log").then(|| file(page, el, line));
        }
        if let Some(el) = page.element("#state")
            && let Some(doc) = state(el)
        {
            return Some(doc);
        }
        if readonly && let Some(key @ ("#def-diff" | "#proc-diff")) = self.space.key() {
            return Some(Document::snapshot(
                "changes.diff",
                plain_log(page.element(key)?),
                self.place.cursor + 1,
            ));
        }
        for key in ["#toml", "#text"] {
            if let Some(el) =
                page.element(key).filter(|e| e.tag == "textarea" && e.has_class("editor"))
            {
                return Some(self.area(key, el, readonly, true));
            }
        }
        let layout = &self.space.layout;
        let area = self
            .current()
            .map(|i| &layout.focus[i])
            .filter(|f| f.kind == Kind::Area)
            .or_else(|| layout.focus.iter().find(|f| f.kind == Kind::Area && f.hint == "toml"));
        if let Some(f) = area {
            return Some(self.area(&f.key, page.element(&f.key)?, readonly, true));
        }
        None
    }

    /// From a list, a single GET may be needed to get the actual source.
    /// Never follow a second link automatically or activate a form button.
    pub(super) fn source(&mut self, readonly: bool, follow: bool) -> Vec<Effect> {
        let Some(page) = &self.page else { return Vec::new() };
        if let Some(doc) = self.document(page, readonly) {
            return vec![Effect::Edit(doc)];
        }
        if page.element("#file-text").is_some() {
            return self.say("Binary file · no text to open");
        }
        if follow
            && let Some(link) = self.source_link()
            && let Some(url) = resolve(&page.url, link)
        {
            return self.fetch(Request::Get(url), Nav::Source(readonly));
        }
        self.say("No source here · select a file, procedure, definition or text area")
    }

    fn source_link(&self) -> Option<&str> {
        use crate::layout::workspace::Destination;
        if self.place.record.is_some() {
            let target = &self.space.layout.focus[self.current()?];
            return (target.kind == Kind::Link).then_some(&target.hint);
        }
        // Agent Overview carries a Context tab, not the state itself.
        self.space.routes.iter().skip(self.space.menu_len).find_map(|entry| match &entry.to {
            Destination::Route(href) if entry.label == "Context" => Some(href.as_str()),
            _ => None,
        })
    }

    pub(super) fn edited(&mut self, key: Option<String>, text: Result<Option<String>, String>) {
        self.message = match (key, text) {
            (_, Err(why)) => why,
            (None, _) => "Read-only snapshot · no changes sent".into(),
            (Some(_), Ok(None)) => "the editor changed nothing".into(),
            (Some(key), Ok(Some(text))) => {
                let Some(page) = &self.page else { return };
                page.draft(&mut self.view, &key, text);
                if !self.space.layout.focus.iter().any(|f| f.key == key) {
                    self.sheet(String::new());
                }
                self.place.focus = Some(key);
                self.dirty = true;
                "edited: not saved until you press the form's button".into()
            }
        };
    }
}

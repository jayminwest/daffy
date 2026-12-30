//! One page of the dashboard as the terminal holds it: its address, its
//! markup, and what a browser does with them without a script or with
//! `dash.js` (`fleetd/dashboard.md`, "Live updates"): resolve a link,
//! submit a form, name the page's stream, apply a patch.

use std::fmt::Write;

use crate::html::{self, Change, Element, Node};
use crate::layout::View;

/// What the terminal asks the dashboard for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// A path with its query.
    Get(String),
    Post {
        url: String,
        form: Vec<(String, String)>,
    },
}

impl Request {
    pub fn url(&self) -> &str {
        match self {
            Self::Get(url) | Self::Post { url, .. } => url,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    /// The path and query the page came from, after redirects.
    pub url: String,
    pub status: u16,
    pub dom: Vec<Node>,
    pub title: String,
}

fn find<'a>(nodes: &'a [Node], pred: &dyn Fn(&Element) -> bool) -> Option<&'a Element> {
    nodes.iter().find_map(|n| match n {
        Node::Element(e) => e.find(pred),
        Node::Text(_) => None,
    })
}

/// `text` as a form or a query value.
pub fn encode(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'`' => {
                out.push(char::from(b));
            }
            b' ' => out.push('+'),
            _ => {
                let _ = write!(out, "%{b:02X}");
            }
        }
    }
    out
}

/// `name=value` pairs joined with `&`.
pub fn query(pairs: &[(String, String)]) -> String {
    let pair = |(n, v): &(String, String)| format!("{}={}", encode(n), encode(v));
    pairs.iter().map(pair).collect::<Vec<_>>().join("&")
}

/// The path and query `href` names on the page at `base`. `None`: another
/// site, or a place on this page.
pub fn resolve(base: &str, href: &str) -> Option<String> {
    let path = base.split(['?', '#']).next().unwrap_or("/");
    let href = href.split('#').next().unwrap_or_default();
    if href.is_empty() || href.contains("://") || href.starts_with("//") {
        None
    } else if href.starts_with('/') {
        Some(href.to_owned())
    } else if href.starts_with('?') {
        Some(format!("{path}{href}"))
    } else {
        let dir = path.rsplit_once('/').map_or("", |(dir, _)| dir);
        Some(format!("{dir}/{href}"))
    }
}

fn is_control(el: &Element) -> bool {
    matches!(el.tag.as_str(), "input" | "textarea" | "button" | "select")
}

/// The controls of `form` with their keys: those inside it, and those
/// anywhere that name it with a `form` attribute.
fn controls<'a>(
    nodes: &'a [Node],
    parent: &str,
    inside: bool,
    form: &Element,
    out: &mut Vec<(String, &'a Element)>,
) {
    for (i, node) in nodes.iter().enumerate() {
        let Node::Element(el) = node else { continue };
        let key = html::key(parent, i, el);
        let inside = inside || std::ptr::eq(el, form);
        let owned = match el.attr("form") {
            Some(id) => form.attr("id") == Some(id),
            None => inside,
        };
        if owned && is_control(el) {
            out.push((key.clone(), el));
        }
        controls(&el.children, &key, inside, form, out);
    }
}

impl Page {
    pub fn new(url: &str, status: u16, markup: &str) -> Self {
        let dom = html::parse(markup);
        let head = find(&dom, &|e| e.tag == "title" && e.attrs.is_empty());
        let title = head.map(|t| {
            let all: String = t
                .children
                .iter()
                .map(|n| match n {
                    Node::Text(t) => t.as_str(),
                    Node::Element(_) => "",
                })
                .collect();
            all.trim().to_owned()
        });
        Self { url: url.to_owned(), status, dom, title: title.unwrap_or_default() }
    }

    /// The path of the page, without its query.
    pub fn path(&self) -> &str {
        self.url.split('?').next().unwrap_or("/")
    }

    /// The list whose new items a patch puts on top (`data-follow`).
    fn list(&self) -> Option<&Element> {
        find(&self.dom, &|e| e.has("data-follow"))
    }

    /// The page's stream: its path and `/stream`, its query, and for a list
    /// that follows the seq of its newest item as `after`; for a feed with
    /// `data-after` (the chat pages) its newest message id.
    pub fn stream(&self) -> String {
        let (path, old) = self.url.split_once('?').unwrap_or((&self.url, ""));
        let mut pairs: Vec<&str> =
            old.split('&').filter(|p| !p.is_empty() && !p.starts_with("after=")).collect();
        let after = self.list().map(|list| {
            let first = list.elements().find_map(|e| e.find(&|e| e.has("id")));
            let seq = first.and_then(|e| e.attr("id")).and_then(|id| id.rsplit_once('-'));
            let seq = seq
                .map(|(_, n)| n)
                .filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
            format!("after={}", seq.unwrap_or("0"))
        });
        let after = after.or_else(|| {
            let value = find(&self.dom, &|e| e.has("data-after"))?.attr("data-after")?;
            Some(format!("after={value}"))
        });
        pairs.extend(after.as_deref());
        let query = if pairs.is_empty() { String::new() } else { format!("?{}", pairs.join("&")) };
        format!("{}/stream{query}", path.trim_end_matches('/'))
    }

    /// Applies one patch of the stream (`{"id", "op", "html"}`). False: the
    /// page has no such element, the patch is not one, or it is for the
    /// list of a page that shows older items (`?before=`).
    pub fn apply(&mut self, patch: &str) -> bool {
        let Ok(p) = serde_json::from_str::<serde_json::Value>(patch) else { return false };
        let (Some(id), Some(op)) = (p["id"].as_str(), p["op"].as_str()) else { return false };
        let older = self
            .url
            .split_once('?')
            .is_some_and(|(_, q)| q.split('&').any(|p| p.starts_with("before=")));
        if older && self.list().and_then(|l| l.attr("id")) == Some(id) {
            return false;
        }
        let new = || html::parse(p["html"].as_str().unwrap_or_default());
        let mut change = Some(match op {
            "replace" => Change::Replace(new()),
            "prepend" => Change::Prepend(new()),
            "append" => Change::Append(new()),
            "remove" => Change::Remove,
            _ => return false,
        });
        html::change(&mut self.dom, id, &mut change)
    }

    /// Says in the page's `#live` whether its stream is connected, as
    /// `dash.js` does.
    pub fn live(&mut self, on: bool) {
        let (text, class) = if on { ("live", "grn") } else { ("live: disconnected", "red") };
        let span = Element {
            tag: "span".into(),
            attrs: vec![("id".into(), "live".into()), ("class".into(), class.into())],
            children: vec![Node::Text(text.into())],
        };
        html::change(&mut self.dom, "live", &mut Some(Change::Replace(vec![Node::Element(span)])));
    }

    /// The element with `key`.
    pub fn element(&self, key: &str) -> Option<&Element> {
        html::path(&self.dom, key).pop()
    }

    pub fn read_only(&self) -> bool {
        self.element("#top").is_some_and(|e| e.text().contains(" (read-only)"))
    }

    /// Only a single unambiguous enabled submit button can be a shortcut.
    pub fn button_in(&self, form: &Element) -> Option<String> {
        let mut all = Vec::new();
        controls(&self.dom, "", false, form, &mut all);
        let mut buttons = all.into_iter().filter(|(_, e)| e.tag == "button" && !e.has("disabled"));
        let (key, _) = buttons.next()?;
        buttons.next().is_none().then_some(key)
    }

    /// Keep the version the operator actually edited. A reload must not
    /// silently rebase an older draft onto somebody else's new version.
    pub fn draft(&self, view: &mut View, key: &str, text: String) {
        let path = html::path(&self.dom, key);
        let form = path.iter().rev().find(|e| e.tag == "form");
        if let Some(base) = form
            .and_then(|f| f.find(&|e| e.tag == "input" && e.attr("name") == Some("base")))
            .and_then(|e| e.attr("value"))
        {
            view.draft_bases.entry(key.to_owned()).or_insert_with(|| base.to_owned());
        }
        view.values.insert(key.to_owned(), text);
    }

    /// The request the button with `key` sends: its form's fields as
    /// `view` has them, to the button's `formaction` or the form's
    /// `action`.
    ///
    /// # Errors
    ///
    /// What to tell the reader: the button has no form, or a required
    /// field is empty.
    pub fn submit(&self, key: &str, view: &View) -> Result<Request, String> {
        let path = html::path(&self.dom, key);
        let button = path.last().copied().ok_or("the page changed: no such button")?;
        let named = button
            .attr("form")
            .and_then(|id| find(&self.dom, &|e| e.tag == "form" && e.attr("id") == Some(id)));
        let form = named.or_else(|| path.iter().rev().copied().find(|e| e.tag == "form"));
        let form = form.ok_or("this button is in no form")?;
        let mut all = Vec::new();
        controls(&self.dom, "", false, form, &mut all);
        let base = all.iter().find_map(|(k, _)| view.draft_bases.get(k));
        let mut fields = Vec::new();
        for (k, el) in all {
            let name = el.attr("name").unwrap_or_default();
            let kind = el.attr("type").unwrap_or_default();
            let value = match el.tag.as_str() {
                _ if el.has("disabled") => continue,
                "input" if name == "base" && base.is_some() => base.cloned(),
                "button" if k == key => el.attr("value").map(str::to_owned),
                "button" => None,
                "textarea" => Some(view.values.get(&k).cloned().unwrap_or_else(|| el.text())),
                _ if kind == "checkbox" => {
                    let on = view.checks.get(&k).copied().unwrap_or(el.has("checked"));
                    on.then(|| el.attr("value").unwrap_or("on").to_owned())
                }
                _ => Some(
                    view.values
                        .get(&k)
                        .cloned()
                        .unwrap_or_else(|| el.attr("value").unwrap_or_default().to_owned()),
                ),
            };
            let Some(value) = value else { continue };
            if value.is_empty() && el.has("required") {
                return Err(format!("{name} is required"));
            }
            if !name.is_empty() {
                fields.push((name.to_owned(), value));
            }
        }
        let action = button.attr("formaction").or(form.attr("action")).unwrap_or(self.path());
        let url = resolve(&self.url, action).ok_or("this form posts to another site")?;
        if form.attr("method").is_some_and(|m| m.eq_ignore_ascii_case("post")) {
            Ok(Request::Post { url, form: fields })
        } else {
            let path = url.split('?').next().unwrap_or_default();
            Ok(Request::Get(format!("{path}?{}", query(&fields))))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = r#"<html><head><title> Events - daffy </title></head><body>
<span id="live" class="gray">live: off</span><svg><title>a tooltip</title></svg>
<ul id="events" data-follow><li id="ev-7">seven</li><li id="ev-6">six</li></ul>
<form id="f" action="/search"><input name="q" value="a b"><input name="off" value="x" disabled>
<input type="checkbox" name="all" checked><input type="checkbox" name="none"><button>Go</button></form>
<button form="f" name="via" value="outside" id="out">Out</button><input form="f" name="far" value="1">
<form method="POST"><textarea name="text">hello</textarea><button id="send">Send</button></form>
<form method="post" action="https://example.com/x"><button id="away">Away</button></form>
<button id="lost">Lost</button></body></html>"#;

    #[test]
    fn a_link_is_resolved_against_the_page() {
        assert_eq!(resolve("/agents/pm/log?before=9", "/alerts"), Some("/alerts".into()));
        assert_eq!(
            resolve("/agents/pm/log?before=9", "?days=all"),
            Some("/agents/pm/log?days=all".into())
        );
        assert_eq!(resolve("/agents/pm/log", "events/5#top"), Some("/agents/pm/events/5".into()));
        assert_eq!(resolve("/", "tools"), Some("/tools".into()));
        for other in ["https://example.com/", "//example.com/x", "#top", ""] {
            assert_eq!(resolve("/agents/pm", other), None, "{other}");
        }
    }

    #[test]
    fn a_form_value_is_encoded() {
        assert_eq!(encode("a b&c=d/é`_-."), "a+b%26c%3Dd%2F%C3%A9`_-.");
        assert_eq!(query(&[("k".into(), "v 1".into()), ("e".into(), String::new())]), "k=v+1&e=");
    }

    #[test]
    fn a_page_has_its_title_and_its_stream() {
        let page = Page::new("/events?kind=step&after=3", 200, LIST);
        assert_eq!((page.title.as_str(), page.path()), ("Events - daffy", "/events"));
        assert_eq!(page.stream(), "/events/stream?kind=step&after=7");
        assert_eq!(Page::new("/", 200, "<p>no list</p>").stream(), "/stream");
        assert_eq!(Page::new("/agents/pm/", 200, "<p>x</p>").stream(), "/agents/pm/stream");
        let empty = Page::new("/log", 200, "<div data-follow></div>");
        assert_eq!((empty.stream().as_str(), empty.title.as_str()), ("/log/stream?after=0", ""));
    }

    #[test]
    fn a_patch_replaces_prepends_or_removes_by_id() {
        let mut page = Page::new("/events", 200, LIST);
        let text = |page: &Page| page.element("#events").map(Element::text).unwrap_or_default();
        assert!(
            page.apply(r#"{"id":"events","op":"prepend","html":"<li id=\"ev-8\">eight</li>"}"#)
        );
        assert_eq!(text(&page), "eightsevensix");
        assert_eq!(page.stream(), "/events/stream?after=8");
        assert!(page.apply(r#"{"id":"ev-7","op":"replace","html":"<li id=\"ev-7\">SEVEN</li>"}"#));
        assert!(page.apply(r#"{"id":"ev-6","op":"remove"}"#));
        assert_eq!(text(&page), "eightSEVEN");
        for bad in [
            "not json",
            r#"{"id":"events"}"#,
            r#"{"id":"events","op":"move"}"#,
            r#"{"id":"gone","op":"remove"}"#,
        ] {
            assert!(!page.apply(bad), "{bad}");
        }
        // A page of older items keeps its list as it is.
        let mut older = Page::new("/events?before=6", 200, LIST);
        assert!(
            !older.apply(r#"{"id":"events","op":"prepend","html":"<li id=\"ev-8\">eight</li>"}"#)
        );
        assert!(older.apply(r#"{"id":"ev-6","op":"remove"}"#));
    }

    #[test]
    fn the_live_mark_says_whether_the_stream_is_connected() {
        let mut page = Page::new("/events", 200, LIST);
        let live = |page: &Page| {
            page.element("#live").map(|e| (e.text(), e.attr("class").map(str::to_owned)))
        };
        page.live(true);
        assert_eq!(live(&page), Some(("live".into(), Some("grn".into()))));
        page.live(false);
        assert_eq!(live(&page), Some(("live: disconnected".into(), Some("red".into()))));
    }

    #[test]
    fn a_button_sends_its_forms_fields() {
        let page = Page::new("/events?kind=step", 200, LIST);
        let key = |id: &str| format!("#{id}");
        let go = page.dom.iter().find_map(|n| match n {
            Node::Element(e) => e.find(&|e| e.tag == "button" && e.text() == "Go").map(|_| ()),
            Node::Text(_) => None,
        });
        assert!(go.is_some());
        let view = View::default();
        // A button outside its form names it; so does a field.
        let get = page.submit(&key("out"), &view);
        assert_eq!(get, Ok(Request::Get("/search?q=a+b&all=on&via=outside&far=1".into())));
        let post = page.submit(&key("send"), &view);
        let form = vec![("text".to_owned(), "hello".to_owned())];
        assert_eq!(post, Ok(Request::Post { url: "/events".into(), form }));
        assert_eq!(page.submit(&key("away"), &view), Err("this form posts to another site".into()));
        assert_eq!(page.submit(&key("lost"), &view), Err("this button is in no form".into()));
        assert_eq!(page.submit("#nope", &view), Err("the page changed: no such button".into()));
        assert_eq!(Request::Get("/x".into()).url(), "/x");
    }
}

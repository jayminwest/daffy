//! The dashboard's vocabulary as the layout knows it: the tags its pages
//! use and the classes of `daffy.css` (`fleetd/dashboard-design.md`,
//! "Class vocabulary"). A page with a tag or a class outside it has
//! something the terminal may not show; the tests keep the lists whole.

use std::collections::BTreeSet;

use crate::html::{Element, Node};

pub const TAGS: [&str; 59] = [
    "a",
    "b",
    "body",
    "br",
    "button",
    "circle",
    "code",
    "datalist",
    "dd",
    "details",
    "div",
    "dl",
    "dt",
    "em",
    "fieldset",
    "figcaption",
    "figure",
    "form",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "head",
    "header",
    "html",
    "i",
    "img",
    "input",
    "label",
    "legend",
    "li",
    "line",
    "link",
    "main",
    "meta",
    "nav",
    "ol",
    "option",
    "p",
    "pre",
    "rect",
    "script",
    "span",
    "strong",
    "summary",
    "svg",
    "table",
    "tbody",
    "td",
    "text",
    "textarea",
    "th",
    "thead",
    "time",
    "title",
    "tr",
    "ul",
];

/// Every class a rule of `daffy.css` names, in its order (sorted).
pub const CLASSES: [&str; 94] = [
    "action", "add", "alert", "amb", "bad", "bar", "blu", "box", "cat", "cells", "chart", "code",
    "cols", "count", "crumb", "cur", "danger", "day", "del", "editor", "filters", "fix", "full",
    "g", "gray", "grn", "grow", "h0", "h1", "h2", "h3", "h4", "h5", "hbars", "hd", "heat", "id",
    "json", "k1", "k2", "k3", "k4", "k5", "k6", "k7", "k8", "kv", "lane", "legend", "line", "ln",
    "log", "login", "mb", "menu", "meta", "meter", "meters", "mini", "more", "mw", "narrow",
    "note", "num", "pager", "plot", "prose", "ramp", "range", "raw", "red", "redb", "row", "scat",
    "seg", "small", "spark", "st", "stack", "status", "tab", "tabs", "tbox", "tile", "tiles",
    "time", "tl", "track", "vbars", "warn", "wide", "xax", "yax", "zebra",
];

fn walk(el: &Element, out: &mut BTreeSet<String>) {
    if !TAGS.contains(&el.tag.as_str()) {
        out.insert(format!("<{}>", el.tag));
    }
    out.extend(el.classes().filter(|c| !CLASSES.contains(c)).map(|c| format!(".{c}")));
    for child in el.elements() {
        walk(child, out);
    }
}

/// The tags (`<x>`) and classes (`.x`) of `dom` outside the vocabulary.
pub fn unknown(dom: &[Node]) -> Vec<String> {
    let mut out = BTreeSet::new();
    for node in dom {
        if let Node::Element(el) = node {
            walk(el, &mut out);
        }
    }
    out.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::html::parse;

    /// The ratchet: a class the stylesheet gains fails here until the
    /// layout has been taught it (or it is added as one that needs nothing).
    #[test]
    fn the_class_list_is_the_stylesheets() {
        let css = include_str!("../../fleetd/src/features/dashboard/daffy.css");
        let mut found = BTreeSet::new();
        let mut rest = css;
        while let Some(open) = rest.find("/*") {
            classes(&rest[..open], &mut found);
            rest = rest[open..].split_once("*/").map_or("", |(_, after)| after);
        }
        classes(rest, &mut found);
        assert_eq!(found.into_iter().collect::<Vec<_>>(), CLASSES);
    }

    /// The class names in `css`: a dot, a letter, then letters, digits, hyphens.
    fn classes(css: &str, out: &mut BTreeSet<String>) {
        for (at, _) in css.match_indices('.') {
            let name: String = css[at + 1..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
                .collect();
            if name.starts_with(|c: char| c.is_ascii_lowercase()) {
                out.insert(name);
            }
        }
    }

    #[test]
    fn a_tag_or_a_class_outside_the_vocabulary_is_named() {
        let dom = parse(
            r#"<div class="tiles nope"><marquee class="tile">x</marquee></div><p class="note">y</p>"#,
        );
        assert_eq!(unknown(&dom), [".nope", "<marquee>"]);
    }
}

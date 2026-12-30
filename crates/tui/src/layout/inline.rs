//! Text and controls in a line: the tokens of a paragraph ([`Tok`]) and how
//! they wrap ([`wrap`]). A link, an input, a checkbox and a button are
//! focus targets; a one-row chart (`svg`: a meter, a spark) takes the room
//! the line has left.

use super::{Cx, Kind, Lay, is_block};
use crate::chart;
use crate::html::{Element, Node};
use crate::style::{Color, Line, Span};

/// One piece of a paragraph.
pub(super) enum Tok<'a> {
    /// Text that is not broken, unless it is longer than a line.
    Word(Span),
    /// A key hint: it stays on the line of the word after it.
    Tag(Span),
    /// Space between words: dropped at the start and end of a line unless
    /// white space is kept.
    Space(Span),
    /// The line ends here.
    Break,
    /// A chart of one row, as wide as the line has room.
    Fill(&'a Element),
}

/// The widest a one-row chart in a line gets.
const FILL_MAX: usize = 40;
/// The widest an input is drawn.
const INPUT_MAX: usize = 60;

impl Lay<'_> {
    /// The tokens of `nodes`, the children of the element of `cx`.
    pub(super) fn inline<'a>(&mut self, nodes: &'a [Node], cx: &Cx, out: &mut Vec<Tok<'a>>) {
        for (i, node) in nodes.iter().enumerate() {
            self.node(node, i, cx, out);
        }
    }

    /// The tokens of one child of the element of `cx`.
    pub(super) fn node<'a>(
        &mut self,
        node: &'a Node,
        index: usize,
        cx: &Cx,
        out: &mut Vec<Tok<'a>>,
    ) {
        match node {
            Node::Text(t) if cx.pre => kept(t, cx, out),
            Node::Text(t) => words(t, cx, out),
            Node::Element(el) if self.hidden(el) => {}
            Node::Element(el) => {
                if cx.gap > 0 && !out.is_empty() {
                    out.push(Tok::Space(Span::plain(" ".repeat(cx.gap))));
                }
                self.element(el, &cx.child(el, index), out);
            }
        }
    }

    /// The tokens of `el`; `cx` is its own context.
    fn element<'a>(&mut self, el: &'a Element, cx: &Cx, out: &mut Vec<Tok<'a>>) {
        let word = |text: String| Tok::Word(Span { text, style: cx.style, focus: cx.focus });
        match el.tag.as_str() {
            "br" => out.push(Tok::Break),
            "img" => {
                let alt = el.attr("alt").unwrap_or_default().trim();
                let text = if alt.is_empty() {
                    "[image]".to_owned()
                } else {
                    format!("[image: {alt}]")
                };
                let mut style = cx.style;
                style.fg = Color::Gray;
                out.push(Tok::Word(Span { text, style, focus: cx.focus }));
            }
            "a" => self.link(el, cx, out),
            "input" => self.input(el, cx, out),
            "button" => self.button(el, cx, out),
            "svg" if cx.legend => {
                out.extend([Tok::Word(chart::swatch(el)), Tok::Space(Span::plain(" "))]);
            }
            "svg" => {
                out.push(Tok::Fill(el));
                // A meter's value is only in its tooltip: say it.
                let value = el.find(&|e| e.tag == "title").map(Element::text);
                if let Some(text) = value.filter(|_| el.has_class("meter") && !cx.mini) {
                    let text = text.rsplit(": ").next().unwrap_or_default().to_owned();
                    let mut span = Span::new(text, cx.style);
                    span.style.fg = Color::Gray;
                    out.extend([Tok::Space(Span::plain(" ")), Tok::Word(span)]);
                }
            }
            "i" if el.children.is_empty() => {
                let swatch = match el.classes().find(|c| c.starts_with('h')) {
                    Some(step) => chart::shade(step, 1),
                    None => Span::new("■", cx.style),
                };
                out.extend([Tok::Word(swatch), Tok::Space(Span::plain(" "))]);
            }
            _ if el.has_class("count") => {
                if matches!(out.last(), Some(Tok::Word(_))) {
                    out.push(Tok::Space(Span::plain(" ")));
                }
                out.push(word(format!("({})", el.text().trim())));
            }
            _ if is_block(el) => {
                out.push(Tok::Break);
                self.inline(&el.children, cx, out);
                out.push(Tok::Break);
            }
            _ => self.inline(&el.children, cx, out),
        }
    }

    fn link<'a>(&mut self, el: &'a Element, cx: &Cx, out: &mut Vec<Tok<'a>>) {
        let Some(href) = el.attr("href") else {
            return self.inline(&el.children, cx, out);
        };
        let mut cx = cx.clone();
        let at = self.target(&cx.key, Kind::Link, href);
        out.extend(self.label(at).map(Tok::Tag));
        cx.focus = Some(at);
        cx.style.underline = true;
        if cx.style.fg == Color::Default {
            cx.style.fg = Color::Blue;
        }
        self.inline(&el.children, &cx, out);
    }

    fn input(&mut self, el: &Element, cx: &Cx, out: &mut Vec<Tok<'_>>) {
        let name = el.attr("name").unwrap_or_default();
        if el.attr("type") == Some("file") {
            let mut style = cx.style;
            style.fg = Color::Gray;
            out.push(Tok::Word(Span { text: "[attach]".into(), style, focus: cx.focus }));
            return;
        }
        if el.attr("type") == Some("checkbox") {
            let on = self.view.checks.get(&cx.key).copied().unwrap_or(el.has("checked"));
            let label = el.attr("aria-label").unwrap_or(name);
            let at = self.target(&cx.key, Kind::Check, label);
            out.extend(self.label(at).map(Tok::Tag));
            let text = if on { "[x]" } else { "[ ]" };
            out.push(Tok::Word(Span { text: text.into(), style: cx.style, focus: Some(at) }));
            return;
        }
        let typed = self.view.values.get(&cx.key).map(String::as_str);
        let value = typed.or(el.attr("value")).unwrap_or_default();
        let size = el.attr("size").and_then(|s| s.parse().ok()).unwrap_or(20_usize);
        let mut style = cx.style;
        let shown = if value.is_empty() {
            style.fg = Color::Gray;
            el.attr("placeholder").unwrap_or_default()
        } else {
            value
        };
        let width = shown.chars().count().max(size).min(INPUT_MAX);
        let shown: String = shown.chars().take(width).collect();
        let at = self.target(&cx.key, Kind::Text, name);
        out.extend(self.label(at).map(Tok::Tag));
        out.push(Tok::Word(Span { text: format!("[{shown:<width$}]"), style, focus: Some(at) }));
    }

    fn button(&mut self, el: &Element, cx: &Cx, out: &mut Vec<Tok<'_>>) {
        let label = el.text();
        let label = label.trim();
        if label.is_empty() {
            return;
        }
        let mut span = Span::new(format!("[ {label} ]"), cx.style.bold());
        if el.has("disabled") {
            span.style.fg = Color::Gray;
        } else {
            let to = el.attr("formaction").unwrap_or("submit");
            let at = self.target(&cx.key, Kind::Button, to);
            out.extend(self.label(at).map(Tok::Tag));
            span.focus = Some(at);
        }
        out.push(Tok::Word(span));
    }
}

/// Text whose white space is one space.
fn words(text: &str, cx: &Cx, out: &mut Vec<Tok<'_>>) {
    let span = |t: &str| Span { text: t.into(), style: cx.style, focus: cx.focus };
    if text.starts_with(char::is_whitespace) {
        out.push(Tok::Space(span(" ")));
    }
    let mut any = false;
    for word in text.split_whitespace() {
        if any {
            out.push(Tok::Space(span(" ")));
        }
        any = true;
        out.push(Tok::Word(span(word)));
    }
    if any && text.ends_with(char::is_whitespace) {
        out.push(Tok::Space(span(" ")));
    }
}

/// Text whose white space is kept: its line ends and its runs of spaces.
fn kept(text: &str, cx: &Cx, out: &mut Vec<Tok<'_>>) {
    let span = |t: String| Span { text: t, style: cx.style, focus: cx.focus };
    for (i, line) in text.split('\n').enumerate() {
        if i > 0 {
            out.push(Tok::Break);
        }
        let line = line.trim_end_matches('\r').replace('\t', "    ");
        let mut rest = line.as_str();
        while !rest.is_empty() {
            let space = rest.starts_with(' ');
            let end = rest.find(|c: char| (c == ' ') != space).unwrap_or(rest.len());
            let piece = span(rest[..end].to_owned());
            out.push(if space { Tok::Space(piece) } else { Tok::Word(piece) });
            rest = &rest[end..];
        }
    }
}

/// A one-row chart in `w` columns.
fn fill(svg: &Element, w: usize) -> Line {
    if svg.has_class("spark") {
        chart::columns(svg, w.min(20), 1).pop().unwrap_or_default()
    } else {
        chart::strip(svg, w)
    }
}

/// The paragraph being wrapped.
struct Para {
    width: usize,
    pre: bool,
    out: Vec<Line>,
    line: Line,
    used: usize,
    /// The space before the next word, if the word stays on this line.
    space: Option<Span>,
    /// The key hint before the next word.
    tag: Option<Span>,
}

impl Para {
    fn end_line(&mut self) {
        self.out.push(std::mem::take(&mut self.line));
        self.used = 0;
        self.space = None;
    }

    fn put_space(&mut self) {
        if let Some(space) = self.space.take().filter(|s| self.used + s.width() < self.width) {
            self.used += space.width();
            self.line.push(space);
        }
    }

    /// A key hint no word followed is a word itself.
    fn flush(&mut self) {
        if let Some(tag) = self.tag.take() {
            self.word(tag);
        }
    }

    fn word(&mut self, span: Span) {
        let tag = self.tag.take();
        let space = self.space.as_ref().map_or(0, Span::width);
        let lead = tag.as_ref().map_or(0, Span::width);
        if self.used > 0 && self.used + space + lead + span.width() > self.width {
            self.end_line();
        }
        self.put_space();
        if let Some(tag) = tag {
            self.push(tag);
        }
        self.push(span);
    }

    /// Adds `span` to the line, broken where the line is full.
    fn push(&mut self, mut span: Span) {
        while self.used + span.width() > self.width {
            let room = self.width - self.used;
            if room > 0 {
                let head: String = span.text.chars().take(room).collect();
                span.text = span.text.chars().skip(room).collect();
                self.line.push(Span { text: head, ..span.clone() });
            }
            self.end_line();
        }
        self.used += span.width();
        self.line.push(span);
    }

    fn fill(&mut self, svg: &Element) {
        let space = self.space.as_ref().map_or(0, Span::width);
        if self.used > 0 && self.width.saturating_sub(self.used + space) < 8 {
            self.end_line();
        }
        self.put_space();
        let chart = fill(svg, (self.width - self.used).clamp(1, FILL_MAX));
        self.used += crate::style::width(&chart);
        self.line.extend(chart);
    }
}

/// The lines of a paragraph in `width` columns. With `pre` its white space
/// is kept; a paragraph of white space only has no lines.
pub(super) fn wrap(toks: Vec<Tok<'_>>, width: usize, pre: bool) -> Vec<Line> {
    if toks.iter().all(|t| matches!(t, Tok::Space(_) | Tok::Break)) {
        return Vec::new();
    }
    let mut p = Para {
        width: width.max(1),
        pre,
        out: Vec::new(),
        line: Line::new(),
        used: 0,
        space: None,
        tag: None,
    };
    for tok in toks {
        match tok {
            Tok::Break if p.line.is_empty() && !p.pre => p.space = None,
            // A blank line of the text itself: not spacing.
            Tok::Break if p.line.is_empty() => p.out.push(vec![Span::plain("")]),
            Tok::Break => {
                p.flush();
                p.end_line();
            }
            Tok::Tag(s) => {
                p.flush();
                p.tag = Some(s);
            }
            Tok::Space(s) if p.pre || p.used > 0 => {
                let wider = p.space.as_ref().is_none_or(|old| old.width() < s.width());
                if wider {
                    p.space = Some(s);
                }
            }
            Tok::Space(_) => {}
            Tok::Word(s) => p.word(s),
            Tok::Fill(svg) => {
                p.flush();
                p.fill(svg);
            }
        }
    }
    p.flush();
    if !p.line.is_empty() {
        p.out.push(p.line);
    }
    p.out
}

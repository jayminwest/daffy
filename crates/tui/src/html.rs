//! The dashboard's markup as a tree. fleetd's `ui` module writes every page
//! (`fleetd/dashboard-design.md`), so the parser reads what that module
//! writes: tags, quoted attributes, the five entities and numeric ones. It
//! never fails: markup it does not know becomes text or is closed at the end.

/// One node of a page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    Element(Element),
    Text(String),
}

/// An element: its tag in lower case, its attributes in order, its children.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Element {
    pub tag: String,
    pub attrs: Vec<(String, String)>,
    pub children: Vec<Node>,
}

/// Elements with no end tag.
const VOID: [&str; 6] = ["meta", "link", "input", "br", "hr", "img"];
/// Elements whose content is text up to their end tag.
const RAW: [&str; 4] = ["script", "style", "textarea", "title"];

impl Element {
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }

    pub fn has(&self, name: &str) -> bool {
        self.attr(name).is_some()
    }

    pub fn classes(&self) -> impl Iterator<Item = &str> {
        self.attr("class").unwrap_or_default().split_ascii_whitespace()
    }

    pub fn has_class(&self, class: &str) -> bool {
        self.classes().any(|c| c == class)
    }

    /// The first of `classes` the element has.
    pub fn class_of<'a>(&self, classes: &[&'a str]) -> Option<&'a str> {
        classes.iter().copied().find(|c| self.has_class(c))
    }

    /// The child elements, without the text between them.
    pub fn elements(&self) -> impl Iterator<Item = &Element> {
        self.children.iter().filter_map(|n| match n {
            Node::Element(e) => Some(e),
            Node::Text(_) => None,
        })
    }

    /// All the text under the element, as written, without the tooltips
    /// (`title` elements).
    pub fn text(&self) -> String {
        let mut out = String::new();
        text_into(&self.children, &mut out);
        out
    }

    /// The first element under this one, itself included, that `pred` takes.
    pub fn find<'a>(&'a self, pred: &dyn Fn(&Element) -> bool) -> Option<&'a Element> {
        if pred(self) {
            return Some(self);
        }
        self.elements().find_map(|e| e.find(pred))
    }

    /// Every element under this one, itself included, that `pred` takes.
    pub fn all<'a>(&'a self, pred: &dyn Fn(&Element) -> bool, out: &mut Vec<&'a Element>) {
        if pred(self) {
            out.push(self);
        }
        for e in self.elements() {
            e.all(pred, out);
        }
    }
}

fn text_into(nodes: &[Node], out: &mut String) {
    for n in nodes {
        match n {
            Node::Text(t) => out.push_str(t),
            Node::Element(e) if e.tag == "title" => {}
            Node::Element(e) => text_into(&e.children, out),
        }
    }
}

/// The key of child `index` of the node with key `parent`: `#id` for an
/// element with an id, else its place under its parent. A key names the
/// same element after a reload, and after a patch elsewhere in the page.
pub fn key(parent: &str, index: usize, el: &Element) -> String {
    match el.attr("id") {
        Some(id) if !id.is_empty() => format!("#{id}"),
        _ => format!("{parent}/{index}"),
    }
}

/// The elements from a root down to the one with `key`, that one last.
pub fn path<'a>(roots: &'a [Node], want: &str) -> Vec<&'a Element> {
    let mut found = Vec::new();
    walk(roots, "", want, &mut found);
    found.reverse();
    found
}

fn walk<'a>(nodes: &'a [Node], parent: &str, want: &str, found: &mut Vec<&'a Element>) -> bool {
    for (i, n) in nodes.iter().enumerate() {
        let Node::Element(e) = n else { continue };
        let k = key(parent, i, e);
        if k == want || walk(&e.children, &k, want, found) {
            found.push(e);
            return true;
        }
    }
    false
}

/// What a patch does to the element with an id (`fleetd/dashboard.md`,
/// "Live updates").
pub enum Change {
    /// The element becomes these nodes.
    Replace(Vec<Node>),
    /// These nodes go first in the element, or in its `tbody` if it has one.
    Prepend(Vec<Node>),
    /// These nodes go last in the element.
    Append(Vec<Node>),
    Remove,
}

/// Applies `change` to the element with `id`. False: no such element.
pub fn change(nodes: &mut Vec<Node>, id: &str, change: &mut Option<Change>) -> bool {
    let at = nodes.iter().position(|n| matches!(n, Node::Element(e) if e.attr("id") == Some(id)));
    if let Some(at) = at {
        match change.take() {
            Some(Change::Replace(new)) => {
                nodes.splice(at..=at, new);
            }
            Some(Change::Remove) => {
                nodes.remove(at);
            }
            Some(Change::Prepend(new)) => {
                if let Node::Element(e) = &mut nodes[at] {
                    let body = e
                        .children
                        .iter()
                        .position(|n| matches!(n, Node::Element(c) if c.tag == "tbody"));
                    let into = match body.and_then(|b| e.children.get_mut(b)) {
                        Some(Node::Element(tbody)) => &mut tbody.children,
                        _ => &mut e.children,
                    };
                    into.splice(0..0, new);
                }
            }
            Some(Change::Append(new)) => {
                if let Node::Element(e) = &mut nodes[at] {
                    e.children.extend(new);
                }
            }
            None => {}
        }
        return true;
    }
    nodes.iter_mut().any(|n| match n {
        Node::Element(e) => self::change(&mut e.children, id, change),
        Node::Text(_) => false,
    })
}

/// `src` with its entities as characters.
pub fn decode(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut rest = src;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let end = rest.find(';').filter(|e| *e <= 10);
        if let Some((e, c)) = end.and_then(|e| entity(&rest[1..e]).map(|c| (e, c))) {
            out.push(c);
            rest = &rest[e + 1..];
        } else {
            out.push('&');
            rest = &rest[1..];
        }
    }
    out.push_str(rest);
    out
}

fn entity(name: &str) -> Option<char> {
    let code = match name {
        "amp" => return Some('&'),
        "lt" => return Some('<'),
        "gt" => return Some('>'),
        "quot" => return Some('"'),
        "apos" => return Some('\''),
        "nbsp" => return Some(' '),
        _ => name.strip_prefix('#')?,
    };
    let n = match code.strip_prefix(['x', 'X']) {
        Some(hex) => u32::from_str_radix(hex, 16).ok()?,
        None => code.parse().ok()?,
    };
    char::from_u32(n)
}

/// The nodes of `src`: a page or a patch's fragment.
pub fn parse(src: &str) -> Vec<Node> {
    let mut p = Parser { src, at: 0, open: vec![Element::default()] };
    while p.at < src.len() {
        p.step();
    }
    while p.open.len() > 1 {
        p.close();
    }
    p.open.pop().map(|root| root.children).unwrap_or_default()
}

struct Parser<'a> {
    src: &'a str,
    at: usize,
    /// The open elements; the first is the root that holds the result.
    open: Vec<Element>,
}

impl<'a> Parser<'a> {
    fn rest(&self) -> &'a str {
        &self.src[self.at..]
    }

    fn push(&mut self, node: Node) {
        if let Some(top) = self.open.last_mut() {
            top.children.push(node);
        }
    }

    /// Ends the innermost open element.
    fn close(&mut self) {
        if let Some(done) = self.open.pop() {
            self.push(Node::Element(done));
        }
    }

    fn skip_past(&mut self, end: &str) {
        self.at = self.rest().find(end).map_or(self.src.len(), |i| self.at + i + end.len());
    }

    fn step(&mut self) {
        let rest = self.rest();
        if rest.starts_with("<!--") {
            self.skip_past("-->");
        } else if rest.starts_with("<!") || rest.starts_with("<?") {
            self.skip_past(">");
        } else if let Some(after) = rest.strip_prefix("</") {
            let name = after.split('>').next().unwrap_or_default().trim().to_ascii_lowercase();
            self.skip_past(">");
            if let Some(depth) = self.open.iter().rposition(|e| e.tag == name).filter(|d| *d > 0) {
                while self.open.len() > depth {
                    self.close();
                }
            }
        } else if rest.starts_with('<') && rest[1..].starts_with(|c: char| c.is_ascii_alphabetic())
        {
            self.tag();
        } else {
            let end = rest[1..].find('<').map_or(rest.len(), |i| i + 1);
            let text = decode(&rest[..end]);
            self.at += end;
            self.push(Node::Text(text));
        }
    }

    /// A start tag at the cursor.
    fn tag(&mut self) {
        self.at += 1;
        let rest = self.rest();
        let end = rest.find(|c: char| c.is_ascii_whitespace() || c == '>' || c == '/');
        let end = end.unwrap_or(rest.len());
        let tag = rest[..end].to_ascii_lowercase();
        self.at += end;
        let (attrs, empty) = self.attrs();
        let mut el = Element { tag, attrs, children: Vec::new() };
        if RAW.contains(&el.tag.as_str()) {
            let close = format!("</{}", el.tag);
            let rest = self.rest();
            let end = rest.find(&close).unwrap_or(rest.len());
            let body = &rest[..end];
            let body =
                if el.tag == "textarea" { body.strip_prefix('\n').unwrap_or(body) } else { body };
            if !body.is_empty() {
                let text = if el.tag == "script" || el.tag == "style" {
                    body.to_owned()
                } else {
                    decode(body)
                };
                el.children.push(Node::Text(text));
            }
            self.at += end;
            self.skip_past(">");
            self.push(Node::Element(el));
        } else if empty || VOID.contains(&el.tag.as_str()) {
            self.push(Node::Element(el));
        } else {
            self.open.push(el);
        }
    }

    /// The attributes up to the tag's `>`, and whether it ended with `/>`.
    fn attrs(&mut self) -> (Vec<(String, String)>, bool) {
        let mut attrs = Vec::new();
        loop {
            let rest = self.rest();
            let trimmed = rest.trim_start();
            self.at += rest.len() - trimmed.len();
            if trimmed.is_empty() {
                return (attrs, false);
            }
            if let Some(after) = trimmed.strip_prefix("/>").or_else(|| trimmed.strip_prefix('>')) {
                let empty = trimmed.starts_with('/');
                self.at = self.src.len() - after.len();
                return (attrs, empty);
            }
            if trimmed.starts_with('/') {
                self.at += 1;
                continue;
            }
            let end = trimmed
                .find(|c: char| c.is_ascii_whitespace() || c == '=' || c == '>' || c == '/')
                .unwrap_or(trimmed.len())
                .max(1);
            let name = trimmed[..end].to_ascii_lowercase();
            self.at += end;
            let value = self.value();
            attrs.push((name, value));
        }
    }

    /// The value after an attribute's name: `""` when it has none.
    fn value(&mut self) -> String {
        let Some(after) = self.rest().trim_start().strip_prefix('=') else {
            return String::new();
        };
        let after = after.trim_start();
        self.at = self.src.len() - after.len();
        let quote = after.chars().next().filter(|c| *c == '"' || *c == '\'');
        let (raw, used) = if let Some(q) = quote {
            let body = &after[1..];
            let end = body.find(q).unwrap_or(body.len());
            (&body[..end], (end + 2).min(after.len()))
        } else {
            let end = after.find(|c: char| c.is_ascii_whitespace() || c == '>');
            let end = end.unwrap_or(after.len());
            (&after[..end], end)
        };
        self.at += used;
        decode(raw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn el(nodes: &[Node]) -> &Element {
        match &nodes[0] {
            Node::Element(e) => e,
            Node::Text(t) => panic!("text {t:?}"),
        }
    }

    #[test]
    fn markup_is_parsed_as_a_browser_reads_it() {
        let dom = parse(
            "<!doctype html><!-- note --><div id=a class='x  y' hidden data-n=\"1 &amp; 2\">one<br>two <b>bold</b>\n\
             <input name=q value=v><img src=x /><svg><rect width=\"5\"/><title>tip</title></svg></div>",
        );
        let div = el(&dom);
        assert_eq!(
            (div.tag.as_str(), div.attr("id"), div.attr("data-n")),
            ("div", Some("a"), Some("1 & 2"))
        );
        assert!(div.has("hidden") && div.has_class("y") && !div.has_class("z"));
        assert_eq!(div.classes().collect::<Vec<_>>(), ["x", "y"]);
        assert_eq!(div.class_of(&["q", "y", "x"]), Some("y"));
        let tags: Vec<&str> = div.elements().map(|e| e.tag.as_str()).collect();
        assert_eq!(tags, ["br", "b", "input", "img", "svg"]);
        // A tooltip is not text.
        assert_eq!(div.text(), "onetwo bold\n");
        let mut rects = Vec::new();
        div.all(&|e| e.tag == "rect", &mut rects);
        assert_eq!(rects.len(), 1);
    }

    #[test]
    fn raw_text_entities_and_markup_cut_short() {
        let dom =
            parse("<textarea>\n<b>not a tag</b> &lt;\n</textarea><script>if (a < b) {}</script>");
        assert_eq!(el(&dom).text(), "<b>not a tag</b> <\n");
        assert_eq!(
            decode("&lt;&gt;&amp;&quot;&#39;&#x41;&#66;&nbsp;&nope; & &toolongtobeanentity;"),
            "<>&\"'AB &nope; & &toolongtobeanentity;"
        );
        // Tags never closed, a stray close, a tag cut off: no panic, the text stays.
        for cut in [
            "<p>one<p>two</div>three",
            "<div><span>x",
            "<a href=\"/x",
            "a < b",
            "</p>x<",
            "<div class=>y</div>",
        ] {
            let dom = parse(cut);
            assert!(!dom.is_empty(), "{cut}");
        }
        let dom = parse("<ul><li>one<li>two</ul>after");
        assert_eq!(el(&dom).text(), "onetwo");
    }

    #[test]
    fn an_element_has_a_key_that_finds_it_again() {
        let dom = parse("<main><p>a</p><div id=\"box\"><span>b</span></div></main>");
        let main = el(&dom);
        let p = main.elements().next().unwrap();
        let k = key(&key("", 0, main), 0, p);
        assert_eq!(path(&dom, &k).last().map(|e| e.tag.as_str()), Some("p"));
        let chain: Vec<&str> = path(&dom, "#box").iter().map(|e| e.tag.as_str()).collect();
        assert_eq!(chain, ["main", "div"]);
        assert_eq!(path(&dom, "#nope").len(), 0);
    }

    #[test]
    fn a_change_is_applied_to_the_element_with_the_id() {
        let mut dom = parse(
            "<table id=\"t\"><thead><tr><th>h</th></tr></thead><tbody><tr id=\"r1\"><td>1</td></tr></tbody></table>",
        );
        let row = parse("<tr id=\"r2\"><td>2</td></tr>");
        assert!(change(&mut dom, "t", &mut Some(Change::Prepend(row))));
        // New rows go on top of the body, under the head.
        assert_eq!(el(&dom).text(), "h21");
        assert!(change(&mut dom, "r1", &mut Some(Change::Remove)));
        assert!(change(
            &mut dom,
            "r2",
            &mut Some(Change::Replace(parse("<tr id=\"r3\"><td>3</td></tr>")))
        ));
        assert_eq!(el(&dom).text(), "h3");
        assert!(!change(&mut dom, "r2", &mut Some(Change::Remove)));
    }
}

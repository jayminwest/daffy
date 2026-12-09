//! The parts of a page that a stream keeps current, and the patches that
//! do it (`fleetd/dashboard.md`, "Live updates"). Each part is found by its
//! `id` in the HTML the page's own render made, so a patched page is the
//! page a reload shows.
//!
//! The HTML is fleetd's: every text and attribute value went through
//! `html::escape`, so `<` starts a tag and ` id="` is an attribute.

use std::collections::HashMap;

use serde::Serialize;

/// Tags with no end tag.
const VOID: [&str; 6] = ["br", "hr", "img", "input", "link", "meta"];

/// One SSE `patch`: put `html` in place of, or at the top of, the element
/// `id`, or remove it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(super) struct Patch {
    pub op: &'static str,
    pub id: String,
    pub html: String,
}

impl Patch {
    fn new(op: &'static str, id: &str, html: &str) -> Self {
        Self { op, id: id.to_owned(), html: html.to_owned() }
    }
}

/// A list whose new items go on top: the log, fleetd's events. Its items
/// have ids `<prefix><seq>`, newest first.
#[derive(Debug, Clone, Copy)]
pub(super) struct Follow {
    pub id: &'static str,
    pub prefix: &'static str,
    /// Items per page: this many new ones may hide more, so the whole list
    /// is replaced.
    pub page: usize,
}

/// What a stream keeps current on one page.
#[derive(Debug, Clone, Default)]
pub(super) struct Spec {
    /// Elements replaced whole when they change.
    pub replace: Vec<String>,
    /// Tables `(id, row prefix)` patched by row: a changed row is replaced,
    /// a gone row removed, and a new or moved row replaces the table.
    pub rows: Vec<(&'static str, &'static str)>,
    pub follow: Option<Follow>,
}

/// What the stream sent, so it sends each change once.
#[derive(Debug, Default)]
pub(super) struct Sent {
    parts: HashMap<String, String>,
    rows: HashMap<&'static str, Vec<(String, String)>>,
    /// The newest item of the followed list that the page has; `Some(0)`:
    /// none. `None` until known: the first look sets it and sends no item.
    pub cursor: Option<u64>,
}

impl Sent {
    /// After `cursor` (`Last-Event-ID`, or the page's newest item).
    pub fn after(cursor: Option<u64>) -> Self {
        Self { cursor, ..Self::default() }
    }

    /// The patches from what the stream sent to `page`, each with the
    /// cursor once the browser applied it. The followed list is last, so a
    /// reconnect after any patch resumes right.
    pub fn patches(&mut self, spec: &Spec, page: &str) -> Vec<(Patch, Option<u64>)> {
        let mut out = Vec::new();
        for id in &spec.replace {
            let now = find(page, id);
            let was = self.parts.get(id.as_str()).map(String::as_str);
            match now {
                Some(html) if was != Some(html) => {
                    out.push(Patch::new("replace", id, html));
                    self.parts.insert(id.clone(), html.to_owned());
                }
                None if was.is_some() => {
                    out.push(Patch::new("remove", id, ""));
                    self.parts.remove(id.as_str());
                }
                _ => {}
            }
        }
        for (id, prefix) in &spec.rows {
            if let Some(table) = find(page, id) {
                out.extend(self.rows(id, table, prefix));
            }
        }
        let mut out: Vec<_> = out.into_iter().map(|p| (p, self.cursor)).collect();
        if let Some(f) = spec.follow
            && let Some(list) = find(page, f.id)
            && let Some(p) = self.follow(f, list)
        {
            out.push((p, self.cursor));
        }
        out
    }

    fn rows(&mut self, id: &'static str, table: &str, prefix: &str) -> Vec<Patch> {
        let now: Vec<(String, String)> = children(table, prefix)
            .into_iter()
            .map(|(k, h)| (k.to_owned(), h.to_owned()))
            .collect();
        let was = self.rows.insert(id, now.clone());
        let Some(was) = was else { return vec![Patch::new("replace", id, table)] };
        let mut kept = was.iter().filter(|(k, _)| now.iter().any(|(n, _)| n == k));
        if !now.iter().all(|(k, _)| kept.next().is_some_and(|(w, _)| w == k)) {
            // A new row, or the order changed.
            return vec![Patch::new("replace", id, table)];
        }
        let mut out: Vec<Patch> = was
            .iter()
            .filter(|(k, _)| !now.iter().any(|(n, _)| n == k))
            .map(|(k, _)| Patch::new("remove", k, ""))
            .collect();
        for (k, html) in &now {
            if was.iter().any(|(w, h)| w == k && h != html) {
                out.push(Patch::new("replace", k, html));
            }
        }
        out
    }

    fn follow(&mut self, f: Follow, list: &str) -> Option<Patch> {
        let items: Vec<(u64, &str)> = children(list, f.prefix)
            .into_iter()
            .filter_map(|(id, html)| Some((id.strip_prefix(f.prefix)?.parse().ok()?, html)))
            .collect();
        let newest = items.first().map_or(0, |(n, _)| *n);
        let Some(cursor) = self.cursor else {
            self.cursor = Some(newest);
            return None;
        };
        let new: Vec<&str> = items.iter().filter(|(n, _)| *n > cursor).map(|(_, h)| *h).collect();
        if new.is_empty() {
            return None;
        }
        self.cursor = Some(newest);
        // An empty list holds a "None" text, and a full page may hide more.
        if cursor == 0 || new.len() >= f.page {
            return Some(Patch::new("replace", f.id, list));
        }
        let html = new.iter().fold(String::new(), |mut s, h| {
            s.push_str(h);
            s.push('\n');
            s
        });
        Some(Patch::new("prepend", f.id, &html))
    }
}

/// The element `id` of `html`, start tag to end tag.
pub(super) fn find<'a>(html: &'a str, id: &str) -> Option<&'a str> {
    let at = html.find(&format!(" id=\"{id}\""))?;
    element(html, at).map(|(_, el)| el)
}

/// The elements of `html` whose id starts with `prefix`, in order, as
/// `(id, element)`. One inside another is part of the outer one.
pub(super) fn children<'a>(html: &'a str, prefix: &str) -> Vec<(&'a str, &'a str)> {
    let needle = format!(" id=\"{prefix}");
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(at) = html[from..].find(&needle).map(|i| i + from) {
        let Some((start, el)) = element(html, at) else { break };
        let id = &html[at + 5..];
        let id = &id[..id.find('"').unwrap_or(0)];
        out.push((id, el));
        from = start + el.len();
    }
    out
}

/// The element whose start tag holds the attribute at `at`: its start and
/// the element.
fn element(html: &str, at: usize) -> Option<(usize, &str)> {
    let start = html[..at].rfind('<')?;
    let name = &html[start + 1..at];
    let name = &name[..name.find(|c: char| c.is_ascii_whitespace()).unwrap_or(name.len())];
    let open_end = at + html[at..].find('>')? + 1;
    if VOID.contains(&name) {
        return Some((start, &html[start..open_end]));
    }
    let (open, close) = (format!("<{name}"), format!("</{name}>"));
    let mut depth = 1;
    let mut i = open_end;
    loop {
        let next_close = html[i..].find(&close)? + i;
        let next_open = html[i..next_close].match_indices(&open).map(|(j, _)| j + i).find(|&j| {
            html[j + open.len()..].starts_with(|c: char| c == '>' || c.is_ascii_whitespace())
        });
        if let Some(j) = next_open {
            depth += 1;
            i = j + open.len();
        } else {
            depth -= 1;
            i = next_close + close.len();
            if depth == 0 {
                return Some((start, &html[start..i]));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::*;

    const PAGE: &str = "<main><p id=\"summary\">2 agents</p>\n<table id=\"agents\"><tbody>\n\
        <tr id=\"agent-a\"><td><input type=\"checkbox\" id=\"x\"></td><td><table><tr><td>in</td></tr></table></td></tr>\n\
        <tr id=\"agent-b\"><td>b</td></tr>\n</tbody></table>\n</main>";

    #[test]
    fn find_gives_the_whole_element_with_nested_tags_of_its_name() {
        assert_eq!(find(PAGE, "summary"), Some("<p id=\"summary\">2 agents</p>"));
        let a = find(PAGE, "agent-a").unwrap();
        assert!(a.starts_with("<tr id=\"agent-a\">") && a.ends_with("</table></td></tr>"), "{a}");
        assert_eq!(find(PAGE, "x"), Some("<input type=\"checkbox\" id=\"x\">"));
        assert!(find(PAGE, "agents").unwrap().ends_with("</tbody></table>"));
        assert_eq!(find(PAGE, "agent"), None);
        // Escaped text is no attribute.
        assert_eq!(find("<p>id=&quot;y&quot;</p>", "y"), None);
        let ids: Vec<&str> = children(PAGE, "agent-").into_iter().map(|(id, _)| id).collect();
        assert_eq!(ids, ["agent-a", "agent-b"]);
    }

    fn spec() -> Spec {
        Spec {
            replace: vec!["summary".into(), "gone".into()],
            rows: vec![("agents", "agent-")],
            follow: Some(Follow { id: "log", prefix: "ev-", page: 3 }),
        }
    }

    fn page(summary: &str, rows: &[(&str, &str)], log: &[u64]) -> String {
        let mut table = String::new();
        for (a, s) in rows {
            let _ = writeln!(table, "<tr id=\"agent-{a}\"><td>{s}</td></tr>");
        }
        let mut lines = String::new();
        for n in log {
            let _ = writeln!(lines, "<span id=\"ev-{n}\">{n}</span>");
        }
        if log.is_empty() {
            lines.push_str("No events.\n");
        }
        format!(
            "<p id=\"summary\">{summary}</p><table id=\"agents\"><tbody>\n{table}</tbody></table>\n\
             <pre id=\"log\">{lines}</pre>"
        )
    }

    fn ops(p: &[(Patch, Option<u64>)]) -> Vec<(&str, &str, Option<u64>)> {
        p.iter().map(|(p, c)| (p.op, p.id.as_str(), *c)).collect()
    }

    #[test]
    fn each_change_is_sent_once_by_part_by_row_and_by_new_item() {
        let mut sent = Sent::after(Some(5));
        let first = sent.patches(&spec(), &page("1", &[("a", "idle"), ("b", "idle")], &[7, 6, 5]));
        assert_eq!(
            ops(&first),
            [
                ("replace", "summary", Some(5)),
                ("replace", "agents", Some(5)),
                ("prepend", "log", Some(7))
            ]
        );
        assert_eq!(first[2].0.html, "<span id=\"ev-7\">7</span>\n<span id=\"ev-6\">6</span>\n");
        let same = page("1", &[("a", "idle"), ("b", "idle")], &[7, 6, 5]);
        assert_eq!(sent.patches(&spec(), &same), []);

        let next = page("1", &[("a", "working"), ("b", "idle")], &[8, 7, 6]);
        assert_eq!(
            ops(&sent.patches(&spec(), &next)),
            [("replace", "agent-a", Some(7)), ("prepend", "log", Some(8))]
        );
        let gone = page("2", &[("b", "idle")], &[8, 7, 6]);
        assert_eq!(
            ops(&sent.patches(&spec(), &gone)),
            [("replace", "summary", Some(8)), ("remove", "agent-a", Some(8))]
        );
        // A new row, or a new order, replaces the table.
        let moved = page("2", &[("c", "idle"), ("b", "idle")], &[8, 7, 6]);
        assert_eq!(ops(&sent.patches(&spec(), &moved)), [("replace", "agents", Some(8))]);
        // A full page of new items may hide more: the list is replaced.
        let burst = page("2", &[("c", "idle"), ("b", "idle")], &[11, 10, 9]);
        assert_eq!(ops(&sent.patches(&spec(), &burst)), [("replace", "log", Some(11))]);
    }

    #[test]
    fn the_first_look_sets_an_unknown_cursor_and_an_empty_list_is_replaced() {
        let mut sent = Sent::after(None);
        let p = sent.patches(&spec(), &page("1", &[], &[4, 3]));
        assert_eq!(ops(&p), [("replace", "summary", None), ("replace", "agents", None)]);
        assert_eq!(sent.cursor, Some(4));

        let mut sent = Sent::after(Some(0));
        assert_eq!(sent.patches(&spec(), &page("1", &[], &[])).len(), 2);
        let p = sent.patches(&spec(), &page("1", &[], &[1]));
        assert_eq!(ops(&p), [("replace", "log", Some(1))]);
        assert!(p[0].0.html.contains("ev-1") && !p[0].0.html.contains("No events"));
    }
}

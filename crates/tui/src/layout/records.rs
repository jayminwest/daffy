//! A list row and its full inspector share one set of controls. The raw
//! snapshot used for comparisons has neither hint letters nor line breaks
//! introduced by wrapping, so resizing or prepending cannot fake a change.

use super::{Cx, Lay, Layout, View, columns::Columns, hint};
use crate::html::{Element, Node};
use crate::style::{Color, Line, Span, Style, clip, plain, width};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sample {
    pub source: String,
    pub plot: Option<String>,
    reason: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Pin {
    pub name: String,
    pub values: Vec<Sample>,
    pub headers: Vec<String>,
}

#[derive(Debug)]
pub struct Record {
    pub key: String,
    pub detail: Vec<Line>,
    pub text: String,
    pub values: Vec<Sample>,
    pub signal: Color,
    pub changes: usize,
}

struct Row<'a> {
    el: &'a Element,
    cx: Cx,
    header: bool,
}

fn rows<'a>(el: &'a Element, cx: &Cx, head: bool, out: &mut Vec<Row<'a>>) {
    for (i, node) in el.children.iter().enumerate() {
        let Node::Element(child) = node else { continue };
        let c = cx.child(child, i);
        if child.tag == "tr" || child.has_class("ln") {
            let log_head = child.has_class("ln")
                && out.is_empty()
                && !child.has("id")
                && !el.has("aria-label");
            let header = head || log_head || child.elements().any(|e| e.tag == "th");
            out.push(Row { el: child, cx: c, header });
        } else if !child.has_class("day") {
            rows(child, &c, head || child.tag == "thead", out);
        }
    }
}

impl<'a> Row<'a> {
    fn cells(&self) -> bool {
        self.el.tag == "tr" || self.el.elements().next().is_some_and(|e| e.has_class("time"))
    }

    fn parts(&self) -> Vec<&'a Element> {
        if self.cells() { self.el.elements().collect() } else { vec![self.el] }
    }

    fn signal(&self) -> Color {
        let red =
            |e: &Element| e.class_of(&["red", "redb"]).is_some() && !e.text().trim().is_empty();
        if self.el.has_class("bad") || self.el.find(&red).is_some() {
            Color::Red
        } else if self.el.has_class("warn") {
            Color::Yellow
        } else {
            Color::Default
        }
    }

    fn fields(&self, lay: &mut Lay, w: usize) -> Vec<Vec<Line>> {
        let cx = self.cx.at(w);
        if !self.cells() {
            return vec![lay.blocks(&self.el.children, &Cx { pre: true, ..cx })];
        }
        let mut fields = Vec::new();
        for (i, node) in self.el.children.iter().enumerate() {
            let Node::Element(cell) = node else { continue };
            let c = cx.child(cell, i);
            if cell.tag == "details" {
                fields.push(lay.details(cell, &c));
            } else {
                let mut lines = lay.blocks(&cell.children, &c);
                if let Some(title) = cell.attr("title").filter(|_| cell.has_class("time")) {
                    lines.push(vec![Span::new(title, Style::fg(Color::Gray))]);
                }
                fields.push(lines);
            }
        }
        fields
    }
}

/// The inspector aligns short fields on one axis, giving prose the entire
/// width. An empty value is a dash, not a dangling label.
fn inspect(
    record: &mut Record,
    fields: Vec<Vec<Line>>,
    head: &[String],
    w: usize,
    pin: Option<&Pin>,
) {
    let label_width = head.iter().map(|h| h.chars().count()).max().unwrap_or(0).min(w / 3);
    let detail = &mut record.detail;
    for (i, mut lines) in fields.into_iter().enumerate() {
        let label = head.get(i).map_or("", String::as_str).trim();
        let current = record.values.get(i);
        let old = pin.and_then(|p| p.values.get(i)).filter(|v| Some(*v) != record.values.get(i));
        let gray = Style::fg(Color::Gray);
        let style = if old.is_some() { Style::fg(Color::Cyan).bold() } else { gray };
        if !label.is_empty() {
            let mut title = vec![Span::new(format!("{label:<label_width$}  "), style)];
            if lines.is_empty() {
                lines.push(vec![Span::new("—", gray)]);
            }
            if lines.len() == 1 && width(&title) + width(&lines[0]) <= w {
                title.extend(lines.remove(0));
            } else if !detail.is_empty() {
                detail.push(Line::new());
            }
            detail.push(clip(title, w));
        }
        detail.extend(lines);
        if let Some(reason) = current.and_then(|v| v.reason.as_deref()) {
            let indent = (label_width + 2).min(w.saturating_sub(reason.chars().count()));
            for chunk in reason.chars().collect::<Vec<_>>().chunks(w - indent) {
                let text: String = chunk.iter().collect();
                detail
                    .push(vec![Span::new(format!("{:indent$}{text}", ""), Style::fg(Color::Red))]);
            }
        }
        if let Some(previous) = old {
            record.changes += 1;
            let prefix = if label.is_empty() { 0 } else { label_width + 2 };
            detail.push(was(previous, prefix, w));
        }
    }
}

fn was(previous: &Sample, prefix: usize, w: usize) -> Line {
    let gray = Style::fg(Color::Gray);
    if let Some(plot) = &previous.plot {
        return vec![Span::new(format!("{:>prefix$}{plot}", "was  "), gray)];
    }
    let previous = previous.source.split_whitespace().collect::<Vec<_>>().join(" ");
    let was = if previous.is_empty() { "—" } else { &previous };
    let available = w.saturating_sub(prefix + 4);
    let mut short: String = was.chars().take(available).collect();
    if was.chars().count() > available {
        short.pop();
        short.push('…');
    }
    vec![Span::new(format!("{:prefix$}was {short}", ""), gray)]
}

fn value(el: &Element) -> Sample {
    // Sparkline tooltips contain the data; comparing a rasterized spark
    // instead would depend on the terminal width.
    if let Some(spark) = el.find(&|e| e.has_class("spark")) {
        let mut titles = Vec::new();
        spark.all(&|e| e.tag == "title", &mut titles);
        let source = titles.iter().map(|e| e.text()).collect::<Vec<_>>().join(" · ");
        let plot = crate::chart::columns(spark, 20, 1).pop().map(|line| plain(&line));
        return Sample { source, plot, reason: None };
    }
    let reason = el
        .find(&|e| e.has("title") && e.class_of(&["red", "redb"]).is_some())
        .and_then(|e| e.attr("title"))
        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "));
    Sample { source: el.text().trim().into(), plot: None, reason }
}

pub(super) fn collect(
    el: &Element,
    cx: &Cx,
    view: &View,
    list: usize,
    detail: usize,
    pin: Option<&Pin>,
) -> Layout {
    let mut all = Vec::new();
    rows(el, cx, false, &mut all);
    let headers = all.iter().find(|r| r.header).map(Row::parts).unwrap_or_default();
    let head: Vec<_> =
        headers
            .iter()
            .map(|e| {
                if e.find(&|el| el.has("data-all")).is_some() {
                    "Pick".to_owned()
                } else {
                    e.text()
                }
            })
            .collect();
    let pin = pin.filter(|p| p.headers == head);
    all.retain(|r| !r.header);
    let mut lay = Lay { view, focus: Vec::new(), surface: super::Surface::Terminal(&[]), hint: 1 };
    loop {
        let mut layout = Layout::default();
        let mut data = Vec::new();
        for (i, row) in all.iter().enumerate() {
            let fields = row.fields(&mut lay, detail);
            layout.rows.resize(lay.focus.len(), i);
            data.push(fields.iter().map(|v| v.first().cloned().unwrap_or_default()).collect());
            let values: Vec<_> = row.parts().iter().map(|el| value(el)).collect();
            let text = values
                .iter()
                .flat_map(|v| [v.source.as_str(), v.reason.as_deref().unwrap_or("")])
                .collect::<Vec<_>>()
                .join("\n");
            let mut record = Record {
                key: row.cx.key.clone(),
                detail: Vec::new(),
                text,
                values,
                signal: row.signal(),
                changes: 0,
            };
            inspect(&mut record, fields, &head, detail, pin);
            layout.records.push(record);
        }
        let needed = hint::length(lay.focus.len());
        if needed > lay.hint {
            lay.hint = needed;
            lay.focus.clear();
            continue;
        }
        layout.focus = lay.focus;
        layout.hint = lay.hint;
        let columns = Columns::fit(&headers, &layout, &mut data, list.saturating_sub(2));
        let titles: Vec<_> =
            head.iter().map(|h| vec![Span::new(h, Style::default().bold())]).collect();
        layout.head = columns.line(Span::plain(" "), &titles, None);
        layout.headers = head;
        layout.lines = all
            .iter()
            .zip(data)
            .enumerate()
            .map(|(i, (row, fields))| {
                let color = layout.records[i].signal;
                let mark = if color == Color::Default {
                    Span::plain(" ")
                } else {
                    Span::new("▌", Style::fg(color))
                };
                columns.line(mark, &fields, Some(row.el))
            })
            .collect();
        return layout;
    }
}

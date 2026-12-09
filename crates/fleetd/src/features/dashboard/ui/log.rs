//! The log block (`fleetd/dashboard-design.md`, "Components"): log lines
//! in `div.log > div.ln`, each a grid of its columns (time, seq, kind,
//! the actor if any, detail) whose first columns keep their width and
//! whose detail wraps in its own column; under the column titles. The text
//! of a line is `daffy log`'s (`daffy_core::logline`); its tone is its
//! row's tint (`ln bad`, `ln warn`, `ln gray`). When the lines span more
//! than one UTC day, `div.day` (the date) stands before the first line of
//! each day. On a phone, where a line's detail goes under its first
//! columns, a hairline stands between lines (the stylesheet's). The lines
//! are in the element `id`, which the page's stream follows when the block
//! follows.

use std::fmt::Write as _;

use daffy_core::Timestamp;
use daffy_core::logline::{LogLine, Tone};
use daffy_core::timefmt::{self, Zone};

use super::{Html, id_attr, json, size};
use crate::html::escape;

/// One line of a block.
pub(in super::super) struct Line {
    /// The element id: `<prefix><seq>`.
    pub id: String,
    pub event: LogLine,
    /// The event's time: the time column's `title`, in UTC.
    pub ts: Timestamp,
    /// The link on the seq: the event's page, if it has one.
    pub href: Option<String>,
    /// The whole of a detail the line cuts (a fleet event's payload, which
    /// has no page of its own): behind `show all` under the detail.
    pub more: Option<String>,
}

/// A log block: its lines in the element `id`.
pub(in super::super) struct LogBlock {
    id: String,
    follow: bool,
    by: bool,
    /// Each line's UTC date (`2026-12-08`) and its markup.
    lines: Vec<(String, String)>,
}

impl LogBlock {
    pub fn new(id: &str) -> Self {
        Self { id: id.to_owned(), follow: false, by: false, lines: Vec::new() }
    }

    /// The page's stream prepends new lines (`data-follow`).
    pub fn follow(mut self) -> Self {
        self.follow = true;
        self
    }

    /// The lines have the actor's column (fleetd's events).
    pub fn by(mut self) -> Self {
        self.by = true;
        self
    }

    /// The lines, newest first.
    pub fn lines(self, lines: impl IntoIterator<Item = Line>) -> Self {
        lines.into_iter().fold(self, |b, l| b.line(&l))
    }

    pub fn line(mut self, l: &Line) -> Self {
        let seq = match &l.href {
            Some(href) => format!("<a href=\"{}\">{}</a>", escape(href), escape(&l.event.seq)),
            None => escape(&l.event.seq),
        };
        let more = l.more.as_deref().map(more).unwrap_or_default();
        let html = format!(
            "<div id=\"{}\" class=\"{}\">{}{more}</div>",
            escape(&l.id),
            class(l.event.tone),
            cells(&l.event, Some(&timefmt::absolute(l.ts, &Zone::utc())), &seq)
        );
        self.lines.push((day(l.ts), html));
        self
    }

    /// The block; with no lines, one gray line that says so.
    pub fn render(&self) -> Html {
        let head = LogLine {
            time: "TIME".into(),
            seq: "SEQ".into(),
            kind: "KIND".into(),
            by: self.by.then(|| "BY".into()),
            detail: "DETAIL".into(),
            tone: Tone::Quiet,
        };
        let follow = if self.follow { " data-follow" } else { "" };
        let mut out = format!(
            "<div class=\"log\">\n<div class=\"ln gray\">{}</div>\n<div{}{follow}>\n",
            cells(&head, None, "SEQ"),
            id_attr(Some(&self.id))
        );
        let days = self.lines.windows(2).any(|w| w[0].0 != w[1].0);
        let mut last: Option<&str> = None;
        for (day, l) in &self.lines {
            if days && last != Some(day.as_str()) {
                let _ = writeln!(
                    out,
                    "<div class=\"day\"><span class=\"time\">{}</span></div>",
                    escape(day)
                );
            }
            last = Some(day);
            let _ = writeln!(out, "{l}");
        }
        if self.lines.is_empty() {
            out.push_str("<div class=\"ln gray\">No events.</div>\n");
        }
        out.push_str("</div>\n</div>\n");
        Html(out)
    }
}

/// The color of a line of a [`TextBlock`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in super::super) enum LineTone {
    Plain,
    /// An error stream's line: red.
    Red,
    /// A marker of lines left out: bold red.
    RedBold,
}

/// A block of text lines (a run's own log): each line its text as it is,
/// columns and all, wrapped anywhere past the block's width (a `.code`
/// span); its time in `title`. Under the column titles `head`. The
/// lines are in the block's element `id`, which the page's stream
/// replaces.
pub(in super::super) struct TextBlock {
    id: String,
    head: String,
    lines: Vec<String>,
    shown: usize,
    empty: String,
}

impl TextBlock {
    pub fn new(id: &str, head: &str) -> Self {
        Self {
            id: id.to_owned(),
            head: head.to_owned(),
            lines: Vec::new(),
            shown: 0,
            empty: "No lines.".into(),
        }
    }

    /// The gray line in place of a block with no lines (default `No lines.`).
    pub fn empty(mut self, text: &str) -> Self {
        text.clone_into(&mut self.empty);
        self
    }

    /// A gray line that is not a line of the text: where the others are.
    pub fn aside(mut self, text: &str) -> Self {
        self.lines.push(format!("<div class=\"ln gray\">{}</div>", escape(text)));
        self
    }

    /// A line: its element id, its time (`title`), its tone, its text.
    pub fn line(mut self, id: &str, title: &str, tone: LineTone, text: &str) -> Self {
        let class = match tone {
            LineTone::Plain => "ln",
            LineTone::Red => "ln red",
            LineTone::RedBold => "ln redb",
        };
        self.lines.push(format!(
            "<div id=\"{}\" class=\"{class}\" title=\"{}\"><span class=\"code\">{}</span></div>",
            escape(id),
            escape(title),
            escape(text)
        ));
        self.shown += 1;
        self
    }

    pub fn render(&self) -> Html {
        let mut out = format!(
            "<div class=\"log\"{}>\n<div class=\"ln gray\">{}</div>\n",
            id_attr(Some(&self.id)),
            escape(&self.head)
        );
        for l in &self.lines {
            let _ = writeln!(out, "{l}");
        }
        if self.shown == 0 {
            let _ = writeln!(out, "<div class=\"ln gray\">{}</div>", escape(&self.empty));
        }
        out.push_str("</div>\n");
        Html(out)
    }
}

/// The mark of a line of [`plain`]: a diff's added and removed lines,
/// its context gray.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in super::super) enum Mark {
    Plain,
    Add,
    Del,
    Gray,
}

impl Mark {
    fn class(self) -> &'static str {
        match self {
            Self::Plain => "ln",
            Self::Add => "ln add",
            Self::Del => "ln del",
            Self::Gray => "ln gray",
        }
    }
}

/// A block of plain lines (a diff, a file): `div.log` with the id `id`
/// and the name `label` for a screen reader, each line its text as it is
/// in its mark's color; `numbered`, each after its number, gray.
pub(in super::super) fn plain<'a>(
    id: &str,
    label: &str,
    numbered: bool,
    lines: impl IntoIterator<Item = (Mark, &'a str)>,
) -> Html {
    let mut out =
        format!("<div class=\"log\"{} aria-label=\"{}\">\n", id_attr(Some(id)), escape(label));
    for (i, (mark, text)) in lines.into_iter().enumerate() {
        let n = if numbered {
            format!("<span class=\"gray\">{:>4}  </span>", i + 1)
        } else {
            String::new()
        };
        let _ = writeln!(out, "<div class=\"{}\">{n}{}</div>", mark.class(), escape(text));
    }
    out.push_str("</div>\n");
    Html(out)
}

/// A line's class: `ln` and its tone's.
fn class(tone: Tone) -> String {
    match tone.class() {
        "" => "ln".to_owned(),
        t => format!("ln {t}"),
    }
}

/// The UTC date of `ts`: `2026-12-08`.
fn day(ts: Timestamp) -> String {
    timefmt::rfc3339(ts).chars().take(10).collect()
}

/// The whole of a cut detail, closed: `show all (1.2 KB)`, then its JSON
/// view (or code block) under the detail.
fn more(text: &str) -> String {
    format!(
        "<details class=\"more\"><summary>show all ({})</summary>{}</details>",
        size(text.len()),
        json::stored(text)
    )
}

/// The longest actor its column shows whole; a longer one ends in an
/// ellipsis (the stylesheet's), the whole in `title`. A kind is always
/// whole: its column is as wide as the longest kind.
const IDENT_SHOWN: usize = 20;

/// An actor column: never breaks; cut by the stylesheet past its column,
/// the whole in `title`.
fn ident(s: &str) -> String {
    let title = if s.chars().count() > IDENT_SHOWN {
        format!(" title=\"{}\"", escape(s))
    } else {
        String::new()
    };
    format!("<span class=\"id\"{title}>{}</span>", escape(s))
}

/// A line's columns; `seq` is markup.
fn cells(l: &LogLine, at: Option<&str>, seq: &str) -> String {
    let title = at.map(|t| format!(" title=\"{}\"", escape(t))).unwrap_or_default();
    let mut out = format!(
        "<span class=\"time\"{title}>{}</span><span class=\"num\">{seq}</span><span class=\"id\">{}</span>",
        escape(&l.time),
        escape(&l.kind)
    );
    if let Some(by) = &l.by {
        out.push_str(&ident(by));
    }
    let _ = write!(out, "<span class=\"code\">{}</span>", escape(&l.detail));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(by: Option<&str>, detail: &str, tone: Tone) -> LogLine {
        LogLine {
            time: "00:00:01".into(),
            seq: "4".into(),
            kind: "tool_call".into(),
            by: by.map(str::to_owned),
            detail: detail.into(),
            tone,
        }
    }

    #[test]
    fn a_text_block_keeps_each_lines_text_and_says_when_it_has_none() {
        let html = TextBlock::new("run-logs", "TIME  LINE")
            .aside("Earlier lines: elsewhere")
            .line("line-2", "at <t>", LineTone::Red, "12:00  a  <b>")
            .render()
            .into_string();
        assert_eq!(
            html,
            "<div class=\"log\" id=\"run-logs\">\n<div class=\"ln gray\">TIME  LINE</div>\n\
             <div class=\"ln gray\">Earlier lines: elsewhere</div>\n\
             <div id=\"line-2\" class=\"ln red\" title=\"at &lt;t&gt;\"><span class=\"code\">12:00  a  \
             &lt;b&gt;</span></div>\n</div>\n"
        );
        let none = TextBlock::new("l", "T").empty("No lines yet.").aside("x").render();
        assert!(
            none.as_str().ends_with("<div class=\"ln gray\">No lines yet.</div>\n</div>\n"),
            "{none}"
        );
    }

    #[test]
    fn an_empty_block_has_its_titles_and_says_so() {
        assert_eq!(
            LogBlock::new("log").follow().render().as_str(),
            "<div class=\"log\">\n<div class=\"ln gray\"><span class=\"time\">TIME</span><span class=\"num\">SEQ</span>\
             <span class=\"id\">KIND</span><span class=\"code\">DETAIL</span></div>\n\
             <div id=\"log\" data-follow>\n<div class=\"ln gray\">No events.</div>\n</div>\n</div>\n"
        );
    }

    #[test]
    fn a_line_is_its_columns_with_the_seq_linked_and_a_long_detail_whole() {
        let detail = "d<".repeat(200);
        let l = line(Some("dashboard:op"), &detail, Tone::Alarm);
        let html = LogBlock::new("events")
            .by()
            .lines([Line {
                id: "event-4".into(),
                event: l,
                ts: Timestamp(60_000),
                href: Some("/e/4".into()),
                more: None,
            }])
            .render()
            .into_string();
        let at = escape(&timefmt::absolute(Timestamp(60_000), &Zone::utc()));
        assert!(html.contains("<span class=\"id\">BY</span>"), "{html}");
        assert!(html.contains(&format!(
            "<div id=\"event-4\" class=\"ln bad\"><span class=\"time\" title=\"{at}\">00:00:01</span>\
             <span class=\"num\"><a href=\"/e/4\">4</a></span><span class=\"id\">tool_call</span>\
             <span class=\"id\">dashboard:op</span><span class=\"code\">{}</span></div>\n",
            "d&lt;".repeat(200)
        )), "{html}");
        assert!(!html.contains("data-follow"));
        let l = line(None, "x", Tone::Plain);
        let html = LogBlock::new("log")
            .line(&Line { id: "ev-4".into(), event: l, ts: Timestamp(0), href: None, more: None })
            .render();
        assert!(
            html.as_str().contains("<div id=\"ev-4\" class=\"ln\"><span class=\"time\" title=\""),
            "{html}"
        );
        let l = LogLine {
            by: Some("operator:someone-with-a-long-name".into()),
            ..line(None, "x", Tone::Plain)
        };
        let long = LogBlock::new("events").by().line(&Line {
            id: "event-5".into(),
            event: l,
            ts: Timestamp(0),
            href: None,
            more: None,
        });
        assert!(long.render().as_str().contains(
            "<span class=\"id\" title=\"operator:someone-with-a-long-name\">operator:someone-with-a-long-name</span>"
        ));
        assert!(html.as_str().contains("<span class=\"num\">4</span><span class=\"id\">tool_call</span><span class=\"code\">x</span>"));
    }

    fn at(id: &str, ms: i64, tone: Tone) -> Line {
        Line {
            id: id.into(),
            event: line(None, "x", tone),
            ts: Timestamp(ms),
            href: None,
            more: None,
        }
    }

    #[test]
    fn lines_over_two_utc_days_have_the_date_before_each_days_first_line() {
        let day = 86_400_000;
        let html = LogBlock::new("log")
            .lines([
                at("ev-3", day + 5, Tone::Plain),
                at("ev-2", day + 1, Tone::Warn),
                at("ev-1", 7, Tone::Quiet),
            ])
            .render()
            .into_string();
        let later = html.find(
            "<div class=\"day\"><span class=\"time\">1970-01-02</span></div>\n<div id=\"ev-3\"",
        );
        let earlier = html.find(
            "<div class=\"day\"><span class=\"time\">1970-01-01</span></div>\n<div id=\"ev-1\"",
        );
        assert!(later.is_some() && earlier.is_some(), "{html}");
        assert_eq!(html.matches("class=\"day\"").count(), 2, "{html}");
        assert!(html.contains("<div id=\"ev-2\" class=\"ln warn\">"), "{html}");
        assert!(html.contains("<div id=\"ev-1\" class=\"ln gray\">"), "{html}");
        // One day: no date line.
        let one =
            LogBlock::new("log").lines([at("ev-2", 9, Tone::Plain), at("ev-1", 7, Tone::Plain)]);
        assert!(!one.render().as_str().contains("class=\"day\""));
    }

    #[test]
    fn a_cut_detail_has_its_whole_behind_show_all() {
        let whole = r#"{"reason": "a long reason"}"#;
        let html = LogBlock::new("events")
            .line(&Line { more: Some(whole.into()), ..at("event-9", 0, Tone::Plain) })
            .render()
            .into_string();
        let more = format!(
            "<span class=\"code\">x</span><details class=\"more\"><summary>show all ({})</summary><div class=\"json\">",
            size(whole.len())
        );
        assert!(html.contains(&more), "{html}");
        assert!(html.contains("<span class=\"id\">reason</span>"), "{html}");
    }

    #[test]
    fn the_kind_column_holds_every_event_kind_whole() {
        let css = include_str!("../daffy.css");
        let (_, rest) = css
            .split_once(".log .ln:has(> .time) { display: grid; grid-template-columns: 10ch 7ch ")
            .unwrap();
        let ch: usize = rest[..rest.find("ch").unwrap()].parse().unwrap();
        // The kind, then the half indent of space after it.
        for (kind, _) in daffy_core::log::EventKind::CURRENT {
            assert!(kind.len() + 1 < ch, "{kind} is wider than the kind column ({ch}ch)");
        }
        let html = LogBlock::new("log").line(&Line {
            event: LogLine {
                kind: "gateway_call_completed".into(),
                ..line(None, "x", Tone::Plain)
            },
            ..at("ev-1", 0, Tone::Plain)
        });
        assert!(
            html.render().as_str().contains("<span class=\"id\">gateway_call_completed</span>")
        );
    }

    #[test]
    fn on_a_phone_a_hairline_stands_between_log_lines_and_not_after_a_date() {
        let css = include_str!("../daffy.css");
        // Adjacent lines only: a day's date (div.day) has its own rule.
        let rule =
            "  .log .ln:has(> .time) + .ln:has(> .time) { border-top: 1px solid var(--rule); }";
        let at_rule = css.find(rule).expect("the hairline rule");
        let block = &css[css[..at_rule].rfind("@media").unwrap()..at_rule];
        assert!(block.starts_with("@media (max-width: 699px) {\n"), "{block}");
        assert!(!block.contains("\n}"), "the rule is in the phone block: {block}");
        let html = LogBlock::new("log")
            .lines([at("ev-2", 86_400_000, Tone::Plain), at("ev-1", 7, Tone::Plain)])
            .render()
            .into_string();
        assert!(html.contains("</div>\n<div class=\"day\">"), "{html}");
    }

    #[test]
    fn plain_lines_keep_their_text_and_mark_and_may_be_numbered() {
        let diff = plain("d", "Diff", false, [(Mark::Add, "+a<"), (Mark::Gray, " b")]);
        assert_eq!(
            diff.as_str(),
            "<div class=\"log\" id=\"d\" aria-label=\"Diff\">\n<div class=\"ln add\">+a&lt;</div>\n\
             <div class=\"ln gray\"> b</div>\n</div>\n"
        );
        let file = plain("f", "File", true, [(Mark::Plain, "x")]);
        assert!(
            file.as_str().contains("<div class=\"ln\"><span class=\"gray\">   1  </span>x</div>")
        );
    }
}

//! Terminal chrome is fixed. Only the active buffer, navigator and record
//! inspector have scroll positions; none are part of document flow.

use super::{App, Ask, Effect, Mode};
use crate::keys::Key;
use crate::layout::{
    Kind, hint,
    workspace::{Destination, split},
};
use crate::style::{Color, Line, Span, Style, clip, fit, width};

const HELP: &[&str] = &[
    "daffy-tui · workspace",
    "F          feedback to agent · Enter send, Esc cancel",
    "V          Neovim · edit draft or view snapshot",
    "Space v    Neovim · force read-only view",
    "Space e    explorer · j/k move, l or Enter open",
    "Space f    find a view or link · type to filter",
    "Space b    recent buffers · Tab / Shift-Tab move",
    "J K        next / previous local buffer",
    "M          maximize record · Esc returns to list",
    "C          full chart deck · C again returns",
    "=          pin a snapshot · j/k compare · = clear",
    "n N        jump to next / previous marked record",
    "j k        next / previous row · counts work (5j)",
    "h l        previous / next action in row",
    "B E        first / last action in row",
    "g G        first / last row · 42G jumps to row 42",
    "Ctrl-d/u   half page · Ctrl-f/b full page",
    "Tab S-Tab  next / previous action across rows",
    "[a] [sd]   type a label directly, or f then label",
    "Enter      open, toggle, edit or submit button",
    "o          toggle all folds · $EDITOR for long text",
    "/ n N      smart-case search · next / previous",
    "H L        back / forward · also [ ] or arrows",
    "r :        reload / open a path",
    "Esc        cancel or clear search · q quit",
];
const RAIL: usize = 22;
const GRAY: Style = Style::fg(Color::Gray);
const BLUE: Style = Style::fg(Color::Blue);
const GOLD: Style = Style::fg(Color::Yellow);
const CYAN: Style = Style::fg(Color::Cyan);

fn inverse(style: Style) -> Style {
    Style { reverse: true, ..style }
}

fn bar(left: Line, right: Line, cols: usize) -> Line {
    let mut line = fit(left, cols.saturating_sub(width(&right)), false);
    line.extend(right);
    clip(line, cols)
}

pub(super) fn prompt(label: &str, text: &str, cols: usize) -> Line {
    let room = cols.saturating_sub(label.chars().count() + 1);
    let tail: String = text.chars().skip(text.chars().count().saturating_sub(room)).collect();
    vec![Span::new(label, Style::default().bold()), Span::plain(format!("{tail}█"))]
}

impl App {
    fn rail_width(&self) -> usize {
        if self.cols >= 115 && !self.in_charts() { RAIL } else { 0 }
    }
    fn gutter(&self) -> usize {
        if self.cols >= 40 { 5 } else { 2 }
    }
    pub(super) fn content_width(&self) -> usize {
        self.cols - self.rail_width() - self.gutter()
    }
    fn strip(&self) -> bool {
        self.rows >= 6
    }
    fn headings(&self) -> bool {
        self.rows >= 7 && !self.space.layout.records.is_empty()
    }
    fn breathing_room(&self) -> usize {
        if self.rows >= 22 { 2 } else { 0 }
    }
    pub(super) fn panel_height(&self) -> usize {
        self.rows - 2 - self.breathing_room() - usize::from(self.strip())
    }
    pub(super) fn body(&self) -> usize {
        self.panel_height() - usize::from(self.headings())
    }

    pub(super) fn help(&mut self, top: usize, key: Key) -> Vec<Effect> {
        let max = HELP.len().saturating_sub(self.rows - 2);
        self.mode = match key {
            Key::Char('j') | Key::Down => Mode::Help((top + 1).min(max)),
            Key::Char('k') | Key::Up => Mode::Help(top.saturating_sub(1)),
            Key::Char('G') | Key::End => Mode::Help(max),
            Key::Char('g') | Key::Home => Mode::Help(0),
            _ => Mode::Normal,
        };
        Vec::new()
    }

    pub fn frame(&mut self) -> Vec<Line> {
        self.lay();
        let height = self.rows - 2;
        let mut out = vec![self.title()];
        let body = match &self.mode {
            Mode::Help(top) => HELP
                .iter()
                .skip((*top).min(HELP.len().saturating_sub(height)))
                .take(height)
                .map(|l| vec![Span::plain(*l)])
                .collect(),
            Mode::Picker(p) => p.overlay(self.panes(height), self.cols),
            Mode::Rail(_) if self.rail_width() == 0 => self.navigation(height),
            _ => self.panes(height),
        };
        out.extend(body);
        out.resize(self.rows - 1, Line::new());
        out.push(self.foot());
        out.into_iter().map(|line| clip(line, self.cols)).collect()
    }

    fn title(&self) -> Line {
        let (title, url) =
            self.page.as_ref().map_or(("daffy", ""), |p| (p.title.as_str(), p.url.as_str()));
        let mut right = Vec::new();
        if !self.space.live.is_empty() {
            let color = match self.space.live.as_str() {
                "live" => Color::Green,
                "live: off" => Color::Gray,
                _ => Color::Red,
            };
            right.push(Span::new(format!(" • {} ", self.space.live), Style::fg(color).bold()));
        }
        if url.chars().count() + width(&right) < self.cols / 2 {
            right.push(Span::plain(format!(" {url} ")));
        }
        let mut left = vec![Span::new(" DAFFY ", inverse(BLUE.bold()))];
        let (name, fleet) = title.split_once(" - daffy").unwrap_or((title, ""));
        if !fleet.trim().is_empty() && !fleet.trim().eq_ignore_ascii_case(name) && self.cols >= 70 {
            left.push(Span::new(format!("  {}  /", fleet.trim()), GRAY));
        }
        left.push(Span::new(format!("  {name}   "), Style::default().bold()));
        if !self.view.draft_bases.is_empty() {
            left.push(Span::new("+ draft  ", GOLD.bold()));
        }
        let room = self.cols.saturating_sub(width(&left) + width(&right) + 2);
        let mut map = self.map(room);
        if !map.is_empty() {
            map.push(Span::plain("   "));
            map.extend(right);
            right = map;
        }
        bar(left, right, self.cols)
    }

    fn navigation(&self, height: usize) -> Vec<Line> {
        let focus = if let Mode::Rail(at) = self.mode { Some(at) } else { None };
        let mut lines = Vec::new();
        let mut cursor = 0;
        let local = self.space.sheets.len();
        let views = local + self.space.menu_len;
        for (i, e) in self.space.entries().enumerate() {
            let heading = match i {
                0 => Some("BUFFERS"),
                i if i == views => Some("VIEWS"),
                i if i == local => Some("FLEET"),
                _ => None,
            };
            if let Some(title) = heading {
                if i > 0 && height >= 18 {
                    lines.push(Line::new());
                }
                lines.push(vec![
                    Span::new(format!("  {title}  "), CYAN.bold()),
                    Span::new("─".repeat(9), GRAY),
                ]);
            }
            if i == focus.unwrap_or(self.space.selected) {
                cursor = lines.len();
            }
            let current = i == self.space.selected || e.to == Destination::Here;
            let mark = if current { "› " } else { "  " };
            let style = if focus == Some(i) {
                inverse(BLUE.bold())
            } else if current {
                BLUE.bold()
            } else {
                Style::default()
            };
            lines.push(vec![Span::new(format!("{mark}{}", e.label), style)]);
        }
        let start = cursor.saturating_sub(height / 2).min(lines.len().saturating_sub(height));
        lines.into_iter().skip(start).take(height).collect()
    }

    fn panes(&self, height: usize) -> Vec<Line> {
        let pad = self.breathing_room() / 2;
        let height = height - 2 * pad;
        let mut panel = Vec::new();
        let space = &self.space;
        if self.strip() {
            let name = &space.sheets[space.selected].label;
            let mut strip = vec![Span::new(format!(" {name}  "), BLUE.bold())];
            if space.sheets.len() > 1 {
                strip.push(Span::new(
                    format!("{}/{}  J/K   ", space.selected + 1, space.sheets.len()),
                    GRAY,
                ));
            }
            let room = self.cols - self.rail_width();
            for stat in space.stats.split("  ·  ").filter(|s| !s.is_empty()) {
                if stat.split_whitespace().next() == name.split_whitespace().next() {
                    continue;
                }
                if width(&strip) + stat.chars().count() > room {
                    break;
                }
                if let Some((label, value)) = stat.rsplit_once(' ') {
                    strip.push(Span::new(format!("{label} "), GRAY));
                    strip.push(Span::new(format!("{value}   "), CYAN.bold()));
                }
            }
            panel.push(strip);
        }
        let (list, detail) = split(self.content_width());
        let current = self.current();
        if self.headings() {
            let head = self.detail_title();
            let mut columns = vec![Span::plain(" ".repeat(self.gutter()))];
            if !self.place.zoom {
                columns.extend(space.layout.head.clone());
            }
            panel.push(self.join(columns, head, list, detail));
        }
        panel.extend(self.body_lines(list, detail, current));
        if self.rail_width() > 0 {
            let mut nav = self.navigation(height);
            nav.resize(height, Line::new());
            for (line, entry) in panel.iter_mut().zip(nav) {
                let mut full = fit(entry, RAIL - 2, false);
                full.push(Span::new("│ ", GRAY));
                full.append(line);
                *line = full;
            }
        }
        if pad > 0 {
            panel.insert(0, Line::new());
            panel.push(Line::new());
        }
        panel
    }

    fn body_lines(&self, list: usize, detail: usize, current: Option<usize>) -> Vec<Line> {
        let layout = &self.space.layout;
        let record = layout.records.get(self.place.cursor);
        let rows = self.body();
        let (left, right) = self.space.shelf.fit(
            rows.saturating_sub(layout.lines.len()),
            rows.saturating_sub(record.map_or(0, |r| r.detail.len())),
        );
        let mut panel = Vec::with_capacity(rows);
        for i in 0..rows {
            let row = self.place.scroll + i;
            let mut line = self.row(row);
            if let Some(chart) = row.checked_sub(layout.lines.len()).and_then(|n| left.get(n)) {
                line = vec![Span::plain(" ".repeat(self.gutter()))];
                line.extend_from_slice(chart);
            }
            self.mark(&mut line, current);
            if let Some(record) = record {
                let at = self.place.offset + i;
                let mut field = record
                    .detail
                    .get(at)
                    .or_else(|| right.get(at - record.detail.len()))
                    .cloned()
                    .unwrap_or_default();
                self.mark(&mut field, current);
                line = self.join(line, field, list, detail);
            }
            panel.push(line);
        }
        panel
    }

    fn detail_title(&self) -> Line {
        let row = self.place.cursor;
        if let Some(pin) = &self.place.pin {
            let n = self.space.layout.records[row].changes;
            return vec![Span::new(format!("∆ {n}  vs  {}", pin.name), CYAN.bold())];
        }
        let mut title = vec![Span::new(format!("Record {}", row + 1), BLUE.bold())];
        title.push(Span::new("    = compare", GRAY));
        title
    }

    fn join(&self, line: Line, field: Line, list: usize, detail: usize) -> Line {
        if self.place.zoom || (detail == 0 && self.place.pin.is_some()) {
            return field;
        }
        if detail == 0 {
            return line;
        }
        let mut line = fit(line, list + self.gutter(), false);
        line.push(Span::new("│ ", GRAY));
        line.extend(field);
        line
    }

    fn row(&self, at: usize) -> Line {
        let Some(line) = self.space.layout.lines.get(at) else { return Line::new() };
        let active = at == self.place.cursor;
        let number = if active { at + 1 } else { at.abs_diff(self.place.cursor) };
        let style = if self.matches(at) {
            inverse(GOLD)
        } else if active {
            inverse(BLUE.bold())
        } else {
            GRAY
        };
        let label = if self.gutter() == 5 {
            format!("{number:>4} ")
        } else if active {
            "› ".into()
        } else {
            "  ".into()
        };
        let mut out = vec![Span::new(label, style)];
        out.extend_from_slice(line);
        if active && !self.space.layout.records.is_empty() {
            for span in &mut out[1..] {
                span.style.bold = true;
                if span.style.fg == Color::Gray {
                    span.style.fg = Color::Default;
                }
            }
        }
        out
    }

    fn mark(&self, line: &mut Line, current: Option<usize>) {
        for s in line {
            let Some(i) = s.focus else { continue };
            if let Mode::Hints(prefix) = &self.mode {
                let label = hint::label(i, self.space.layout.hint);
                if !label.starts_with(prefix) {
                    s.style = GRAY;
                } else if s.text == format!("[{label}]") || s.text == format!("{label} ") {
                    s.style = inverse(GOLD.bold());
                }
            } else if current == Some(i) {
                s.style = inverse(BLUE.bold());
            } else if s.style.underline {
                s.style.underline = false;
            }
        }
    }

    fn foot(&self) -> Line {
        let label = match &self.mode {
            Mode::Prompt(ask, buf) => {
                let label = match ask {
                    Ask::Input(_) => "value: ",
                    Ask::Search(..) => "find: ",
                    Ask::Goto => "go to: ",
                    Ask::Feedback(feedback) => feedback.label(),
                };
                return prompt(label, buf, self.cols);
            }
            Mode::Picker(_) => "FIND  Tab move  Enter open  Esc return",
            Mode::Leader => "SPACE  e explorer  f find  b buffers  v view  s search  k keys",
            Mode::Rail(_) => "EXPLORER  j/k move  Enter open  / find  Esc return",
            Mode::Help(_) => "HELP  j/k scroll  Esc return",
            Mode::Hints(buf) => return vec![Span::new(format!("[{buf}…]  Esc to drop"), GOLD)],
            Mode::Normal if !self.message.is_empty() => {
                return vec![Span::new(&self.message, GOLD)];
            }
            Mode::Normal if self.count != 0 => {
                return vec![Span::new(self.count.to_string(), GOLD)];
            }
            Mode::Normal => return self.status(),
        };
        vec![Span::new(label, BLUE.bold())]
    }

    fn status(&self) -> Line {
        let layout = &self.space.layout;
        let count = layout.lines.len();
        let position = format!(" {}/{count}  ? help", (self.place.cursor + 1).min(count));
        let mut left = vec![Span::new(
            if self.place.zoom { " INSPECT " } else { " NORMAL " },
            inverse(BLUE.bold()),
        )];
        if let Some(i) = self.current() {
            let target = &layout.focus[i];
            let what = match target.kind {
                Kind::Link => "link",
                Kind::Details => "Enter to",
                Kind::Text => "input",
                Kind::Area => "editor",
                Kind::Check => "checkbox",
                Kind::Button => "button",
            };
            left.push(Span::plain(format!(" {what} {}", target.hint)));
        }
        let mut keys = Vec::new();
        if self.place.zoom {
            keys.push(("Esc", "list"));
        }
        if self.place.pin.is_some() {
            keys.push(("=", "unpin"));
        }
        if self.space.has_charts {
            keys.push(("C", if self.in_charts() { "back" } else { "charts" }));
        }
        keys.push(("f", "hints"));
        if self.place.record.is_some() && !self.place.zoom {
            keys.push(("M", "inspect"));
        }
        keys.push(("F", "feedback"));
        keys.push(("V", "nvim"));
        keys.push(("Space", "menu"));
        for (key, action) in keys {
            if width(&left) + key.len() + action.len() + position.len() + 4 > self.cols {
                break;
            }
            left.push(Span::new(format!("   {key} "), CYAN.bold()));
            left.push(Span::new(action, GRAY));
        }
        bar(left, vec![Span::new(position, GRAY)], self.cols)
    }
}

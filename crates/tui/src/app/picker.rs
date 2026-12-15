//! Space-leader navigation. Snapshot picker choices on open so a patch
//! cannot change the meaning of Enter while the operator types.

use super::{App, Effect, Mode};
use crate::keys::Key;
use crate::layout::Kind;
use crate::layout::workspace::Destination;
use crate::style::{Color, Line, Span, Style, fit, plain};

#[derive(Debug)]
pub(super) struct Picker {
    pub title: &'static str,
    pub query: String,
    pub at: usize,
    choices: Vec<(String, Destination)>,
    pub hits: Vec<usize>,
}

impl Picker {
    fn new(title: &'static str) -> Self {
        Self { title, query: String::new(), at: 0, choices: Vec::new(), hits: Vec::new() }
    }

    fn add(&mut self, label: String, to: Destination) {
        if to != Destination::Here && !self.choices.iter().any(|(_, old)| *old == to) {
            self.hits.push(self.choices.len());
            self.choices.push((label, to));
        }
    }

    pub fn overlay(&self, mut lines: Vec<Line>, cols: usize) -> Vec<Line> {
        let w = (cols * 2 / 3).clamp(36, 84).min(cols);
        let n = lines.len().saturating_sub(4).clamp(1, 10);
        let start = self.at.saturating_sub(n / 2).min(self.hits.len().saturating_sub(n));
        let left = (cols - w) / 2;
        let top = lines.len().saturating_sub(n + 4) / 3;
        let blue = Style::fg(Color::Blue);
        let gray = Style::fg(Color::Gray);
        let mut window = Vec::new();
        let cap = format!("─ {} · {} ", self.title, self.hits.len());
        let rule = "─".repeat((w - 2).saturating_sub(cap.chars().count()));
        if lines.len() >= 5 {
            window.push(vec![Span::new(format!("┌{cap}{rule}┐"), blue)]);
        }
        let framed = |line| {
            let mut row = vec![Span::new("│ ", blue)];
            row.extend(fit(line, w - 4, false));
            row.push(Span::new(" │", blue));
            row
        };
        window.push(framed(super::draw::prompt("› ", &self.query, w - 4)));
        if lines.len() >= 5 {
            window.push(framed(vec![Span::new("─".repeat(w - 4), gray)]));
        }
        for i in start..start + n {
            let mut entry = if i >= self.hits.len() {
                if i == 0 { vec![Span::new("  No matches", gray)] } else { Line::new() }
            } else {
                self.result(i)
            };
            entry = fit(entry, w - 4, false);
            if i == self.at && !self.hits.is_empty() {
                for span in &mut entry {
                    span.style = Style { reverse: true, ..blue.bold() };
                }
            }
            window.push(framed(entry));
        }
        window.push(vec![Span::new(format!("└{}┘", "─".repeat(w - 2)), blue)]);
        for (row, base) in lines.iter_mut().enumerate() {
            let background = plain(base);
            *base = vec![Span::new(&background, gray)];
            if let Some(content) = row.checked_sub(top).and_then(|i| window.get(i)) {
                *base = fit(std::mem::take(base), left.saturating_sub(1), false);
                if left > 0 {
                    base.push(Span::plain(" "));
                }
                base.extend_from_slice(content);
                let tail = background.chars().skip(left + w + 1).collect::<String>();
                base.push(Span::new(format!(" {tail}"), gray));
            }
        }
        lines
    }

    fn result(&self, i: usize) -> Line {
        let (label, to) = &self.choices[self.hits[i]];
        let mark = if i == self.at { "› " } else { "  " };
        let (name, path) = label.split_once("  ").unwrap_or((
            label,
            match to {
                Destination::Route(path) if path != label => path,
                Destination::Sheet(_) => "buffer",
                _ => "",
            },
        ));
        vec![Span::plain(format!("{mark}{name:<24}  ")), Span::new(path, Style::fg(Color::Gray))]
    }

    fn filter(&mut self) {
        let needle = self.query.to_lowercase();
        self.at = 0;
        self.hits.clear();
        for (i, (label, _)) in self.choices.iter().enumerate() {
            let text = label.to_lowercase();
            let mut hay = text.chars();
            if needle.chars().all(|c| hay.any(|h| h == c)) {
                self.hits.push(i);
            }
        }
        self.hits
            .sort_by_key(|i| self.choices[*i].0.to_lowercase().find(&needle).unwrap_or(usize::MAX));
    }
}

impl App {
    pub(super) fn leader(&mut self, key: Key) -> Vec<Effect> {
        self.mode = match key {
            Key::Char('e') => Mode::Rail(self.space.selected),
            Key::Char('v') => return self.source(true, true),
            Key::Char('f') => Mode::Picker(self.destinations()),
            Key::Char('b' | 'o') => {
                let mut picker = Picker::new("Buffers");
                for v in self.back.iter().rev().chain(self.forward.iter().rev()) {
                    picker.add(v.url.clone(), Destination::Route(v.url.clone()));
                }
                Mode::Picker(picker)
            }
            Key::Char('s') => self.search(),
            Key::Char('h' | 'k' | '?') => Mode::Help(0),
            _ => Mode::Normal,
        };
        Vec::new()
    }

    fn destinations(&self) -> Picker {
        let mut picker = Picker::new("Find");
        for entry in self.space.entries() {
            picker.add(entry.label.clone(), entry.to.clone());
        }
        let layout = &self.space.layout;
        for (i, target) in layout.focus.iter().enumerate().filter(|(_, f)| f.kind == Kind::Link) {
            let row = layout.rows[i];
            let lines =
                layout.records.get(row).map_or(&layout.lines[row..=row], |r| r.detail.as_slice());
            let title: String = lines
                .iter()
                .flatten()
                .filter(|s| s.focus == Some(i) && !s.text.starts_with('['))
                .map(|s| s.text.as_str())
                .collect();
            picker
                .add(format!("{title}  {}", target.hint), Destination::Route(target.hint.clone()));
        }
        picker
    }

    fn go(&mut self, to: Destination) -> Vec<Effect> {
        match to {
            Destination::Route(url) => return self.follow(&url),
            Destination::Sheet(key) => self.sheet(key),
            Destination::Here => {}
        }
        Vec::new()
    }

    pub(super) fn rail(&mut self, at: usize, key: Key) -> Vec<Effect> {
        let last = self.space.entries().count().saturating_sub(1);
        let at = at.min(last);
        self.mode = match key {
            Key::Char('j') | Key::Down | Key::Tab => Mode::Rail((at + 1).min(last)),
            Key::Char('k') | Key::Up | Key::BackTab => Mode::Rail(at.saturating_sub(1)),
            Key::Char('g') | Key::Home => Mode::Rail(0),
            Key::Char('G') | Key::End => Mode::Rail(last),
            Key::Char('/') => Mode::Picker(self.destinations()),
            Key::Enter | Key::Char('l') => {
                let to = self.space.entries().nth(at).map(|e| e.to.clone());
                if let Some(to) = to {
                    return self.go(to);
                }
                Mode::Normal
            }
            _ => Mode::Normal,
        };
        Vec::new()
    }

    pub(super) fn pick(&mut self, mut p: Picker, key: Key) -> Vec<Effect> {
        match key {
            Key::Esc | Key::Ctrl('c') => return Vec::new(),
            Key::Enter => {
                if let Some(i) = p.hits.get(p.at) {
                    return self.go(p.choices[*i].1.clone());
                }
                return self.say("no matches");
            }
            Key::Down | Key::Tab | Key::Ctrl('n' | 'j') => {
                p.at = (p.at + 1).min(p.hits.len().saturating_sub(1));
            }
            Key::Up | Key::BackTab | Key::Ctrl('p' | 'k') => p.at = p.at.saturating_sub(1),
            _ => {
                match key {
                    Key::Char(c) => p.query.push(c),
                    Key::Backspace => {
                        p.query.pop();
                    }
                    Key::Ctrl('u') => p.query.clear(),
                    _ => {}
                }
                p.filter();
            }
        }
        self.mode = Mode::Picker(p);
        Vec::new()
    }
}

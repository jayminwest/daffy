//! Cursor motion is in buffer units: one record in a list, one line in
//! Overview. A focus is always on the cursor's row, never off-screen.

use super::{App, Ask, Effect, Mode};
use crate::keys::Key;
use crate::layout::{Kind, hint, workspace::Destination};
use crate::style::plain;

impl App {
    pub(super) fn current(&self) -> Option<usize> {
        let key = self.place.focus.as_ref()?;
        self.space.layout.focus.iter().position(|f| &f.key == key)
    }

    fn primary(&self) -> Option<usize> {
        let layout = &self.space.layout;
        let row = self.place.cursor;
        (0..layout.focus.len()).filter(|i| layout.rows[*i] == row).min_by_key(|i| {
            match layout.focus[*i].kind {
                Kind::Link => 0,
                Kind::Button => 2,
                _ => 1,
            }
        })
    }

    pub(super) fn restore(&mut self) {
        let layout = &self.space.layout;
        let focused = self.current().map(|i| layout.rows[i]);
        let record = self
            .place
            .record
            .as_ref()
            .and_then(|key| layout.records.iter().position(|r| &r.key == key));
        let row = record.or(focused).unwrap_or(self.place.cursor);
        if layout.records.is_empty() {
            self.place.zoom = false;
        }
        self.position(row, focused == Some(row));
    }

    pub(super) fn position(&mut self, row: usize, keep: bool) {
        let layout = &self.space.layout;
        let height = self.body();
        let row = row.min(layout.lines.len().saturating_sub(1));
        self.place.cursor = row;
        self.place.record = layout.records.get(row).map(|r| r.key.clone());
        if !keep {
            self.place.focus = self.primary().map(|i| layout.focus[i].key.clone());
            self.place.offset = 0;
        }
        let margin = (height / 3).min(16);
        let first = (row + 1 + margin).saturating_sub(height);
        self.place.scroll = self
            .place
            .scroll
            .max(first)
            .min(row.saturating_sub(margin))
            .min(layout.lines.len().saturating_sub(height));
        self.reveal();
    }

    /// Bring the selected control into the inspector even if its column
    /// doesn't fit in the list.
    fn reveal(&mut self) {
        let Some(record) = self.space.layout.records.get(self.place.cursor) else { return };
        let height = self.body();
        let mut offset = self.place.offset.min(record.detail.len().saturating_sub(height));
        if let Some(i) = self.current()
            && let Some(at) =
                record.detail.iter().position(|l| l.iter().any(|s| s.focus == Some(i)))
        {
            offset = offset.min(at).max((at + 1).saturating_sub(height));
        }
        self.place.offset = offset;
    }

    pub(super) fn select(&mut self, at: usize) {
        self.place.focus = Some(self.space.layout.focus[at].key.clone());
        self.position(self.space.layout.rows[at], true);
    }

    pub(super) fn step(&mut self, forward: bool) {
        let rows = &self.space.layout.rows;
        if rows.is_empty() {
            return;
        }
        let at = match (self.current(), forward) {
            (Some(i), true) => (i + 1) % rows.len(),
            (Some(i), false) => i.checked_sub(1).unwrap_or(rows.len() - 1),
            (None, true) => rows.iter().position(|r| *r >= self.place.cursor).unwrap_or(0),
            (None, false) => {
                rows.iter().rposition(|r| *r <= self.place.cursor).unwrap_or(rows.len() - 1)
            }
        };
        self.select(at);
    }

    fn horizontal(&mut self, key: char) {
        let items: Vec<_> = self
            .space
            .layout
            .rows
            .iter()
            .enumerate()
            .filter_map(|(i, r)| (*r == self.place.cursor).then_some(i))
            .collect();
        if items.is_empty() {
            return;
        }
        let pos = items.iter().position(|i| Some(*i) == self.current()).unwrap_or(0);
        let i = match key {
            'h' => pos.saturating_sub(1),
            'l' => (pos + 1).min(items.len() - 1),
            'B' | '0' => 0,
            _ => items.len() - 1,
        };
        self.select(items[i]);
    }

    fn cycle(&mut self, next: bool) {
        let n = self.space.sheets.len();
        let index = (self.space.selected + if next { 1 } else { n - 1 }) % n;
        if let Destination::Sheet(key) = &self.space.sheets[index].to {
            self.sheet(key.clone());
        }
    }

    fn charts(&mut self) {
        if self.in_charts() {
            self.sheet(self.chart_return.clone());
        } else if self.space.has_charts {
            self.sheet(crate::layout::workspace::CHARTS.into());
        } else {
            self.message = "No charts on this page".into();
        }
    }

    pub(super) fn in_charts(&self) -> bool {
        self.place.sheet.as_deref() == Some(crate::layout::workspace::CHARTS)
    }

    pub(super) fn inspect(&mut self) -> Vec<Effect> {
        if self.place.record.is_none() {
            return self.say("Tab moves to a link or a control; ? for help");
        }
        self.place.zoom = !self.place.zoom;
        self.dirty = true;
        Vec::new()
    }

    fn shift(&mut self, down: bool, by: usize) {
        let moved = |at: usize| if down { at.saturating_add(by) } else { at.saturating_sub(by) };
        if self.place.zoom
            && let Some(r) = self.space.layout.records.get(self.place.cursor)
        {
            self.place.offset =
                moved(self.place.offset).min(r.detail.len().saturating_sub(self.body()));
        } else {
            self.position(moved(self.place.cursor), false);
        }
    }

    pub(super) fn normal(&mut self, key: Key) -> Vec<Effect> {
        if let Key::Char(c @ '0'..='9') = key
            && (c != '0' || self.count != 0)
        {
            self.count = (self.count * 10 + c.to_digit(10).unwrap_or(0) as usize).min(999_999);
            return Vec::new();
        }
        let count = std::mem::take(&mut self.count);
        let n = count.max(1);
        let page = self.body();
        match key {
            Key::Char('q') | Key::Ctrl('c') => return vec![Effect::Quit],
            Key::Char('j') | Key::Down => self.shift(true, n),
            Key::Char('k') | Key::Up => self.shift(false, n),
            Key::Ctrl('d') => self.shift(true, (page / 2).max(1) * n),
            Key::Ctrl('u') => self.shift(false, (page / 2).max(1) * n),
            Key::PageDown | Key::Ctrl('f') => self.shift(true, page * n),
            Key::Char('b') | Key::PageUp | Key::Ctrl('b') => self.shift(false, page * n),
            Key::Char('g') | Key::Home => self.position(n - 1, false),
            Key::Char('G') | Key::End => {
                self.position(count.checked_sub(1).unwrap_or(usize::MAX), false);
            }
            Key::Char(c @ ('h' | 'l' | 'B' | 'E' | '0' | '$')) => self.horizontal(c),
            Key::Char('J' | '}') => self.cycle(true),
            Key::Char('K' | '{') => self.cycle(false),
            Key::Char('M') => return self.inspect(),
            Key::Char('C') => self.charts(),
            Key::Esc if self.in_charts() && self.found.is_empty() => self.charts(),
            Key::Char('V') => return self.source(false, true),
            Key::Char('F') => return self.feedback(),
            Key::Char('=') => self.pin(),
            Key::Tab => self.step(true),
            Key::BackTab => self.step(false),
            Key::Enter => return self.activate(),
            Key::Esc if self.place.zoom => return self.inspect(),
            Key::Esc if self.found.is_empty() && self.place.pin.is_some() => self.pin(),
            Key::Esc => {
                self.found.clear();
                self.place.focus = None;
            }
            Key::Char(' ') => self.mode = Mode::Leader,
            Key::Char('f') => self.mode = Mode::Hints(String::new()),
            Key::Char(c) if hint::KEYS.contains(c) => return self.hinted(String::new(), key),
            Key::Char('?') => self.mode = Mode::Help(0),
            Key::Char('/') => self.mode = self.search(),
            Key::Char(':') => self.mode = Mode::Prompt(Ask::Goto, String::new()),
            Key::Char('n' | 'N') => self.find(key == Key::Char('n')),
            Key::Char('o') => {
                self.view.open_all = !self.view.open_all;
                self.view.toggled.clear();
                self.dirty = true;
            }
            _ => return self.travel(key),
        }
        Vec::new()
    }

    pub(super) fn matches(&self, row: usize) -> bool {
        if self.found.is_empty() {
            return false;
        }
        let layout = &self.space.layout;
        let line;
        let text = if let Some(r) = layout.records.get(row) {
            r.text.as_str()
        } else {
            line = plain(&layout.lines[row]);
            &line
        };
        if self.found.chars().any(char::is_uppercase) {
            text.contains(&self.found)
        } else {
            text.to_lowercase().contains(&self.found)
        }
    }

    pub(super) fn find(&mut self, forward: bool) {
        if self.found.is_empty() {
            self.jump_signal(forward);
            return;
        }
        let len = self.space.layout.lines.len();
        let here = self.place.cursor;
        let mut hits = (1..=len).map(|i| (here + if forward { i } else { len - i }) % len);
        if let Some(row) = hits.find(|r| self.matches(*r)) {
            self.position(row, false);
        } else {
            self.message = format!("not found: {}", self.found);
        }
    }
}

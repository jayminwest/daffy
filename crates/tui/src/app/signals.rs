//! One address space for the list, the overview strip and n/N. The map
//! compresses *all* rows (not just the viewport), preserving the strongest
//! mark per bin. It reports server tones, not inferred fleet health.

use super::{App, Pin};
use crate::style::{Color, Line, Span, Style};

impl App {
    pub(super) fn pin(&mut self) {
        let layout = &self.space.layout;
        let Some(record) = layout.records.get(self.place.cursor) else {
            self.message = "Select a record to compare".into();
            return;
        };
        if self.place.pin.take().is_none() {
            let name = record
                .values
                .iter()
                .enumerate()
                .find(|(column, value)| {
                    !value.source.is_empty()
                        && value.plot.is_none()
                        && layout
                            .records
                            .iter()
                            .all(|r| r.key == record.key || r.values.get(*column) != Some(*value))
                })
                .map_or_else(
                    || format!("#{}", self.place.cursor + 1),
                    |(_, v)| v.source.chars().filter(|c| !c.is_control()).take(22).collect(),
                );
            self.place.pin =
                Some(Pin { name, values: record.values.clone(), headers: layout.headers.clone() });
        }
        self.place.offset = 0;
        self.dirty = true;
    }

    pub(super) fn jump_signal(&mut self, forward: bool) {
        let records = &self.space.layout.records;
        let n = records.len();
        if n == 0 {
            return;
        }
        let here = self.place.cursor;
        let mut next = (1..=n).map(|i| (here + if forward { i } else { n - i }) % n);
        if let Some(at) = next.find(|i| records[*i].signal != Color::Default) {
            self.position(at, false);
        } else {
            self.message = "No marked rows · / search".into();
        }
    }

    pub(super) fn map(&self, room: usize) -> Line {
        let layout = &self.space.layout;
        let n = layout.records.len();
        if room < 21 || n == 0 {
            return Line::new();
        }
        let searching = !self.found.is_empty();
        let bins = n.min(room - 16).min(48);
        let mut marks = vec![0; bins];
        let mut count = 0;
        for (i, r) in layout.records.iter().enumerate() {
            let strength = if searching {
                3 * usize::from(self.matches(i))
            } else {
                match r.signal {
                    Color::Red => 2,
                    Color::Yellow => 1,
                    _ => 0,
                }
            };
            let bin = &mut marks[i * bins / n];
            *bin = (*bin).max(strength);
            count += usize::from(strength > 0);
        }
        let gray = Style::fg(Color::Gray);
        let cursor = self.place.cursor * bins / n;
        let mut line = Vec::new();
        for (i, mark) in marks.into_iter().enumerate() {
            let (ch, color) = match mark {
                3 => ("•", Color::Cyan),
                2 => ("•", Color::Red),
                1 => ("•", Color::Yellow),
                _ => ("·", Color::Gray),
            };
            line.push(if i == cursor {
                let accent = if mark == 0 { Color::Blue } else { color };
                Span::new(" ", Style { reverse: true, ..Style::fg(accent) })
            } else {
                Span::new(ch, Style::fg(color))
            });
        }
        if searching || count > 0 {
            let label = if searching { "hits" } else { "marked" };
            line.push(Span::new(format!("  {count} {label}  n/N"), gray));
        }
        line
    }
}

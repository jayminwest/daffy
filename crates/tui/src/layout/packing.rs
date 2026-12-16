//! Terminal geometry. Measure the actual wrapped content rather than
//! carrying desktop spans, fixed pane ratios or row heights into a buffer.
//! Trials start at the same hint offset; only the winner owns controls.

use super::{Cx, Lay, spaced, tidy};
use crate::html::{Element, Node};
use crate::style::{Color, Line, Span, Style, beside, fit, indent, width};

type Item<'a> = (&'a Element, Cx);
const GAP: usize = 3;

/// Do not open an extra lane just to leave most of the last band empty.
/// E.g. six stats in a space that could fit four across become two threes.
fn lanes(count: usize, cols: usize, minimum: usize) -> usize {
    let room = ((cols + GAP) / (minimum + GAP)).max(1);
    count.div_ceil(count.div_ceil(room).max(1)).max(1)
}

/// Find one alignment stop that lets the most neighboring facts share a
/// line. A fact that doesn't fit still owns the entire width. No clipping.
fn pair(facts: Vec<Vec<Line>>, cols: usize) -> Vec<Line> {
    if cols < 70 {
        return facts.into_iter().flatten().collect();
    }
    let sizes: Vec<_> = facts
        .iter()
        .map(|f| match &f[..] {
            [line] => width(line),
            _ => cols,
        })
        .collect();
    let fits = |i: usize, stop: usize| {
        sizes[i] + GAP <= stop && sizes.get(i + 1).is_some_and(|next| stop + next <= cols)
    };
    let stop = (cols * 2 / 5..=cols * 3 / 5)
        .max_by_key(|&stop| {
            let mut n = 0;
            let mut i = 0;
            while i < sizes.len() {
                if fits(i, stop) {
                    n += 1;
                    i += 1;
                }
                i += 1;
            }
            (n, std::cmp::Reverse(stop.abs_diff(cols / 2)))
        })
        .unwrap_or(cols / 2);
    let mut out = Vec::new();
    let mut iter = facts.into_iter().enumerate();
    while let Some((i, mut first)) = iter.next() {
        if fits(i, stop)
            && let Some((_, second)) = iter.next()
        {
            let mut row = fit(first.pop().unwrap_or_default(), stop, false);
            row.extend(second.into_iter().flatten());
            out.push(row);
        } else {
            out.extend(first);
        }
    }
    out
}

impl Lay<'_> {
    /// Minimize scroll height, keeping the first (wider) alternative on
    /// ties. Never register an invisible hint from a discarded layout.
    fn shortest(
        &mut self,
        choices: &[usize],
        render: impl Fn(&mut Self, usize) -> Vec<Line>,
    ) -> Vec<Line> {
        let start = self.focus.len();
        let mut best = None;
        for &choice in choices {
            let lines = render(self, choice);
            if best.as_ref().is_none_or(|(height, _, _)| lines.len() < *height) {
                best = Some((lines.len(), lines, self.focus.split_off(start)));
            } else {
                self.focus.truncate(start);
            }
        }
        let Some((_, lines, focus)) = best else { return Vec::new() };
        self.focus.extend(focus);
        lines
    }

    /// Independent lanes: a long tool result or timer in one pane never
    /// forces its neighbors to wait for another imaginary row to start.
    pub(super) fn packed(&mut self, items: &[Item], cols: usize, minimum: usize) -> Vec<Line> {
        let n = lanes(items.len(), cols, minimum);
        // Compare useful lane counts, not e.g. a four-plus-one grid
        // against five very narrow columns for the five Overview cards.
        let mut choices = vec![n];
        if n > 1 {
            choices.insert(0, items.len().div_ceil(items.len().div_ceil(n - 1)));
        }
        self.shortest(&choices, |lay, count| {
            let room = (cols - (count - 1) * GAP) / count;
            let mut stacks = vec![(room, Vec::new()); count];
            for (el, cx) in items {
                let card = lay.card(el, &cx.at(room));
                if card.is_empty() {
                    continue;
                }
                let at = stacks
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, (_, s))| s.len())
                    .map_or(0, |(i, _)| i);
                let stack = &mut stacks[at].1;
                if !stack.is_empty() && !el.has_class("alert") {
                    stack.push(Line::new());
                }
                stack.extend(card);
            }
            beside(stacks, GAP)
        })
    }

    /// Only a pure run of notices can become parallel lanes. In particular,
    /// never detach a refusal from the form or text it describes.
    pub(super) fn alert_group(&mut self, nodes: &[Node], cx: &Cx) -> Option<Vec<Line>> {
        let mut alerts = Vec::new();
        for (i, node) in nodes.iter().enumerate() {
            match node {
                Node::Text(s) if s.trim().is_empty() => {}
                Node::Element(el) if el.has_class("alert") && !self.hidden(el) => {
                    alerts.push((el, cx.child(el, i)));
                }
                _ => return None,
            }
        }
        (alerts.len() > 1).then(|| self.packed(&alerts, cx.width, 56))
    }

    fn card(&mut self, el: &Element, cx: &Cx) -> Vec<Line> {
        let mut lines = tidy(self.block(el, cx));
        let mini = el.elements().nth(1).is_some_and(|e| e.has_class("mini"));
        // A cell title and its miniature chart caption share one heading
        // where possible, with no dedicated margin between them otherwise.
        if mini && lines.len() >= 3 && lines[1].is_empty() {
            lines.remove(1);
            if width(&lines[0]) + width(&lines[1]) + 3 <= cx.width {
                let caption = lines.remove(1);
                lines[0].push(Span::new(" · ", Style::fg(Color::Gray)));
                lines[0].extend(caption);
            }
        }
        lines
    }

    /// Consecutive web rows form one chart deck. Pair tall matrices and
    /// timelines before placing the smaller plots underneath them.
    pub(super) fn charts(&mut self, mut items: Vec<Item>, cols: usize) -> Vec<Line> {
        items.sort_by_key(|(el, _)| el.find(&|e| e.class_of(&["heat", "tl"]).is_some()).is_none());
        spaced(self.packed(&items, cols, 44))
    }

    pub(super) fn tile_grid(&mut self, items: &[Item], cols: usize) -> Vec<Line> {
        let count = lanes(items.len(), cols, 26);
        let room = (cols - (count - 1) * GAP) / count;
        let mut out = Vec::new();
        for batch in items.chunks(count) {
            let row = batch.iter().map(|(el, cx)| {
                let mut lines = self.block(el, &cx.at(room));
                if lines.len() >= 2 && width(&lines[0]) + width(&lines[1]) + 2 <= room {
                    let value = lines.remove(1);
                    lines[0].push(Span::plain("  "));
                    lines[0].extend(value);
                }
                (room, lines)
            });
            if !out.is_empty() {
                out.push(Line::new());
            }
            out.extend(beside(row.collect(), GAP));
        }
        out
    }

    /// Short facts share a row. A long value can instead take the entire
    /// width under its label; a web label's fixed indent would otherwise
    /// consume half of a narrow lane on every continuation line.
    pub(super) fn facts(&mut self, el: &Element, cx: &Cx) -> Vec<Line> {
        let label = el
            .elements()
            .filter(|e| e.tag == "dt" && !self.hidden(e))
            .map(|e| e.text().trim().chars().count())
            .max()
            .unwrap_or(0);
        let mut facts = Vec::new();
        let mut term = None;
        for (i, node) in el.children.iter().enumerate() {
            let Node::Element(e) = node else { continue };
            if self.hidden(e) {
                continue;
            }
            let mut c = cx.child(e, i);
            if e.tag == "dt" {
                c.style.fg = Color::Gray;
                term = Some(self.blocks(&e.children, &c));
                continue;
            }
            let title = term.take().unwrap_or_default();
            facts.push(self.fact(e, &c, &title, label));
        }
        facts.extend(term);
        pair(facts, cx.width)
    }

    fn fact(&mut self, el: &Element, cx: &Cx, title: &[Line], label: usize) -> Vec<Line> {
        if title.is_empty() {
            return self.blocks(&el.children, cx);
        }
        let room = cx.width.saturating_sub(label + 1);
        let choices: &[usize] = if room < 16 || title.iter().any(|l| width(l) > label) {
            &[0]
        } else if el.text().len() > room * 2 {
            &[room, 0]
        } else {
            &[room]
        };
        self.shortest(choices, |lay, w| {
            if w > 0 {
                let mut value = lay.blocks(&el.children, &cx.at(w));
                if let [line] = value.as_mut_slice() {
                    super::plots::gauge(&el.text(), line, w);
                }
                return beside(vec![(label, title.to_vec()), (w, value)], 1);
            }
            let pad = Span::plain("  ");
            let mut stack = title.to_vec();
            stack.extend(indent(lay.blocks(&el.children, &cx.narrow(2)), &pad, &pad));
            stack
        })
    }

    /// Prefer a true split only when it takes fewer rows than stacking.
    /// A side panel with little content gives space back to the other.
    pub(super) fn panes(&mut self, items: &[Item], cols: usize) -> Vec<Line> {
        let mut splits = vec![0];
        if cols >= 75 {
            splits.push((cols - GAP) / 2);
        }
        if cols >= 105 {
            splits.extend([(cols - GAP) * 3 / 5, (cols - GAP) * 2 / 5]);
        }
        self.shortest(&splits, |lay, left| {
            if left == 0 {
                let mut out = lay.card(items[0].0, &items[0].1);
                out.push(Line::new());
                out.extend(lay.card(items[1].0, &items[1].1));
                return tidy(out);
            }
            let widths = [left, cols - GAP - left];
            let panes = items.iter().zip(widths).map(|((el, cx), w)| (w, lay.card(el, &cx.at(w))));
            beside(panes.collect(), GAP)
        })
    }
}

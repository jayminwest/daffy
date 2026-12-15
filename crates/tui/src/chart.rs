//! The dashboard's charts in character cells (`fleetd/dashboard.md`,
//! "Charts"). Every chart is an `svg` of `rect`, `line` and `circle` marks
//! placed in percent of the plot, so one reader of those marks ([`marks`])
//! serves every chart, and three painters draw them: [`strip`] (one row:
//! meters, ranked bars, segments, timeline lanes), [`columns`] (bars that
//! stand: columns, sparks) and [`dots`] (lines and scatters, in braille).
//! All arithmetic is in integers: 100% is [`FULL`].

use crate::html::Element;
use crate::style::{Color, Line, Span, Style, tone};

/// 100% of a plot's width or height.
const FULL: u64 = 100_000;

fn us(n: u64) -> usize {
    usize::try_from(n).unwrap_or(usize::MAX)
}

/// A length of the markup: percent of the viewport, or pixels.
#[derive(Clone, Copy)]
enum Len {
    /// In units of [`FULL`].
    Pct(u64),
    Px(i64),
}

fn len(s: Option<&str>) -> Option<Len> {
    let s = s?.trim();
    let Some(pct) = s.strip_suffix('%') else {
        return s.split('.').next()?.parse().ok().map(Len::Px);
    };
    let (whole, frac) = pct.split_once('.').unwrap_or((pct, ""));
    let whole: u64 = whole.parse().ok()?;
    let frac: String = frac.chars().chain("000".chars()).take(3).collect();
    Some(Len::Pct(whole * 1000 + frac.parse::<u64>().ok()?))
}

/// A length as a part of [`FULL`]: pixels count as none.
fn pct(s: Option<&str>, default: u64) -> u64 {
    match len(s) {
        Some(Len::Pct(p)) => p,
        Some(Len::Px(_)) => 0,
        None => default,
    }
}

/// A part of the whole plot, in units of [`FULL`].
#[derive(Clone, Copy)]
struct Viewport {
    x: u64,
    y: u64,
    w: u64,
    h: u64,
}

impl Viewport {
    const ALL: Self = Self { x: 0, y: 0, w: FULL, h: FULL };

    fn x(self, part: u64) -> u64 {
        self.x + self.w * part / FULL
    }

    fn y(self, part: u64) -> u64 {
        self.y + self.h * part / FULL
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Rect,
    Line,
    Dot,
}

/// One mark: its corners in units of [`FULL`] of the whole plot.
#[derive(Clone, Copy)]
struct Mark {
    kind: Kind,
    x0: u64,
    y0: u64,
    x1: u64,
    y1: u64,
    /// The tone of its class; a mark with none is a grid line, or a spark's bar.
    color: Option<Color>,
    /// The empty part of a bar or a meter.
    track: bool,
}

fn color(el: &Element) -> Option<Color> {
    el.classes().filter_map(tone).last()
}

/// The first number of `translate(<x> <y>)`.
fn shift(el: &Element) -> i64 {
    el.attr("transform")
        .and_then(|t| t.strip_prefix("translate("))
        .and_then(|t| t.split([' ', ',', ')']).next())
        .and_then(|n| n.parse().ok())
        .unwrap_or(0)
}

/// The marks of `svg`, those of its nested viewports included.
fn marks(svg: &Element, vp: Viewport, out: &mut Vec<Mark>) {
    // Rects sized in pixels (a column in its slot): their pixel offsets.
    let mut px: Vec<(usize, i64, i64)> = Vec::new();
    for el in svg.elements() {
        let a = |name: &str, default: u64| pct(el.attr(name), default);
        let mark = |kind, x0, y0, x1, y1| Mark {
            kind,
            x0,
            y0,
            x1,
            y1,
            color: color(el),
            track: el.has_class("track"),
        };
        match el.tag.as_str() {
            "svg" => {
                let inner = Viewport {
                    x: vp.x(a("x", 0)),
                    y: vp.y(a("y", 0)),
                    w: vp.w * a("width", FULL) / FULL,
                    h: vp.h * a("height", FULL) / FULL,
                };
                marks(el, inner, out);
            }
            "rect" => {
                let (y0, h) = (a("y", 0), a("height", FULL));
                if let Some(Len::Px(w)) = len(el.attr("width")) {
                    px.push((out.len(), shift(el), w));
                }
                let x0 = a("x", 0);
                out.push(mark(
                    Kind::Rect,
                    vp.x(x0),
                    vp.y(y0),
                    vp.x(x0 + a("width", 0)),
                    vp.y(y0 + h),
                ));
            }
            "line" => out.push(mark(
                Kind::Line,
                vp.x(a("x1", 0)),
                vp.y(a("y1", 0)),
                vp.x(a("x2", 0)),
                vp.y(a("y2", 0)),
            )),
            "circle" => {
                let (x, y) = (vp.x(a("cx", 0)), vp.y(a("cy", 0)));
                out.push(mark(Kind::Dot, x, y, x, y));
            }
            _ => {}
        }
    }
    spread(&px, vp, out);
}

/// Places the pixel-sized rects of one viewport across the middle 80% of
/// it, in the order and proportion of their pixel offsets.
fn spread(px: &[(usize, i64, i64)], vp: Viewport, out: &mut [Mark]) {
    let lo = px.iter().map(|(_, at, _)| *at).min().unwrap_or(0);
    let hi = px.iter().map(|(_, at, w)| at + w).max().unwrap_or(1);
    let span = u64::try_from(hi - lo).unwrap_or(1).max(1);
    for (i, at, w) in px {
        let from = u64::try_from(at - lo).unwrap_or(0);
        let to = u64::try_from(at + w - lo).unwrap_or(0);
        out[*i].x0 = vp.x(FULL / 10 + FULL * 8 / 10 * from / span);
        out[*i].x1 = vp.x(FULL / 10 + FULL * 8 / 10 * to / span);
    }
}

fn all_marks(svg: &Element) -> Vec<Mark> {
    let mut out = Vec::new();
    marks(svg, Viewport::ALL, &mut out);
    out
}

/// `[from, to)` of `slots` that a mark from `a` to `b` covers: never empty.
fn range(a: u64, b: u64, slots: usize) -> (usize, usize) {
    let n = slots as u64;
    let from = us(a * n / FULL).min(slots.saturating_sub(1));
    let to = us((b * n).div_ceil(FULL)).clamp(from + 1, slots.max(from + 1));
    (from, to)
}

fn push(line: &mut Line, c: char, style: Style) {
    match line.last_mut() {
        Some(last) if last.style == style => last.text.push(c),
        _ => line.push(Span::new(c, style)),
    }
}

/// The bars of `svg` in one row of `w` cells: each rect from its left to its
/// right edge, a later one over an earlier one, the track in gray, a point
/// as a dot.
pub fn strip(svg: &Element, w: usize) -> Line {
    const LEFT: [char; 8] = [' ', '▏', '▎', '▍', '▌', '▋', '▊', '▉'];
    let slots = w * 8;
    let mut paint: Vec<Option<Color>> = vec![None; slots];
    let mut track = vec![false; slots];
    for m in all_marks(svg).iter().filter(|m| m.kind == Kind::Rect) {
        let (from, to) = range(m.x0, m.x1.max(m.x0), slots);
        for slot in from..to.min(slots) {
            if m.track {
                track[slot] = true;
            } else {
                paint[slot] = Some(m.color.unwrap_or(Color::Blue));
            }
        }
    }
    let mut cells = Vec::with_capacity(w);
    for cell in 0..w {
        let here = &paint[cell * 8..cell * 8 + 8];
        let n = here.iter().flatten().count();
        let prefix = here.iter().take_while(|s| s.is_some()).count();
        let c = match n {
            0 if track[cell * 8 + 4] => '░',
            0 => ' ',
            8 => '█',
            _ if prefix == n => LEFT[n],
            _ if n >= 5 => '█',
            _ => '▐',
        };
        let fg = here.iter().flatten().nth(n / 2).copied().unwrap_or(Color::Gray);
        cells.push((c, fg));
    }
    // A point (an alert on a timeline) stands over the bars.
    for m in all_marks(svg).iter().filter(|m| m.kind == Kind::Dot) {
        let at = range(m.x0, m.x0, w).0.min(w.saturating_sub(1));
        if let Some(cell) = cells.get_mut(at) {
            *cell = ('●', m.color.unwrap_or(Color::Red));
        }
    }
    let mut line = Line::new();
    for (c, fg) in cells {
        push(&mut line, c, Style::fg(fg));
    }
    line
}

/// The standing bars of `svg` in `w` by `h` cells, in eighths of a row.
pub fn columns(svg: &Element, w: usize, h: usize) -> Vec<Line> {
    const UP: [char; 9] = [' ', '▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let units = h * 8;
    let mut paint: Vec<Option<Color>> = vec![None; w * units];
    for m in all_marks(svg).iter().filter(|m| m.kind == Kind::Rect && !m.track) {
        let (left, right) = range(m.x0, m.x1, w);
        let (mut top, bottom) = (us(m.y0 * units as u64 / FULL), us(m.y1 * units as u64 / FULL));
        if m.y1 > m.y0 && top >= bottom {
            top = bottom.saturating_sub(1);
        }
        for col in left..right.min(w) {
            for y in top..bottom.min(units) {
                paint[col * units + y] = Some(m.color.unwrap_or(Color::Blue));
            }
        }
    }
    (0..h)
        .map(|row| {
            let mut line = Line::new();
            for col in 0..w {
                let cell = &paint[col * units + row * 8..col * units + row * 8 + 8];
                let stand = cell.iter().rev().take_while(|s| s.is_some()).count();
                let any = cell.iter().flatten().count();
                let c = if stand > 0 {
                    UP[stand]
                } else if any >= 4 {
                    '█'
                } else {
                    ' '
                };
                let fg = cell.iter().rev().flatten().next().copied().unwrap_or_default();
                push(&mut line, c, Style::fg(fg));
            }
            line
        })
        .collect()
}

/// The dots of a `w` by `h` cell plot: two across and four down in a cell.
struct Dots {
    w: usize,
    h: usize,
    bits: Vec<u8>,
    color: Vec<Option<Color>>,
}

/// The bit of a braille cell's dot, by its row and column.
const BIT: [[u8; 2]; 4] = [[0x01, 0x08], [0x02, 0x10], [0x04, 0x20], [0x40, 0x80]];

impl Dots {
    fn set(&mut self, x: i64, y: i64, color: Color) {
        let (Ok(x), Ok(y)) = (usize::try_from(x), usize::try_from(y)) else { return };
        if x >= self.w * 2 || y >= self.h * 4 {
            return;
        }
        let cell = (y / 4) * self.w + x / 2;
        self.bits[cell] |= BIT[y % 4][x % 2];
        // A mark in a tone stays over a gray one (a marker line).
        if color != Color::Gray || self.color[cell].is_none() {
            self.color[cell] = Some(color);
        }
    }

    /// The dot of a point in units of [`FULL`].
    fn at(&self, x: u64, y: u64) -> (i64, i64) {
        let scale = |v: u64, dots: usize| {
            i64::try_from(v.min(FULL) * (dots.max(1) as u64 - 1) / FULL).unwrap_or(0)
        };
        (scale(x, self.w * 2), scale(y, self.h * 4))
    }

    fn line(&mut self, m: &Mark, color: Color) {
        let ((mut x, mut y), (x1, y1)) = (self.at(m.x0, m.y0), self.at(m.x1, m.y1));
        let (dx, dy) = ((x1 - x).abs(), -(y1 - y).abs());
        let (sx, sy) = ((x1 - x).signum(), (y1 - y).signum());
        let mut err = dx + dy;
        loop {
            self.set(x, y, color);
            if x == x1 && y == y1 {
                return;
            }
            let twice = 2 * err;
            if twice >= dy {
                err += dy;
                x += sx;
            }
            if twice <= dx {
                err += dx;
                y += sy;
            }
        }
    }
}

/// The lines and points of `svg` in `w` by `h` cells of braille. A mark
/// with no tone is a grid line and is left out: the axis labels say the
/// scale.
pub fn dots(svg: &Element, cols: usize, rows: usize) -> Vec<Line> {
    let (w, h) = (cols, rows);
    let mut grid = Dots { w, h, bits: vec![0; w * h], color: vec![None; w * h] };
    for m in &all_marks(svg) {
        let Some(color) = m.color else { continue };
        match m.kind {
            Kind::Line => grid.line(m, color),
            Kind::Dot => {
                let (x, y) = grid.at(m.x0, m.y0);
                grid.set(x, y, color);
            }
            Kind::Rect => {
                let (from, to) = (grid.at(m.x0, m.y0), grid.at(m.x1, m.y1));
                for x in from.0..=to.0 {
                    for y in from.1..=to.1 {
                        grid.set(x, y, color);
                    }
                }
            }
        }
    }
    (0..h)
        .map(|row| {
            let mut line = Line::new();
            for col in 0..w {
                let cell = row * w + col;
                let c = char::from_u32(0x2800 + u32::from(grid.bits[cell])).unwrap_or(' ');
                push(&mut line, c, Style::fg(grid.color[cell].unwrap_or_default()));
            }
            line
        })
        .collect()
}

/// A legend's swatch: the first mark of `svg`, a point round and a bar square.
pub fn swatch(svg: &Element) -> Span {
    let mark = all_marks(svg).into_iter().next();
    let c = if mark.is_some_and(|m| m.kind == Kind::Dot) { "●" } else { "■" };
    Span::new(c, Style::fg(mark.and_then(|m| m.color).unwrap_or_default()))
}

/// A heatmap's cell or a ramp's swatch of step `class` (`h0` to `h5`), `w`
/// columns wide.
pub fn shade(class: &str, w: usize) -> Span {
    let (c, style) = match class {
        "h0" => ('·', Style::fg(Color::Gray)),
        "h1" => ('░', Style::fg(Color::Blue)),
        "h2" => ('▒', Style::fg(Color::Blue)),
        "h3" => ('▓', Style::fg(Color::Blue)),
        "h4" => ('█', Style::fg(Color::Blue)),
        _ => ('█', Style::fg(Color::Cyan).bold()),
    };
    Span::new(c.to_string().repeat(w), style)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::html::{Node, parse};
    use crate::style::plain;

    fn svg(src: &str) -> Element {
        match parse(src).remove(0) {
            Node::Element(e) => e,
            Node::Text(t) => panic!("text: {t}"),
        }
    }

    #[test]
    fn a_meter_fills_its_share_over_the_track() {
        let m = svg(
            r#"<svg class="plot meter"><rect class="track" width="100%" height="100%"/><rect class="blu" width="50.00%" height="100%"/></svg>"#,
        );
        assert_eq!(plain(&strip(&m, 8)), "████░░░░");
        let line = strip(&m, 8);
        assert_eq!(line[0].style.fg, Color::Blue);
        assert_eq!(line[1].style.fg, Color::Gray);
    }

    #[test]
    fn a_mark_thinner_than_a_cell_still_shows() {
        let lane = svg(
            r#"<svg><rect class="blu" x="50.00%" width="0.0045%" y="10%" height="80%"/></svg>"#,
        );
        assert_eq!(plain(&strip(&lane, 10)).trim(), "▏");
    }

    #[test]
    fn columns_stand_to_their_height_in_eighths() {
        let s = svg(
            r#"<svg class="spark"><rect x="0%" width="50%" y="50.00%" height="50.00%"/><rect x="50%" width="50%" y="0%" height="100%"/></svg>"#,
        );
        let rows: Vec<String> = columns(&s, 2, 2).iter().map(|l| plain(l)).collect();
        assert_eq!(rows, [" █", "██"]);
        let one = svg(r#"<svg><rect x="0%" width="100%" y="75%" height="25%"/></svg>"#);
        assert_eq!(plain(&columns(&one, 1, 1)[0]), "▂");
    }

    #[test]
    fn a_column_sized_in_pixels_stands_in_its_slot() {
        let s = svg(
            r#"<svg><svg x="50%" width="50%" height="100%"><rect class="blu" x="50%" width="24" transform="translate(-12 0)" y="0%" height="100%"/></svg></svg>"#,
        );
        assert_eq!(plain(&columns(&s, 20, 1)[0]), format!("{}{} ", " ".repeat(11), "█".repeat(8)));
    }

    #[test]
    fn a_line_is_drawn_in_braille_and_grid_lines_are_not() {
        let s = svg(
            r#"<svg><line x1="0" x2="100%" y1="50%" y2="50%"/><line class="blu" x1="0%" y1="100%" x2="100%" y2="0%"/></svg>"#,
        );
        let rows: Vec<String> = dots(&s, 2, 1).iter().map(|l| plain(l)).collect();
        assert_eq!(rows, ["⡠⠊"]);
        let p = svg(r#"<svg><circle class="blu" cx="0%" cy="0%" r="3"/></svg>"#);
        assert_eq!(plain(&dots(&p, 1, 1)[0]), "⠁");
    }
}

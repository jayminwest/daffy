//! Styled text: what the layout makes and the screen paints. A [`Span`] is
//! text in one [`Style`]; a [`Line`] is the spans of one terminal row. The
//! dashboard's tone classes (`fleetd/dashboard-design.md`, "Class
//! vocabulary") become colors here and nowhere else.

use crate::html::Element;

/// A foreground color: the terminal's own palette, so both its themes work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Color {
    #[default]
    Default,
    Gray,
    Red,
    Green,
    Yellow,
    Blue,
    Cyan,
    /// One of the 256 colors: a categorical hue.
    Idx(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Style {
    pub fg: Color,
    pub bold: bool,
    pub underline: bool,
    pub reverse: bool,
}

/// The categorical hues `k1` to `k8`.
const HUES: [u8; 8] = [33, 208, 35, 170, 220, 44, 167, 246];

/// The color of a tone class, if `class` is one.
pub fn tone(class: &str) -> Option<Color> {
    Some(match class {
        "gray" | "track" | "note" | "h0" => Color::Gray,
        "red" | "redb" | "bad" | "danger" | "mb" => Color::Red,
        "grn" => Color::Green,
        "amb" | "warn" | "mw" | "count" => Color::Yellow,
        "blu" | "h1" | "h2" | "h3" | "h4" | "h5" => Color::Blue,
        _ => {
            let n: usize = class.strip_prefix('k')?.parse().ok()?;
            Color::Idx(*HUES.get(n.checked_sub(1)?)?)
        }
    })
}

impl Style {
    pub const fn fg(color: Color) -> Self {
        Self { fg: color, bold: false, underline: false, reverse: false }
    }

    #[must_use]
    pub fn bold(mut self) -> Self {
        self.bold = true;
        self
    }

    /// This style with the tones of `el`'s classes and tag.
    #[must_use]
    pub fn of(mut self, el: &Element) -> Self {
        for class in el.classes() {
            if let Some(color) = tone(class) {
                self.fg = color;
            }
            if matches!(class, "redb" | "cur" | "day") {
                self.bold = true;
            }
        }
        match el.tag.as_str() {
            "b" | "strong" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "th" | "figcaption" => {
                self.bold = true;
            }
            "code" => self.fg = Color::Cyan,
            _ => {}
        }
        self
    }

    /// The escape sequence that sets this style, after a reset.
    pub fn sgr(self) -> String {
        let mut s = String::from("\x1b[0");
        if self.bold {
            s.push_str(";1");
        }
        if self.underline {
            s.push_str(";4");
        }
        if self.reverse {
            s.push_str(";7");
        }
        match self.fg {
            Color::Default => {}
            Color::Gray => s.push_str(";90"),
            Color::Red => s.push_str(";31"),
            Color::Green => s.push_str(";32"),
            Color::Yellow => s.push_str(";33"),
            Color::Blue => s.push_str(";34"),
            Color::Cyan => s.push_str(";36"),
            Color::Idx(n) => {
                s.push_str(";38;5;");
                s.push_str(&n.to_string());
            }
        }
        s.push('m');
        s
    }
}

/// Text in one style. `focus` is the index of the page's focus target the
/// text belongs to (a link, a control), if any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    pub text: String,
    pub style: Style,
    pub focus: Option<usize>,
}

impl Span {
    pub fn new(text: impl Into<String>, style: Style) -> Self {
        Self { text: text.into(), style, focus: None }
    }

    pub fn plain(text: impl Into<String>) -> Self {
        Self::new(text, Style::default())
    }

    /// The columns the text takes: one per character.
    pub fn width(&self) -> usize {
        self.text.chars().count()
    }
}

/// The spans of one row. A line with no span is spacing between blocks; a
/// blank line of the page's own text has one empty span.
pub type Line = Vec<Span>;

pub fn width(line: &[Span]) -> usize {
    line.iter().map(Span::width).sum()
}

/// `line` as text, without its styles.
pub fn plain(line: &[Span]) -> String {
    line.iter().map(|s| s.text.as_str()).collect()
}

/// `line` cut to `max` columns.
pub fn clip(line: Line, max: usize) -> Line {
    let mut left = max;
    let mut out = Line::new();
    for mut span in line {
        if left == 0 {
            break;
        }
        let w = span.width();
        if w > left {
            span.text = span.text.chars().take(left).collect();
            left = 0;
        } else {
            left -= w;
        }
        out.push(span);
    }
    out
}

/// `line` in exactly `w` columns: cut, or spaces added on the right, or on
/// the left when `right` (a number's column).
pub fn fit(line: Line, w: usize, right: bool) -> Line {
    let mut line = clip(line, w);
    let gap = w - width(&line);
    if gap > 0 {
        let pad = Span::plain(" ".repeat(gap));
        if right {
            line.insert(0, pad);
        } else {
            line.push(pad);
        }
    }
    line
}

/// Columns of lines side by side, each in its width, `gap` spaces between;
/// a shorter column is filled with spaces. The last column is not padded.
pub fn beside(cols: Vec<(usize, Vec<Line>)>, gap: usize) -> Vec<Line> {
    let rows = cols.iter().map(|(_, lines)| lines.len()).max().unwrap_or(0);
    let last = cols.len().saturating_sub(1);
    let mut out = vec![Line::new(); rows];
    for (c, (w, lines)) in cols.into_iter().enumerate() {
        let mut lines = lines.into_iter();
        for row in &mut out {
            let line = lines.next().unwrap_or_default();
            if c == last {
                row.extend(clip(line, w));
            } else {
                row.extend(fit(line, w, false));
                row.push(Span::plain(" ".repeat(gap)));
            }
        }
    }
    out
}

/// `lines` with `first` before the first and `rest` before each other one.
pub fn indent(lines: Vec<Line>, first: &Span, rest: &Span) -> Vec<Line> {
    lines
        .into_iter()
        .enumerate()
        .map(|(i, mut line)| {
            line.insert(0, if i == 0 { first.clone() } else { rest.clone() });
            line
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::html::parse;

    fn line(text: &str) -> Line {
        vec![Span::plain(text)]
    }

    #[test]
    fn a_tone_class_is_a_color_and_a_style_an_escape_sequence() {
        assert_eq!(tone("red"), Some(Color::Red));
        assert_eq!(tone("warn"), Some(Color::Yellow));
        assert_eq!(tone("h0"), Some(Color::Gray));
        assert_eq!(tone("k1"), Some(Color::Idx(33)));
        for none in ["k9", "k0", "kx", "plot", ""] {
            assert_eq!(tone(none), None, "{none}");
        }
        assert_eq!(Style::default().sgr(), "\x1b[0m");
        assert_eq!(Style::fg(Color::Green).bold().sgr(), "\x1b[0;1;32m");
        let all = Style { fg: Color::Idx(208), bold: false, underline: true, reverse: true };
        assert_eq!(all.sgr(), "\x1b[0;4;7;38;5;208m");
        for (color, code) in
            [(Color::Gray, "90"), (Color::Yellow, "33"), (Color::Blue, "34"), (Color::Cyan, "36")]
        {
            assert_eq!(Style::fg(color).sgr(), format!("\x1b[0;{code}m"));
        }
    }

    #[test]
    fn an_element_styles_its_text_by_tag_and_class() {
        let dom = parse(
            "<b class=\"red\">x</b><code>y</code><span class=\"gray small\">z</span><i>w</i>\
             <strong>s</strong><h4>d</h4><em>e</em>",
        );
        let styles: Vec<Style> = dom
            .iter()
            .filter_map(|n| match n {
                crate::html::Node::Element(e) => Some(Style::default().of(e)),
                crate::html::Node::Text(_) => None,
            })
            .collect();
        assert_eq!(styles[0], Style::fg(Color::Red).bold());
        assert_eq!(styles[1], Style::fg(Color::Cyan));
        assert_eq!(styles[2], Style::fg(Color::Gray));
        assert_eq!(styles[3], Style::default());
        assert_eq!(styles[4], Style::default().bold());
        assert_eq!(styles[5], Style::default().bold());
        assert_eq!(styles[6], Style::default());
    }

    #[test]
    fn lines_are_cut_padded_set_beside_and_indented() {
        let two = vec![Span::plain("abc"), Span::new("def", Style::fg(Color::Red))];
        assert_eq!((width(&two), plain(&two)), (6, "abcdef".into()));
        assert_eq!(plain(&clip(two.clone(), 4)), "abcd");
        assert_eq!(clip(two.clone(), 3).len(), 1);
        assert_eq!(plain(&clip(two.clone(), 9)), "abcdef");
        assert_eq!(plain(&fit(two.clone(), 8, false)), "abcdef  ");
        assert_eq!(plain(&fit(two.clone(), 8, true)), "  abcdef");
        assert_eq!(plain(&fit(two, 2, true)), "ab");
        let cols = vec![(3, vec![line("a"), line("b")]), (2, vec![line("xy")])];
        let rows: Vec<String> = beside(cols, 1).iter().map(|l| plain(l)).collect();
        assert_eq!(rows, ["a   xy", "b   "]);
        let lines = indent(vec![line("one"), line("two")], &Span::plain("- "), &Span::plain("  "));
        assert_eq!(lines.iter().map(|l| plain(l)).collect::<Vec<_>>(), ["- one", "  two"]);
        assert_eq!(Span::plain("é√").width(), 2);
    }
}

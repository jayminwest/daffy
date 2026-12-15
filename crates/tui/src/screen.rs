//! Terminal output. Redraw only changed rows; resize and editor return
//! invalidate the entire alternate screen.

use std::fmt::Write as _;

use crate::style::{Line, Style, plain};

/// Enters the alternate screen and hides the cursor.
pub const ENTER: &str = "\x1b[?1049h\x1b[?25l";
/// Leaves it and shows the cursor.
pub const LEAVE: &str = "\x1b[0m\x1b[?25h\x1b[?1049l";
/// `line` with its styles as escape sequences.
pub fn styled(line: &Line) -> String {
    let mut out = String::new();
    let mut last = Style::default();
    for span in line {
        if span.style != last {
            out.push_str(&span.style.sgr());
            last = span.style;
        }
        out.push_str(&span.text);
    }
    if last != Style::default() {
        out.push_str("\x1b[0m");
    }
    out
}

/// Clear *before* writing: erasing to end after a full-width line would
/// also erase the final cell on terminals with pending autowrap.
pub fn paint(shown: &mut Vec<Line>, lines: Vec<Line>) -> String {
    let mut out = String::new();
    if shown.len() != lines.len() {
        shown.clear();
        out.push_str("\x1b[2J");
    }
    for (i, line) in lines.iter().enumerate() {
        if shown.get(i) != Some(line) {
            let _ = write!(out, "\x1b[{};1H\x1b[2K{}", i + 1, styled(line));
        }
    }
    *shown = lines;
    out
}

/// `lines` as text, a line a row: with the styles when `color`.
pub fn text(lines: &[Line], color: bool) -> String {
    let row = |l: &Line| if color { styled(l) } else { plain(l).trim_end().to_owned() };
    lines.iter().map(row).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::{Color, Span};

    #[test]
    fn a_line_is_painted_with_its_styles_and_reset() {
        let line =
            vec![Span::plain("a "), Span::new("b", Style::fg(Color::Red).bold()), Span::plain(" ")];
        assert_eq!(styled(&line), "a \x1b[0;1;31mb\x1b[0m ");
        let mut shown = Vec::new();
        let first = vec![line.clone(), Line::new()];
        assert_eq!(
            paint(&mut shown, first.clone()),
            "\x1b[2J\x1b[1;1H\x1b[2Ka \x1b[0;1;31mb\x1b[0m \x1b[2;1H\x1b[2K"
        );
        assert_eq!(paint(&mut shown, first), "");
        assert_eq!(
            paint(&mut shown, vec![line.clone(), vec![Span::plain("new")]]),
            "\x1b[2;1H\x1b[2Knew"
        );
        assert_eq!(text(std::slice::from_ref(&line), false), "a b");
        assert_eq!(text(&[line], true), "a \x1b[0;1;31mb\x1b[0m ");
    }
}

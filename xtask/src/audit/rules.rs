//! The finding rules of `dash-audit`: invariants 1 to 7 of
//! `fleetd/dashboard-design.md`, "Invariants", over what `measure.js` measured
//! on one page at one width, through [`super::charts`] invariants 11 to 15
//! and through [`super::craft`] 17 to 24. The script only measures; every
//! threshold is in these three.

use serde_json::Value;

/// Pixels a measure may be off by (subpixel layout).
pub(super) const SLACK: f64 = 1.0;
/// Invariant 2: below this width a `.tbox` may not scroll either; invariant
/// 4: labels may wrap below it.
pub(super) const PHONE: f64 = 700.0;
/// Invariant 3: a cell with fewer characters than this ...
const SHORT: u64 = 60;
/// ... on this many lines or more is squeezed.
const SQUEEZED: u64 = 3;
/// Invariant 6: how much taller than the main pane a side pane may be.
const SIDE_TALLER: f64 = 900.0;
/// Invariant 7: the tallest page, at [`TALL_AT`] px.
const TALLEST: f64 = 12_000.0;
const TALL_AT: f64 = 1440.0;
/// `--side-min` when the stylesheet has none.
const SIDE_MIN: f64 = 400.0;

/// One page measured: where, and what the rules may exempt.
#[derive(Debug, Clone)]
pub struct Seen {
    pub page: String,
    pub theme: String,
    pub width: u32,
    /// A file's own page: invariant 7 does not apply.
    pub file_page: bool,
    /// Measured with every `<details>` open (`--open`): invariant 7 does
    /// not apply either, as no reader opens them all.
    pub opened: bool,
}

/// One breach of an invariant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub page: String,
    pub theme: String,
    pub width: u32,
    pub invariant: u8,
    pub selector: String,
    pub measure: String,
    /// Found only with the page's details open (`--open`).
    pub opened: bool,
}

impl Finding {
    /// One line: page, width, theme, `opened` if so, selector, measure,
    /// invariant.
    pub fn line(&self) -> String {
        format!(
            "{} {} {}{} {}: {} (invariant {})",
            self.page,
            self.width,
            self.theme,
            if self.opened { " opened" } else { "" },
            self.selector,
            self.measure,
            self.invariant
        )
    }

    pub fn json(&self) -> Value {
        serde_json::json!({
            "page": self.page, "theme": self.theme, "width": self.width,
            "invariant": self.invariant, "selector": self.selector, "measure": self.measure,
            "opened": self.opened,
        })
    }

    /// What makes two findings of one page the same breach: the width, the
    /// invariant and the element.
    pub fn key(&self) -> (u32, u8, String) {
        (self.width, self.invariant, self.selector.clone())
    }
}

pub(super) fn num(v: &Value, k: &str) -> f64 {
    v[k].as_f64().unwrap_or_default()
}

pub(super) fn int(v: &Value, k: &str) -> u64 {
    v[k].as_u64().unwrap_or_default()
}

pub(super) fn rows<'a>(m: &'a Value, k: &str) -> impl Iterator<Item = &'a Value> {
    m[k].as_array().into_iter().flatten()
}

/// Every finding of measurement `m` of page `seen`.
pub fn findings(m: &Value, seen: &Seen) -> Vec<Finding> {
    let mut out = Vec::new();
    let mut add = |invariant: u8, selector: &str, measure: String| {
        out.push(Finding {
            page: seen.page.clone(),
            theme: seen.theme.clone(),
            width: seen.width,
            invariant,
            selector: selector.to_owned(),
            measure,
            opened: seen.opened,
        });
    };
    // The breakpoints are on the window's width, as the stylesheet's media
    // queries see it; the layout's (`viewport`) is less a scroll bar's.
    let width = f64::from(seen.width);
    page_rules(m, seen, &mut add);
    scroll_rules(m, width, &mut add);
    text_rules(m, width, &mut add);
    pane_rules(m, &mut add);
    super::charts::findings(m, width, &mut add);
    super::craft::findings(m, width, &mut add);
    out
}

/// Invariants 1 and 7: the document's width and height, and a box that
/// runs past the viewport's edge though the document's width does not show
/// it.
fn page_rules(m: &Value, seen: &Seen, add: &mut impl FnMut(u8, &str, String)) {
    let viewport = num(m, "viewport");
    let wide = num(m, "scrollWidth");
    if wide > viewport + SLACK {
        add(1, "html", format!("document {wide}px wide in a {viewport}px viewport"));
    }
    for p in rows(m, "past") {
        let (left, right) = (num(p, "left"), num(p, "right"));
        let sel = p["sel"].as_str().unwrap_or("?");
        if right > viewport + SLACK {
            add(1, sel, format!("runs to {right}px in a {viewport}px viewport"));
        } else if left < -SLACK {
            add(1, sel, format!("starts at {left}px, left of the viewport"));
        }
    }
    let tall = num(m, "scrollHeight");
    if f64::from(seen.width) >= TALL_AT && tall > TALLEST && !seen.file_page && !seen.opened {
        add(7, "html", format!("page {tall}px tall, over {TALLEST}px"));
    }
}

/// Invariants 2 and 5: what scrolls sideways (a `.tbox` from the phone
/// width, `nav.tabs` below it), and code wider than its box.
fn scroll_rules(m: &Value, width: f64, add: &mut impl FnMut(u8, &str, String)) {
    for s in rows(m, "scrollers") {
        let (wide, room) = (num(s, "scrollWidth"), num(s, "clientWidth"));
        if wide <= room + SLACK {
            continue;
        }
        let sel = s["sel"].as_str().unwrap_or("?");
        if s["block"].as_bool() == Some(true) {
            add(5, sel, format!("content {wide}px wide in a {room}px box"));
        } else if s["tabs"].as_bool() == Some(true) {
            if width >= PHONE {
                add(2, sel, format!("tabs scroll sideways: {wide}px in {room}px"));
            }
        } else if s["tbox"].as_bool() != Some(true) || width < PHONE {
            add(2, sel, format!("scrolls sideways: {wide}px in {room}px"));
        }
    }
}

/// Invariants 3 and 4: squeezed cells, and values that must stay on one line.
fn text_rules(m: &Value, width: f64, add: &mut impl FnMut(u8, &str, String)) {
    for c in rows(m, "cells") {
        let (chars, lines) = (int(c, "chars"), int(c, "lines"));
        if chars < SHORT && lines >= SQUEEZED {
            let sel = c["sel"].as_str().unwrap_or("?");
            add(3, sel, format!("{chars} chars on {lines} lines, {}px wide", num(c, "width")));
        }
    }
    for o in rows(m, "oneline") {
        let kind = o["kind"].as_str().unwrap_or("?");
        let lines = int(o, "lines");
        if lines > 1 && (kind != "label" || width > PHONE) {
            let sel = o["sel"].as_str().unwrap_or("?");
            add(4, sel, format!("{kind} on {lines} lines"));
        }
    }
}

/// Invariant 6: a side pane beside the main pane is wide enough and not
/// much taller than it.
fn pane_rules(m: &Value, add: &mut impl FnMut(u8, &str, String)) {
    let min = m["sideMin"].as_f64().filter(|v| *v > 0.0).unwrap_or(SIDE_MIN);
    for p in rows(m, "panes").filter(|p| p["beside"].as_bool() == Some(true)) {
        let sel = p["sel"].as_str().unwrap_or("?");
        let (side, side_h, main_h) =
            (num(p, "sideWidth"), num(p, "sideHeight"), num(p, "mainHeight"));
        if side + SLACK < min {
            add(6, sel, format!("side pane {side}px wide, under {min}px"));
        }
        if side_h - main_h > SIDE_TALLER {
            add(
                6,
                sel,
                format!("side pane {side_h}px tall, {}px taller than main", side_h - main_h),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn seen(width: u32) -> Seen {
        Seen {
            page: "/agents/pm".into(),
            theme: "dark".into(),
            width,
            file_page: false,
            opened: false,
        }
    }

    fn invariants(m: &Value, s: &Seen) -> Vec<u8> {
        findings(m, s).iter().map(|f| f.invariant).collect()
    }

    #[test]
    fn a_page_that_fits_has_no_finding() {
        let m = json!({"viewport": 1024, "scrollWidth": 1024.5, "scrollHeight": 3000,
            "scrollers": [{"sel": "div.tbox", "scrollWidth": 900, "clientWidth": 900, "tbox": true}],
            "cells": [{"sel": "td", "chars": 300, "lines": 6, "width": 400}],
            "oneline": [{"sel": "td.id", "kind": "id", "lines": 1}], "panes": []});
        assert_eq!(findings(&m, &seen(1024)), []);
    }

    #[test]
    fn a_document_wider_than_the_viewport_is_invariant_1() {
        let m = json!({"viewport": 390, "scrollWidth": 1210, "scrollHeight": 800});
        let f = findings(&m, &seen(390));
        assert_eq!(f.len(), 1);
        assert_eq!(
            f[0].line(),
            "/agents/pm 390 dark html: document 1210px wide in a 390px viewport (invariant 1)"
        );
    }

    #[test]
    fn a_box_past_the_viewport_is_invariant_1_though_the_document_fits() {
        let m = json!({"viewport": 1280, "scrollWidth": 1280, "past": [
            {"sel": "table#def-others", "left": 870, "right": 1530.5},
            {"sel": "div.sb", "left": -40, "right": 300},
            {"sel": "td", "left": 10, "right": 1280.5}]});
        let f = findings(&m, &seen(1280));
        assert_eq!(
            f.iter().map(Finding::line).collect::<Vec<_>>(),
            [
                "/agents/pm 1280 dark table#def-others: runs to 1530.5px in a 1280px viewport \
                 (invariant 1)",
                "/agents/pm 1280 dark div.sb: starts at -40px, left of the viewport (invariant 1)",
            ]
        );
    }

    #[test]
    fn the_breakpoints_are_on_the_window_width_not_the_scroll_bar_less_layout() {
        // A window 720 px wide with a scroll bar lays out 705 px: not a phone.
        let m = json!({"viewport": 705, "scrollWidth": 705, "scrollers": [
            {"sel": "div.tbox", "scrollWidth": 900, "clientWidth": 600, "tbox": true}],
            "oneline": [{"sel": "th", "kind": "label", "lines": 2}]});
        assert_eq!(invariants(&m, &seen(720)), [4]);
        let at = json!({"viewport": 685, "scrollWidth": 685, "scrollers": m["scrollers"]});
        assert_eq!(invariants(&at, &seen(700)), [] as [u8; 0]);
        let tall = json!({"viewport": 1425, "scrollWidth": 1425, "scrollHeight": 26306});
        assert_eq!(invariants(&tall, &seen(1440)), [7]);
    }

    #[test]
    fn only_a_tbox_above_the_phone_width_may_scroll_sideways() {
        let m = |vw: u32| {
            json!({"viewport": vw, "scrollWidth": vw, "scrollers": [
            {"sel": "div.tbox", "scrollWidth": 2000, "clientWidth": 600, "tbox": true},
            {"sel": "div#x", "scrollWidth": 2000, "clientWidth": 600}]})
        };
        assert_eq!(invariants(&m(1024), &seen(1024)), [2]);
        assert_eq!(findings(&m(1024), &seen(1024))[0].selector, "div#x");
        assert_eq!(invariants(&m(390), &seen(390)), [2, 2]);
    }

    #[test]
    fn the_tabs_may_scroll_sideways_only_on_a_phone() {
        let m = |vw: u32| {
            json!({"viewport": vw, "scrollWidth": vw, "scrollers": [
            {"sel": "nav#agent-menu", "scrollWidth": 574, "clientWidth": 366, "tabs": true}]})
        };
        assert_eq!(invariants(&m(390), &seen(390)), [] as [u8; 0]);
        assert_eq!(invariants(&m(700), &seen(700)), [2]);
    }

    #[test]
    fn a_code_block_wider_than_its_box_is_invariant_5() {
        let m = json!({"viewport": 1440, "scrollWidth": 1440, "scrollers": [
            {"sel": "pre#event", "scrollWidth": 72312, "clientWidth": 1100, "block": true}]});
        let f = findings(&m, &seen(1440));
        assert_eq!(
            (f[0].invariant, f[0].measure.as_str()),
            (5, "content 72312px wide in a 1100px box")
        );
    }

    #[test]
    fn a_short_value_on_three_lines_is_squeezed_and_a_long_one_is_not() {
        let m = json!({"viewport": 1024, "scrollWidth": 1024, "cells": [
            {"sel": "td.mono", "chars": 4, "lines": 4, "width": 32},
            {"sel": "td.w", "chars": 59, "lines": 2, "width": 120},
            {"sel": "td.w", "chars": 60, "lines": 9, "width": 120}]});
        let f = findings(&m, &seen(1024));
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].measure, "4 chars on 4 lines, 32px wide");
    }

    #[test]
    fn identifiers_never_wrap_and_labels_only_on_a_phone() {
        let m = |vw: u32| {
            json!({"viewport": vw, "scrollWidth": vw, "oneline": [
            {"sel": "td.id", "kind": "id", "lines": 2},
            {"sel": "th", "kind": "label", "lines": 2}]})
        };
        assert_eq!(invariants(&m(1440), &seen(1440)), [4, 4]);
        assert_eq!(invariants(&m(390), &seen(390)), [4]);
    }

    #[test]
    fn a_narrow_or_tall_side_pane_beside_main_is_invariant_6() {
        let m = json!({"viewport": 1440, "scrollWidth": 1440, "sideMin": 400, "panes": [
            {"sel": "div.cols", "beside": true, "sideWidth": 320, "sideHeight": 4000, "mainHeight": 900},
            {"sel": "div.cols", "beside": false, "sideWidth": 300, "sideHeight": 9000, "mainHeight": 100}]});
        let f = findings(&m, &seen(1440));
        assert_eq!(
            f.iter().map(|f| f.measure.as_str()).collect::<Vec<_>>(),
            ["side pane 320px wide, under 400px", "side pane 4000px tall, 3100px taller than main",]
        );
        let no_token = json!({"viewport": 1440, "panes": [{"beside": true, "sideWidth": 399.5}]});
        assert_eq!(invariants(&no_token, &seen(1440)), [] as [u8; 0]);
    }

    #[test]
    fn a_tall_page_is_invariant_7_at_1440_but_a_file_page_is_not() {
        let m = json!({"viewport": 1440, "scrollWidth": 1440, "scrollHeight": 26306});
        assert_eq!(invariants(&m, &seen(1440)), [7]);
        let file = Seen { file_page: true, ..seen(1440) };
        assert_eq!(invariants(&m, &file), [] as [u8; 0]);
        let opened = Seen { opened: true, ..seen(1440) };
        assert_eq!(invariants(&m, &opened), [] as [u8; 0]);
        let narrow = json!({"viewport": 1024, "scrollWidth": 1024, "scrollHeight": 26306});
        assert_eq!(invariants(&narrow, &seen(1024)), [] as [u8; 0]);
    }

    #[test]
    fn a_finding_is_json_with_every_field() {
        let m = json!({"viewport": 390, "scrollWidth": 500});
        let j = findings(&m, &seen(390))[0].json();
        for k in ["page", "theme", "width", "invariant", "selector", "measure", "opened"] {
            assert!(!j[k].is_null(), "{k}: {j}");
        }
        let opened = findings(&m, &Seen { opened: true, ..seen(390) });
        assert_eq!(opened[0].json()["opened"], true);
        assert_eq!(
            opened[0].line(),
            "/agents/pm 390 dark opened html: document 500px wide in a 390px viewport (invariant 1)"
        );
    }
}

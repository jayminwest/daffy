//! The finding rules of `dash-audit` for the visual craft of the
//! dashboard: invariants 17 to 24 of `fleetd/dashboard-design.md`,
//! "Invariants", over what `measure.js` measured of them (its `craft`):
//! marks drawn, cards and plot wells framed, chart tables attached, x
//! labels whole and tabs on one line, key-value values beside their
//! labels, the rhythm's gaps, a heatmap's columns equal, and the plots of
//! a chart row's line level. A page with none of them has no finding.

use serde_json::Value;

use super::rules::{PHONE, SLACK, num, rows};

/// Invariant 17: the least drawn size of a mark above zero, a timeline
/// span's and a column's or bar's.
const SPAN: f64 = 2.0;
const MARK: f64 = 1.0;
/// Invariant 18: a card's and a well's border.
const BORDER: f64 = 1.0;
/// Within this much a computed length is the token (subpixel zoom).
const EXACT: f64 = 0.25;
/// Invariant 23: within this much the columns of a heatmap are equal.
const EVEN: f64 = 0.5;

/// Every finding of the visual craft of measurement `m`. `width` is the
/// window's, which the breakpoints are on.
pub fn findings(m: &Value, width: f64, add: &mut impl FnMut(u8, &str, String)) {
    let c = &m["craft"];
    mark_rules(c, add);
    stack_rules(c, add);
    surface_rules(c, add);
    table_rules(c, add);
    label_rules(c, width, add);
    kv_rules(c, add);
    rhythm_rules(c, add);
    heat_rules(c, add);
    level_rules(c, add);
}

fn sel(v: &Value) -> &str {
    v["sel"].as_str().unwrap_or("?")
}

/// Invariant 17: every mark above zero is drawn: a timeline span at least
/// [`SPAN`] px wide, a column or a bar at least [`MARK`] px.
fn mark_rules(c: &Value, add: &mut impl FnMut(u8, &str, String)) {
    for s in rows(c, "small") {
        let (kind, size) = (s["kind"].as_str().unwrap_or("mark"), num(s, "size"));
        let least = if kind == "span" { SPAN } else { MARK };
        if size < least {
            add(17, sel(s), format!("{kind} above zero drawn {size}px, under {least}px"));
        }
    }
}

/// Invariant 17: each part of a stacked column is within [`SLACK`] px of
/// its share of the column, by the values of the parts' titles.
fn stack_rules(c: &Value, add: &mut impl FnMut(u8, &str, String)) {
    for s in rows(c, "stacks") {
        let parts: Vec<(f64, f64)> =
            rows(s, "parts").map(|p| (num(p, "px"), num(p, "value"))).collect();
        let (high, total) = parts.iter().fold((0.0, 0.0), |(h, t), (px, v)| (h + px, t + v));
        if total <= 0.0 {
            continue;
        }
        if let Some((px, share)) = parts
            .iter()
            .map(|(px, v)| (*px, high * v / total))
            .find(|(px, share)| (px - share).abs() > SLACK)
        {
            let share = (share * 10.0).round() / 10.0;
            add(17, sel(s), format!("a part {px}px high, its share {share}px of {high}px"));
        }
    }
}

/// The sides of a measured border: top, right, bottom, left.
fn sides(v: &Value) -> Vec<f64> {
    v["border"].as_array().into_iter().flatten().map(|b| b.as_f64().unwrap_or_default()).collect()
}

fn transparent(color: &str) -> bool {
    color.is_empty() || color == "transparent" || color.replace(' ', "") == "rgba(0,0,0,0)"
}

/// Invariant 18: every chart card, Overview cell and tile has a 1 px
/// border, a chart card a background; every plot well a 1 px border on
/// `--field`; a mini chart in a cell no border.
fn surface_rules(c: &Value, add: &mut impl FnMut(u8, &str, String)) {
    let field = c["tokens"]["field"].as_str().unwrap_or_default();
    for s in rows(c, "surfaces") {
        let kind = s["kind"].as_str().unwrap_or("card");
        let border = sides(s);
        let background = s["background"].as_str().unwrap_or_default();
        if kind == "mini" {
            if border.iter().any(|b| *b > 0.0) {
                add(18, sel(s), format!("a mini chart in a cell has a border {border:?}"));
            }
            continue;
        }
        if border.len() != 4 || border.iter().any(|b| (b - BORDER).abs() > EXACT) {
            add(18, sel(s), format!("a {kind} with border {border:?}, not {BORDER}px"));
        }
        if kind == "chart" && transparent(background) {
            add(18, sel(s), "a chart card with a transparent background".to_owned());
        }
        if kind == "well" && !field.is_empty() && background != field {
            add(18, sel(s), format!("a plot well on {background}, not --field {field}"));
        }
    }
}

/// Invariant 19: a chart's detail table is the last child of its figure.
fn table_rules(c: &Value, add: &mut impl FnMut(u8, &str, String)) {
    for t in rows(c, "tables") {
        if t["inFigure"].as_bool() != Some(true) {
            add(19, sel(t), "a chart table outside its figure.chart".to_owned());
        } else if t["last"].as_bool() != Some(true) {
            add(19, sel(t), "a chart table not last in its figure".to_owned());
        }
    }
}

/// Invariant 20: no shown x label is cut, a plot of buckets hides none,
/// and below [`PHONE`] the tabs are one line.
fn label_rules(c: &Value, width: f64, add: &mut impl FnMut(u8, &str, String)) {
    for l in rows(c, "labels") {
        let text = l["text"].as_str().unwrap_or("?");
        if l["shown"].as_bool() == Some(true) {
            let (wide, room) = (num(l, "scrollWidth"), num(l, "clientWidth"));
            if wide > room + SLACK {
                add(20, sel(l), format!("x label {text:?} cut: {wide}px of text in {room}px"));
            }
        } else if l["cat"].as_bool() == Some(true) {
            add(20, sel(l), format!("bucket label {text:?} hidden"));
        }
    }
    if width >= PHONE {
        return;
    }
    for t in rows(c, "tabs") {
        let tops: Vec<f64> = rows(t, "tops").filter_map(Value::as_f64).collect();
        let (lo, hi) =
            tops.iter().fold((f64::MAX, f64::MIN), |(lo, hi), t| (lo.min(*t), hi.max(*t)));
        if hi - lo > SLACK {
            let apart = ((hi - lo) * 10.0).round() / 10.0;
            add(20, sel(t), format!("tabs on more than one line: tops {apart}px apart"));
        }
    }
}

/// Invariant 21: the text of a key-value value starts at its box's left.
fn kv_rules(c: &Value, add: &mut impl FnMut(u8, &str, String)) {
    for k in rows(c, "kv") {
        let offset = num(k, "offset");
        if offset.abs() > SLACK {
            let what = if k["num"].as_bool() == Some(true) { "a number" } else { "a value" };
            add(21, sel(k), format!("{what} starts {offset}px from its box's left"));
        }
    }
}

/// Invariant 22: the gaps of a row of cards are `--s4` both ways; an
/// `h2` not first in its box has `--s5` above it.
fn rhythm_rules(c: &Value, add: &mut impl FnMut(u8, &str, String)) {
    let (s4, s5) = (num(&c["tokens"], "s4"), num(&c["tokens"], "s5"));
    if s4 > 0.0 {
        for g in rows(c, "gaps") {
            let (row, column) = (num(g, "row"), num(g, "column"));
            if (row - s4).abs() > EXACT || (column - s4).abs() > EXACT {
                add(22, sel(g), format!("gaps {row}px {column}px, not --s4 {s4}px"));
            }
        }
    }
    if s5 > 0.0 {
        for h in rows(c, "heads") {
            let top = num(h, "top");
            if (top - s5).abs() > EXACT {
                add(22, sel(h), format!("{top}px above a heading, not --s5 {s5}px"));
            }
        }
    }
}

/// Invariant 23: the columns of a heatmap are equal within [`EVEN`] px
/// (a column label sizes no column; daffy-831f72).
fn heat_rules(c: &Value, add: &mut impl FnMut(u8, &str, String)) {
    for h in rows(c, "heats") {
        let (least, most) = (num(h, "least"), num(h, "most"));
        if most - least > EVEN {
            let n = num(h, "columns");
            add(23, sel(h), format!("{n} columns {least}px to {most}px wide, not equal"));
        }
    }
}

/// Invariant 24: the plots of the figures on one line of a chart row
/// start within [`SLACK`] px of each other, whether or not each figure
/// has a legend (the figures share their tracks; daffy-638d60).
fn level_rules(c: &Value, add: &mut impl FnMut(u8, &str, String)) {
    for l in rows(c, "levels") {
        let tops: Vec<f64> = rows(l, "tops").filter_map(Value::as_f64).collect();
        let (lo, hi) =
            tops.iter().fold((f64::MAX, f64::MIN), |(lo, hi), t| (lo.min(*t), hi.max(*t)));
        if hi - lo > SLACK {
            let apart = ((hi - lo) * 10.0).round() / 10.0;
            let n = tops.len();
            add(24, sel(l), format!("plots of {n} figures on a line start {apart}px apart"));
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn found(m: &Value) -> Vec<(u8, String, String)> {
        let mut out = Vec::new();
        findings(m, num(m, "viewport"), &mut |i, s: &str, measure| {
            out.push((i, s.to_owned(), measure));
        });
        out
    }

    fn measures(m: &Value) -> Vec<String> {
        found(m).into_iter().map(|f| f.2).collect()
    }

    fn craft(vw: u32, c: &Value) -> Value {
        json!({"viewport": vw, "craft": c})
    }

    #[test]
    fn a_page_with_no_chart_card_or_list_has_no_finding() {
        assert_eq!(found(&json!({"viewport": 1440})), []);
        let empty = craft(
            390,
            &json!({"tokens": {"s4": 12, "s5": 20, "field": "rgb(10, 10, 10)"},
            "small": [], "stacks": [], "surfaces": [], "tables": [], "labels": [], "tabs": [],
            "kv": [], "gaps": [], "heads": []}),
        );
        assert_eq!(found(&empty), []);
    }

    #[test]
    fn a_mark_above_zero_drawn_too_small_is_invariant_17() {
        let m = craft(
            390,
            &json!({"small": [
            {"sel": "rect.k1", "kind": "span", "size": 0},
            {"sel": "rect.k2", "kind": "span", "size": 2.4},
            {"sel": "rect.blu", "kind": "column", "size": 0.6},
            {"sel": "rect.blu", "kind": "bar", "size": 1}]}),
        );
        assert_eq!(
            found(&m),
            [
                (17, "rect.k1".into(), "span above zero drawn 0px, under 2px".into()),
                (17, "rect.blu".into(), "column above zero drawn 0.6px, under 1px".into()),
            ]
        );
    }

    #[test]
    fn a_stacked_part_off_its_share_is_invariant_17() {
        // A quiet day: cache read 900 and output 10, the floor added to
        // output alone (daffy-4a83a4), and the same column drawn to shares.
        let part = |px: f64, value: f64| json!({"px": px, "value": value});
        let m = craft(
            1440,
            &json!({"stacks": [
            {"sel": "svg:nth-of-type(3)", "parts": [part(0.9, 900.0), part(1.1, 10.0)]},
            {"sel": "svg:nth-of-type(4)", "parts": [part(90.0, 900.0), part(10.0, 100.0)]},
            {"sel": "svg:nth-of-type(5)", "parts": [part(0.0, 0.0), part(0.0, 0.0)]}]}),
        );
        assert_eq!(
            found(&m),
            [(17, "svg:nth-of-type(3)".into(), "a part 0.9px high, its share 2px of 2px".into())]
        );
    }

    #[test]
    fn an_unframed_card_or_well_and_a_framed_mini_chart_are_invariant_18() {
        let s = |kind: &str, border: [f64; 4], background: &str| {
            json!({"sel": format!("x.{kind}"), "kind": kind, "border": border,
                "background": background})
        };
        let field = "rgb(10, 10, 10)";
        let m = craft(
            1024,
            &json!({"tokens": {"field": field}, "surfaces": [
            s("chart", [1.0; 4], "rgb(34, 34, 34)"),
            s("chart", [0.0; 4], "rgba(0, 0, 0, 0)"),
            s("cell", [1.0; 4], "rgba(0, 0, 0, 0)"),
            s("tile", [2.0, 2.0, 2.0, 2.0], "rgba(0, 0, 0, 0)"),
            s("well", [1.0; 4], field),
            s("well", [1.0; 4], "rgb(34, 34, 34)"),
            s("mini", [0.0; 4], "rgba(0, 0, 0, 0)"),
            s("mini", [1.0; 4], "rgba(0, 0, 0, 0)")]}),
        );
        assert_eq!(
            measures(&m),
            [
                "a chart with border [0.0, 0.0, 0.0, 0.0], not 1px",
                "a chart card with a transparent background",
                "a tile with border [2.0, 2.0, 2.0, 2.0], not 1px",
                "a plot well on rgb(34, 34, 34), not --field rgb(10, 10, 10)",
                "a mini chart in a cell has a border [1.0, 1.0, 1.0, 1.0]",
            ]
        );
        assert!(transparent("transparent") && !transparent("rgb(0, 0, 0)"));
    }

    #[test]
    fn a_chart_table_apart_from_its_figure_is_invariant_19() {
        let m = craft(
            1440,
            &json!({"tables": [
            {"sel": "figure.chart > details.more", "inFigure": true, "last": true},
            {"sel": "div.row > details.more", "inFigure": false, "last": true},
            {"sel": "figure.chart > details.more", "inFigure": true, "last": false}]}),
        );
        assert_eq!(
            measures(&m),
            ["a chart table outside its figure.chart", "a chart table not last in its figure"]
        );
    }

    #[test]
    fn a_cut_or_hidden_bucket_label_and_tabs_on_two_lines_are_invariant_20() {
        let m = |vw: u32| {
            craft(
                vw,
                &json!({"labels": [
                {"sel": "span.time", "text": "step 10009", "shown": true, "cat": false,
                 "scrollWidth": 61, "clientWidth": 52},
                {"sel": "span.time", "text": "12-04", "shown": true, "cat": false,
                 "scrollWidth": 40.5, "clientWidth": 40},
                {"sel": "span.time.wide", "text": "1d+", "shown": false, "cat": true},
                {"sel": "span.time.wide", "text": "12-05", "shown": false, "cat": false}],
                "tabs": [{"sel": "nav.tabs", "tops": [80, 80, 104.5]},
                         {"sel": "nav.tabs", "tops": [80, 80.5]}]}),
            )
        };
        let tabs = "tabs on more than one line: tops 24.5px apart";
        assert_eq!(
            measures(&m(390)),
            [
                r#"x label "step 10009" cut: 61px of text in 52px"#,
                r#"bucket label "1d+" hidden"#,
                tabs
            ]
        );
        assert!(!measures(&m(1440)).contains(&tabs.to_owned()));
    }

    #[test]
    fn a_value_flung_from_its_label_is_invariant_21() {
        let m = craft(
            1440,
            &json!({"kv": [
            {"sel": "dd.num", "num": true, "offset": 912.5},
            {"sel": "dd", "num": false, "offset": 0.8}]}),
        );
        assert_eq!(
            found(&m),
            [(21, "dd.num".into(), "a number starts 912.5px from its box's left".into())]
        );
    }

    #[test]
    fn gaps_off_the_rhythm_are_invariant_22() {
        let m = craft(
            1440,
            &json!({"tokens": {"s4": 12, "s5": 20}, "gaps": [
            {"sel": "div.row", "row": 12, "column": 12},
            {"sel": "div.row", "row": 20, "column": 20},
            {"sel": "div.cells", "row": 4, "column": 20}],
            "heads": [{"sel": "h2", "top": 20}, {"sel": "h2", "top": 12}]}),
        );
        assert_eq!(
            measures(&m),
            [
                "gaps 20px 20px, not --s4 12px",
                "gaps 4px 20px, not --s4 12px",
                "12px above a heading, not --s5 20px",
            ]
        );
    }

    #[test]
    fn heatmap_columns_of_unequal_widths_are_invariant_23() {
        let m = craft(
            1024,
            &json!({"heats": [
            {"sel": "table.heat", "columns": 39, "least": 9.5, "most": 19.02},
            {"sel": "table.heat", "columns": 39, "least": 17.4, "most": 17.9},
            {"sel": "table.heat", "columns": 24, "least": 30.0, "most": 30.0}]}),
        );
        assert_eq!(
            found(&m),
            [(23, "table.heat".into(), "39 columns 9.5px to 19.02px wide, not equal".into())]
        );
    }

    #[test]
    fn plots_of_a_line_that_start_apart_are_invariant_24() {
        let m = craft(
            1440,
            &json!({"levels": [
            {"sel": "div.row", "tops": [26.5, 49.0, 26.5]},
            {"sel": "div.row", "tops": [26.5, 27.2]}]}),
        );
        assert_eq!(
            found(&m),
            [(24, "div.row".into(), "plots of 3 figures on a line start 22.5px apart".into())]
        );
    }

    /// The invariants `measure.js` and these rules find on a page of
    /// dash-audit's own fixture, at a phone's width, in Chrome.
    fn measured(page: &str) -> Vec<(u8, String, String)> {
        let root = crate::repo_root();
        let chrome = crate::shots::chrome().unwrap_or_else(|e| panic!("{e:?}"));
        let profile = root.join("target/dash-audit-craft/profile");
        let mut b = super::super::cdp::Browser::launch(&chrome, &profile).unwrap();
        b.navigate(&crate::shots::file_url(&root.join("xtask/src/audit").join(page))).unwrap();
        b.viewport(390).unwrap();
        let mut m = b.eval(super::super::MEASURE).unwrap();
        m["viewport"] = json!(390);
        found(&m)
    }

    #[test]
    #[ignore = "needs Chrome (CHROME=<binary>), as dash-audit: cargo test -p xtask -- --ignored craft"]
    fn conforming_markup_has_no_craft_finding_and_each_breach_is_found() {
        assert_eq!(measured("craft-good.html"), []);
        // Of craft-bad.html's breaches: a span and a stacked part; two
        // charts unframed (border, background), two tiles, a mini chart and
        // two wells; the table; a cut and a hidden label and the tabs; the
        // number; the row's gaps and three headings; the heatmap's columns;
        // the plots of a line, one under a legend.
        let bad = measured("craft-bad.html");
        let count = |i: u8| bad.iter().filter(|f| f.0 == i).count();
        let counts: Vec<usize> = (17..=24).map(count).collect();
        assert_eq!(counts, [2, 9, 1, 3, 1, 4, 1, 1], "{bad:#?}");
    }
}

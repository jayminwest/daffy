//! The finding rules of `dash-audit` for charts and the page frame:
//! invariants 11 to 15 of `fleetd/dashboard-design.md`, "Invariants",
//! over what `measure.js` measured of them (its `charts`). A page with
//! no chart and no frame has nothing to measure and no finding.

use serde_json::Value;

use super::rules::{PHONE, SLACK, int, num, rows};

/// Invariant 11: the x labels an axis may show ("Charts": at most 7, at
/// most 4 below [`PHONE`]).
const MAX_X: u64 = 7;
const MAX_X_PHONE: u64 = 4;
/// A plot of buckets (`vbars cat`) shows every label, at most 8, at every width.
const MAX_CAT: u64 = 8;
/// Invariant 12: the most of a figure that may stand empty beside a
/// neighbor ("Text", rule 7).
const EMPTY: f64 = 0.5;

/// Every finding of the charts and the frame of measurement `m`.
/// `width` is the window's, which the breakpoints are on.
pub fn findings(m: &Value, width: f64, add: &mut impl FnMut(u8, &str, String)) {
    let c = &m["charts"];
    width_rules(c, add);
    axis_rules(c, width, add);
    row_rules(c, add);
    mark_rules(c, add);
    caption_rules(c, width, add);
    frame_rules(&c["frame"], add);
}

fn sel(v: &Value) -> &str {
    v["sel"].as_str().unwrap_or("?")
}

/// Invariant 11: no chart wider than its figure: the part that reaches
/// furthest past it, else what makes the figure scroll.
fn width_rules(c: &Value, add: &mut impl FnMut(u8, &str, String)) {
    for f in rows(c, "figures") {
        let (width, over) = (num(f, "width"), num(f, "over"));
        if over > SLACK {
            let what = f["overSel"].as_str().unwrap_or_else(|| sel(f));
            add(11, what, format!("reaches {over}px past its {width}px figure"));
            continue;
        }
        let (wide, room) = (num(f, "scrollWidth"), num(f, "clientWidth"));
        if wide > room + SLACK {
            add(11, sel(f), format!("content {wide}px wide in a {room}px figure"));
        }
    }
}

/// Invariant 11: no two axis labels overlap, and an x axis shows no more
/// labels than "Charts" allows.
fn axis_rules(c: &Value, width: f64, add: &mut impl FnMut(u8, &str, String)) {
    let most = if width < PHONE { MAX_X_PHONE } else { MAX_X };
    for a in rows(c, "axes") {
        let o = &a["overlap"];
        if o.is_object() {
            let (x, y) = (o["a"].as_str().unwrap_or("?"), o["b"].as_str().unwrap_or("?"));
            add(11, sel(a), format!("labels {x:?} and {y:?} overlap by {}px", num(o, "px")));
        }
        let shown = int(a, "labels");
        let most = if a["cat"].as_bool() == Some(true) { MAX_CAT } else { most };
        if a["y"].as_bool() != Some(true) && shown > most {
            add(11, sel(a), format!("{shown} x labels, over {most}"));
        }
    }
}

/// Invariant 12: the figures side by side in a chart row end level, and
/// none stands more than half empty beside its neighbor.
fn row_rules(c: &Value, add: &mut impl FnMut(u8, &str, String)) {
    for r in rows(c, "rows") {
        let figs: Vec<&Value> = rows(r, "figures").collect();
        let mut done = vec![false; figs.len()];
        for i in 0..figs.len() {
            if done[i] {
                continue;
            }
            let line: Vec<usize> = (i..figs.len())
                .filter(|&j| (num(figs[j], "top") - num(figs[i], "top")).abs() <= SLACK)
                .collect();
            for &j in &line {
                done[j] = true;
            }
            if line.len() < 2 {
                continue;
            }
            let bottoms = line.iter().map(|&j| num(figs[j], "bottom"));
            let (lo, hi) = bottoms.fold((f64::MAX, f64::MIN), |(lo, hi), b| (lo.min(b), hi.max(b)));
            if hi - lo > SLACK {
                add(12, sel(r), format!("figures side by side end {}px apart", hi - lo));
            }
            for &j in &line {
                let (height, content) = (num(figs[j], "height"), num(figs[j], "content"));
                if height > 0.0 && height - content > height * EMPTY {
                    let s = sel(figs[j]);
                    add(
                        12,
                        s,
                        format!("{height}px tall beside its neighbor, content ends at {content}px"),
                    );
                }
            }
        }
    }
}

/// Invariant 13: every mark of a plot has a `title`.
fn mark_rules(c: &Value, add: &mut impl FnMut(u8, &str, String)) {
    for p in rows(c, "plots") {
        let untitled = int(p, "untitled");
        if untitled > 0 {
            let first = p["first"].as_str().unwrap_or_else(|| sel(p));
            add(13, first, format!("{untitled} of {} marks have no title", int(p, "marks")));
        }
    }
}

/// Invariant 14: no legend for one series, and above [`PHONE`] a caption
/// on one line, whole (the stylesheet cuts a long one with an ellipsis
/// rather than wrap it).
fn caption_rules(c: &Value, width: f64, add: &mut impl FnMut(u8, &str, String)) {
    for f in rows(c, "figures") {
        if let Some(n) = f["legendItems"].as_u64().filter(|n| *n < 2) {
            add(14, sel(f), format!("a legend of {n} series"));
        }
        if width <= PHONE {
            continue;
        }
        let lines = int(f, "captionLines");
        if lines > 1 {
            add(14, sel(f), format!("caption on {lines} lines"));
        }
        let (wide, room) = (num(f, "captionWidth"), num(f, "captionRoom"));
        if wide > room + SLACK {
            add(14, sel(f), format!("caption cut: {wide}px of text in {room}px"));
        }
    }
}

/// Invariant 15: one mark of "you are here" a layer at most, and not in
/// two layers.
fn frame_rules(f: &Value, add: &mut impl FnMut(u8, &str, String)) {
    let (tabs, menu) = (int(f, "curTabs"), int(f, "boldMenu"));
    if tabs > 1 {
        add(15, "nav.tabs", format!("{tabs} tabs are cur"));
    }
    if menu > 1 {
        add(15, "header.hd", format!("{menu} menu items are bold"));
    }
    if tabs > 0 && menu > 0 {
        add(15, "header.hd", "a cur tab and a bold menu item".to_owned());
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

    #[test]
    fn a_page_with_no_chart_and_no_frame_has_no_finding() {
        assert_eq!(found(&json!({"viewport": 1440})), []);
        let empty = json!({"viewport": 390, "charts": {"figures": [], "rows": [], "axes": [],
            "plots": [], "frame": {"curTabs": 0, "boldMenu": 0}}});
        assert_eq!(found(&empty), []);
    }

    #[test]
    fn a_plot_past_its_figure_is_invariant_11() {
        let m = json!({"viewport": 390, "charts": {"figures": [
            {"sel": "figure.chart", "width": 358, "over": 212.5, "overSel": "div.plot.vbars",
             "scrollWidth": 570, "clientWidth": 358},
            {"sel": "figure.chart", "width": 358, "over": 0.5, "scrollWidth": 358, "clientWidth": 358},
            {"sel": "figure.chart", "width": 358, "over": 0, "scrollWidth": 570, "clientWidth": 358}]}});
        assert_eq!(
            found(&m),
            [
                (11, "div.plot.vbars".into(), "reaches 212.5px past its 358px figure".into()),
                (11, "figure.chart".into(), "content 570px wide in a 358px figure".into()),
            ]
        );
    }

    #[test]
    fn overlapping_labels_and_too_many_x_labels_are_invariant_11() {
        let m = |vw: u32| {
            json!({"viewport": vw, "charts": {"axes": [
                {"sel": "div.xax", "labels": 7, "overlap": {"a": "11-20", "b": "11-26", "px": 9.5}},
                {"sel": "div.yax", "y": true, "labels": 3, "overlap": null},
                {"sel": "div.xax", "labels": 4, "overlap": null},
                {"sel": "div.cat", "cat": true, "labels": 6, "overlap": null}]}})
        };
        assert_eq!(measures(&m(1440)), [r#"labels "11-20" and "11-26" overlap by 9.5px"#]);
        assert_eq!(measures(&m(390))[1], "7 x labels, over 4");
        assert_eq!(found(&m(390)).len(), 2);
    }

    #[test]
    fn figures_side_by_side_end_level_and_none_stands_half_empty() {
        let fig = |top: f64, bottom: f64, content: f64| {
            json!({"sel": "figure.chart", "top": top, "bottom": bottom, "height": bottom - top,
                "content": content})
        };
        let m = json!({"viewport": 1440, "charts": {"rows": [
            {"sel": "div.row", "figures": [fig(100.0, 400.0, 290.0), fig(100.0, 460.0, 360.0)]},
            {"sel": "div.row", "figures": [fig(100.0, 400.0, 290.0), fig(100.0, 400.0, 120.0)]},
            {"sel": "div.row", "figures": [fig(100.0, 400.0, 40.0), fig(420.0, 500.0, 20.0)]}]}});
        assert_eq!(
            measures(&m),
            [
                "figures side by side end 60px apart",
                "300px tall beside its neighbor, content ends at 120px",
            ]
        );
    }

    #[test]
    fn a_mark_with_no_title_is_invariant_13() {
        let m = json!({"viewport": 1024, "charts": {"plots": [
            {"sel": "div.plot.vbars", "marks": 39, "untitled": 3, "first": "rect.blu"},
            {"sel": "svg.spark", "marks": 14, "untitled": 0}]}});
        assert_eq!(found(&m), [(13, "rect.blu".into(), "3 of 39 marks have no title".into())]);
    }

    #[test]
    fn a_legend_of_one_series_and_a_long_caption_are_invariant_14() {
        let m = |vw: u32| {
            json!({"viewport": vw, "charts": {"figures": [
                {"sel": "figure.chart", "legendItems": 1, "captionLines": 1},
                {"sel": "figure.chart", "legendItems": 3, "captionLines": 2},
                {"sel": "figure.chart", "legendItems": null, "captionLines": 1,
                 "captionWidth": 412, "captionRoom": 300}]}})
        };
        assert_eq!(
            measures(&m(1440)),
            ["a legend of 1 series", "caption on 2 lines", "caption cut: 412px of text in 300px"]
        );
        assert_eq!(measures(&m(390)), ["a legend of 1 series"]);
    }

    #[test]
    fn one_mark_of_here_a_layer_and_never_two_layers_is_invariant_15() {
        let frame = |cur: u64, bold: u64| json!({"viewport": 1024, "charts": {"frame": {"curTabs": cur, "boldMenu": bold}}});
        assert_eq!(found(&frame(1, 0)), []);
        assert_eq!(found(&frame(0, 1)), []);
        assert_eq!(measures(&frame(2, 0)), ["2 tabs are cur"]);
        assert_eq!(
            measures(&frame(1, 2)),
            ["2 menu items are bold", "a cur tab and a bold menu item"]
        );
    }
}

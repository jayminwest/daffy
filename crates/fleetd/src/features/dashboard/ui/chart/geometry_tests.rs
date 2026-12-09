//! The chart builders' geometry (`fleetd/dashboard-design.md`, "Charts"
//! and "Tests" 21 to 23): every mark above zero drawn, a stacked column's
//! parts at their shares, round tops by unit, and x labels centered on
//! their slots, the same slots under a columns chart and over a heatmap.

use super::axis::{head_cells, ticks};
use super::bars::Bars;
use super::columns::Columns;
use super::heat::Heat;
use super::timeline::{Mark, Shape, Timeline};
use super::xy::Scatter;
use super::*;

const DAY: i64 = daffy_core::fleet::dashboard::charts::DAY_MS;

fn days(n: usize) -> Vec<String> {
    (1..=n).map(|d| format!("11-{d:02}")).collect()
}

/// The value of each `attr="..."` in `html`, in order, as a number (a
/// trailing `%` dropped).
fn attrs(html: &str, attr: &str) -> Vec<f64> {
    let key = format!(" {attr}=\"");
    html.match_indices(&key)
        .map(|(at, _)| {
            let v = html[at + key.len()..].split('"').next().unwrap();
            v.trim_end_matches('%').parse::<f64>().unwrap()
        })
        .collect()
}

/// The y labels of a plot.
fn y_labels(html: &str) -> Vec<String> {
    let yax = &html[html.find("<div class=\"yax\">").unwrap()..];
    let yax = &yax[..yax.find("</div>").unwrap()];
    yax.split("<span class=\"num\">")
        .skip(1)
        .map(|s| s.split('<').next().unwrap().to_owned())
        .collect()
}

#[test]
fn a_span_of_30_s_over_39_days_is_written_above_zero_and_stroked_2_px() {
    let from = 10 * DAY + 3_600_000;
    let html = Timeline::new(Frame::new("Timeline"), from, from + 39 * DAY)
        .kind("working", Shape::Bar, Ent::Measure)
        .lane("pm", vec![Mark::span(0, from + 5 * DAY, from + 5 * DAY + 30_000, "w")])
        .render()
        .into_string();
    let rect = &html[html.find("<title>w</title>").unwrap() - 120..];
    let widths = attrs(rect, "width");
    assert!(widths[0] > 0.0, "{rect}");
    assert!(!rect.contains("width=\"0\"") && !rect.contains("width=\"0.00%\""), "{rect}");
    // The stroke that keeps it 2 px wide at any plot width.
    let css = include_str!("../../daffy.css");
    assert!(css.contains(".tl rect { stroke-width: 2px; }"), "{css}");
}

#[test]
fn past_two_days_a_timeline_is_whole_utc_days_a_label_centered_on_its_day() {
    // From 01:00 on day 10 to 13:00 on day 13: the axis is days 10 to 13.
    let (from, to) = (10 * DAY + 3_600_000, 13 * DAY + 13 * 3_600_000);
    let html = Timeline::new(Frame::new("x"), from, to)
        .kind("working", Shape::Bar, Ent::Measure)
        .lane("pm", vec![Mark::span(0, 11 * DAY, 12 * DAY, "w")])
        .render()
        .into_string();
    // Day lines at the 00:00 of days 11, 12 and 13: quarters of the axis.
    assert!(html.contains("<line x1=\"25.00%\""), "{html}");
    assert!(html.contains("<line x1=\"75.00%\""), "{html}");
    assert!(html.contains("<rect class=\"blu\" x=\"25.00%\" width=\"25.00%\""), "{html}");
    let xax = &html[html.find("<div class=\"xax\">").unwrap()..];
    assert_eq!(xax.matches("<span class=\"time\">").count(), 4, "{xax}");
    assert!(xax.starts_with("<div class=\"xax\"><span class=\"time\">01-11</span>"), "{xax}");
}

#[test]
fn a_quiet_stacked_day_keeps_its_parts_shares_under_the_floor() {
    // Test 22: cache read 900 and output 10 on a day 100 times quieter
    // than the busiest.
    let html = Columns::new(Frame::new("Tokens per day"), Unit::Count)
        .x("Day", days(2))
        .series(Series::counts("cache read", Ent::Of(Family::Token), &[900, 90_000]))
        .series(Series::counts("output", Ent::Of(Family::Token), &[10, 1_000]))
        .render()
        .into_string();
    let quiet = &html[html.find("<title>11-01: cache read").unwrap() - 150..];
    let quiet = &quiet[..quiet.find("</svg>").unwrap()];
    let heights = attrs(quiet, "height");
    let (read, output) = (heights[1], heights[2]);
    let column = read + output;
    assert!(column >= 1.6 - 1e-9, "{quiet}");
    // Within 1 px of its share on the smallest plot (64 px: 1.6%).
    assert!((output - column * 10.0 / 910.0).abs() < 1.6, "{quiet}");
    assert!(output < read, "{quiet}");
}

#[test]
fn bytes_top_out_binary_and_no_count_label_is_fractional() {
    let kb = |v: f64| v * 1024.0;
    let bytes = Columns::new(Frame::new("Request bytes"), Unit::Bytes)
        .x("Day", days(2))
        .series(Series::new("bytes", Ent::Measure, vec![kb(100.0), kb(400.0)]))
        .render()
        .into_string();
    assert_eq!(y_labels(&bytes), ["512 KB", "256 KB", "0"]);
    let counts = |max: u64| {
        Columns::new(Frame::new("Time to ack"), Unit::Count)
            .x("Age", days(2))
            .series(Series::counts("acks", Ent::Measure, &[max, 1]))
            .render()
            .into_string()
    };
    assert_eq!(y_labels(&counts(23)), ["40", "20", "0"]);
    assert_eq!(y_labels(&counts(5)), ["6", "3", "0"]);
    assert_eq!(y_labels(&counts(1)), ["1", "0"]);
    for max in 1..200 {
        for l in y_labels(&counts(max)) {
            assert!(!l.contains('.'), "{max}: {l}");
        }
    }
}

#[test]
fn a_heatmap_labels_the_slots_a_columns_chart_labels_each_centered_on_its_column() {
    for n in 1..=62 {
        let cells = head_cells(n, 5);
        assert_eq!(cells.iter().map(|(span, _)| span).sum::<usize>(), n, "{n}: {cells:?}");
        let mut at = 0;
        let mut labeled = Vec::new();
        for (span, label) in &cells {
            if let Some((col, hide)) = label {
                assert_eq!(span % 2, 1, "{n}: {cells:?}");
                assert_eq!(at + span / 2, *col, "{n}: centered: {cells:?}");
                labeled.push((*col, *hide));
            }
            at += span;
        }
        assert_eq!(labeled, ticks(n, 5), "{n}");
    }
    let html = Heat::new(Frame::new("x"), Unit::Count, days(39))
        .row("pm", vec![1.0; 39])
        .render()
        .into_string();
    // Groups of 7 columns (39 / 7, odd), centered: 2 columns before.
    assert!(
        html.contains(
            "<th></th><th colspan=\"2\"></th><th class=\"time\" colspan=\"7\">11-06</th>"
        ),
        "{html}"
    );
    let cols = Columns::new(Frame::new("x"), Unit::Count)
        .x("Day", days(39))
        .series(Series::counts("s", Ent::Measure, &[1; 39]))
        .render()
        .into_string();
    let xax = &cols[cols.find("<div class=\"xax\">").unwrap()..];
    // Slot 5 (the sixth cell) is labeled 11-06 under the columns too.
    assert!(
        xax.starts_with(&format!(
            "<div class=\"xax\">{}<span class=\"time\">11-06</span>",
            "<span></span>".repeat(5)
        )),
        "{xax}"
    );
}

#[test]
fn each_heatmap_row_ends_in_an_empty_cell_that_takes_the_rounding_remainder() {
    let html = Heat::new(Frame::new("x"), Unit::Count, days(44))
        .row("pm", vec![1.0; 44])
        .row("code-1", vec![2.0; 44])
        .render()
        .into_string();
    // The head and each row: the days' cells, then one empty `th`.
    assert_eq!(html.matches("<th></th></tr>").count(), 3, "{html}");
    assert_eq!(html.matches("</td><th></th></tr>").count(), 2, "{html}");
}

#[test]
fn under_the_heatmap_a_ramp_shows_zero_the_six_steps_and_the_largest() {
    let html = Heat::new(Frame::new("x"), Unit::Count, days(2))
        .row("pm", vec![1.0, 1234.0])
        .render()
        .into_string();
    assert!(html.contains("</table><div class=\"ramp\"><span class=\"num\">0</span><i class=\"h0\"></i><i class=\"h1\"></i><i class=\"h2\"></i><i class=\"h3\"></i><i class=\"h4\"></i><i class=\"h5\"></i><span class=\"num\">1,234</span></div>"), "{html}");
}

#[test]
fn every_ranked_bar_stands_on_its_track() {
    let html = Bars::new(Frame::new("Alerts by kind"), Unit::Count)
        .bar("model_down", vec![3.0])
        .bar("stalled", vec![1.0])
        .render()
        .into_string();
    assert!(html.contains("<svg><rect class=\"track\" width=\"100%\" height=\"100%\"><title>stalled: 1</title></rect><rect class=\"blu\" x=\"0.00%\" width=\"33.33%\""), "{html}");
    assert_eq!(html.matches("<rect class=\"track\"").count(), 2);
}

#[test]
fn a_short_ranked_bar_is_raised_whole_to_the_floor() {
    let html = Bars::new(Frame::new("Events by kind"), Unit::Count)
        .parts(&[("ok", Ent::Measure), ("failed", Ent::Failed)])
        .bar("step", vec![1000.0, 0.0])
        .bar("rare", vec![1.0, 1.0])
        .render()
        .into_string();
    // 2 of 1000 is 0.2%: raised 8 times to 1.6%, each part to 0.8%.
    let rare = &html[html.find("<title>rare: 2</title>").unwrap()..];
    assert!(
        rare.contains("x=\"0.00%\" width=\"0.80%\"")
            && rare.contains("x=\"0.80%\" width=\"0.80%\""),
        "{rare}"
    );
    assert!(
        html.contains("width=\"100.00%\" height=\"100%\"><title>step, ok: 1,000</title>"),
        "{html}"
    );
}

#[test]
fn a_bucket_plot_labels_every_bucket_at_every_width() {
    let buckets: Vec<String> =
        ["< 1m", "1m-10m", "10m-1h", "1h-6h", "6h-1d", "1d-7d", "7d-30d", "30d+"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
    let html = Columns::new(Frame::new("Waiting now, by age"), Unit::Count)
        .x("Age", buckets)
        .cat()
        .series(Series::counts("pending", Ent::Measure, &[1, 2, 3, 4, 5, 6, 7, 8]))
        .render()
        .into_string();
    assert!(html.contains("<div class=\"plot vbars cat\">"), "{html}");
    let xax = &html[html.find("<div class=\"xax\">").unwrap()..];
    assert_eq!(xax.matches("<span class=\"time\">").count(), 8, "{xax}");
    assert!(!xax.contains("wide") && xax.contains(">30d+<") && xax.contains(">&lt; 1m<"), "{xax}");
}

#[test]
fn a_scatter_dot_stays_inside_its_plot() {
    let html =
        Scatter::new(Frame::new("x"), ("Output tokens", Unit::Count), ("Seconds", Unit::Secs))
            .point("step 1", 0.0, 0.0)
            .point("step 2", 40.0, 5.0)
            .point("step 3", 13.0, 2.2)
            .render()
            .into_string();
    for v in attrs(&html, "cx").into_iter().chain(attrs(&html, "cy")) {
        assert!((3.0..=97.0).contains(&v), "{v} in {html}");
    }
    // The half of x has its grid line.
    assert!(html.contains("<line x1=\"50%\" x2=\"50%\" y1=\"0\" y2=\"100%\"/>"), "{html}");
}

#[test]
fn an_axis_tops_by_its_unit() {
    assert_eq!(Unit::Bytes.short(262_144.0), "256 KB");
    assert_eq!(Unit::Bytes.short(1_048_576.0), "1 MB");
    assert_eq!(Unit::Bytes.short(4200.0), "4.1 KB");
    let tops = |unit, maxes: &[f64]| maxes.iter().map(|m| nice_top(unit, *m)).collect::<Vec<f64>>();
    // A count's top is even, so its half is whole.
    assert_eq!(
        tops(Unit::Count, &[0.0, 0.5, 1.0, 3.0, 7.0, 9.0, 10.0, 11.0, 23.0, 4100.0]),
        [1.0, 1.0, 1.0, 4.0, 8.0, 10.0, 10.0, 20.0, 40.0, 5000.0]
    );
    assert_eq!(tops(Unit::Secs, &[2.2, 11.0, 60.0]), [5.0, 20.0, 100.0]);
    assert!((nice_top(Unit::Usd, 0.034) - 0.05).abs() < 1e-12);
    assert_eq!(tops(Unit::Bytes, &[409_600.0, 2048.0, 1.0]), [524_288.0, 2048.0, 2.0]);
}

#[test]
fn long_x_labels_get_fewer_slots_so_none_overlap_at_half_a_row() {
    let steps = |first: usize| -> Vec<String> {
        (first..first + 50).map(|s| format!("step {s}")).collect()
    };
    let shown = |x: Vec<String>| {
        let html = Columns::new(Frame::new("x"), Unit::Count)
            .x("Call", x)
            .series(Series::counts("s", Ent::Measure, &[1; 50]))
            .render()
            .into_string();
        html.matches("<span class=\"time").count()
    };
    // `step 11612` (10 characters): at most 4 in 50 characters with room
    // between; `step 50` (7) keeps the 5 of short labels.
    assert_eq!(shown(steps(11_601)), 4);
    assert_eq!(shown(steps(1)), 5);
    assert_eq!(ticks(50, 5), ticks(50, 7));
    assert!(ticks(50, 10).len() <= 4);
    // A label too long for two: one, in the middle.
    assert_eq!(ticks(3, 40), [(1, false)]);
}

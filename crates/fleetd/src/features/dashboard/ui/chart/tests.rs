//! The chart builders' tests (`fleetd/dashboard-design.md`, "Tests" 11
//! to 15 for what a builder decides).

use super::bars::Bars;
use super::columns::Columns;
use super::heat::{Heat, SQRT_NOTE};
use super::parts::{Segments, meter};
use super::spark::spark;
use super::timeline::{Mark, Shape, Timeline};
use super::xy::{Line, Scatter};
use super::*;

fn days(n: usize) -> Vec<String> {
    (1..=n).map(|d| format!("11-{d:02}")).collect()
}

/// The marks of a plot (`rect`, `circle`, `line` but the grid's, a heat
/// cell) and how many of them have a `title`; a legend's swatches, before
/// the plot, are not marks.
fn marks(html: &str) -> (usize, usize) {
    let html = html.find("<div class=\"plot").map_or(html, |at| &html[at..]);
    let svg_marks =
        ["<rect", "<circle", "<line class="].iter().map(|m| html.matches(m).count()).sum::<usize>();
    let cells = html.matches("<td class=\"h").count();
    let titled = html.matches("</title></").count() + html.matches("\"></td>").count();
    (svg_marks + cells, titled)
}

fn every_chart() -> Vec<Html> {
    let tl = Timeline::new(Frame::new("Timeline"), 0, 3 * DAY)
        .kind("working", Shape::Bar, Ent::Measure)
        .kind("paused", Shape::Thin, Ent::Paused)
        .kind("alert", Shape::Dot, Ent::Failed)
        .kind("start", Shape::Tick, Ent::Neutral)
        .kind("load", Shape::Square, Ent::Neutral)
        .kind("ack", Shape::Ring, Ent::Neutral)
        .lane(
            "pm",
            vec![
                Mark::span(0, 1000, 2000, "working"),
                Mark::span(1, DAY, DAY + 10, "paused"),
                Mark::at(2, 2 * DAY, "alert <x>").href("/events/7"),
                Mark::at(3, 10, "start"),
                Mark::at(4, 20, "load"),
                Mark::at(5, 30, "ack"),
            ],
        );
    vec![
        Columns::new(Frame::new("Tokens per day").detail(), Unit::Count)
            .x("Day", days(3))
            .series(Series::counts("input", Ent::Of(Family::Token), &[1, 0, 5]))
            .series(Series::counts("output", Ent::Of(Family::Token), &[2, 0, 1]))
            .failed(vec![false, true, false])
            .render(),
        Bars::new(Frame::new("Steps by model"), Unit::Count)
            .parts(&[("ok", Ent::Measure), ("failed", Ent::Failed)])
            .bar("sonnet", vec![4.0, 1.0])
            .bar("opus", vec![2.0, 0.0])
            .render(),
        Heat::new(Frame::new("Steps"), Unit::Count, days(2)).row("pm", vec![1.0, 3.0]).render(),
        tl.render(),
        Line::new(Frame::new("Request bytes"), Unit::Bytes)
            .point("step 1", 10.0)
            .point("step 2", 2048.0)
            .rule(1, "compaction")
            .render(),
        Scatter::new(
            Frame::new("Seconds"),
            ("Output tokens", Unit::Count),
            ("Seconds", Unit::Secs),
        )
        .point("step 1", 10.0, 1.0)
        .point("step 2", 20.0, 3.5)
        .render(),
        Segments::new(Frame::new("Request now"), Unit::Bytes)
            .part("tools", Ent::Of(Family::Part), 10.0)
            .part("tail", Ent::Of(Family::Part), 30.0)
            .meter("to compact_at", 90.0, 100.0, Unit::Count)
            .render(),
        spark(Unit::Count, &[("a".into(), 1.0), ("b".into(), 2.0)]),
    ]
}

const DAY: i64 = daffy_core::fleet::dashboard::charts::DAY_MS;

#[test]
fn no_chart_writes_a_style_attribute_or_a_script_and_every_mark_has_a_title() {
    for chart in every_chart() {
        let html = chart.as_str();
        assert_ne!(html, "");
        assert!(!html.contains("style="), "{html}");
        assert!(!html.contains("<script"), "{html}");
        let (marks, titled) = marks(html);
        assert!(marks > 0, "{html}");
        assert_eq!(marks, titled, "{html}");
    }
}

#[test]
fn a_columns_chart_of_39_days_labels_five_slots_and_three_on_a_phone() {
    let html = Columns::new(Frame::new("Steps / day"), Unit::Count)
        .x("Day", days(39))
        .series(Series::counts("steps", Ent::Measure, &[3; 39]))
        .render()
        .into_string();
    let xax = &html[html.find("<div class=\"xax\">").unwrap()..];
    assert_eq!(xax.matches("<span class=\"time").count(), 5, "{xax}");
    assert_eq!(xax.matches("<span class=\"time wide\">").count(), 2, "{xax}");
    // A cell a slot; each label the middle slot of a group of 7 (39 / 7,
    // odd), the groups centered: as far from the ends as from each other.
    assert_eq!(xax.matches("<span").count(), 39, "{xax}");
    let empty = "<span></span>".repeat(5);
    assert!(
        xax.starts_with(&format!("<div class=\"xax\">{empty}<span class=\"time\">11-06</span>")),
        "{xax}"
    );
    assert!(xax.contains(&format!("<span class=\"time\">11-34</span>{empty}</div>")), "{xax}");
    // Few slots: a label each.
    assert_eq!(super::xax(&days(3), false).matches("<span class=\"time\">").count(), 3);
}

#[test]
fn columns_stack_from_the_base_on_a_round_top_and_a_failure_is_a_red_mark() {
    let html = every_chart().remove(0).into_string();
    assert!(html.starts_with(
        "<figure class=\"chart\" data-span=\"6\"><figcaption>Tokens per day</figcaption>"
    ));
    // Top 6 (5 + 1), a count below 10, is even already: labels 6, 3, 0.
    assert!(html.contains(
        "<span class=\"num\">6</span><span class=\"num\">3</span><span class=\"num\">0</span>"
    ));
    // Day 3: input 5 from the base, output 1 on it; hues of the token kinds.
    assert!(html.contains("<rect class=\"k3\" x=\"50%\" width=\"24\" transform=\"translate(-12 0)\" y=\"16.67%\" height=\"83.33%\"><title>11-03: input 5</title>"), "{html}");
    assert!(html.contains("<rect class=\"k4\" x=\"50%\" width=\"24\" transform=\"translate(-12 0)\" y=\"0.00%\" height=\"16.67%\">"), "{html}");
    // Day 2 is zero: no column; it failed: a red mark.
    assert_eq!(html.matches("<svg x=").count(), 2);
    assert!(html.contains("<rect class=\"red\" x=\"36.67%\" width=\"26.67%\" height=\"100%\"><title>11-02: failed</title>"), "{html}");
    assert!(
        html.contains(
            "<details class=\"more\"><summary>Tokens per day: show table (3 rows)</summary>"
        ),
        "{html}"
    );
    // The table is the figure's footer: its last child.
    assert!(html.ends_with("</table></div>\n</details></figure>\n"), "{html}");
}

#[test]
fn a_column_that_is_not_zero_is_never_lower_than_its_floor() {
    let html = Columns::new(Frame::new("x"), Unit::Count)
        .x("Day", days(2))
        .series(Series::counts("steps", Ent::Measure, &[1, 10_000]))
        .render()
        .into_string();
    assert!(html.contains("height=\"1.60%\"><title>11-01: 1</title>"), "{html}");
    assert!(html.contains("<title>11-02: 10,000</title>"), "{html}");
}

#[test]
fn a_chart_with_no_data_is_one_gray_line_and_one_with_nothing_to_compare_is_not_drawn() {
    let none = "<p class=\"gray\">None in range.</p></figure>";
    let cols = Columns::new(Frame::new("x"), Unit::Count).x("Day", days(3)).series(Series::counts(
        "a",
        Ent::Measure,
        &[0, 0, 0],
    ));
    assert!(cols.render().as_str().ends_with(&format!("{none}\n")));
    assert!(Bars::new(Frame::new("x"), Unit::Count).render().as_str().contains(none));
    // One model in range: no "Steps by model"; three: drawn (test 13).
    let one = Bars::new(Frame::new("Steps by model"), Unit::Count).bar("sonnet", vec![9.0]);
    assert!(one.render().is_empty());
    let three = (0..3).fold(Bars::new(Frame::new("Steps by model"), Unit::Count), |b, i| {
        b.bar(&format!("m{i}"), vec![1.0])
    });
    assert_eq!(three.render().as_str().matches("<span class=\"id\">").count(), 3);
    assert!(Line::new(Frame::new("x"), Unit::Bytes).point("s", 1.0).render().is_empty());
    let seg = Segments::new(Frame::new("x"), Unit::Bytes).part("tools", Ent::Of(Family::Part), 5.0);
    assert!(seg.render().is_empty());
    assert!(Heat::new(Frame::new("x"), Unit::Count, days(2)).render().as_str().contains(none));
    assert!(
        Timeline::new(Frame::new("x"), 0, 1).lane("pm", vec![]).render().as_str().contains(none)
    );
}

#[test]
fn one_series_has_no_legend_and_nine_have_eight_hues_and_other() {
    let one = Columns::new(Frame::new("x"), Unit::Count).x("Day", days(2)).series(Series::counts(
        "a",
        Ent::Measure,
        &[1, 2],
    ));
    assert!(!one.render().as_str().contains("legend"));
    let names =
        ["system", "cli", "tool", "timer", "slack", "dashboard", "subsession", "subagent", "cron"];
    let nine = names.iter().enumerate().fold(
        Columns::new(Frame::new("Received per day"), Unit::Count).x("Day", days(1)),
        |c, (i, n)| {
            c.series(Series::counts(n, Ent::Of(Family::Source), &[u64::try_from(i).unwrap() + 1]))
        },
    );
    let html = nine.render().into_string();
    let legend = &html
        [html.find("<div class=\"legend\">").unwrap()..html.find("<div class=\"plot").unwrap()];
    for k in 1..=8 {
        assert_eq!(legend.matches(&format!("<i class=\"k{k}\">")).count(), 1, "{legend}");
    }
    // A hue belongs to its entity: cron, a name with no hue of its own and
    // none left, folds into other, gray.
    assert!(legend.contains("<i class=\"gray\"></i>other</span>"), "{legend}");
    assert!(!legend.contains("cron"), "{legend}");
    assert!(legend.contains("<i class=\"k1\"></i>system"), "{legend}");
    assert!(legend.contains("<i class=\"k8\"></i>subagent"), "{legend}");
}

#[test]
fn a_hue_belongs_to_its_entity_not_its_rank() {
    let p = palette(vec![
        Series::new("cli", Ent::Of(Family::Actor), vec![1.0]),
        Series::new("dashboard", Ent::Of(Family::Actor), vec![9.0]),
        Series::new("cron", Ent::Of(Family::Actor), vec![5.0]),
        Series::new("failed", Ent::Failed, vec![1.0]),
    ]);
    let hues: Vec<(&str, Hue)> = p.iter().map(|(s, h)| (s.name.as_str(), *h)).collect();
    assert_eq!(
        hues,
        [("cli", Hue::K(2)), ("dashboard", Hue::K(0)), ("cron", Hue::K(5)), ("failed", Hue::Red)]
    );
}

#[test]
fn the_heatmap_takes_the_square_root_scale_past_twenty_times_the_median() {
    let mut steps = vec![1.0; 38];
    steps.push(100.0);
    let html = Heat::new(Frame::new("Model steps by agent and day"), Unit::Count, days(39))
        .row("pm", steps)
        .row("idle", vec![0.0; 39])
        .render()
        .into_string();
    assert!(html.contains(&format!("<span class=\"small gray\">{SQRT_NOTE}</span>")), "{html}");
    // sqrt(1/100) = 0.1: step 1, not lost; the largest step 5; none 0.
    assert!(html.contains("<td class=\"h1\" title=\"pm, 11-01: 1\"></td>"), "{html}");
    assert!(html.contains("<td class=\"h5\" title=\"pm, 11-39: 100\"></td>"), "{html}");
    assert_eq!(html.matches("<td class=\"h0\"").count(), 39);
    assert_eq!(html.matches("<th class=\"time").count(), 5);
    assert_eq!(html.matches("<th class=\"time wide\"").count(), 2);
    let even = Heat::new(Frame::new("x"), Unit::Count, days(2)).row("pm", vec![1.0, 3.0]).render();
    assert!(!even.as_str().contains(SQRT_NOTE));
}

#[test]
fn a_heatmap_or_timeline_row_name_a_phone_cuts_carries_the_whole_in_title() {
    let long = "an-agent-name-of-forty-four-characters-in-all";
    let heat = Heat::new(Frame::new("x"), Unit::Count, days(2))
        .row(long, vec![1.0, 2.0])
        .row("pm", vec![1.0, 0.0])
        .render()
        .into_string();
    assert!(heat.contains(&format!("<th class=\"id\" title=\"{long}\">")), "{heat}");
    assert!(heat.contains("<tr><th class=\"id\">pm</th>"), "{heat}");
    let tl = Timeline::new(Frame::new("x"), 0, DAY)
        .kind("working", Shape::Bar, Ent::Measure)
        .lane(long, vec![Mark::span(0, 0, 60_000, "w")])
        .lane("twenty-characters-ok", vec![Mark::span(0, 0, 60_000, "w")])
        .render()
        .into_string();
    assert!(
        tl.contains(&format!("<div class=\"lane\"><span class=\"id\" title=\"{long}\">")),
        "{tl}"
    );
    assert!(tl.contains("<span class=\"id\">twenty-characters-ok</span>"), "{tl}");
}

#[test]
fn past_four_series_the_detail_table_is_a_slot_its_total_and_its_parts() {
    let sources = ["system", "cli", "tool", "timer", "slack"];
    let wide = |n: usize| {
        sources[..n]
            .iter()
            .enumerate()
            .fold(
                Columns::new(Frame::new("x").detail(), Unit::Count).x("Day", days(2)),
                |c, (i, s)| {
                    c.series(Series::counts(
                        s,
                        Ent::Of(Family::Source),
                        &[u64::try_from(i).unwrap(), 0],
                    ))
                },
            )
            .render()
            .into_string()
    };
    let four = wide(4);
    assert!(four.contains("<th class=\"num\">timer</th>"), "{four}");
    let five = wide(5);
    assert!(
        five.contains(
            "<th class=\"time\">Day</th><th class=\"num\">Total</th><th class=\"prose\">Source</th>"
        ),
        "{five}"
    );
    assert!(five.contains("slack 4, timer 3, tool 2, cli 1<"), "{five}");
    assert!(!five.contains("system 0") && !five.contains("<th class=\"num\">timer</th>"), "{five}");
}

#[test]
fn ranked_bars_are_largest_first_at_most_twelve_with_the_parts_stacked() {
    let bars = (0..15).fold(Bars::new(Frame::new("Alerts by kind"), Unit::Count), |b, i| {
        b.bar(&format!("kind{i:02}"), vec![f64::from(i) + 1.0])
    });
    let html = bars.render().into_string();
    assert!(html.contains("<figcaption>Alerts by kind, top 12 of 15</figcaption>"), "{html}");
    assert_eq!(html.matches("<span class=\"id\">").count(), 12);
    assert!(html.find("kind14").unwrap() < html.find("kind13").unwrap());
    assert!(!html.contains("kind02"));
    assert!(!html.contains("legend"));
    let parts = every_chart().remove(1).into_string();
    assert!(parts.contains("<rect class=\"red\" x=\"80.00%\" width=\"20.00%\" height=\"100%\"><title>sonnet, failed: 1</title>"), "{parts}");
    assert!(
        parts.contains(
            "<span><i class=\"blu\"></i>ok</span><span><i class=\"red\"></i>failed</span>"
        ),
        "{parts}"
    );
}

#[test]
fn a_timeline_draws_each_kind_by_its_shape_and_links_an_event() {
    let html = every_chart().remove(3).into_string();
    assert!(html.contains("<div class=\"lane\"><span class=\"id\">pm</span><svg>"), "{html}");
    // Day lines at 00:00 UTC of days 1 and 2.
    assert!(
        html.contains(
            "<line x1=\"33.33%\" x2=\"33.33%\" y1=\"0\" y2=\"100%\"/><line x1=\"66.67%\""
        ),
        "{html}"
    );
    // A second of three days: never written as zero wide.
    assert!(
        html.contains(
            "<rect class=\"blu\" x=\"0.00%\" width=\"0.0004%\" y=\"10%\" height=\"80%\">"
        ),
        "{html}"
    );
    assert!(html.contains("y=\"35%\" height=\"30%\""), "{html}");
    assert!(html.contains("<a href=\"/events/7\"><circle class=\"red\" cx=\"66.67%\" cy=\"50%\" r=\"3\"><title>alert &lt;x&gt;</title></circle></a>"), "{html}");
    assert!(html.contains("<circle class=\"gray\" fill-opacity=\"0\""), "{html}");
    assert!(html.contains("<line class=\"gray\" x1="), "{html}");
    // Three days: a label each, on its day.
    assert!(
        html.contains(
            "<div class=\"xax\"><span class=\"time\">01-01</span><span class=\"time\">01-02</span>\
             <span class=\"time\">01-03</span></div>"
        ),
        "{html}"
    );
    let short = Timeline::new(Frame::new("x"), DAY, DAY + 3_600_000)
        .kind("working", Shape::Bar, Ent::Measure)
        .lane("pm", vec![Mark::span(0, DAY, DAY + 60_000, "w")])
        .render();
    assert!(short.as_str().contains("<span class=\"time\">00:04</span>"), "{}", short.as_str());
    assert!(!short.as_str().contains("legend"));
}

#[test]
fn a_timeline_legend_swatch_is_its_kinds_shape_so_kinds_of_one_hue_differ() {
    let html = every_chart().remove(3).into_string();
    let legend = &html
        [html.find("<div class=\"legend\">").unwrap()..html.find("<div class=\"plot").unwrap()];
    for swatch in [
        "<span><svg><rect class=\"blu\" x=\"0.00%\" width=\"100.00%\" y=\"10%\" height=\"80%\"></rect></svg>working</span>",
        "<span><svg><rect class=\"amb\" x=\"0.00%\" width=\"100.00%\" y=\"35%\" height=\"30%\"></rect></svg>paused</span>",
        "<span><svg><circle class=\"red\" cx=\"50.00%\" cy=\"50%\" r=\"3\"></circle></svg>alert</span>",
        "<span><svg><line class=\"gray\" x1=\"50.00%\" x2=\"50.00%\" y1=\"0\" y2=\"100%\"></line></svg>start</span>",
        "<span><svg><rect class=\"gray\" x=\"50.00%\" y=\"50%\" width=\"7\" height=\"7\" transform=\"translate(-3.5 -3.5)\"></rect></svg>load</span>",
        "<span><svg><circle class=\"gray\" fill-opacity=\"0\" cx=\"50.00%\" cy=\"50%\" r=\"3.5\"></circle></svg>ack</span>",
    ] {
        assert!(legend.contains(swatch), "{swatch} in {legend}");
    }
    assert!(!legend.contains("<i "), "{legend}");
}

#[test]
fn a_line_labels_its_last_value_and_marks_an_event_with_a_rule() {
    let html = every_chart().remove(4).into_string();
    assert!(html.contains("<line class=\"gray\" x1=\"100.00%\" x2=\"100.00%\" y1=\"0\" y2=\"100%\"><title>compaction</title></line>"), "{html}");
    // A binary top (2 KB); the first segment's hover holds the first point.
    assert!(
        html.contains("<span class=\"num\">2 KB</span><span class=\"num\">1 KB</span>"),
        "{html}"
    );
    assert!(html.contains("<line class=\"blu\" x1=\"0.00%\" y1=\"99.51%\" x2=\"100.00%\" y2=\"0.00%\"><title>step 1: 10 B, step 2: 2.0 KB</title></line>"), "{html}");
    // Under it the first step, and the last with its value.
    assert!(
        html.contains(
            "<div class=\"xax\"><span class=\"id\">step 1</span><span class=\"num\">step 2: 2.0 KB</span></div>"
        ),
        "{html}"
    );
}

#[test]
fn a_scatter_places_each_step_on_both_round_tops() {
    let html = every_chart().remove(5).into_string();
    // Inset 3% each side: the top is at 97%, never on the well's edge.
    assert!(html.contains("<circle class=\"blu\" cx=\"97.00%\" cy=\"31.20%\" r=\"3\"><title>step 2: Output tokens 20, Seconds 3.5 s</title>"), "{html}");
    assert!(
        html.contains(
            "<span class=\"num\">0</span><span class=\"num\">10</span><span class=\"num\">20</span>"
        ),
        "{html}"
    );
}

#[test]
fn a_segment_shows_its_percent_when_wide_enough_and_a_meter_turns_amber_then_red() {
    let html = every_chart().remove(6).into_string();
    assert!(html.contains("<rect class=\"k1\" x=\"0.00%\" width=\"25.00%\" height=\"100%\"><title>tools: 10 B (25%)</title></rect><text class=\"num\" x=\"12.50%\" y=\"50%\">25%</text>"), "{html}");
    let narrow = Segments::new(Frame::new("x"), Unit::Bytes)
        .part("tools", Ent::Of(Family::Part), 5.0)
        .part("tail", Ent::Of(Family::Part), 95.0)
        .render();
    assert_eq!(narrow.as_str().matches("<text").count(), 1);
    assert!(
        html.contains(
            "<div class=\"meters\"><div class=\"meter\"><span class=\"id\">to compact_at</span><svg class=\"plot meter\">"
        ),
        "{html}"
    );
    let two = Segments::new(Frame::new("x"), Unit::Count)
        .meter("a", 1.0, 2.0, Unit::Count)
        .meter("a longer name", 1.0, 2.0, Unit::Count)
        .render()
        .into_string();
    assert_eq!(two.matches("<div class=\"meters\">").count(), 1, "one column of labels: {two}");
    assert_eq!(two.matches("<div class=\"meter\">").count(), 2, "{two}");
    let class = |v| {
        let m = meter("m", v, 100.0, Unit::Count).into_string();
        m[m.rfind("<rect class=\"").unwrap() + 13..].split('"').next().unwrap().to_owned()
    };
    assert_eq!([class(79.0), class(80.0), class(100.0), class(250.0)], ["blu", "mw", "mb", "mb"]);
    assert!(meter("m", 250.0, 100.0, Unit::Count).as_str().contains("width=\"100.00%\""));
    assert!(meter("m", 1.0, 0.0, Unit::Count).is_empty());
}

#[test]
fn a_spark_has_no_axis_and_its_last_column_is_blue() {
    let html = every_chart().remove(7).into_string();
    assert!(
        html.starts_with(
            "<svg class=\"spark wide\"><line x1=\"0\" x2=\"100%\" y1=\"100%\" y2=\"100%\"/><rect x="
        ),
        "{html}"
    );
    assert_eq!(html.matches("class=\"blu\"").count(), 1);
    assert!(html.contains("<rect class=\"blu\" x=\"55.00%\""), "{html}");
    assert!(!html.contains("num"));
    assert_eq!(spark(Unit::Count, &[("a".into(), 0.0)]), absent_html());
}

fn absent_html() -> Html {
    crate::features::dashboard::ui::absent()
}

#[test]
fn a_mini_chart_is_its_caption_and_plot_and_a_row_leaves_out_what_is_not_drawn() {
    let mini = Columns::new(Frame::new("Inbox items per day").mini().detail(), Unit::Count)
        .x("Day", days(2))
        .series(Series::counts("cli", Ent::Of(Family::Source), &[1, 2]))
        .series(Series::counts("slack", Ent::Of(Family::Source), &[1, 0]))
        .render()
        .into_string();
    assert!(mini.starts_with("<figure class=\"chart mini\"><figcaption>Inbox items per day</figcaption><div class=\"plot vbars\">"), "{mini}");
    assert!(!mini.contains("legend") && !mini.contains("details"), "{mini}");
    let a = Frame::new("a").span(20).none();
    assert!(a.as_str().contains("data-span=\"12\""));
    let r = row(&[a.clone(), Html::default()]);
    assert_eq!(r.as_str(), format!("<div class=\"row\">\n{a}</div>\n"));
    assert!(row(&[Html::default()]).is_empty());
}

#[test]
fn values_read_by_their_unit_and_an_axis_tops_on_a_round_number() {
    assert_eq!(Unit::Count.exact(1_234_567.0), "1,234,567");
    assert_eq!(Unit::Count.exact(999.0), "999");
    assert_eq!(Unit::Count.short(12_300.0), "12.3k");
    assert_eq!(Unit::Count.short(2_000_000.0), "2M");
    assert_eq!(Unit::Count.short(2.5), "2.5");
    assert_eq!(Unit::Usd.exact(0.01234), "$0.0123");
    assert_eq!(Unit::Usd.exact(12.346), "$12.35");
    assert_eq!(Unit::Usd.short(0.025), "$0.025");
    assert_eq!(Unit::Bytes.exact(4200.0), "4.1 KB");
    assert_eq!(Unit::Secs.exact(1.24), "1.2 s");
}

#[test]
fn a_row_packs_its_spans_into_full_lines() {
    let fig = |span: u8| Frame::new("x").span(span).none();
    let spans = |r: &Html| -> Vec<String> {
        r.as_str()
            .split(" data-span=\"")
            .skip(1)
            .map(|s| s[..s.find('"').unwrap()].to_owned())
            .collect()
    };
    // One figure of 6 alone spans 12.
    assert_eq!(spans(&row(&[fig(6), Html::default()])), ["12"]);
    // Two of 6 fill a line as they are.
    assert_eq!(spans(&row(&[fig(6), fig(6)])), ["6", "6"]);
    // 6, 3, then 6 that does not fit: the 3 widens to 6, the last to 12.
    assert_eq!(spans(&row(&[fig(6), fig(3), fig(6)])), ["6", "6", "12"]);
    assert_eq!(spans(&row(&[fig(6), fig(3), fig(3)])), ["6", "3", "3"]);
}

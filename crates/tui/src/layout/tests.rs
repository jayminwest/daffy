//! Each component of the dashboard as the terminal shows it. The markup
//! is the `ui` module's, cut short; the text is what a reader sees.

use super::{Kind, View, layout};
use crate::html::parse;
use crate::style::plain;

fn shown_as(markup: &str, width: usize, view: &View) -> String {
    let lines = layout(&parse(markup), width, view).lines;
    lines.iter().map(|l| plain(l).trim_end().to_owned()).collect::<Vec<_>>().join("\n")
}

fn shown(markup: &str, width: usize) -> String {
    shown_as(markup, width, &View::default())
}

#[test]
fn header_menu_and_meta() {
    let markup = r#"<header class="hd"><b><a href="/">fleet</a></b>
<nav class="menu"><span><b aria-current="page">Fleet</b></span><span><a href="/inbox">Inbox</a><span class="count">200</span></span><span><a href="/tools">Tools</a></span></nav>
<span class="meta"><span class="wide">fleet.example:8000</span> <span id="live" class="gray">live: off</span> <span>usr-op [<form method="post" action="/logout"><button>sign out</button></form>]</span></span></header>
<main><h1><span class="crumb"><a href="/">Fleet</a> &gt; pm</span> <span class="st">IDLE</span></h1>
<nav class="tabs"><span class="tab"><b class="cur">Overview</b></span><span class="tab"><a href="/agents/pm/trigger">Trigger</a><span class="count">3</span></span></nav></main>"#;
    let text = r"fleet
Fleet  Inbox (200)  Tools
fleet.example:8000  live: off  usr-op [[ sign out ]]

Fleet > pm IDLE

Overview  Trigger (3)";
    assert_eq!(shown(markup, 100), text);
}

#[test]
fn tiles_side_by_side() {
    let markup = r#"<div class="tiles"><div class="tile"><div><span class="small gray">Agents</span><b>30</b></div><span class="note">2 paused</span></div>
<div class="tile"><div><span class="small gray">Cache hit, last 24 h</span><b>97%</b></div><svg class="plot meter"><rect class="track" width="100%" height="100%"><title>cache hit: 97%</title></rect><rect class="grn" width="97%" height="100%"></rect></svg></div>
<div class="tile"><div><span class="small gray">Kill switch</span><b class="red">ON</b></div><details open><summary>turn off</summary><form method="post" action="/kill"><button class="danger">Turn off</button></form></details></div></div>"#;
    let text = r"Agents                        Cache hit, last 24 h          Kill switch
30                            97%                           ON
2 paused                      ███████████████████████████▎  ▾ turn off
                                                              [ Turn off ]";
    assert_eq!(shown(markup, 90), text);
}

#[test]
fn key_values_beside_their_labels() {
    let markup = r#"<dl class="kv" data-label="12"><dt>Status</dt><dd class="st"><b>IDLE</b></dd><dt>Seq</dt><dd>659 (replicated 659, lag 0)</dd><dt class="wide">agentd</dt><dd class="wide">never shown on a phone</dd><dt>Next timer</dt><dd class="prose">in 1h: re-check that the operator reviews each lane before merge</dd></dl>"#;
    let text = r"Status       IDLE
Seq          659 (replicated 659, lag 0)
Next timer   in 1h: re-check that the operator reviews each
             lane before merge";
    assert_eq!(shown(markup, 60), text);
}

#[test]
fn a_table_in_columns() {
    let markup = r#"<table class="g zebra"><thead><tr><th>Agent</th><th class="num">Seq</th><th>Detail</th><th>Steps</th></tr></thead><tbody>
<tr><td class="id"><a href="/agents/pm">pm</a></td><td class="num">659</td><td class="prose">the operator reviews each lane before merge; a failing gate stops the push and the agent files a seed</td><td><svg class="spark"><rect x="0%" width="25%" y="50%" height="50%"></rect><rect x="50%" width="25%" y="0%" height="100%"></rect></svg></td></tr>
<tr class="bad"><td class="id"><a href="/agents/code-1">code-1</a></td><td class="num">7</td><td class="prose">down</td><td>-</td></tr></tbody></table>"#;
    let text = r" Agent   Seq  Detail                                                                           Steps
 ───────────────────────────────────────────────────────────────────────────────────────────────────
 pm      659  the operator reviews each lane before merge; a failing gate stops the push and   ▄▄██
              the agent files a seed
▌code-1    7  down                                                                             -";
    assert_eq!(shown(markup, 100), text);
}

#[test]
fn a_stacking_table_on_a_phone() {
    let markup = r#"<table class="g stack"><thead><tr><th>Seq</th><th class="wide">Role</th><th>Block</th><th>First line</th></tr></thead><tbody>
<tr class="warn"><td class="id"><a href="/e/599">599</a></td><td class="wide" data-head="Role">user</td><td data-head="Block">tool_result codemode</td><td class="code" data-head="First line">test result: ok. 412 passed; 0 failed; 3 ignored; in 8.31s</td></tr></tbody></table>"#;
    let text = r"▌599  Block tool_result codemode
▌First line test result: ok. 412 passed; 0
▌           failed; 3 ignored; in 8.31s
▌";
    assert_eq!(shown(markup, 44), text);
}

/// The agents table of `/` (`fleetd`'s `ui::table`): one agent, its Def
/// cell `def` and its cost cell `cost`.
fn agents(def: &str, cost: &str) -> String {
    format!(
        r#"<table id="agents" class="g full"><thead><tr><th class="st"><input type="checkbox" data-all="agents" hidden></th><th class="id">Agent</th><th class="st">Status</th><th class="id wide">VM</th><th class="id">Def</th><th class="num wide">Seq</th><th class="num">Lag</th><th class="id wide">Last event</th><th class="time wide">Age</th><th class="num">Inbox</th><th class="st wide">Steps / day</th><th class="num">Cost 24h</th><th class="num wide">Cache</th><th class="num">Alerts</th></tr></thead><tbody>
<tr id="agent-pm"><td class="st"><input type="checkbox" name="agents" value="pm" form="bulk"></td><td class="id"><a href="/agents/pm">pm</a></td><td class="st"><span class="grn">IDLE</span></td><td class="id wide">vm-7f3c2a91</td><td class="id">{def}</td><td class="num wide">12</td><td class="num">0</td><td class="id wide">step_completed</td><td class="time wide">14m</td><td class="num">2</td><td class="st wide"><svg class="spark"><rect x="0%" width="50%" y="50%" height="50%"></rect></svg></td><td class="num">{cost}</td><td class="num wide">73%</td><td class="num">0</td></tr></tbody></table>"#
    )
}

#[test]
fn the_agents_table_keeps_a_short_cell_on_one_line() {
    let cost = "$0.42 (42% of $1.00)";
    for width in [100, 120] {
        let text = shown(&agents("pm/v13", cost), width);
        assert!(text.contains("pm/v13"), "at {width}:\n{text}");
    }
    // The long cost is the cell that gives way at 120 columns, so the
    // drifted Def keeps its line.
    let text = shown(&agents("v5 (v6 saved)", cost), 120);
    assert!(text.contains("v5 (v6 saved)"), "{text}");
    assert!(text.contains("vm-7f3c2a91") && text.contains("step_completed"), "{text}");
    assert!(!text.contains(cost), "the long cost wraps:\n{text}");
}

#[test]
fn the_agents_table_fits_a_narrow_page_and_a_wide_one() {
    let markup = agents("pm/v13", "$0.42 (42% of $1.00)");
    for width in [80, 100, 120, 152] {
        let text = shown(&markup, width);
        let wide = text.lines().find(|l| l.chars().count() > width);
        assert_eq!(wide, None, "at {width}:\n{text}");
    }
    // A phone drops the wide columns and keeps every value whole.
    let phone = shown(&markup, 80);
    assert!(!phone.contains("vm-7f3c2a91"), "{phone}");
    assert!(phone.contains("$0.42 (42% of $1.00)"), "{phone}");
    // Room for every column: one line a row, nothing wrapped.
    let wide = shown(&markup, 152);
    assert_eq!(wide.lines().count(), 3, "{wide}");
    assert!(wide.contains("vm-7f3c2a91") && wide.contains("$0.42 (42% of $1.00)"), "{wide}");
}

#[test]
fn a_table_gives_way_in_its_prose_before_its_short_cells() {
    let detail = "the operator reviews each lane before merge, and a failing gate stops the push \
                  for every agent in turn";
    let markup = format!(
        r#"<table class="g"><thead><tr><th>Agent</th><th class="num">Seq</th><th class="prose">Detail</th></tr></thead><tbody>
<tr><td class="id">pm</td><td class="num">659</td><td class="prose">{detail}</td></tr></tbody></table>"#
    );
    let narrow = shown(&markup, 100);
    let wide = shown(&markup, 120);
    // The short cells keep their line; the prose takes the room the page
    // has left and wraps in it.
    for text in [&narrow, &wide] {
        let row = text.lines().find(|l| l.contains("pm")).unwrap();
        assert!(row.contains("pm") && row.contains("659"), "{text}");
    }
    assert_eq!((narrow.lines().count(), wide.lines().count()), (4, 3), "{narrow}\n{wide}");
    assert!(wide.contains(detail) && !narrow.contains(detail), "{narrow}\n{wide}");
}

#[test]
fn a_heatmap_with_its_ramp() {
    let markup = r#"<figure class="chart"><figcaption>Steps by agent and day</figcaption><div class="plot"><table class="heat"><thead><tr><th></th><th class="time" colspan="3">12-21</th><th class="time" colspan="3">12-24</th></tr></thead><tbody><tr><th class="id">code-1</th><td class="h0"></td><td class="h1"></td><td class="h2"></td><td class="h3"></td><td class="h4"></td><td class="h5"></td></tr><tr><th class="id"><a href="/agents/pm">pm</a></th><td class="h5"></td><td class="h0"></td><td class="h0"></td><td class="h0"></td><td class="h0"></td><td class="h1"></td></tr></tbody></table></div><div class="ramp"><span class="num">0</span><i class="h0"></i><i class="h3"></i><i class="h5"></i><span class="num">200</span></div></figure>"#;
    let text = r"Steps by agent and day
       12-21 12-24
code-1 ··░░▒▒▓▓████
pm     ██········░░
0  ·  ▓  █  200";
    assert_eq!(shown(markup, 60), text);
}

#[test]
fn ranked_bars_and_meters() {
    let markup = r#"<figure class="chart"><figcaption>Tool steps, top 2</figcaption><div class="legend"><span><svg><rect class="blu" width="100%" height="100%"></rect></svg>ok</span><span><svg><circle class="red" cx="50%" cy="50%" r="3"></circle></svg>failed</span></div><div class="plot hbars"><span class="id">read</span><svg><rect class="track" width="100%" height="100%"></rect><rect class="blu" x="0%" width="100%" height="100%"></rect></svg><span class="num">14</span><span class="id">codemode</span><svg><rect class="track" width="100%" height="100%"></rect><rect class="blu" x="0%" width="50%" height="100%"></rect></svg><span class="num">7</span></div></figure>
<div class="meters"><div class="meter"><span class="id">tokens to compact_at</span><svg class="plot meter"><rect class="track" width="100%" height="100%"><title>tokens to compact_at: 150 of 300 (50%)</title></rect><rect class="blu" width="50%" height="100%"></rect></svg></div></div>"#;
    let text = r"Tool steps, top 2
■ ok  ● failed
read     ██████████████████████████████████████ 14
codemode ███████████████████░░░░░░░░░░░░░░░░░░░  7
tokens to compact_at ██████░░░░░░ 150 of 300 (50%)";
    assert_eq!(shown(markup, 50), text);
}

#[test]
fn columns_with_their_axes() {
    let markup = r#"<figure class="chart"><figcaption>Cost per day</figcaption><div class="plot vbars"><div class="yax"><span class="num">$50</span><span class="num">$25</span><span class="num">0</span></div><svg><line x1="0" x2="100%" y1="0" y2="0"/><svg x="0%" width="50%" height="100%"><rect class="k1" x="50%" width="24" y="50%" height="50%"></rect></svg><svg x="50%" width="50%" height="100%"><rect class="k1" x="50%" width="24" y="0%" height="100%"></rect></svg></svg><div class="xax"><span>12-21</span><span>12-22</span></div></div><details><summary>Cost per day: show table (2 rows)</summary><table class="g"><tbody><tr><td>12-21</td><td class="num">$25</td></tr></tbody></table></details></figure>"#;
    let text = r"Cost per day
$50                    ████████████████
                       ████████████████
                       ████████████████
$25                    ████████████████
     ████████████████  ████████████████
     ████████████████  ████████████████
     ████████████████  ████████████████
  0  ████████████████  ████████████████
    12-21             12-22
▸ Cost per day: show table (2 rows)";
    assert_eq!(shown(markup, 40), text);
}

#[test]
fn a_line_and_its_points() {
    let markup = r#"<figure class="chart mini"><figcaption>Request bytes per step</figcaption><div class="plot line"><div class="yax"><span class="num">512 KB</span><span class="num">0</span></div><svg><line x1="0" x2="100%" y1="50%" y2="50%"/><line class="blu" x1="0%" y1="100%" x2="100%" y2="0%"></line></svg><div class="xax"><span>step 1</span><span>step 9</span></div></div></figure>
<figure class="chart mini"><figcaption>Seconds by tokens</figcaption><div class="plot scat"><div class="yax"><span class="num">100 s</span><span class="num">0</span></div><svg><circle class="blu" cx="0%" cy="100%" r="3"></circle><circle class="red" cx="100%" cy="0%" r="3"></circle></svg></div></figure>"#;
    let text = r"Request bytes per step
512 KB ⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⣀⣀⡠⠤⠔⠒⠊⠉
       ⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⢀⣀⡠⠤⠤⠒⠒⠉⠉⠀⠀⠀⠀⠀⠀⠀⠀
       ⠀⠀⠀⠀⠀⠀⠀⠀⣀⣀⠤⠤⠒⠒⠊⠉⠁⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀
     0 ⣀⡠⠤⠔⠒⠊⠉⠉⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀
       step 1          step 9

Seconds by tokens
100 s ⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠈
      ⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀
      ⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀
    0 ⡀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀";
    assert_eq!(shown(markup, 40), text);
}

#[test]
fn a_timeline_of_lanes() {
    let markup = r#"<figure class="chart"><figcaption>Timeline</figcaption><div class="plot tl"><div class="lane"><span class="id">code-1</span><svg><rect class="blu" x="0%" width="50%" y="10%" height="80%"></rect><circle class="red" cx="75%" cy="50%" r="3"></circle></svg></div><div class="lane"><span class="id"><a href="/agents/pm">pm</a></span><svg><rect class="amb" x="50%" width="50%" y="35%" height="30%"></rect></svg></div><div class="xax"><span>12-20</span><span>12-23</span></div></div></figure>"#;
    let text = r"Timeline
code-1 █████████████████████▌          ●
pm                          ▐█████████████████████
       12-20                12-23";
    assert_eq!(shown(markup, 50), text);
}

#[test]
fn the_log_with_marks() {
    let markup = r#"<div class="log"><div class="ln gray"><span class="time">TIME</span><span class="num">SEQ</span><span class="id">KIND</span><span class="code">DETAIL</span></div>
<div id="log" data-follow><div id="ev-9" class="ln bad"><span class="time">00:00:09</span><span class="num"><a href="/agents/pm/events/9">9</a></span><span class="id">step_failed</span><span class="code">the model upstream answered 529 and the step was given up after three tries</span></div>
<div id="ev-8" class="ln"><span class="time">00:00:08</span><span class="num"><a href="/agents/pm/events/8">8</a></span><span class="id">step</span><span class="code">ok</span></div></div></div><p class="pager"><a href="/agents/pm/log?before=8">older</a></p>"#;
    let text = r" TIME      SEQ    KIND                    DETAIL
▌00:00:09  9      step_failed             the model upstream answered 529 and the step was given up after
▌                                         three tries
 00:00:08  8      step                    ok
older";
    assert_eq!(shown(markup, 110), text);
}

#[test]
fn boxes_and_folded_parts() {
    let markup = r#"<div class="box alert" role="alert"><b class="red">upstream_failed</b> the model upstream answered 529. <div class="json"><ul><li><details><summary><span class="gray">object, 2 keys</span></summary><ul><li><span class="id">attempt</span>: <span class="num">0</span></li></ul></details></li></ul></div></div>
<details open><summary>state.md</summary><div class="raw">line one
  indented &amp; kept</div></details><ul><li>one</li><li>two <code>code</code></li></ul><pre>a   b
c</pre>"#;
    let text = r"┃ upstream_failed the model upstream answered 529.
┃   ▸ object, 2 keys

▾ state.md
  │ line one
  │   indented & kept
• one
• two code
a   b
c";
    assert_eq!(shown(markup, 50), text);
}

#[test]
fn a_form_with_its_controls() {
    let markup = r#"<fieldset><legend>Control</legend><form method="post" action="/agents/pm/pause"><div class="bar"><label for="r">Reason:</label><input id="r" name="reason" size="12"></div><input type="hidden" name="back" value="/agents/pm"><div class="bar"><button hidden disabled></button><button formaction="/agents/pm/pause">Pause</button><button class="danger" formaction="/agents/pm/kill">Kill agent</button><button disabled>Resume</button></div><label><input type="checkbox" name="ack" checked> acknowledge</label><p class="note">Pause stops at the next step boundary.</p></form></fieldset>
<form method="post" action="/definitions/pm"><textarea name="toml" class="editor">name = "pm"
model = "x"
</textarea><div class="bar"><button>Save</button></div></form>"#;
    let text = r#"┌ Control
│ Reason:  [            ]
│ [ Pause ]  [ Kill agent ]  [ Resume ]
│ [x] acknowledge
│ Pause stops at the next step boundary.

│ name = "pm"
│ model = "x"
[ edit ]
[ Save ]"#;
    assert_eq!(shown(markup, 60), text);
}

#[test]
fn panes_and_cells() {
    let markup = r#"<div class="cols"><div class="grow"><dl class="kv"><dt>Status</dt><dd>IDLE</dd></dl></div><div><p>Second pane.</p></div></div>
<div class="cells"><div><h2><a href="/a">Context</a></h2><p>one</p></div><div><h2>Model</h2><p>two</p></div></div>
<div class="row"><figure class="chart" data-span="8"><figcaption>Wide</figcaption><p>left</p></figure><figure class="chart" data-span="4"><figcaption>Narrow</figcaption><p>right</p></figure></div>
<p class="narrow">only on a phone</p><p class="range">Charts: <b>last 14 d</b> | <a href="?days=all">all</a></p>"#;
    let text = r"Status       IDLE
Second pane.

Context
one

Model
two


Wide                                               Narrow
left                                               right

Charts: last 14 d | all";
    assert_eq!(shown(markup, 100), text);
}

fn buffer(markup: &str, cols: usize) -> super::Layout {
    let view = View { hints: true, ..View::default() };
    super::workspace::build(&parse(markup), &view, None, (cols, 24), false, None).layout
}

#[test]
fn the_next_card_starts_in_the_free_lane_without_waiting_for_a_long_neighbor() {
    let markup = r#"<div class="cells">
    <div><h2><a href="/a">One</a></h2><pre>1
2
3
4
5
6
7</pre></div>
    <div><h2><a href="/b">Two</a></h2><p>b</p></div>
    <div><h2><a href="/c">Three</a></h2><p>c</p></div>
    <div><h2><a href="/d">Four</a></h2><p>d</p></div>
    <div><h2><a href="/e">Five</a></h2><p>e</p></div></div>
    <div class="log"><div class="ln">Head</div><div class="ln">Recent log</div></div>"#;
    let layout = buffer(markup, 100);
    let lines: Vec<_> = layout.lines.iter().map(|l| plain(l)).collect();
    assert!(lines[3].starts_with('3') && lines[3].contains("Three"), "{lines:?}");
    assert!(lines[6].starts_with('6') && lines[6].contains("Four"));
    assert!(lines.len() <= 11, "{lines:?}");
    // Trying alternate widths never leaves extra or unreachable hints.
    for cols in [26, 75, 100, 130, 185, 230] {
        let layout = buffer(markup, cols);
        assert_eq!(layout.focus.len(), 5);
        assert!(layout.lines.iter().all(|l| crate::style::width(l) <= cols));
        for (i, &row) in layout.rows.iter().enumerate() {
            assert!(layout.lines[row].iter().any(|s| s.focus == Some(i)));
        }
    }
}

#[test]
fn adjacent_web_rows_are_one_chart_deck_but_never_cross_a_heading() {
    let markup = r#"<div class="row"><figure data-span="12"><figcaption>Alpha</figcaption></figure></div>
    <div class="row"><figure data-span="12"><figcaption>Beta</figcaption></figure></div>
    <h2>Boundary</h2><div class="row"><figure><figcaption>Gamma</figcaption></figure></div>"#;
    let layout = buffer(markup, 105);
    let first = plain(&layout.lines[0]);
    assert!(first.contains("Alpha") && first.contains("Beta") && !first.contains("Gamma"));
    assert!(plain(layout.lines.last().unwrap()).contains("Gamma"));
    assert!(!shown(markup, 105).lines().any(|l| l.contains("Alpha") && l.contains("Beta")));
}

#[test]
fn terminal_balances_six_stats_and_measures_actual_fact_labels() {
    let tiles = r#"<div class="tile"><div><span>Stat</span><b>1</b></div></div>"#.repeat(6);
    let markup = format!(
        r#"<div class="tiles">{tiles}</div><dl class="kv" data-label="44"><dt>Tag</dt><dd>here</dd></dl>"#
    );
    let layout = buffer(&markup, 126);
    let lines: Vec<_> = layout.lines.iter().map(|l| plain(l)).collect();
    let counts: Vec<_> =
        lines.iter().map(|l| l.matches("Stat").count()).filter(|n| *n > 0).collect();
    assert_eq!(counts, [3, 3], "{lines:?}");
    assert!(lines.iter().any(|s| s.contains("Tag here")));
}

const FORM: &str = r#"<details id="more"><summary>show more</summary><p>Hidden text.</p></details>
<form method="post" action="/x"><input name="reason" size="6"> <input type="checkbox" name="ack"> <button>Go</button></form>
<p><a href="/alerts">Alerts</a></p><textarea name="toml">a
b</textarea>"#;

#[test]
fn the_links_and_controls_are_focus_targets_in_page_order() {
    let got = layout(&parse(FORM), 60, &View::default());
    let targets: Vec<(Kind, &str)> = got.focus.iter().map(|f| (f.kind, f.hint.as_str())).collect();
    let want = [
        (Kind::Details, "open"),
        (Kind::Text, "reason"),
        (Kind::Check, "ack"),
        (Kind::Button, "submit"),
        (Kind::Link, "/alerts"),
        (Kind::Area, "toml"),
    ];
    assert_eq!(targets, want);
    assert_eq!(got.focus[0].key, "#more");
    assert_eq!(got.rows, [0, 1, 1, 1, 2, 5]);
}

#[test]
fn what_the_reader_changed_is_shown_over_the_markup() {
    let closed = shown(FORM, 60);
    assert!(
        closed.starts_with("▸ show more\n[      ] [ ] [ Go ]\nAlerts\n│ a\n│ b\n[ edit ]"),
        "{closed}"
    );
    let page = layout(&parse(FORM), 60, &View::default());
    let key = |kind| page.focus.iter().find(|f| f.kind == kind).map(|f| f.key.clone()).unwrap();
    let mut view = View::default();
    view.toggled.insert(key(Kind::Details));
    view.values.insert(key(Kind::Text), "why".into());
    view.checks.insert(key(Kind::Check), true);
    view.values.insert(key(Kind::Area), "new text".into());
    let open = shown_as(FORM, 60, &view);
    assert!(open.starts_with("▾ show more\n  Hidden text.\n[why   ] [x] [ Go ]"), "{open}");
    assert!(open.contains("│ new text\n[ edit ]"), "{open}");
    let all = shown_as(FORM, 60, &View { open_all: true, ..View::default() });
    assert!(all.contains("Hidden text."), "{all}");
}

#[test]
fn a_long_editor_shows_its_first_lines_and_how_many_follow() {
    let body = (1..=30).map(|n| format!("line {n}")).collect::<Vec<_>>().join("\n");
    let text = shown(&format!("<textarea name=\"toml\">{body}</textarea>"), 40);
    assert!(text.contains("│ line 12\n│ … 18 more lines\n[ edit ]"), "{text}");
    assert!(!text.contains("line 13"), "{text}");
}

#[test]
fn no_line_is_wider_than_the_page_however_narrow() {
    let markup = r#"<table class="g"><tr><th>Name</th><th>Value</th><th>Detail</th></tr><tr><td>integration-reviewer-of-the-west-region-pool</td><td>1,234,567</td><td class="prose">the operator reviews each lane before merge</td></tr></table>
<p>averyveryverylongwordthatcannotbebrokenatanyspace and more words after it</p>
<div class="plot hbars"><span class="id">a-long-label-of-a-bar</span><svg><rect class="blu" width="50%" height="100%"></rect></svg><span class="num">168,543 of 300,000 (56%)</span></div>"#;
    for width in [20, 24, 31, 47, 80] {
        let text = shown(markup, width);
        let wide = text.lines().find(|l| l.chars().count() > width);
        assert_eq!(wide, None, "at {width}:\n{text}");
    }
}

#[test]
fn a_key_hint_stands_before_its_target_and_stays_on_its_line() {
    let hints = View { hints: true, ..View::default() };
    let text = shown_as(FORM, 60, &hints);
    assert!(text.starts_with("[a]▸ show more\n"), "{text}");
    assert!(text.contains("[ edit ]") && text.contains("]["), "{text}");
    let markup = r#"<p>some words before <a href="/a">a link</a> and <a href="/b">another</a> <button>Go</button></p>
<table class="g"><tr><td><a href="/agents/integration-reviewer">integration-reviewer</a></td><td><input type="checkbox" name="pick"></td></tr></table>"#;
    for width in [20, 22, 25, 31, 47] {
        let text = shown_as(markup, width, &hints);
        let wide = text.lines().find(|l| l.chars().count() > width);
        assert_eq!(wide, None, "at {width}:\n{text}");
        // No label ends a line with its target on the next.
        let alone =
            text.lines().find(|l| l.trim_end().ends_with("[a]") || l.trim_end().ends_with("[c]"));
        assert_eq!(alone, None, "at {width}:\n{text}");
    }
}

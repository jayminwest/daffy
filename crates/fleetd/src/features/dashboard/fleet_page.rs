//! `GET /`: the Fleet page (`fleetd/dashboard.md`, "Fleet page"), in the
//! look of artboard `Main`: the summary as stat tiles (the kill switch and
//! the fleet budget behind theirs), the agents table in the status order,
//! then the open alerts folded by agent and code (`alerts::fold`), with the
//! forms of its actions (`forms`). The cell
//! functions here are also the agent page's summary. Below 700 px
//! (artboard `PhoneFleet`) the open alerts, the agents table and the bulk
//! buttons give way to `phone`.

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use daffy_core::Timestamp;
use daffy_core::control::ErrorBody;
use daffy_core::fleet::FleetDb;
use daffy_core::fleet::dashboard::charts::Range;
use daffy_core::fleet::supervision::acks::Open;
use daffy_core::fleet::supervision::{Status, Waiting, status::Usage};
use daffy_core::proxy::provider_down::Outage;
use daffy_core::step::CEILING;
use daffy_core::timefmt;
use daffy_core::units::Usd;

use super::charts::{self, FleetCharts, Ranged};
use super::ui::block::{Show, heading, section};
use super::ui::chart::{Ent, Series, Unit, num};
use super::ui::notice::{Line, Look, para};
use super::ui::table::{Row, RowState, Table};
use super::ui::tiles::{Action, Mark, Tile, Tone, tiles};
use super::ui::{Html, Kind, inline, limits};
use super::views::{self, AgentRow, FleetView};
use super::{Dash, agent_href, alerts, forms, phone};
use crate::Fleet;
use crate::features::auth::Operator;

/// `v5`, or `v5 (v6 saved)` when the latest saved version is newer.
pub(super) fn def_cell(running: Option<u64>, latest: Option<u64>) -> String {
    let run = running.map_or_else(|| "-".to_owned(), |v| format!("v{v}"));
    match latest {
        Some(l) if drift(running, latest) => format!("{run} (v{l} saved)"),
        _ => run,
    }
}

/// `$0.42 (42% of $1.00)`: the 24 h cost and its share of `daily_cost`.
pub(super) fn cost_cell(micros: u64, daily_cost: Option<Usd>) -> String {
    let cost = Usd(micros);
    match daily_cost {
        Some(cap) if cap.0 > 0 => {
            format!("${cost} ({}% of ${cap})", u128::from(micros) * 100 / u128::from(cap.0))
        }
        _ => format!("${cost}"),
    }
}

/// The cache hit rate in percent, or `-` with no calls.
pub(super) fn cache_cell(rate: Option<f64>) -> String {
    rate.map_or_else(|| "-".to_owned(), |r| format!("{:.0}%", r * 100.0))
}

/// `kind` and its age, or `-`.
pub(super) fn last_cells(last: Option<&(String, Timestamp)>, now: Timestamp) -> (String, String) {
    last.map_or_else(
        || ("-".to_owned(), "-".to_owned()),
        |(kind, ts)| (kind.clone(), timefmt::relative(*ts, now)),
    )
}

/// The codes of the open alerts, each once.
fn codes(open: &[Open]) -> Vec<&str> {
    let mut codes: Vec<&str> = Vec::new();
    for o in open {
        if !codes.contains(&o.alert.code.as_str()) {
            codes.push(&o.alert.code);
        }
    }
    codes
}

/// The open alerts: count and codes, `0` with none.
pub(super) fn alerts_cell(open: &[Open]) -> String {
    let codes = codes(open);
    if codes.is_empty() { "0".into() } else { format!("{} ({})", open.len(), codes.join(", ")) }
}

/// Whether a version newer than the running one is saved.
fn drift(running: Option<u64>, latest: Option<u64>) -> bool {
    latest.is_some_and(|l| running.is_none_or(|r| l > r))
}

/// The state of a row and the tone of its status cell
/// (`fleetd/dashboard.md`, "Fleet page"): red from `vm_<state>` to
/// `rejected`; amber for `held`, `paused` and `stopped`. A wait on a down
/// upstream needs no one: its row and cell are not colored.
pub(super) fn tone(status: &Status) -> (Option<RowState>, inline::Tone) {
    match status {
        Status::Stopped | Status::Held | Status::Paused => {
            (Some(RowState::Warn), inline::Tone::Amber)
        }
        Status::Working => (None, inline::Tone::Blue),
        Status::Idle | Status::Waiting(_) => (None, inline::Tone::Gray),
        Status::Vm(_) | Status::Failed | Status::CrashLoop | Status::Silent | Status::Rejected => {
            (Some(RowState::Bad), inline::Tone::RedBold)
        }
    }
}

/// The wait's upstream and age: `anthropic since 12m`.
pub(super) fn wait_cell(w: &Waiting, now: Timestamp) -> String {
    format!("{} since {}", w.upstream, timefmt::span(now.saturating_since(w.since)))
}

/// The calls the agent made in the wait: `1 try`, `3 tries`.
pub(super) fn tries(w: &Waiting) -> String {
    if w.tries == 1 { "1 try".to_owned() } else { format!("{} tries", w.tries) }
}

/// The longest wait before the next try (`core/step.md`, "Calls to
/// fleetd"): the backoff's ceiling, since a `retry-after` may set it.
pub(super) fn next_try() -> String {
    format!("within {}", timefmt::span(CEILING))
}

/// The status cell's text, as artboard `Main` writes it: `idle`, the
/// quiet state, in lower case; every other status in capitals, and a wait
/// with its upstream and age (`WAITING on anthropic since 12m`).
fn status_text(status: &Status, now: Timestamp) -> String {
    match status {
        Status::Idle => status.to_string(),
        Status::Waiting(w) => format!("WAITING on {}", wait_cell(w, now)),
        _ => status.to_string().to_uppercase(),
    }
}

/// Whether the status needs the operator: any but `working`, `waiting`
/// and `idle`.
pub(super) fn needs_operator(status: &Status) -> bool {
    !matches!(status, Status::Working | Status::Waiting(_) | Status::Idle)
}

/// The age of the last event in its largest unit: `<1m`, `14m`, `2h`.
fn age(ts: Timestamp, now: Timestamp) -> String {
    let span = timefmt::span(now.saturating_since(ts));
    span.split(' ').next().unwrap_or_default().to_owned()
}

/// `0` as an empty cell.
fn blank_zero(n: u64) -> String {
    if n == 0 { String::new() } else { n.to_string() }
}

/// An agent's row (`agent-<name>`) of the agents table.
fn row(r: &AgentRow, now: Timestamp, steps: &Html) -> Row {
    let v = &r.view;
    let (state, status) = tone(&v.status);
    let (kind, age) = r.last.as_ref().map_or_else(
        || ("-".to_owned(), "-".to_owned()),
        |(kind, ts)| (kind.clone(), age(*ts, now)),
    );
    let codes = codes(&r.alerts);
    let alerts = blank_zero(r.alerts.len() as u64);
    let alerts = if codes.is_empty() {
        inline::tone(&alerts, inline::Tone::RedBold)
    } else {
        inline::tone_titled(&alerts, inline::Tone::RedBold, &codes.join(", "))
    };
    let def = def_cell(v.running, v.latest);
    let def = if drift(v.running, v.latest) {
        inline::tone(&def, inline::Tone::Amber)
    } else {
        Html::text(&def)
    };
    let lag = inline::tone(
        &v.lag.to_string(),
        if v.lag > 0 { inline::Tone::RedBold } else { inline::Tone::Gray },
    );
    let mut row = Row::new().id(format!("agent-{}", r.name())).state(state);
    // The bulk form's checkbox, in the table's select column: none for a
    // read-only operator (`fleetd/auth.md`, "Writes").
    if limits::writes() {
        row = row.cell(forms::bulk_box(r.name()));
    }
    row.cell(inline::link(&agent_href(r.name()), r.name()))
        .cell(inline::tone(&status_text(&v.status, now), status))
        .cell(v.vm.as_deref().unwrap_or("-"))
        .cell(def)
        .cell(v.agent_seq.to_string())
        .cell(lag)
        .cell(kind)
        .cell(age)
        .cell(blank_zero(r.inbox))
        .cell(steps.clone())
        .cell(cost_cell(v.usage.cost_micros, r.daily_cost))
        .cell(cache_cell(v.usage.cache_hit_rate()))
        .cell(alerts)
}

/// The agents table (`agents`), in the status order; each row's
/// checkbox names the bulk form under it, when the operator may write.
fn agents_table(f: &FleetView, now: Timestamp, c: &FleetCharts) -> Html {
    let mut table = Table::new(Some("agents"));
    if limits::writes() {
        table = table.select_col("bulk");
    }
    table
        .col("Agent", Kind::Ident)
        .col("Status", Kind::Status)
        .wide_col("VM", Kind::Ident)
        .col("Def", Kind::Ident)
        .wide_col("Seq", Kind::Num)
        .col("Lag", Kind::Num)
        .wide_col("Last event", Kind::Ident)
        .wide_col("Age", Kind::Time)
        .col("Inbox", Kind::Num)
        .wide_col("Steps / day", Kind::Status)
        .col("Cost 24h", Kind::Num)
        .wide_col("Cache", Kind::Num)
        .col("Alerts", Kind::Num)
        .empty("No agents. Add one with daffy def add on the fleet VM.")
        .rows(f.agents.iter().map(|r| row(r, now, &c.spark(r.name()))))
        .render()
}

/// The page's path: each form's way back.
const BACK: &str = "/";

/// `3,904`.
fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// A token count in 3 digits: `950`, `12.4k`, `18.2M`.
fn tokens(n: u64) -> String {
    #[expect(clippy::cast_precision_loss, reason = "a rounded token count")]
    let f = n as f64;
    match n {
        0..1_000 => n.to_string(),
        1_000..1_000_000 => format!("{:.1}k", f / 1e3),
        _ => format!("{:.1}M", f / 1e6),
    }
}

/// The Agents tile: the count, and a segmented bar of the statuses in the
/// table's order (any but `working` and `idle` needs the operator).
fn agents_tile(agents: &[AgentRow]) -> Tile<'static> {
    let mut by: Vec<(String, Ent, u64)> = Vec::new();
    for r in agents {
        let s = r.view.status.to_string();
        match by.iter_mut().find(|(k, ..)| *k == s) {
            Some((.., n)) => *n += 1,
            None => by.push((s, ent(&r.view.status), 1)),
        }
    }
    let fallback = match by.first() {
        None => "no agents".to_owned(),
        Some((s, ..)) => format!("all {s}"),
    };
    let parts = by.iter().map(|(s, e, n)| Series::counts(s, *e, &[*n])).collect();
    let bar = Mark::Bar { parts, unit: Unit::Count, fallback };
    Tile::new("tile-agents", "Agents", agents.len().to_string(), bar)
}

/// A status's part of the Agents bar: the color of its row.
fn ent(status: &Status) -> Ent {
    match tone(status) {
        (Some(RowState::Bad), _) => Ent::Failed,
        (Some(RowState::Warn), _) => Ent::Paused,
        _ if *status == Status::Working => Ent::Measure,
        _ => Ent::Neutral,
    }
}

/// The Replication lag tile: the worst agent's lag, and who it is.
fn lag_tile(agents: &[AgentRow]) -> Tile<'static> {
    let worst = agents.iter().max_by_key(|r| r.view.lag);
    let (lag, line) = match worst {
        None => (0, "no agents".to_owned()),
        Some(r) if r.view.lag == 0 => (0, "every agent at lag 0".to_owned()),
        Some(r) => (r.view.lag, format!("{} behind", r.name())),
    };
    let tone = if lag > 0 { Tone::Bad } else { Tone::Plain };
    Tile::new("tile-lag", "Replication lag", lag.to_string(), Mark::Line(line)).tone(tone)
}

/// The agents' 24 h usage, summed over their rows.
fn usage(agents: &[AgentRow]) -> Usage {
    let mut usage = Usage::default();
    for u in agents.iter().map(|r| &r.view.usage) {
        usage.calls += u.calls;
        usage.cost_micros += u.cost_micros;
        usage.input_tokens += u.input_tokens;
        usage.output_tokens += u.output_tokens;
        usage.cache_read += u.cache_read;
        usage.cache_write += u.cache_write;
    }
    usage
}

/// The Cost tile: the 24 h cost, a meter against the fleet budget with the
/// budget under it (`of $100.00 budget`).
fn cost_tile(cost: Usd, budget: Option<Usd>) -> Tile<'static> {
    let mark = match budget {
        Some(b) if b.0 > 0 => Mark::Meter {
            v: usd(cost),
            limit: usd(b),
            unit: Unit::Usd,
            line: format!("of ${b} budget"),
        },
        Some(b) => Mark::Line(format!("fleet budget ${b}")),
        None => Mark::Line("fleet budget off".to_owned()),
    };
    Tile::new("tile-cost", "Cost, last 24 h", format!("${cost}"), mark)
}

/// USD as a chart value.
fn usd(u: Usd) -> f64 {
    num(u.0) / 1e6
}

/// The Upstream down tile, the page's first while an outage is open: its
/// upstream and age, the agents that wait on it and its last error, in
/// amber (`fleetd/dashboard.md`, "Fleet page"). More than one open outage
/// is `+N more`.
fn outage_tile(outages: &[Outage], now: Timestamp) -> Option<Tile<'static>> {
    let (first, rest) = outages.split_first()?;
    let line = format!("{} waiting; last error: {}", first.agents.len(), first.failure());
    let line = if rest.is_empty() { line } else { format!("{line}; +{} more", rest.len()) };
    let since = timefmt::span(now.saturating_since(first.since));
    let value = format!("{} since {since}", first.upstream);
    let tile = Tile::new("tile-upstream-down", "Upstream down", value, Mark::Line(line));
    Some(tile.tone(Tone::Warn))
}

/// The summary (`fleetd/dashboard.md`, "Fleet page"): a row of stat
/// tiles, the upstream's while one is down, the fleet budget's and the
/// kill switch's forms behind theirs.
fn summary(f: &FleetView, now: Timestamp) -> Html {
    let usage = usage(&f.agents);
    let budget = forms::budget(f.budget, BACK);
    let kill = forms::kill_switch(f.kill_switch, BACK);
    let calls = Mark::Line(format!(
        "{} in, {} out",
        tokens(usage.input_tokens + usage.cache_read + usage.cache_write),
        tokens(usage.output_tokens),
    ));
    let rate = usage.cache_hit_rate();
    let cache = rate.map_or_else(|| Mark::Line("no calls".to_owned()), Mark::Share);
    let (state, tone, line, verb) = if f.kill_switch {
        ("ON", Tone::Bad, "every agent paused, model calls refused", "turn off")
    } else {
        ("OFF", Tone::Good, "model calls allowed", "turn on")
    };
    let budget_tile = cost_tile(Usd(usage.cost_micros), f.budget).action(Action {
        id: "fleet-budget",
        summary: "set budget",
        form: &budget,
        open: false,
    });
    let kill_tile = Tile::new("kill-switch", "Kill switch", state, Mark::Line(line.to_owned()))
        .tone(tone)
        .action(Action { id: "kill-form", summary: verb, form: &kill, open: f.kill_switch });
    summary_tiles(
        outage_tile(&f.outages, now),
        [
            agents_tile(&f.agents),
            budget_tile,
            Tile::new("tile-calls", "Model calls, last 24 h", thousands(usage.calls), calls),
            Tile::new("tile-cache", "Cache hit, last 24 h", cache_cell(rate), cache),
            lag_tile(&f.agents),
            kill_tile,
        ],
    )
}

/// The summary's row of tiles, the outage's first: the tiles of `rest`,
/// whose forms borrow the caller's.
fn summary_tiles<'a>(outage: Option<Tile<'a>>, rest: [Tile<'a>; 6]) -> Html {
    let mut list: Vec<Tile<'a>> = Vec::new();
    list.extend(outage);
    list.extend(rest);
    tiles("Fleet summary", &list)
}

/// The page's `<main>`, with `top` (HTML: a refused action's error box)
/// first and the chart rows `c` above the lists: the agents first, so the
/// fleet's health is in view, then the open alerts, folded.
pub(super) fn render(f: &FleetView, now: Timestamp, top: &str, c: &FleetCharts) -> String {
    let mut main = top.to_owned();
    main.push_str(summary(f, now).as_str());
    main.push_str(&c.rows);
    main.push_str(&phone::fleet(f, now));
    let title = |id, s: String| heading(Some(id), Show::All, &Line::new().text(&s));
    let sorted = Line::new().text("Sorted by: need attention, then name. Updates live.");
    let folded = Line::new()
        .text("Newest first; the repeats of a code from one agent are one row. ")
        .link("/alerts", "All alerts\u{2026}");
    let all: Html = [
        title("agents-title", format!("Agents ({})", f.agents.len())),
        para(None, Look::Gray, &sorted),
        agents_table(f, now, c),
        forms::bulk(BACK),
        title("open-alerts-title", format!("Open alerts ({})", f.alerts.len())),
        para(None, Look::Gray, &folded),
        alerts::open_table(&f.alerts, now, BACK),
        Html::text("\n"),
    ]
    .into_iter()
    .collect();
    main.push_str(section(Some(phone::ALL), Show::Wide, &all).as_str());
    main
}

/// The page's `<main>` from `db` (a reader) with its charts over
/// `range`, and `top` under its title: `GET /`, and the page of a refused
/// fleet action.
pub(super) fn main(
    fleet: &Fleet,
    db: &FleetDb,
    range: Range,
    top: &str,
) -> Result<String, ErrorBody> {
    let f = views::fleet_view(fleet, db)?;
    let c = charts::fleet(fleet, db, &f, &Ranged::new(fleet, db, range)?)?;
    Ok(render(&f, fleet.clock().now(), top, &c))
}

/// `GET /`.
pub(super) async fn fleet_page(
    State(d): State<Dash>,
    Operator(user): Operator,
    headers: HeaderMap,
    Query(q): Query<Vec<(String, String)>>,
) -> Response {
    let fleet = d.fleet.clone();
    let range = charts::range_of(&q);
    let read = crate::features::dashboard::blocking(move || {
        let db = fleet.reader().map_err(|e| crate::fleet::error_body(&e))?;
        main(&fleet, &db, range, "")
    });
    match read.await {
        Ok(main) => d.page(&user, &headers, BACK, StatusCode::OK, "Fleet", &main).await,
        Err(e) => d.failed(&user, &headers, BACK, &e).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cells_show_drift_the_budget_share_and_no_calls() {
        assert_eq!(def_cell(Some(5), Some(5)), "v5");
        assert_eq!(def_cell(Some(5), Some(6)), "v5 (v6 saved)");
        assert_eq!(def_cell(None, Some(1)), "- (v1 saved)");
        assert_eq!(def_cell(None, None), "-");
        assert_eq!(cost_cell(420_000, Some(Usd(1_000_000))), "$0.42 (42% of $1.00)");
        assert_eq!(cost_cell(420_000, None), "$0.42");
        assert_eq!(cost_cell(420_000, Some(Usd(0))), "$0.42");
        assert_eq!(cache_cell(None), "-");
        assert_eq!(cache_cell(Some(0.734)), "73%");
        let now = Timestamp(3_600_000);
        assert_eq!(last_cells(None, now), ("-".into(), "-".into()));
        let last = ("step_completed".to_owned(), Timestamp(0));
        assert_eq!(last_cells(Some(&last), now), ("step_completed".into(), "1h ago".into()));
    }

    #[test]
    fn rows_are_toned_by_status_and_ages_are_one_unit() {
        let (bad, warn) = (Some(RowState::Bad), Some(RowState::Warn));
        assert_eq!(tone(&Status::CrashLoop), (bad, inline::Tone::RedBold));
        assert_eq!(tone(&Status::Vm("stopped".into())), (bad, inline::Tone::RedBold));
        assert_eq!(tone(&Status::Stopped), (warn, inline::Tone::Amber));
        assert_eq!(tone(&Status::Working), (None, inline::Tone::Blue));
        assert_eq!(tone(&Status::Idle), (None, inline::Tone::Gray));
        assert_eq!(status_text(&Status::Idle, Timestamp(0)), "idle");
        assert_eq!(status_text(&Status::CrashLoop, Timestamp(0)), "CRASH_LOOP");
        assert!(needs_operator(&Status::Paused) && !needs_operator(&Status::Idle));
        assert!(drift(Some(5), Some(6)) && drift(None, Some(1)) && !drift(Some(5), Some(5)));
        let now = Timestamp(3 * 3_600_000 + 600_000);
        assert_eq!(age(Timestamp(0), now), "3h");
        assert_eq!(age(Timestamp(3 * 3_600_000), now), "10m");
        assert_eq!(age(now, now), "<1m");
        assert_eq!(age(Timestamp(now.0 + 1), now), "<1m", "a clock ahead is not an age");
    }

    #[test]
    fn a_waiting_status_is_not_colored_and_needs_no_operator() {
        let wait = Waiting { upstream: "anthropic".into(), since: Timestamp(0), tries: 2 };
        let waiting = Status::Waiting(wait.clone());
        assert_eq!(tone(&waiting), (None, inline::Tone::Gray), "a wait is not colored");
        assert_eq!(status_text(&waiting, Timestamp(600_000)), "WAITING on anthropic since 10m");
        assert_eq!(wait_cell(&wait, Timestamp(600_000)), "anthropic since 10m");
        assert_eq!((tries(&wait), next_try()), ("2 tries".into(), "within 1m".into()));
        let one = Waiting { tries: 1, ..wait };
        assert_eq!(tries(&one), "1 try");
        assert!(!needs_operator(&waiting), "a wait needs no one");
    }

    #[test]
    fn the_tiles_open_the_kill_switch_while_it_is_on_and_meter_the_budget() {
        use daffy_core::Seq;

        use crate::features::supervision::View;
        let view = View {
            agent: "pm".into(),
            status: Status::Idle,
            held: None,
            stopped: None,
            rejected: None,
            vm: None,
            unit: None,
            last_contact: Timestamp(0),
            replicated_seq: Seq(4),
            agent_seq: Seq(7),
            lag: 3,
            running: None,
            latest: None,
            started: None,
            usage: Usage { cost_micros: 1_800_000, ..Usage::default() },
            upstream: None,
            alerts: Vec::new(),
        };
        let pm = AgentRow { view, last: None, inbox: 0, daily_cost: None, alerts: Vec::new() };
        let f = FleetView {
            kill_switch: true,
            budget: Some(Usd(2_000_000)),
            alerts: Vec::new(),
            outages: Vec::new(),
            agents: vec![pm],
        };
        let s = summary(&f, Timestamp(0)).into_string();
        for part in [
            "<b>1</b><span class=\"gray\">all idle</span>",
            "<b>$1.80</b><svg class=\"plot meter\">",
            "<rect class=\"mw\" width=\"90.00%\"",
            "</svg><span class=\"gray\">of $2.00 budget</span></div>",
            "<b>0</b><span class=\"gray\">0 in, 0 out</span>",
            "<b>-</b><span class=\"gray\">no calls</span>",
            "<b class=\"redb\">3</b><span class=\"gray\">pm behind</span>",
            "<b class=\"redb\">ON</b><span class=\"gray\">every agent paused, model calls refused</span>",
            "<details id=\"kill-form\" open><summary>turn off</summary>",
            "<details id=\"fleet-budget\"><summary>set budget</summary>",
        ] {
            assert!(s.contains(part), "{part}\n{s}");
        }
        let none =
            summary(&FleetView { kill_switch: false, budget: Some(Usd(0)), ..f }, Timestamp(0));
        assert!(none.as_str().contains("<span class=\"gray\">fleet budget $0.00</span>"), "{none}");
    }

    #[test]
    fn an_open_outage_is_the_first_tile_and_names_its_agents_and_error() {
        let outage = Outage {
            upstream: "anthropic".into(),
            since: Timestamp(0),
            alert: None,
            agents: vec!["pm".into(), "ops".into()],
            last_status: Some(503),
            last_error: Some("overloaded_error".into()),
        };
        let more = Outage { upstream: "openrouter".into(), ..outage.clone() };
        let now = Timestamp(600_000);
        let tile = outage_tile(&[outage.clone(), more], now).unwrap();
        let html = tiles("s", &[tile]).into_string();
        let part = "<div id=\"tile-upstream-down\"><span>Upstream down</span>\
                    <b class=\"amb\">anthropic since 10m</b>\
                    <span class=\"gray\">2 waiting; last error: 503 overloaded_error; \
                    +1 more</span>";
        assert!(html.contains(part), "{part}\n{html}");
        assert_eq!(outage.failure(), "503 overloaded_error");
        let unknown = Outage { last_status: None, last_error: None, ..outage };
        assert_eq!(unknown.failure(), "unknown");
        assert!(outage_tile(&[], now).is_none(), "no tile without an outage");
    }

    #[test]
    fn numbers_are_compact_and_zeros_blank() {
        assert_eq!((blank_zero(0), blank_zero(3)), (String::new(), "3".into()));
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(904), "904");
        assert_eq!(thousands(3_904), "3,904");
        assert_eq!(thousands(1_234_567), "1,234,567");
        assert_eq!(tokens(950), "950");
        assert_eq!(tokens(12_449), "12.4k");
        assert_eq!(tokens(18_200_000), "18.2M");
    }
}

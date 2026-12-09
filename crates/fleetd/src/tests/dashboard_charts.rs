//! The chart rows of the fleet's pages through the real port 8000
//! (`fleetd/dashboard.md`, "Charts"): the range line, each chart of `/`,
//! `/alerts`, `/inbox` and `/events`, and the agents table's
//! `Steps / day` from the read the heatmap draws (invariant 14).

use std::time::Duration;

use daffy_core::Clock as _;
use daffy_core::fleet::Actor;
use daffy_core::fleet::dashboard::charts::{DAY_MS, Day};
use daffy_core::fleet::supervision::{acks, alerts};
use daffy_core::log::payloads::{DefinitionLoaded, EffectPolicy, StepKind, StepStarted};
use daffy_core::log::{EventKind, NewEvent, StepLink};
use serde_json::json;

use super::add_agent;
use super::dashboard_reads::{World, item, loaded};

/// A definition the Overview's cells read.
fn def() -> NewEvent {
    let text =
        "version = 1\nname = \"pm\"\nidentity = \"i\"\nmodel = \"m\"\nprovider.upstream = \"x\"\n";
    NewEvent::new(EventKind::DefinitionLoaded(DefinitionLoaded {
        version: "v1".into(),
        text: text.into(),
    }))
}

/// A model step's start with a request of `bytes`.
fn model_step(bytes: u64) -> NewEvent {
    NewEvent::new(EventKind::StepStarted(StepStarted {
        kind: StepKind::Model,
        input: json!({"model": "m", "request_hash": "h", "bytes": bytes}),
        policy: EffectPolicy::Rerun,
        attempt: 1,
    }))
    .step(StepLink::This)
}

/// `12-04`: a day's label on the charts, `days` before now.
fn label(w: &World, days: i64) -> String {
    let day = Day::of(w.clock.now()).0 - days;
    Day(day).to_string()[5..].to_owned()
}

/// A model step of `agent` `days` before now.
fn step(w: &World, agent: &str, step: i64, days: i64) {
    let at = w.clock.now().as_millis() - days * DAY_MS;
    w.fleetd
        .fleet()
        .write(|db| {
            db.db().execute(
                "INSERT INTO model_calls (agent, step_id, started_at, model, request_hash, bytes,
                 status, input_tokens, output_tokens, cache_read, cache_write, cost_micros)
                 VALUES (?1, ?2, ?3, 'm', 'h', 1, 200, 10, 5, 30, 0, 250000)",
                rusqlite::params![agent, step, at],
            )?;
            Ok(())
        })
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_fleet_page_has_its_range_line_charts_and_a_steps_per_day_column() {
    let w = World::with(50, |_| {}).await;
    for agent in ["pm", "ops", "zed"] {
        add_agent(&w.fleetd, agent).await;
    }
    w.clock.advance(Duration::from_secs(91));
    w.replica("pm", vec![loaded(1)]);
    w.replica("ops", vec![loaded(1)]);
    for (i, days) in [(1, 0), (2, 0), (3, 2)] {
        step(&w, "pm", i, days);
    }
    step(&w, "pm/c1", 1, 0);
    step(&w, "run-1/c1-1", 1, 0);
    let alert = w.fleetd.fleet().write(|db| alerts::raise(db, None, "disk_low", "full")).unwrap().0;
    w.clock.advance(Duration::from_secs(1));

    let (status, page) = w.get("/").await;
    assert_eq!(status, 200, "{page}");
    assert!(
        page.contains(
            "<p class=\"range\">Charts: <b>last 14 d</b> | <a href=\"/?days=all\">all</a></p>"
        ),
        "{page}"
    );
    for title in ["Model steps by agent and day", "Tokens per day", "Cost per day", "Timeline"] {
        assert!(page.contains(&format!("<figcaption>{title}")), "{title}\n{page}");
    }
    let (today, two_ago) = (label(&w, 0), label(&w, 2));
    // The heatmap's cell and the spark's column are one value: pm's two
    // steps and its child's today.
    assert!(page.contains(&format!("title=\"pm, {today}: 3\"")), "{page}");
    assert!(page.contains(&format!("title=\"pm, {two_ago}: 1\"")), "{page}");
    let pm = &page[page.find("<tr id=\"agent-pm\"").unwrap()..];
    let pm = &pm[..pm.find("</tr>").unwrap()];
    assert!(
        pm.contains("<svg class=\"spark wide\">")
            && pm.contains(&format!("<title>{today}: 3</title>")),
        "{pm}"
    );
    let ops = &page[page.find("<tr id=\"agent-ops\"").unwrap()..];
    assert!(
        ops[..ops.find("</tr>").unwrap()]
            .contains("<td class=\"st wide\"><span class=\"gray\">-</span></td>")
    );
    assert!(!page.contains("run-1"), "a procedure run is no agent's row: {page}");
    assert!(page.contains("<th class=\"st wide\">Steps / day</th>"));
    // zed never started: fleetd's status, not its replica, has it down.
    assert!(page.contains("agentd down since"), "{page}");
    assert!(page.contains(">fleetd</span>"), "fleetd's lane: {page}");
    // A fleet event has no page: its mark links to the Events page from it.
    let href =
        format!("<a href=\"/events?before={}#event-{alert}\"><circle class=\"red\"", alert + 1);
    assert!(page.contains(&href), "{href}\n{page}");

    let (_, all) = w.get("/?days=all").await;
    assert!(all.contains("<a href=\"/?days=14\">last 14 d</a> | <b>all</b>"), "{all}");
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn alerts_inbox_and_events_have_their_rows_above_their_lists() {
    let w = World::with(50, |_| {}).await;
    add_agent(&w.fleetd, "pm").await;
    w.replica("pm", vec![loaded(1), item("one"), item("two")]);
    let fleet = w.fleetd.fleet();
    let seq = fleet.write(|db| alerts::raise(db, Some("pm"), "budget", "over")).unwrap();
    fleet.write(|db| alerts::raise(db, None, "disk_low", "full")).unwrap();
    fleet.write(|db| alerts::raise(db, None, "disk_low", "again")).unwrap();
    w.clock.advance(Duration::from_mins(5));
    let acked = fleet.write(|db| Ok(acks::ack(db, &[seq], &Actor::Operator, ""))).unwrap();
    assert_eq!(acked.unwrap(), [seq]);

    let (_, page) = w.get("/alerts?days=7").await;
    assert!(page.contains("<b>last 7 d</b> | <a href=\"/alerts?days=14\">last 14 d</a>"), "{page}");
    assert!(page.contains("<figcaption>Alerts by kind"), "{page}");
    assert!(page.contains("disk_low: 2"), "{page}");
    assert!(page.contains("<figcaption>Time to ack") && page.contains("1m-10m: 1"), "{page}");
    assert!(page.find("<figure").unwrap() < page.find("id=\"alerts\"").unwrap());

    let (_, page) = w.get("/inbox").await;
    assert!(page.contains("<figcaption>Waiting now, by age"), "{page}");
    assert!(page.contains("<figcaption>Received per day"), "{page}");
    assert!(page.find("<figure").unwrap() < page.find("id=\"inbox\"").unwrap());

    let (_, page) = w.get("/events").await;
    assert!(page.contains("<figcaption>Events per day, by actor"), "{page}");
    assert!(page.contains("<figcaption>Events by kind"), "{page}");
    assert!(
        page.contains(
            "<p class=\"range\">Charts: <b>last 14 d</b> | <a href=\"/events?days=all\">"
        )
    );
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn each_overview_cell_has_its_small_chart_above_its_table() {
    let w = World::with(50, |_| {}).await;
    add_agent(&w.fleetd, "pm").await;
    w.replica("pm", vec![def(), model_step(9000), item("one"), model_step(12_000)]);
    step(&w, "pm", 2, 0);
    step(&w, "pm", 4, 0);

    let (status, page) = w.get("/agents/pm?days=7").await;
    assert_eq!(status, 200, "{page}");
    assert!(
        page.contains(
            "<p class=\"range\">Charts: <b>last 7 d</b> | <a href=\"/agents/pm?days=14\">"
        ),
        "{page}"
    );
    for (cell, caption) in [
        ("context", "Request bytes per step"),
        ("model", "Cost per call, last 50"),
        ("trigger", "Inbox items per day"),
        ("tools", "Tool steps, top 4"),
        ("harness", "Working, paused, alert"),
    ] {
        let at =
            page.find(&format!("<div id=\"cell-{cell}\">")).unwrap_or_else(|| panic!("{page}"));
        let cell = &page[at..];
        let figure = format!("<figure class=\"chart mini\"><figcaption>{caption}</figcaption>");
        let fig = cell.find(&figure).unwrap_or_else(|| panic!("{cell}"));
        assert!(fig < cell.find("<dl").unwrap(), "{cell}");
    }
    assert!(page.contains("step 4: 11.7 KB</title>"), "{page}");
    assert!(page.contains("<title>step 4: $0.2500</title>"), "{page}");
    assert!(page.contains(&format!("<title>{}: 1</title>", label(&w, 0))), "{page}");
    assert!(!page.contains("class=\"legend\""), "{page}");
    w.fleetd.stop().await;
}

/// A finished model call of `agent` on `model` now: 2 s, 40 output tokens.
fn timed(w: &World, agent: &str, step: i64, model: &str) {
    let at = w.clock.now().as_millis();
    w.fleetd
        .fleet()
        .write(|db| {
            db.db().execute(
                "INSERT INTO model_calls (agent, step_id, started_at, model, request_hash, bytes,
                 status, input_tokens, output_tokens, cache_read, cache_write, cost_micros,
                 duration_ms) VALUES (?1, ?2, ?3, ?4, 'h', 1, 200, 10, 40, 0, 0, 1000, 2000)",
                rusqlite::params![agent, step, at, model],
            )?;
            Ok(())
        })
        .unwrap();
}

/// The part of `page` from the range line to the first two-pane layout.
fn chart_part(page: &str) -> &str {
    let from = page.find("<p class=\"range\">").unwrap_or_else(|| panic!("{page}"));
    let to = page[from..].find("<div class=\"cols\"").map_or(page.len(), |i| from + i);
    &page[from..to]
}

#[tokio::test(flavor = "multi_thread")]
async fn each_primitive_page_has_its_chart_row_under_the_tabs_above_its_tables() {
    let w = World::with(50, |_| {}).await;
    add_agent(&w.fleetd, "pm").await;
    w.replica("pm", vec![def(), model_step(9000), item("one"), model_step(12_000)]);
    timed(&w, "pm", 2, "m");
    timed(&w, "pm", 3, "m");
    w.clock.advance(Duration::from_secs(60));

    for (page, captions) in [
        ("context", &["Request now, bytes", "Request bytes per model step"][..]),
        ("model", &["Last 50 calls: tokens", "Last 50 calls: cost", "Seconds against"][..]),
        (
            "trigger",
            &["Inbox items per day", "Wake decisions, all time", "Arrivals by weekday"][..],
        ),
        ("tools", &["Tool steps", "Gateway calls"][..]),
        ("harness", &["Timeline"][..]),
    ] {
        let (status, html) = w.get(&format!("/agents/pm/{page}?days=7")).await;
        assert_eq!(status, 200, "{page}: {html}");
        let part = chart_part(&html);
        assert!(
            part.starts_with(&format!(
                "<p class=\"range\">Charts: <b>last 7 d</b> | <a href=\"/agents/pm/{page}?days=14\">"
            )),
            "{page}: {part}"
        );
        for caption in captions {
            assert!(part.contains(&format!("<figcaption>{caption}")), "{page} {caption}: {part}");
        }
    }
    let (_, model) = w.get("/agents/pm/model").await;
    assert!(model.contains("<title>step 2: Output tokens 40, Seconds 2.0 s</title>"), "{model}");
    assert!(!model.contains("Steps by model"), "one model is not drawn: {model}");
    timed(&w, "pm", 5, "n");
    let (_, model) = w.get("/agents/pm/model").await;
    assert!(model.contains("<figcaption>Steps by model"), "{model}");
    let (_, harness) = w.get("/agents/pm/harness").await;
    let part = chart_part(&harness);
    assert!(part.contains(">definition</span>"), "the load's lane: {part}");
    assert!(
        part.contains("<a href=\"/agents/pm/events/1\"><rect class=\"blu\" x="),
        "the load's mark links to its event: {part}"
    );
    assert!(!harness.contains(">children</span>"), "an empty lane is left out: {harness}");
    let (_, children) = w.get("/agents/pm/children").await;
    assert!(!children.contains("<figure"), "no child, no chart: {children}");
    w.fleetd.stop().await;
}

//! The dashboard settings of the builders (`fleetd/dashboard-design.md`,
//! "Settings"): `dashboard.clamp_lines`, `dashboard.page_rows` and
//! `dashboard.json_collapse` change the pages and their live parts.

use std::time::{Duration, Instant};

use daffy_core::units::Size;

use super::OPERATOR;
use super::add_agent;
use super::dashboard_reads::{World, item};

/// A JSON body of about 200 bytes: closed past a `json_collapse` of 64 B.
const JSON: &str = r#"{"kind": "deploy", "service": "billing-api", "region": "eu-west-1", "status": "failed", "detail": "the health check timed out after 300 seconds"}"#;

/// pm with three items (the newest first on the page): a JSON body, a
/// body of three lines, and a one-line body.
async fn pm(settings: impl FnOnce(&mut crate::Settings)) -> World {
    let w = World::with(200, settings).await;
    add_agent(&w.fleetd, "pm").await;
    w.replica("pm", vec![item("lunch?"), item("one\ntwo\nthree"), item(JSON)]);
    w
}

/// The items table of pm's Trigger page.
async fn items(w: &World) -> String {
    let (status, page) = w.get("/agents/pm/trigger").await;
    assert_eq!(status, 200, "{page}");
    let at = page.find("<div id=\"items\">").expect("the items table");
    page[at..].to_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_defaults_show_every_item_whole() {
    let w = pm(|_| {}).await;
    let items = items(&w).await;
    assert!(items.contains("3 of 3 items."), "{items}");
    assert!(!items.contains("show all ("), "{items}");
    assert!(!items.contains("<details><summary>"), "{items}");
}

#[tokio::test(flavor = "multi_thread")]
async fn smaller_settings_clamp_close_and_page_the_items_and_the_live_parts() {
    let w = pm(|s| {
        s.clamp_lines = 6;
        s.page_rows = 2;
        s.json_collapse = Size(64);
    })
    .await;
    let items = items(&w).await;
    // A table cell clamps at a third of clamp_lines: two lines.
    assert!(items.contains("one\ntwo<details class=\"more\"><summary>show all (13 B)"), "{items}");
    // The JSON body is closed: its rendering is over 64 bytes.
    assert!(items.contains("<li><details><summary>"), "{items}");
    // Two rows a page: the oldest item is on the next one.
    assert!(items.contains("2 of 3 items."), "{items}");
    assert!(!items.contains("lunch?"), "{items}");

    // The live stream renders on a task of its own, with the same settings.
    let res = reqwest::Client::new()
        .get(format!("http://{}/agents/pm/trigger/stream", w.fleetd.agent_addr()))
        .header("X-Exedev-Userid", OPERATOR)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let mut res = res;
    let (mut seen, end) = (String::new(), Instant::now() + Duration::from_secs(10));
    while !(seen.contains("show all (13 B)") && seen.contains("2 of 3 items.")) {
        let left = end.saturating_duration_since(Instant::now());
        let Ok(Ok(Some(chunk))) = tokio::time::timeout(left, res.chunk()).await else {
            panic!("no clamped items in the stream: {seen}")
        };
        seen.push_str(&String::from_utf8_lossy(&chunk));
    }
}

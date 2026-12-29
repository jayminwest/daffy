//! A wait on a down upstream shows as `waiting`, naming the upstream and
//! since when, on the Fleet and agent pages (daffy-f41791;
//! `fleetd/dashboard.md`, "Fleet page" and "Overview"), and it returns to
//! `working` when the upstream answers. An agent on a healthy upstream is
//! unaffected.

use daffy_core::Clock as _;
use daffy_core::log::payloads::DefinitionLoaded;
use daffy_core::log::{EventKind, NewEvent};

use super::add_agent;
use super::dashboard_reads::{World, tool_step};

/// `agent`'s running definition, on `upstream`.
fn def(agent: &str, upstream: &str) -> NewEvent {
    let text = format!(
        "version = 1\nname = \"{agent}\"\nidentity = \"i\"\nmodel = \"m\"\n\
         provider.upstream = \"{upstream}\"\n"
    );
    NewEvent::new(EventKind::DefinitionLoaded(DefinitionLoaded { version: "v1".into(), text }))
}

/// A `model_calls` row of `agent` at step 1, started `ago_ms` ago, pinned to
/// `pinned`, answered by `served` with `status` (and a stream `error`
/// event's type).
fn call(
    w: &World,
    agent: &str,
    pinned: &str,
    served: Option<&str>,
    status: Option<u16>,
    error: Option<&str>,
    ago_ms: i64,
) {
    let now = w.clock.now().as_millis();
    w.fleetd
        .fleet()
        .write(|db| {
            db.db().execute(
                "INSERT INTO model_calls (agent, step_id, started_at, duration_ms, model,
                   request_hash, bytes, status, pinned, upstream, upstream_error)
                 VALUES (?1, 1, ?2, 1, 'm', 'h', 1, ?3, ?4, ?5, ?6)",
                rusqlite::params![agent, now - ago_ms, status, pinned, served, error],
            )?;
            Ok(())
        })
        .unwrap();
}

/// An open `provider_down` row for `upstream`, since `ago_ms` ago.
fn outage(w: &World, upstream: &str, ago_ms: i64) {
    let since = w.clock.now().as_millis() - ago_ms;
    w.fleetd
        .fleet()
        .write(|db| {
            db.db().execute(
                "INSERT INTO provider_down (upstream, since, last_status, last_error)
                 VALUES (?1, ?2, 503, 'overloaded_error')",
                rusqlite::params![upstream, since],
            )?;
            Ok(())
        })
        .unwrap();
}

/// `agent`'s `<tr>` in the agents table.
fn row<'a>(page: &'a str, agent: &str) -> &'a str {
    let tag = format!("<tr id=\"agent-{agent}\"");
    let start = page.find(tag.as_str()).unwrap_or_else(|| panic!("{page}"));
    let len = page[start..].find("</tr>").unwrap();
    &page[start..start + len]
}

/// pm waits on `anthropic` (five minutes into its outage); ops works on
/// `openrouter`, which is fine.
async fn world() -> World {
    let w = World::with(200, |_| {}).await;
    for (agent, upstream) in [("pm", "anthropic"), ("ops", "openrouter")] {
        add_agent(&w.fleetd, agent).await;
        w.replica(agent, vec![def(agent, upstream), tool_step()]);
    }
    let (failed, answered) = (Some("overloaded_error"), None);
    call(&w, "pm", "anthropic", Some("anthropic"), Some(503), failed, 300_000);
    call(&w, "ops", "openrouter", Some("openrouter"), Some(200), answered, 300_000);
    outage(&w, "anthropic", 300_000);
    w
}

/// Checks the Fleet page while `pm` waits on `anthropic` and `ops` works.
fn assert_fleet_waiting(page: &str) {
    let pm = row(page, "pm");
    assert!(pm.contains("<td class=\"st\"><span class=\"gray\">"), "{pm}");
    assert!(pm.contains("WAITING on anthropic since 5m</span>"), "{pm}");
    assert!(!pm.contains("class=\"bad\"") && !pm.contains("class=\"warn\""), "not stuck: {pm}");
    let ops = row(page, "ops");
    assert!(ops.contains("<span class=\"blu\">WORKING</span>"), "{ops}");
    assert!(
        page.find("<tr id=\"agent-pm\"") < page.find("<tr id=\"agent-ops\""),
        "waiting before working: {page}"
    );
    // The open outage is the first tile, with the agents that wait on it.
    let tile = "<div id=\"tile-upstream-down\"><span>Upstream down</span>\
                <b class=\"amb\">anthropic since 5m</b>\
                <span class=\"gray\">1 waiting; last error: 503 overloaded_error</span>";
    assert!(page.contains(tile), "{tile}\n{page}");
    // A phone lists it as working, not as one that needs the operator.
    assert!(page.contains("<h2>Need attention (0)</h2>"), "{page}");
    assert!(page.contains("<h2>Working (2)</h2>"), "{page}");
}

/// Checks `pm`'s Overview and Model pages while it waits on `anthropic`.
async fn assert_agent_waiting(w: &World) {
    let (status, page) = w.get("/agents/pm").await;
    assert_eq!(status, 200, "{page}");
    for part in [
        "<dt>Status</dt><dd class=\"st\"><b>WAITING on anthropic since 5m</b></dd>",
        "<dt>Waiting</dt><dd class=\"st\">1 try, next try within 1m</dd>",
    ] {
        assert!(page.contains(part), "{part}\n{page}");
    }
    let (status, page) = w.get("/agents/pm/model").await;
    assert_eq!(status, 200, "{page}");
    let outage = "<dt>Outage</dt><dd class=\"prose\">anthropic since 5m (1 try); \
                  next try within 1m</dd>";
    assert!(page.contains(outage), "{outage}\n{page}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wait_on_a_down_upstream_is_waiting_and_names_it() {
    let w = world().await;
    let (status, page) = w.get("/").await;
    assert_eq!(status, 200, "{page}");
    assert_fleet_waiting(&page);
    assert_agent_waiting(&w).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_answered_call_returns_the_agent_to_working_and_clears_the_tile() {
    let w = world().await;
    // The upstream answers pm's next call, which ends the outage.
    call(&w, "pm", "anthropic", Some("anthropic"), Some(200), None, 0);
    w.fleetd
        .fleet()
        .write(|db| {
            db.db().execute("DELETE FROM provider_down WHERE upstream = 'anthropic'", [])?;
            Ok(())
        })
        .unwrap();
    let (status, page) = w.get("/").await;
    assert_eq!(status, 200, "{page}");
    assert!(row(&page, "pm").contains("<span class=\"blu\">WORKING</span>"), "{page}");
    assert!(!page.contains("tile-upstream-down"), "no outage, no tile\n{page}");
    let (status, page) = w.get("/agents/pm").await;
    assert_eq!(status, 200, "{page}");
    assert!(!page.contains("<dt>Waiting</dt>") && !page.contains("WAITING"), "{page}");
    let (status, page) = w.get("/agents/pm/model").await;
    assert_eq!(status, 200, "{page}");
    assert!(!page.contains("<dt>Outage</dt>"), "{page}");
}

//! The procedures of the dash-shots fixture fleet (`dash_shots`):
//! `nightly`, two versions with a schedule, and its run 1, which ran a
//! step and an agent call of pm's on its first pass and succeeded, its
//! call's log replicated as `run-1/c2-1` and its model calls recorded,
//! and three console lines of its own; run 2 is queued. The test checks
//! the run page's lines and its calls' links from epoch 2.

use daffy_core::Clock;
use daffy_core::fleet::Actor;
use daffy_core::fleet::procedures::runner::{self, Reported};
use daffy_core::fleet::procedures::{self as procs, Start};
use daffy_core::log::payloads::DefinitionLoaded;
use daffy_core::log::{EventKind, NewEvent};
use daffy_core::procedure::journal::{CallKind, Outcome, RunId, call_hash};
use daffy_core::procedure::passes;
use daffy_core::procedure::wire::{CallDone, LogLine, Report, RunEnd};
use serde_json::{Value, json};

use super::dashboard_reads::{World, item};
use super::socket;

fn text(description: &str) -> String {
    format!(
        "export const meta = {{\n  name: \"nightly\",\n  description: \"{description}\",\n  \
         trigger: {{ schedule: [{{ cron: \"0 3 * * *\", tz: \"UTC\" }}] }},\n  \
         limits: {{ timeout: \"30m\" }},\n}};\n\n\
         export default async function (input, {{ step, agent }}) {{\n  \
         const prs = await step(\"fetch\", () => input.args);\n  \
         return agent({{ definition: \"pm\", prompt: \"Summarise the day's PRs.\" }});\n}}\n"
    )
}

async fn op(w: &World, request: Value) {
    let answer = socket::ask(w.fleetd.socket(), &[&request.to_string()]).await.remove(0);
    assert!(answer.get("code").is_none(), "{request}: {answer}");
}

fn report(kind: CallKind, name: &str, args: Value) -> Report {
    Report { kind, name: name.into(), args_hash: call_hash(kind, name, &args), args }
}

/// Adds the procedure and its runs; `log`: the agent call's events.
pub(super) async fn procedures(w: &World, log: Vec<NewEvent>) {
    op(w, json!({ "op": "proc_add", "name": "nightly", "text": text("PR summary") })).await;
    let v2 = text("the day's PRs, summarised for the team");
    op(w, json!({ "op": "proc_push", "name": "nightly", "text": v2, "comment": "wording" })).await;
    let fleet = w.fleetd.fleet();
    let start = |args: Value| Start {
        procedure: "nightly",
        trigger: "manual",
        actor: &Actor::Operator,
        input: json!({ "args": args }),
        depth: 0,
        seed: [7; 32],
    };
    let run = fleet
        .write(|db| Ok(procs::queue(db, &start(json!({ "day": "2026-01-01" })), 4)))
        .unwrap()
        .unwrap();
    let pass = fleet
        .write(|db| {
            let pass =
                db.transaction(|tx| Ok(passes::start(tx, run, 1, "f", 8).unwrap().unwrap().pass))?;
            procs::starting(db, run, pass).unwrap();
            Ok(pass)
        })
        .unwrap();
    fleet.write(|db| Ok(runner::take(db, run, pass, 30_000))).unwrap().unwrap();
    let calls = [
        (report(CallKind::Step, "fetch", json!(null)), json!([412, 415])),
        (
            report(
                CallKind::Agent,
                "agent",
                json!({ "definition": "pm", "prompt": "Summarise the day's PRs." }),
            ),
            json!("Two PRs merged: the dashboard's procedures and the schedule."),
        ),
    ];
    for (n, (asked, result)) in (1..).zip(calls) {
        let decided =
            fleet.write(|db| Ok(runner::report(db, run, pass, n, &asked))).unwrap().unwrap();
        assert!(matches!(decided, Reported::Decided(_)), "{decided:?}");
        let done = CallDone { outcome: Outcome::Ok, result: Some(result) };
        fleet.write(|db| Ok(runner::call_done(db, run, pass, n, &done, 1 << 20))).unwrap().unwrap();
    }
    w.replica(&format!("run-{}/c2-1", run.0), log);
    let now = w.clock.now().as_millis();
    fleet
        .write(|db| {
            db.db().execute(
                "INSERT INTO model_calls (agent, step_id, started_at, model, request_hash,
                 bytes, input_tokens, output_tokens, cache_read, cache_write, cost_micros)
                 VALUES (?1, 1, ?2, 'm', 'h', 1, 1800, 240, 0, 0, 41000)",
                rusqlite::params![format!("run-{}/c2-1", run.0), now],
            )?;
            Ok(())
        })
        .unwrap();
    let line = |after: u32, stream: &str, line: &str| LogLine {
        pass,
        after,
        stream: stream.into(),
        line: line.into(),
    };
    let lines = [
        line(0, "out", "fetching PRs for 2026-01-01"),
        line(1, "err", "warning: 1 PR has no description"),
        line(2, "out", "summary <done>"),
    ];
    fleet.write(|db| Ok(procs::logs::append(db, run, pass, &lines))).unwrap().unwrap();
    let end = RunEnd::Ok { ok: true, result: json!({ "summary": "Two PRs merged." }) };
    fleet.write(|db| Ok(runner::end(db, run, pass, &end, 1 << 20))).unwrap().unwrap();
    let queued = fleet.write(|db| Ok(procs::queue(db, &start(json!({})), 4))).unwrap().unwrap();
    assert_eq!((run, queued), (RunId(1), RunId(2)));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_runs_page_shows_its_lines_and_links_its_calls_by_the_runs_epoch() {
    let w = World::with(200, |_| {}).await;
    procedures(&w, vec![item("hello")]).await;
    let (status, page) = w.get("/runs/1").await;
    assert_eq!(status, 200, "{page}");
    assert!(page.contains("<div class=\"log\" id=\"run-logs\">"), "{page}");
    assert!(page.contains("fetching PRs for 2026-01-01"), "{page}");
    assert!(page.contains("class=\"ln red\""), "the err line: {page}");
    assert!(page.contains("summary &lt;done&gt;"), "escaped: {page}");
    assert!(page.contains("href=\"/runs/1/calls/c2-1\""), "{page}");
    assert!(!page.contains("Earlier epochs"), "no restart yet: {page}");
    let fleet = w.fleetd.fleet();

    // A restart moved the run to epoch 2 and made its calls again: the
    // agent call's try is `e2-c2-1`.
    let now = w.clock.now().as_millis();
    fleet
        .write(|db| {
            db.db().execute_batch(
                "UPDATE runs SET epoch = 2 WHERE id = 1;
                 INSERT INTO run_calls SELECT run, 2, n, kind, name, args, args_hash, state,
                   outcome, error_code, error, result, pass, tries, started_at, ended_at,
                   copied_from FROM run_calls WHERE run = 1 AND epoch = 1;",
            )?;
            db.db().execute(
                "INSERT INTO model_calls (agent, step_id, started_at, model, request_hash,
                 bytes, input_tokens, output_tokens, cache_read, cache_write, cost_micros)
                 VALUES ('run-1/e2-c2-1', 1, ?1, 'm', 'h', 1, 1, 1, 0, 0, 70000)",
                [now],
            )?;
            Ok(())
        })
        .unwrap();
    w.replica("run-1/e2-c2-1", vec![item("again")]);
    let (_, page) = w.get("/runs/1").await;
    assert!(page.contains("href=\"/runs/1/calls/e2-c2-1\""), "{page}");
    // The journal is epoch 2's; epoch 1's try is under Earlier epochs.
    let (journal, earlier) = page.split_once("<h2>Earlier epochs</h2>").expect("earlier epochs");
    assert!(!journal.contains("href=\"/runs/1/calls/c2-1\""), "{page}");
    assert!(earlier.contains("<tr id=\"earlier-1-2\">"), "{page}");
    assert!(earlier.contains("href=\"/runs/1/calls/c2-1\">try 1</a>"), "{page}");
    assert!(!earlier.contains("e2-c2-1"), "{page}");
    assert!(page.contains("$0.07"), "the epoch's cost: {page}");
    let (status, call) = w.get("/runs/1/calls/e2-c2-1").await;
    assert_eq!(status, 200, "{call}");
    assert!(call.contains(">run-1/e2-c2-1</dd>"), "the replica: {call}");
    assert!(call.contains("href=\"/runs/1/calls/e2-c2-1/events/1\""), "{call}");
    // An earlier epoch's try: its own entry, the current epoch's call 2
    // beside it.
    let (status, call) = w.get("/runs/1/calls/c2-1").await;
    assert_eq!(status, 200, "an earlier epoch's try: {call}");
    assert!(call.contains("1 of 2: the run restarted since"), "{call}");
    assert!(call.contains("epoch 2: call 2 is done, "), "{call}");
    assert!(call.contains("href=\"/runs/1/calls/e2-c2-1\""), "{call}");
    // Epoch 2 has not reached call 2: the earlier try is still there.
    fleet
        .write(|db| Ok(db.db().execute("DELETE FROM run_calls WHERE epoch = 2 AND n = 2", [])?))
        .unwrap();
    let (status, call) = w.get("/runs/1/calls/c2-1").await;
    assert_eq!(status, 200, "{call}");
    assert!(call.contains("epoch 2: no call 2 yet"), "{call}");
    let (_, page) = w.get("/runs/1").await;
    assert!(page.contains("href=\"/runs/1/calls/c2-1\">try 1</a>"), "still linked: {page}");
    assert_eq!(w.get("/runs/1/calls/e2-c2-1").await.0, 404, "not in epoch 2's journal");
    assert_eq!(w.get("/runs/1/calls/e3-c2-1").await.0, 404);
    assert_eq!(w.get("/runs/1/calls/e1-c2-1").await.0, 404, "epoch 1 has no e");
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_calls_error_is_in_its_row_and_a_calls_pages_have_one_menu() {
    let w = World::with(200, |_| {}).await;
    procedures(&w, vec![item("hello")]).await;
    let (_, page) = w.get("/runs/1").await;
    // A run is under its procedure's Runs tab.
    assert!(page.contains("aria-current=\"page\">Runs</span>"), "{page}");
    // A call's error is in its row, in red, not in a title.
    let fleet = w.fleetd.fleet();
    fleet
        .write(|db| {
            Ok(db.db().execute(
                "UPDATE run_calls SET outcome = 'error', error_code = 'step_failed',
                 error = 'fetch: 502 from github'
                 WHERE run = 1 AND n = 1",
                [],
            )?)
        })
        .unwrap();
    let (_, page) = w.get("/runs/1").await;
    assert!(page.contains("<tr id=\"call-1\" class=\"bad\">"), "{page}");
    assert!(
        page.contains("error <span class=\"red\">step_failed</span><br>fetch: 502 from github"),
        "{page}"
    );
    // A call's pages have one menu, the call's; an event is under its Log.
    let (_, call) = w.get("/runs/1/calls/c2-1").await;
    assert!(call.contains("id=\"call-menu\"") && !call.contains("id=\"proc-menu\""), "{call}");
    let (status, event) = w.get("/runs/1/calls/c2-1/events/1").await;
    assert_eq!(status, 200, "{event}");
    assert!(event.contains("id=\"call-menu\"") && !event.contains("id=\"proc-menu\""), "{event}");
    assert!(event.contains("aria-current=\"page\">Log</span>"), "{event}");
    assert!(event.contains("&gt; </span>event 1"), "{event}");
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_call_has_the_agents_context_model_and_tools_pages_read_only() {
    let w = World::with(200, |_| {}).await;
    let text = "name = \"pm\"\nidentity = \"i\"\nmodel = \"m\"\nprovider.upstream = \"anthropic\"\n\
                tools.enabled = [\"read\"]\n";
    let loaded = DefinitionLoaded { version: "pm v1".into(), text: text.into() };
    procedures(&w, vec![NewEvent::new(EventKind::DefinitionLoaded(loaded)), item("hello")]).await;
    let (status, log) = w.get("/runs/1/calls/c2-1").await;
    assert_eq!(status, 200, "{log}");
    assert!(log.contains("id=\"call-menu\""), "{log}");
    assert!(log.contains("href=\"/runs/1/calls/c2-1/context\""), "{log}");
    for (page, part) in [("context", "request"), ("model", "model-calls"), ("tools", "calls")] {
        let (status, html) = w.get(&format!("/runs/1/calls/c2-1/{page}")).await;
        assert_eq!(status, 200, "{page}: {html}");
        assert!(html.contains(&format!("id=\"{part}\"")), "{page}: {html}");
        assert!(html.contains("id=\"call-menu\""), "{page}: {html}");
        assert!(html.contains("href=\"/runs/1/calls/c2-1\""), "the log tab: {html}");
        assert!(!html.contains("/agents/run-1"), "no agent page of the run: {html}");
        assert!(!html.contains("/files?path"), "a call has no files page: {html}");
    }
    let (_, model) = w.get("/runs/1/calls/c2-1/model").await;
    assert!(model.contains("1,800"), "the call's own model call: {model}");
    let (_, tools) = w.get("/runs/1/calls/c2-1/tools").await;
    assert!(tools.contains("Read only: an agent call has no form"), "{tools}");
    assert!(tools.contains("href=\"/runs/1\""), "{tools}");
    let start = tools.find("<main>").unwrap();
    let main = &tools[start..start + tools[start..].find("</main>").unwrap()];
    assert!(!main.contains("<form"), "no form: {tools}");
    let stream = reqwest::Client::new()
        .get(format!("http://{}/runs/1/calls/c2-1/model/stream", w.fleetd.agent_addr()))
        .header("X-Exedev-Userid", super::OPERATOR)
        .send()
        .await
        .unwrap();
    assert_eq!(stream.headers()["content-type"], "text/event-stream");
    drop(stream);
    // Call 1 is a step; there is no call 9; run 9 does not exist.
    for path in
        ["/runs/1/calls/c1-1/model", "/runs/1/calls/c9-1/tools", "/runs/9/calls/c2-1/context"]
    {
        assert_eq!(w.get(path).await.0, 404, "{path}");
    }
    w.fleetd.stop().await;
}

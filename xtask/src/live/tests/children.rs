//! `child-fork-cache`, `child-trace` and `child-cascade` against a
//! scripted daffy-pm and fleet VM.

use serde_json::{Value, json};

use super::super::children::{self, Started};
use super::super::{cascade, parse};
use super::{Fake, ctx, env, ok, opts};

const ASKED: u64 = 10;
const STEP: u64 = 11;

fn started(context: &str) -> Value {
    json!({"seq": STEP, "ts": 1, "kind": "subsession_started", "source": "agentd",
           "payload": {"step_id": STEP, "context": context, "model": "m", "tools": [],
                       "unit": format!("daffy-sub-{STEP}")}})
}

fn item(status: &str) -> Value {
    json!({"seq": 20, "ts": 2, "kind": "inbox_received", "source": format!("subsession:{STEP}"),
           "payload": {"source": format!("subsession:{STEP}"), "sender": "", "body": "the result",
                       "dedupe_key": format!("subsession:{STEP}"),
                       "meta": {"status": status, "steps": 3}}})
}

fn log(events: &[Value]) -> super::Output {
    env(json!({ "events": events }))
}

fn line(seq: u64, kind: &str, detail: &str) -> String {
    format!(
        "<div id=\"ev-{seq}\" class=\"ln\"><span class=\"time\" title=\"t\">12:00:0{seq}</span>\
         <span class=\"num\"><a href=\"/agents/pm/children/sub-{STEP}/events/{seq}\">{seq}</a></span>\
         <span class=\"id\">{kind}</span><span class=\"code\">{detail}</span></div>"
    )
}

/// The child's Log page (as `ui::log::LogBlock` writes it): newest first,
/// its first model step read `read`.
fn child_page(read: u64) -> String {
    let lines = [
        line(14, "step_completed", "ok 1.0s: 10 in, 5 out, cache read 0, stop end_turn"),
        line(13, "step_completed", "ok 0.1s: N1-trace &amp; exit 0"),
        line(
            12,
            "step_completed",
            &format!("ok 2.0s: 3 in, 9 out, cache read {read}, stop tool_use"),
        ),
    ];
    format!(
        "<div class=\"log\">\n<div class=\"ln gray\"><span class=\"time\">TIME</span>\
         <span class=\"num\">SEQ</span><span class=\"id\">KIND</span><span class=\"code\">DETAIL</span></div>\n\
         <div id=\"log\" data-follow>\n{}\n</div>\n</div>\n200",
        lines.join("\n")
    )
}

fn children_page(status: &str) -> String {
    format!(
        "<div class=\"tbox\"><table class=\"g full\"><tbody>\
         <tr><td class=\"id\"><a href=\"/agents/pm/children/sub-{STEP}\">sub-{STEP}</a></td>\
         <td class=\"st wide\">subsession, fresh</td><td class=\"st\">{status}</td>\
         <td class=\"id wide\">m</td><td class=\"num\">3</td></tr></tbody></table></div>\n200"
    )
}

/// daffy-pm with the child tools, not paused, and a fleetd with an operator.
fn parent(fake: Fake) -> Fake {
    fake.on("pm", "true", &[ok("")])
        .on(
            "fleet",
            "def show pm",
            &[env(json!({"text": "tools.enabled = [\"bash\", \"spawn_subsession\"]"}))],
        )
        .on("fleet", "cmdline", &[ok("fleetd\n--operators\nop-1\n")])
        .on("pm", "json send", &[env(json!({ "seq": ASKED }))])
}

fn listed(cost: u64) -> super::Output {
    env(json!({"children": [
        {"path": format!("pm/sub-{STEP}"), "status": "done", "steps": 3, "cost_micros": cost}
    ]}))
}

fn writes() -> super::super::Options {
    let mut o = opts();
    o.write = true;
    o
}

#[test]
fn page_readers_find_steps_cache_reads_and_rows() {
    let lines = children::log_lines(&child_page(4200));
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[1], (13, "12:00:013 13 step_completed ok 0.1s: N1-trace & exit 0".into()));
    assert_eq!(children::model_reads(&lines), Some(((12, 4200), 4200)));
    assert_eq!(children::model_reads(&lines[1..2]), None);
    let page = children_page("DONE");
    let row = children::table_row(&page, &format!("/agents/pm/children/sub-{STEP}")).unwrap();
    assert!(row.starts_with("<tr>") && row.contains(">DONE</td>"), "{row}");
    assert_eq!(children::table_row(&page, "/agents/pm/children/sub-99"), None);
}

#[test]
fn the_parent_log_gives_each_start_and_its_item() {
    let events = parse::events(&json!({"events": [started("fork"), item("done")]}));
    let s = children::started(&events);
    let want = Started {
        step_id: STEP,
        context: "fork".into(),
        unit: format!("daffy-sub-{STEP}"),
        worktree: None,
    };
    assert_eq!(s, [want]);
    assert_eq!(s[0].path("pm"), format!("pm/sub-{STEP}"));
    let got = children::item(&events, &s[0]).unwrap();
    assert_eq!(children::status(got), "done");
    let ask = children::ask("N1", "fresh", "do it.");
    assert!(ask.contains("context \"fresh\", worktree false and this task: do it."), "{ask}");
    let cmd = cascade::counter("/home/agent/N1");
    assert!(cmd.contains("[ ! -e /home/agent/N1.stop ]") && cmd.contains("> /home/agent/N1.count"));
}

#[test]
fn child_tests_skip_without_the_spawn_tool() {
    let fake = Fake::default().on("pm", "true", &[ok("")]).on(
        "fleet",
        "def show pm",
        &[env(json!({"text": "model = \"m\""}))],
    );
    let o = writes();
    let f = children::trace(&ctx(&fake, &o)).unwrap_err();
    assert!(f.skip && f.detail.contains("does not enable spawn_subsession"), "{f:?}");
    assert_eq!(fake.ran("json send"), 0);
}

#[test]
fn trace_passes_when_the_pages_show_the_child_and_its_steps() {
    let fake = parent(Fake::default())
        .on("pm", "json status", &[env(json!({"last": 9, "paused": null}))])
        .on("pm", "kinds subsession_started", &[log(&[started("fresh"), item("done")])])
        .on("fleet", "fleet children pm", &[listed(5)])
        .on("fleet", &format!("children/sub-{STEP}"), &[ok(&child_page(0))])
        .on("fleet", "8000/agents/pm/children", &[ok(&children_page("DONE"))]);
    let o = writes();
    let got = children::trace(&ctx(&fake, &o)).unwrap();
    assert!(got.contains("lists all 1 children") && got.contains("3 completed steps"), "{got}");
    assert_eq!(fake.ran("systemctl stop"), 0);
}

#[test]
fn trace_fails_on_a_row_without_the_status() {
    let fake = parent(Fake::default())
        .on("pm", "json status", &[env(json!({"last": 9}))])
        .on("pm", "kinds subsession_started", &[log(&[started("fresh"), item("done")])])
        .on("fleet", "fleet children pm", &[listed(5)])
        .on("fleet", "8000/agents/pm/children", &[ok(&children_page("RUNNING"))]);
    let o = writes();
    let f = children::trace(&ctx(&fake, &o)).unwrap_err();
    assert!(f.detail.contains("no row for pm/sub-11 with status DONE"), "{f:?}");
}

/// `read`: the child's cache read in its log; `child_read`: in its
/// `model_calls`; `fleet_read`: the parent's roll-up before and after.
fn fork(read: u64, child_read: u64, fleet_read: (u64, u64)) -> Fake {
    let usage = |calls: u64, read: u64| env(json!({"usage": {"calls": calls, "cache_read": read}}));
    let parent_step = json!({"seq": 15, "kind": "step_completed", "payload":
        {"output": {"type": "model", "usage": {"cache_read_tokens": 3000}}}});
    parent(Fake::default())
        .on("pm", "json status", &[env(json!({"last": 9}))])
        .on("fleet", &format!("fleet status pm/sub-{STEP}"), &[usage(2, child_read)])
        .on("fleet", "fleet status pm", &[usage(4, fleet_read.0), usage(9, fleet_read.1)])
        .on("pm", "kinds subsession_started", &[log(&[started("fork"), item("done")])])
        .on("pm", "kinds step_completed", &[log(&[parent_step])])
        .on("fleet", "fleet children pm", &[listed(5)])
        .on("fleet", &format!("children/sub-{STEP}"), &[ok(&child_page(read))])
}

#[test]
fn fork_cache_wants_a_cache_read_in_the_child_and_in_model_calls() {
    let fake = fork(4200, 4200, (100, 9000));
    let o = writes();
    let got = children::fork_cache(&ctx(&fake, &o)).unwrap();
    assert!(got.contains("first model step (seq 12) read 4200 cache tokens"), "{got}");
    assert!(got.contains("model_calls of pm/sub-11: 2 calls, 4200 cache-read tokens"), "{got}");
    assert!(got.contains("pm's own 3000 + pm/sub-11's 4200"), "{got}");

    let fake = fork(0, 0, (100, 9000));
    let f = children::fork_cache(&ctx(&fake, &o)).unwrap_err();
    assert_eq!(f.detail, "pm/sub-11's first model step (seq 12) read no cache");

    let fake = fork(4200, 8400, (100, 9000));
    let f = children::fork_cache(&ctx(&fake, &o)).unwrap_err();
    assert_eq!(
        f.detail,
        "model_calls of pm/sub-11 read 8400 cache tokens over 2 calls; its log's model steps read 4200"
    );

    let fake = fork(4200, 4200, (100, 5000));
    let f = children::fork_cache(&ctx(&fake, &o)).unwrap_err();
    assert!(f.detail.contains("read 4900 cache tokens over the test"), "{f:?}");
}

/// A daffy-pm for the cascade: `freezer` gives the unit's `FreezerState` in
/// order, `counts` the child's count.
fn cascade_fake(freezer: &[&str], counts: &[u64], events: &[Value]) -> Fake {
    let states: Vec<_> = freezer.iter().map(|s| ok(&format!("{s}\n"))).collect();
    let counts: Vec<_> = counts.iter().map(|n| ok(&format!("{n}\n"))).collect();
    let by = |b: Option<&str>| env(json!({"last": 9, "paused": b.map(|b| json!({"by": b}))}));
    parent(Fake::default())
        .on("pm", "json status", &[by(None), by(Some("fleetd")), by(None)])
        .on("fleet", "fleet status pm", &[env(json!({"status": "idle", "held": null}))])
        .on("fleet", "fleet status", &[env(json!({"kill_switch": false}))])
        .on("pm", "kinds subsession_started", &[log(events)])
        .on("pm", "N1.count 2>", &counts)
        .on("pm", "FreezerState", &states)
        .on("pm", "json pause", &[env(json!({"seq": 30}))])
        .on("pm", "json resume", &[env(json!({}))])
        .on("fleet", "fleet hold", &[env(json!({}))])
        .on("fleet", "fleet release", &[env(json!({}))])
        .on("pm", "x-daffy-agent", &[ok("{\"error\": {\"code\": \"agent_stopped\"}}\n403")])
        .on("pm", "touch", &[ok("")])
        .on("pm", "rm -f", &[ok("")])
        .on("pm", "systemctl stop", &[ok("")])
}

#[test]
fn cascade_freezes_on_pause_and_hold_and_thaws_after() {
    let fake = cascade_fake(
        &["frozen", "running", "frozen", "running"],
        &[1, 2, 5, 5, 5, 6, 7, 7, 7, 8],
        &[started("fresh"), item("done")],
    );
    let mut o = opts();
    o.destructive = true;
    let got = cascade::cascade(&ctx(&fake, &o)).unwrap();
    assert!(got.contains("refused pm's and pm/sub-11's model calls"), "{got}");
    assert_eq!((fake.ran("json resume"), fake.ran("fleet release")), (1, 1));
    assert_eq!((fake.ran("x-daffy-agent: pm/sub-11"), fake.ran("systemctl stop")), (1, 0));
    assert_eq!(fake.ran("rm -f /home/agent/N1.count /home/agent/N1.stop"), 1);
}

#[test]
fn cascade_undoes_the_pause_and_stops_the_child_after_a_failure() {
    let fake = cascade_fake(&["running"], &[1, 2], &[started("fresh")]);
    let mut o = opts();
    o.destructive = true;
    let f = cascade::cascade(&ctx(&fake, &o)).unwrap_err();
    assert!(f.detail.contains("FreezerState is running, not frozen"), "{f:?}");
    assert_eq!((fake.ran("json resume"), fake.ran("fleet hold")), (1, 0));
    assert_eq!(fake.ran(&format!("systemctl stop daffy-sub-{STEP}")), 1);
    assert_eq!(fake.ran("rm -f"), 1);
}

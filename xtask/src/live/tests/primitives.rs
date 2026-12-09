//! `dashboard-primitives` and `child-primitives` against a scripted
//! daffy-pm and fleet VM, and the page readers they use.

use serde_json::json;

use super::super::primitives::{self, Facts};
use super::{Fake, Output, ctx, env, ok, opts};

fn facts() -> Facts {
    Facts { agent_seq: 28, running: 1, latest: Some(2), model: "m".into(), pending: 3 }
}

/// An agent's six pages (as `PAGES`) as fleetd renders them for `f`.
fn agent_pages(f: &Facts) -> Vec<String> {
    let label = primitives::def_label(f.running, f.latest);
    vec![
        format!(
            "<th>Seq</th><td class=\"id\">{seq} (replicated {seq}, lag 0)</td>\
             <th class=\"wide\">Definition</th><td class=\"wide\">{label}</td>\
             <tr><th>Pending</th><td>{p} items (0 deferred)</td></tr>",
            seq = f.agent_seq,
            p = f.pending
        ),
        "<h2>Context</h2>".into(),
        format!(
            "<dl class=\"kv\" id=\"model-running\" data-label=\"12\">\n\
             <dt>Model</dt><dd class=\"id\">{}</dd><dd class=\"note\">prefix and definition</dd>\n\
             <dt>Thinking</dt><dd class=\"id\">none</dd>\n</dl>\n\
             <table class=\"g full\" id=\"model-usage\"><td class=\"id\">pm/sub-1</td></table>",
            f.model
        ),
        format!(
            "<dl class=\"kv\" id=\"inbox-summary\" data-label=\"20\">\n\
             <dt>Pending</dt><dd class=\"st\">{} items</dd>\n\
             <dt>Received, 24 h</dt><dd class=\"st\">26 items</dd>\n</dl>",
            f.pending
        ),
        "<h2>Tools</h2>".into(),
        format!(
            "<dl class=\"kv\" id=\"harness-runtime\" data-label=\"12\">\n\
             <dt>agentd</dt><dd class=\"prose\"><span class=\"gray\">not started</span></dd>\n\
             <dt>Replication</dt><dd class=\"prose\">agent_seq {s}, replicated {s}, lag 0</dd>\n</dl>",
            s = f.agent_seq
        ),
    ]
}

fn page(body: &str) -> Output {
    ok(&format!("{body}\n200"))
}

/// daffy-pm answers, fleetd has an operator, and fleetd's view of pm.
fn base(fake: Fake, status: &[Output]) -> Fake {
    fake.on("pm", "true", &[ok("")])
        .on("fleet", "cmdline", &[ok("fleetd\n--operators\nop-1\n")])
        .on("fleet", "fleet status pm", status)
}

fn view(seq: u64, lag: u64) -> Output {
    env(
        json!({"agent_seq": seq, "replicated_seq": seq - lag, "lag": lag, "running": 1, "latest": 2}),
    )
}

fn agent_fake(status: &[Output], pages: &[String]) -> Fake {
    let mut fake = base(Fake::default(), status)
        .on("pm", "json status", &[env(json!({"last": 28, "pending_items": 3}))])
        .on(
            "fleet",
            "def show pm --version 1",
            &[env(json!({"text": "name = \"pm\"\nmodel = \"m\"\n[tools]\nmodel = \"x\""}))],
        );
    for (p, body) in primitives::PAGES.iter().zip(pages).skip(1) {
        fake = fake.on("fleet", &format!("8000/agents/pm{p}"), &[page(body)]);
    }
    fake.on("fleet", "8000/agents/pm", &[page(&pages[0])])
}

#[test]
fn readers_find_the_model_label_section_and_replication() {
    assert_eq!(primitives::model_of("# c\nmodel = \"a/b\" # D8\n[x]\n"), Some("a/b".into()));
    assert_eq!(primitives::model_of("model_x = \"a\"\n[t]\nmodel = \"b\""), None);
    assert_eq!(primitives::def_label(3, Some(3)), "v3");
    assert_eq!(primitives::def_label(3, Some(4)), "v3 (v4 saved)");
    let html = "<p>m</p><table id=\"model-running\"><td>m2</td></table><td>m3</td>";
    assert_eq!(primitives::section(html, "model-running"), "id=\"model-running\"><td>m2</td>");
    assert_eq!(primitives::section(html, "nope"), "");
    let kv =
        "<dl class=\"kv\" id=\"model-running\"><dt>Model</dt><dd>m2</dd></dl><table>m3</table>";
    assert_eq!(
        primitives::section(kv, "model-running"),
        "id=\"model-running\"><dt>Model</dt><dd>m2</dd>"
    );
    let runtime = "<dl class=\"kv\" id=\"harness-runtime\" data-label=\"12\">\n\
                   <dt>Status</dt><dd class=\"prose\">lost, 2 steps</dd>\n\
                   <dt>Replication</dt><dd class=\"id\">3 of 4</dd>\n\
                   <dt>Definition</dt><dd class=\"id\">pm v1 (its parent&#39;s)</dd>\n</dl>";
    assert_eq!(primitives::replication(runtime), Some((3, 4)));
    let value = |label| primitives::value(runtime, "harness-runtime", label);
    assert_eq!(value("Status").as_deref(), Some("lost, 2 steps"));
    assert_eq!(value("Definition").as_deref(), Some("pm v1 (its parent's)"));
    assert_eq!((value("VM"), primitives::value(runtime, "nope", "Status")), (None, None));
    let none = "<dl id=\"harness-runtime\"><dt>Replication</dt><dd class=\"id\"><span class=\"gray\">-</span></dd></dl>";
    assert_eq!(primitives::replication(none), None);
}

#[test]
fn agent_misses_name_each_fact_a_page_lacks() {
    let f = facts();
    assert_eq!(primitives::agent_misses(&f, &agent_pages(&f)), Vec::<String>::new());
    let mut other = f.clone();
    other.pending = 4;
    other.model = "m9".into();
    let misses = primitives::agent_misses(&other, &agent_pages(&f));
    assert_eq!(misses.len(), 3, "{misses:?}");
    assert!(misses[0].starts_with("Overview: Trigger's Pending lacks '>4 item'"), "{misses:?}");
    assert_eq!(misses[2], "Model: Running lacks m9");
    assert_eq!(primitives::agent_misses(&f, &[]), ["0 pages, not 6"]);
}

#[test]
fn dashboard_primitives_passes_when_the_pages_show_the_replica() {
    let f = facts();
    let fake = agent_fake(&[view(28, 2), view(28, 0)], &agent_pages(&f));
    let o = opts();
    let got = primitives::agent(&ctx(&fake, &o)).unwrap();
    assert!(got.contains("seq 28, v1 (v2 saved), model m, 3 pending"), "{got}");
    // The first read had lag 2: no page was asked then.
    assert_eq!(fake.ran("8000/agents/pm/harness"), 1);
}

#[test]
fn dashboard_primitives_fails_on_a_mismatch_that_stays() {
    let mut wrong = facts();
    wrong.agent_seq = 27;
    let fake = agent_fake(&[view(28, 0)], &agent_pages(&wrong));
    let o = opts();
    let f = primitives::agent(&ctx(&fake, &o)).unwrap_err();
    assert!(!f.skip && f.detail.contains("Overview: Seq lacks '>28 (replicated '"), "{f:?}");
    assert!(f.detail.contains("Harness: Replication lacks 'agent_seq 28, replicated '"), "{f:?}");
}

const CHILD: &str = "pm/sub-11";

/// A child page with its heading and `body`.
fn child_page(body: &str) -> String {
    format!(
        "<h1><span class=\"crumb\"><a href=\"/\">Fleet</a> &gt; <a href=\"/agents/pm\">pm</a> &gt; \
         <a href=\"/agents/pm/children\">Children</a> &gt; </span>sub-11 \
         <span id=\"head-status\" class=\"st\">DONE</span>\
         <span> <span class=\"gray\">&#8212; subsession, fresh</span></span></h1>\n\
         <form method=\"post\" action=\"/__exe.dev/logout\"></form>\n\
         <p class=\"small gray\">Read only: act through <a href=\"/agents/pm/harness\">pm</a>.</p>\n{body}"
    )
}

/// The child's seven pages (`PAGES`, then Log), its replica holding `held`.
fn child_pages(held: u64) -> Vec<String> {
    [
        "<dl class=\"kv\" id=\"child-summary\" data-label=\"12\">\n\
         <dt>Kind</dt><dd class=\"st\">subsession, fresh</dd>\n\
         <dt>Status</dt><dd class=\"st\">LOST</dd>\n</dl>"
            .to_owned(),
        String::new(),
        "<dl class=\"kv\" id=\"model-running\" data-label=\"12\">\n\
         <dt>Model</dt><dd class=\"id\">anthropic/claude-haiku</dd>\n</dl>"
            .into(),
        String::new(),
        String::new(),
        format!(
            "<dl class=\"kv\" id=\"harness-runtime\" data-label=\"12\">\n\
             <dt>Status</dt><dd class=\"prose\">lost, 2 steps</dd>\n\
             <dt>Replication</dt><dd class=\"id\">{held} of {held}</dd>\n</dl>"
        ),
        "<div id=\"log\" data-follow>\n\
         <div id=\"ev-3\" class=\"ln\"><span class=\"time\">00:00:03</span><span class=\"num\">\
         <a href=\"/agents/pm/children/sub-11/events/3\">3</a></span><span class=\"id\">step_started</span>\
         <span class=\"code\">model m</span></div>\n\
         <div id=\"ev-2\" class=\"ln\"><span class=\"time\">00:00:02</span><span class=\"num\">\
         <a href=\"/agents/pm/children/sub-11/events/2\">2</a></span><span class=\"id\">turn_started</span>\
         <span class=\"code\"></span></div>\n</div>"
            .into(),
    ]
    .iter()
    .map(|b| child_page(b))
    .collect()
}

fn row() -> Output {
    env(json!({"path": CHILD, "kind": "subsession", "status": "lost", "steps": 2,
               "model": "anthropic/claude-haiku"}))
}

fn child_fake(pages: &[String]) -> Fake {
    let tabs = ["/context", "/model", "/trigger", "/tools", "/harness", "/log"];
    // The child's view first: `fleet status pm` would match it too.
    let child = Fake::default().on("fleet", &format!("fleet status {CHILD}"), &[row()]);
    let mut fake = base(child, &[view(28, 0)]).on(
        "fleet",
        "fleet children pm",
        &[env(json!({"children": [{"path": CHILD}]}))],
    );
    for (t, body) in tabs.iter().zip(&pages[1..]) {
        fake = fake.on("fleet", &format!("children/sub-11{t}"), &[page(body)]);
    }
    fake.on("fleet", "children/sub-11", &[page(&pages[0])])
}

#[test]
fn child_faults_allow_only_the_read_only_links_to_the_parent() {
    let good = child_page("<a href=\"/agents/pm/events/40\">40</a>");
    assert_eq!(primitives::child_faults("pm", CHILD, "/x", &good), Vec::<String>::new());
    let bad = child_page(
        "<a href=\"/agents/pm/harness\">def</a><a href=\"/agents/pm/context/files?path=/w/state.md\">s</a>\
         <form method=\"post\" action=\"/agents/pm/pause\">",
    );
    let faults = primitives::child_faults("pm", CHILD, "/x", &bad);
    assert_eq!(faults.len(), 3, "{faults:?}");
    assert!(faults[0].starts_with("/x: a form that writes"), "{faults:?}");
    assert_eq!(faults[1], "/x: a link to pm's /agents/pm/harness");
    let other = primitives::child_faults("pm", "pm/lead", "/x", &good);
    assert_eq!(other, ["/x: no title line for pm/lead"]);
}

#[test]
fn child_primitives_passes_on_a_child_that_agrees_with_its_replica() {
    let fake = child_fake(&child_pages(3));
    let o = opts();
    let got = primitives::child(&ctx(&fake, &o)).unwrap();
    assert!(got.starts_with("pm/sub-11 (subsession): its seven pages"), "{got}");
    assert!(got.contains("status lost, 2 steps, model anthropic/claude-haiku"), "{got}");
}

#[test]
fn child_primitives_fails_on_a_log_behind_its_replica_and_skips_with_no_child() {
    let fake = child_fake(&child_pages(5));
    let o = opts();
    let f = primitives::child(&ctx(&fake, &o)).unwrap_err();
    assert!(f.detail.contains("Log's newest event is Some(3), its replica holds seq 5"), "{f:?}");

    let mut pages = child_pages(3);
    pages[3].push_str("<form method=\"post\" action=\"/agents/pm/inbox\">");
    let f = primitives::child(&ctx(&child_fake(&pages), &o)).unwrap_err();
    assert!(f.detail.contains("children/sub-11/trigger: a form that writes"), "{f:?}");

    let fake = base(Fake::default(), &[view(28, 0)]).on(
        "fleet",
        "fleet children pm",
        &[env(json!({"children": []}))],
    );
    let f = primitives::child(&ctx(&fake, &o)).unwrap_err();
    assert!(f.skip && f.detail == "fleetd lists no child of pm", "{f:?}");
}

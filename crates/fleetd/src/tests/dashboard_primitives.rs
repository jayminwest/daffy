//! The Model, Tools and Harness pages (`fleetd/dashboard.md`, "Model
//! page", "Tools page", "Harness page") through the real port 8000, from
//! a replica pushed as replication makes it.

use daffy_core::Hash;
use daffy_core::log::payloads::{
    AgentdStarted, DefinitionLoaded, EffectPolicy, HookPoint, HookVerdict, StepKind, StepStarted,
    ToolCall, Verdict,
};
use daffy_core::log::{EventKind, NewEvent, StepLink};
use daffy_core::plugin::PluginRun;
use daffy_core::{Clock as _, Seq};
use serde_json::json;

use super::add_agent;
use super::dashboard_reads::World;

/// pm's running definition: a `cmd` hook, a JS hook and a context function.
const DEF: &str = "version = 1\nname = \"pm\"\nidentity = \"i\"\nmodel = \"m\"\n\
     provider.upstream = \"x\"\n[limits]\ndaily_cost = \"10\"\nturn_steps = 40\n\
     [context]\njs = \"return {\\n  system: input.default };\"\n\
     [[hooks.pre_step]]\nname = \"guard\"\ncmd = [\"/bin/guard\", \"-q\"]\nmatch = { tools = [\"bash\"] }\n\
     [[hooks.pre_step]]\nname = \"jsg\"\njs = '''\nreturn \"allow\";\n'''\n";

fn event(kind: EventKind) -> NewEvent {
    NewEvent::new(kind)
}

fn verdict(hook: &str, verdict: Verdict, js: Option<PluginRun>) -> NewEvent {
    event(EventKind::HookVerdict(HookVerdict {
        point: HookPoint::PreStep,
        hook: hook.into(),
        verdict,
        reason: format!("{hook} said so"),
        error: None,
        duration_ms: 3,
        replaced_hash: None,
        js,
    }))
}

fn bash(command: &str) -> NewEvent {
    let call = ToolCall { model_step: Seq(1), tool_use_id: "t".into() };
    NewEvent::new(EventKind::StepStarted(StepStarted {
        kind: StepKind::Tool { name: "bash".into(), call },
        input: json!({"command": command}),
        policy: EffectPolicy::Rerun,
        attempt: 1,
    }))
    .step(StepLink::This)
}

/// The fleet: pm with the replica of [`DEF`], a hook verdict of each
/// hook, a bash step in flight, and model calls of pm and its child lead.
async fn world() -> World {
    let w = World::with(200, |_| {}).await;
    add_agent(&w.fleetd, "pm").await;
    let run = PluginRun {
        source: Hash::of(b"return \"allow\";"),
        runtime: "rquickjs-test".into(),
        logs: "out: looked <here>".into(),
        duration_ms: 2,
    };
    w.replica(
        "pm",
        vec![
            event(EventKind::DefinitionLoaded(DefinitionLoaded {
                version: "v1".into(),
                text: DEF.into(),
            })),
            event(EventKind::AgentdStarted(AgentdStarted {
                binary: "agentd 0.4.2 (abc)".into(),
                definition: "v1".into(),
                down_ms: 0,
                in_flight: 0,
                poisoned: 0,
            })),
            verdict("guard", Verdict::Block, None),
            verdict("jsg", Verdict::Allow, Some(run)),
            bash("cargo test -p daffy-core"),
        ],
    );
    let now = w.clock.now().as_millis();
    let rows = [
        ("pm", 4, Some(200), None, 1_500_000),
        ("pm", 5, None, Some("budget"), 0),
        ("pm/lead", 6, Some(200), None, 500_000),
    ];
    w.fleetd
        .fleet()
        .write(|db| {
            for (agent, step, status, refused, cost) in rows {
                db.db().execute(
                    "INSERT INTO model_calls (agent, step_id, started_at, duration_ms, model,
                       request_hash, bytes, status, refused, upstream, input_tokens,
                       output_tokens, cache_read, cache_write, cost_micros)
                     VALUES (?1, ?2, ?3, 4100, 'm', 'h', 10, ?4, ?5, 'x', 2311, 10, 58904, 0, ?6)",
                    rusqlite::params![agent, step, now - step, status, refused, cost],
                )?;
            }
            Ok(())
        })
        .unwrap();
    w
}

fn has(page: &str, parts: &[&str]) {
    for part in parts {
        assert!(page.contains(part), "{part}\n{page}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_model_page_has_the_running_model_the_day_by_path_the_budget_and_the_calls() {
    let w = world().await;
    let (status, page) = w.get("/agents/pm/model").await;
    assert_eq!(status, 200, "{page}");
    has(
        &page,
        &[
            "<dl class=\"kv\" id=\"model-running\"",
            "<dd class=\"id\">m</dd><dd class=\"note\">definition; no prefix yet</dd>",
            "<dt>Upstream</dt><dd class=\"prose\">x; answered by x</dd>",
            "<td class=\"id\"><a href=\"/agents/pm/children/lead\">pm/lead</a></td><td class=\"num\">1</td>",
            "<tr><td class=\"id\">Total (budget)</td><td class=\"num\">3</td><td class=\"num wide\">6,933</td>",
            "<dl class=\"kv\" id=\"model-budget\"",
            "<dt>daily_cost</dt><dd class=\"st\">$10.00</dd>",
            "<dt>24 h, with children</dt><dd class=\"st\">$2.00 (20%)</dd>",
            "<dt>State</dt><dd class=\"st\"><span class=\"grn\">ok</span></dd>",
            "<td class=\"st\">refused budget</td>",
            "<td class=\"num wide\">58,904</td>",
            "<td class=\"num wide\">4.1s</td>",
            "<dt>limits.daily_cost</dt>",
        ],
    );
    // pm's own calls only, the refused one red; the child's is on its page.
    let calls = &page[page.find("id=\"model-calls\"").unwrap()..];
    assert_eq!(calls.matches("<tr class=\"bad\">").count(), 1, "{calls}");
    assert!(!calls.contains("/events/6\""), "{calls}");
    assert!(!page.contains("<dt>tools.enabled</dt>"), "Model's fields only");
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_tools_page_has_the_steps_in_flight_the_enabled_tools_and_the_gateway_tables() {
    let w = world().await;
    let (status, page) = w.get("/agents/pm/tools").await;
    assert_eq!(status, 200, "{page}");
    has(
        &page,
        &[
            "<title>pm: tools - daffy fleet</title>",
            "<span class=\"tab cur\" aria-current=\"page\">Tools</span>",
            "<div id=\"tools-flight\">\n<h2>In flight (1)</h2>",
            "cargo test -p daffy-core",
            "<div id=\"tools-jobs\">\n<h2>Background jobs (0)</h2>",
            "id=\"tools-recent\"",
            "<div id=\"tools-enabled\">\n<h2>Enabled (",
            "<td class=\"id\">bash</td><td class=\"prose\"><span class=\"gray\">not in the prefix yet",
            "id=\"grants\"",
            "<h2>Gateway calls</h2>",
            "<dt>tools.enabled</dt>",
        ],
    );
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_harness_page_has_the_runtime_the_loop_each_hook_with_its_verdicts_and_the_editor() {
    let w = world().await;
    let (status, page) = w.get("/agents/pm/harness").await;
    assert_eq!(status, 200, "{page}");
    has(
        &page,
        &[
            "<dl class=\"kv\" id=\"harness-runtime\"",
            "agentd 0.4.2 (abc), started 2026-01-01 00:00 +00:00, 1 start</dd>",
            "agent_seq 5, replicated 5, lag 0",
            "<dt>Definition</dt><dd class=\"prose\">v1, loaded ",
            "<dl class=\"kv\" id=\"harness-loop\"",
            "<dt>max_parallel</dt>",
            "<dt>Poisoned</dt><dd class=\"prose\">none</dd>",
            "<div id=\"harness-hooks\">\n<h2>Hooks (2)</h2>",
            // The cmd hook blocked in the last day: amber.
            "<tr class=\"warn\"><td class=\"id\">pre_step</td><td class=\"id\">guard</td>\
         <td class=\"code\">/bin/guard -q</td><td class=\"code\">tools = [&quot;bash&quot;]</td>",
            "guard said so",
            "<td class=\"prose\">block 1</td>",
            // The JS hook: its source behind <details>, its last run.
            "<td class=\"id\">jsg</td><td class=\"code\">js: return &quot;allow&quot;;</td>",
            "<summary>run 2 ms, rquickjs-test</summary><pre class=\"code\">\
         out: looked &lt;here&gt;</pre>",
            "<dl class=\"kv\" id=\"harness-plugins\"",
            "<summary>return {</summary>",
            "<dt>loop.max_parallel</dt>",
            "<dd class=\"note\">agentd/loop.md</dd>",
            "<dt>plugins.memory_max</dt><dd class=\"num\">64 MB</dd>",
            "<form id=\"editor\" method=\"post\" action=\"/agents/pm/definition\">",
            "id=\"versions\"",
        ],
    );
    w.fleetd.stop().await;
}

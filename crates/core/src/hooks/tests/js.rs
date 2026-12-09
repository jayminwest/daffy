//! JS hooks (`core/hooks.md`, "JS hooks") over a fake sandbox: the
//! verdict and its `js` run, errors as `on_error`, one chain with `cmd`
//! hooks, and the definition rules. agentd's tests run the real sandbox.

use std::time::Duration;

use super::*;
use crate::hooks::{HookPoint, Verdict};
use crate::plugin::{self, ErrorKind, PluginError, PluginRun, Ran};

type Answer = Box<dyn Fn(&Value) -> Result<Value, PluginError> + Send + Sync>;

/// A sandbox that answers with `answer` and keeps each input.
struct Fake {
    answer: Answer,
    inputs: Mutex<Vec<Value>>,
}

impl plugin::Runtime for Fake {
    fn run(&self, source: &str, input: &Value, _: Duration, memory_max: u64) -> Ran {
        assert_eq!(memory_max, 64 << 20, "plugins.memory_max");
        self.inputs.lock().unwrap().push(input.clone());
        let run = PluginRun {
            source: plugin::source_hash(source),
            runtime: "fake".into(),
            logs: "out: ran".into(),
            duration_ms: 1,
        };
        Ran { output: (self.answer)(input), run }
    }
}

fn fake(
    answer: impl Fn(&Value) -> Result<Value, PluginError> + Send + Sync + 'static,
) -> Arc<Fake> {
    Arc::new(Fake { answer: Box::new(answer), inputs: Mutex::default() })
}

fn js(point: &str, name: &str, more: &str) -> String {
    format!("[[hooks.{point}]]\nname = \"{name}\"\njs = 'return 1;'\n{more}\n")
}

fn with(fx: &Fixture, extra: &str, runtime: &Arc<Fake>) -> Hooks {
    fx.hooks(extra).with_plugins(runtime.clone(), 64 << 20)
}

#[test]
fn a_js_pre_step_hook_that_blocks_gives_its_verdict_with_its_run() {
    let fx = Fixture::new();
    let rt = fake(|_| Ok(json!({"verdict": "block", "reason": "force push is not allowed"})));
    let hooks = with(&fx, &js("pre_step", "no-force-push", "match = { tools = [\"bash\"] }"), &rt);
    let gate = hooks.run_gate(HookPoint::PreStep, &bash_step());
    assert_eq!(gate.verdict, Verdict::Block);
    assert_eq!(gate.reason, "force push is not allowed");
    let run = gate.verdicts[0].js.as_ref().expect("a JS hook's verdict has its run");
    assert_eq!(run.source, plugin::source_hash("return 1;"));
    assert_eq!(run.logs, "out: ran");
    let input = &rt.inputs.lock().unwrap()[0];
    assert_eq!(input["point"], "pre_step");
    assert_eq!(input["step"]["input"]["command"], "rm -rf /");
    let read = hooks.run_gate(HookPoint::PreStep, &tool_step("read", json!({}), None));
    assert_eq!(read.verdicts, []);
}

#[test]
fn a_js_error_gives_on_error_with_the_plugin_error() {
    let fx = Fixture::new();
    let rt = fake(|_| Err(PluginError::new(ErrorKind::Exception, "Error: no")));
    let gate = with(&fx, &js("pre_step", "x", ""), &rt).run_gate(HookPoint::PreStep, &bash_step());
    assert_eq!(gate.verdict, Verdict::Block, "pre_step's on_error default");
    assert_eq!(gate.verdicts[0].error.as_deref(), Some("exception: Error: no"));
    assert!(gate.verdicts[0].js.is_some());

    let rt = fake(|_| Ok(json!({"verdict": "replace", "output": "x"})));
    let more = "on_error = \"allow\"";
    let gate =
        with(&fx, &js("pre_step", "x", more), &rt).run_gate(HookPoint::PreStep, &bash_step());
    assert_eq!(gate.verdict, Verdict::Allow);
    let error = gate.verdicts[0].error.clone().unwrap();
    assert!(error.starts_with("bad_output: verdict replace is not allowed at pre_step"), "{error}");
}

#[test]
fn a_hook_set_with_no_runtime_fails_runtime() {
    let fx = Fixture::new();
    let gate = fx
        .hooks(&js("post_step", "x", ""))
        .run_gate(HookPoint::PostStep, &tool_step("bash", json!({}), Some("out")));
    assert_eq!(gate.verdict, Verdict::Allow);
    let error = gate.verdicts[0].error.clone().unwrap();
    assert!(error.starts_with("runtime: "), "{error}");
}

#[test]
fn cmd_and_js_hooks_run_as_one_chain_and_a_replace_reaches_the_next() {
    let fx = Fixture::new();
    let cmd = fx.script(
        "redact",
        "cat >/dev/null; echo '{\"verdict\": \"replace\", \"output\": \"[redacted]\"}'",
    );
    let rt = fake(|input| {
        let out = input["output"].as_str().unwrap_or_default();
        Ok(json!({"verdict": "replace", "output": format!("{out}!")}))
    });
    let extra =
        format!("{}{}", sh_hook("post_step", "redact", &cmd, ""), js("post_step", "shout", ""));
    let gate = with(&fx, &extra, &rt)
        .run_gate(HookPoint::PostStep, &tool_step("bash", json!({}), Some("ghp_secret")));
    assert_eq!(gate.output.as_deref(), Some("[redacted]!"));
    assert_eq!(rt.inputs.lock().unwrap()[0]["output"], "[redacted]");
    assert!(gate.verdicts[0].js.is_none() && gate.verdicts[1].js.is_some());
    assert_eq!(gate.verdicts[1].replaced_hash, Some(crate::Hash::of(b"[redacted]")));
}

#[test]
fn a_js_on_idle_hook_reads_the_continues_of_the_turn() {
    let fx = Fixture::new();
    let rt = fake(|input| {
        Ok(if input["continues"] == 0 {
            json!({"verdict": "continue", "reason": "tests fail"})
        } else {
            json!({"verdict": "allow"})
        })
    });
    let hooks = with(&fx, &js("on_idle", "tests", ""), &rt);
    let first = hooks.run_gate(HookPoint::OnIdle, &Subject::Idle { continues: 0 });
    assert_eq!((first.verdict, first.reason.as_str()), (Verdict::Continue, "tests fail"));
    let then = hooks.run_gate(HookPoint::OnIdle, &Subject::Idle { continues: 1 });
    assert_eq!(then.verdict, Verdict::Allow);
}

fn errors(extra: &str) -> Vec<String> {
    let text = format!(
        "name = \"pm\"\nidentity = \"i\"\nmodel = \"m\"\nprovider.upstream = \"a\"\n{extra}"
    );
    definition::parse(&text)
        .map_or_else(|e| e.iter().map(ToString::to_string).collect(), |_| vec![])
}

#[test]
fn a_hook_has_exactly_one_of_cmd_and_js_and_js_only_at_a_gate_point() {
    assert_eq!(errors(&js("pre_step", "ok", "")), Vec::<String>::new());
    let both = errors(&js("pre_step", "both", "cmd = [\"/opt/h\"]"));
    assert_eq!(
        both,
        [
            "hooks.pre_step[0].js: hooks.pre_step \"both\": give cmd or js, not both. Valid: one of them."
        ]
    );
    let notify = errors(&js("on_start", "n", ""));
    assert_eq!(notify.len(), 1, "{notify:?}");
    assert!(
        notify[0]
            .starts_with("hooks.on_start[0].js: hooks.on_start \"n\": js is for the gate points"),
        "{notify:?}"
    );
    let neither = errors("[[hooks.pre_step]]\nname = \"none\"\n");
    assert!(
        neither[0].starts_with("hooks.pre_step[0].cmd: is required and not set. Valid: cmd = "),
        "{neither:?}"
    );
}

#[test]
fn plugins_memory_max_is_64_mb_unless_set() {
    assert_eq!(definition("").plugins.memory_max.bytes(), 64 << 20);
    assert_eq!(definition("[plugins]\nmemory_max = \"8MB\"").plugins.memory_max.bytes(), 8 << 20);
}

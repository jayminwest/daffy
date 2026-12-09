//! JS hooks in the loop (`core/hooks.md`, "JS hooks"; `core/harness.md`):
//! the real sandbox, its child on a thread (`Launch::Thread`).

use daffy_core::hooks::{HookPoint, Verdict};
use daffy_core::log::EventKind;
use daffy_core::log::payloads::Outcome;
use serde_json::json;

use super::{Harness, calls, done, events, receive, settle};
use crate::definition::{Source, validate};

const NO_FORCE_PUSH: &str = r#"
[[hooks.pre_step]]
name = "no-force-push"
match = { tools = ["bash"] }
js = '''
const cmd = input.step.input.command || "";
console.log("checked " + cmd);
if (/git push .*(--force|-f\b)/.test(cmd)) {
  return { verdict: "block", reason: "force push is not allowed" };
}
return { verdict: "allow" };
'''
"#;

#[tokio::test(flavor = "multi_thread")]
async fn a_js_pre_step_hook_blocks_bash_and_logs_its_run_with_the_verdict() {
    let h = Harness::new(NO_FORCE_PUSH);
    let push = json!({"command": "git push --force origin main"});
    let mut agent = h.start(vec![calls(&[("t1", "bash", push)]), done()]);
    receive(&agent, "k1", "push it");
    settle(&mut agent).await;
    let events = events(&agent);
    let at = events
        .iter()
        .position(|e| matches!(&e.kind, EventKind::HookVerdict(v) if v.point == HookPoint::PreStep))
        .expect("a pre_step verdict");
    let EventKind::HookVerdict(v) = &events[at].kind else { unreachable!() };
    assert_eq!((v.verdict, v.reason.as_str()), (Verdict::Block, "force push is not allowed"));
    let run = v.js.as_ref().expect("the verdict of a JS hook has its run");
    assert_eq!(run.logs, "out: checked git push --force origin main");
    assert_eq!(run.runtime, crate::codemode::RUNTIME);
    assert!(
        matches!(&events[at + 1].kind, EventKind::StepCompleted(c) if c.outcome == Outcome::Blocked),
        "{:?}",
        events[at + 1].kind
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_js_on_idle_hook_that_continues_once_gives_one_more_model_step() {
    let h = Harness::new(
        "[[hooks.on_idle]]\nname = \"tests\"\n\
         js = 'return input.continues === 0 ? { verdict: \"continue\", reason: \"tests fail\" } : { verdict: \"allow\" };'\n",
    );
    let mut agent = h.start(vec![done(), done()]);
    receive(&agent, "k1", "finish");
    settle(&mut agent).await;
    let verdicts: Vec<Verdict> = events(&agent)
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::HookVerdict(v) => Some(v.verdict),
            _ => None,
        })
        .collect();
    assert_eq!(verdicts, [Verdict::Continue, Verdict::Allow]);
    let models = events(&agent)
        .iter()
        .filter(|e| matches!(&e.kind, EventKind::StepStarted(s) if s.kind == daffy_core::log::payloads::StepKind::Model))
        .count();
    assert_eq!(models, 2);
}

#[test]
fn a_definition_whose_js_hook_does_not_compile_is_not_valid() {
    let h = Harness::bare();
    let text = format!("{}[[hooks.post_step]]\nname = \"bad\"\njs = 'return {{'\n", super::BASE);
    let Source::Invalid { errors, .. } = validate(&text, None, &h.env()) else {
        panic!("the definition is valid")
    };
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].starts_with("hooks.post_step[0].js: the JS does not compile:"), "{errors:?}");
    assert!(errors[0].ends_with("at the end of the source."), "{errors:?}");
}

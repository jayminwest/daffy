//! A tool enabled in the definition while the agent runs: the request
//! prefix (tools array, system blocks) stays byte-identical, a `system` item
//! announces the tool, and the model can call it (O17).

use std::sync::{Arc, Mutex};

use daffy_core::log::EventKind;
use daffy_core::log::payloads::{Outcome, StepKind};
use daffy_core::provider::Faux;
use serde_json::json;

use super::{Capture, Scenario, call, done};

const WITHOUT_BASH: &str = "tools.enabled = [\"read\", \"send\"]\n";
const WITH_BASH: &str = "tools.enabled = [\"read\", \"send\", \"bash\"]\n";

// spec/milestones.md M2 done-when 5.
#[test]
fn a_tool_enabled_midrun_is_announced_callable_and_leaves_the_prefix_unchanged() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let script = vec![done(), call("bash", &json!({"command": "echo enabled-ok"})), done()];
    let capture = Capture { inner: Faux::new(script), seen: seen.clone() };
    let mut m = Scenario::build(WITHOUT_BASH, "", |_, _| Arc::new(capture));
    m.send("hello");
    m.settle();

    let path = m.root.join(agentd::definition::FILE);
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, text.replace(WITHOUT_BASH, WITH_BASH)).unwrap();
    m.send("run bash");
    let did = m.settle();
    assert_eq!(did.first(), Some(&"load_definition"), "{did:?}");

    let reqs = seen.lock().unwrap().clone();
    assert_eq!(reqs.len(), 3, "three model calls");
    let (before, after) = (&reqs[0], &reqs[1]);
    assert_eq!(after.tools.get().as_bytes(), before.tools.get().as_bytes(), "tools array");
    assert!(before.tools.get().contains("\"name\":\"bash\""), "bash is in the array all along");
    assert_eq!(after.system, before.system, "system blocks");

    let envelopes = m.envelopes();
    assert!(envelopes[1].contains("Tools enabled: bash."), "{}", envelopes[1]);
    assert!(envelopes[1].contains("run bash"), "{}", envelopes[1]);

    let events = m.events();
    let bash = events
        .iter()
        .find(|e| {
            matches!(&e.kind, EventKind::StepStarted(s)
                if matches!(&s.kind, StepKind::Tool { name, .. } if name == "bash"))
        })
        .expect("the model called bash");
    let completed = events.iter().find_map(|e| match &e.kind {
        EventKind::StepCompleted(c) if e.step_id == Some(bash.seq) => Some(c),
        _ => None,
    });
    let completed = completed.expect("the bash step completed");
    assert_eq!(completed.outcome, Outcome::Ok, "{:?}", completed.output);
    m.finish();
}

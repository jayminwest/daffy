//! A `pre_step` hook blocks a `bash` call: the step is `Blocked` and the effect does not run.

use daffy_core::log::EventKind;
use daffy_core::log::payloads::{Outcome, StepKind};

use super::Scenario;

// spec/milestones.md M0 done-when 5.
#[test]
fn a_pre_step_hook_that_blocks_bash_blocks_the_call_and_the_effect() {
    let hook = "[[hooks.pre_step]]\nname = \"no-bash\"\n\
                cmd = [\"/bin/sh\", \"-c\", '''cat >/dev/null; \
                echo '{\"verdict\": \"block\", \"reason\": \"bash is not allowed\"}' ''']\n\
                match = { tools = [\"bash\"] }\n";
    let mut m = Scenario::new("hook_blocks_bash", hook);
    m.send("Run this exact command with the bash tool: touch b.txt");
    m.settle();
    assert!(!m.home().join("b.txt").exists(), "the effect ran");
    let events = m.events();
    let bash = events
        .iter()
        .find(|e| {
            matches!(&e.kind, EventKind::StepStarted(s)
                if matches!(&s.kind, StepKind::Tool { name, .. } if name == "bash"))
        })
        .expect("the model called bash");
    let completed = events.iter().find_map(|e| match &e.kind {
        EventKind::StepCompleted(c) if e.step_id == Some(bash.seq) => Some(c.outcome),
        _ => None,
    });
    assert_eq!(completed, Some(Outcome::Blocked));
    m.finish();
}

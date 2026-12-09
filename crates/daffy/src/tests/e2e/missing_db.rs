//! agentd refuses to start an agent whose `agent.db` was deleted.

use std::sync::Arc;

// spec/milestones.md M0 done-when 9.
#[test]
fn a_start_with_agent_db_deleted_exits_3() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir(root.join("home")).unwrap();
    std::fs::write(
        root.join(agentd::definition::FILE),
        format!("{}{}{}", super::BASE, super::TOOLS, super::MODEL),
    )
    .unwrap();
    let clock: Arc<dyn daffy_core::Clock> = Arc::new(daffy_core::FakeClock::default());
    agentd::init::init(root, &clock, &super::env(root, None)).unwrap_or_else(|e| panic!("{e:?}"));
    std::fs::remove_file(root.join("agent.db")).unwrap();
    let args = ["agentd", "--data", root.to_str().unwrap()];
    // The lock that `init` held can stay busy for a moment while another
    // test thread forks a process (mx-69d57e): a conflict is tried again.
    let (code, err) = (0..400)
        .map(|_| {
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let code = agentd::run(args, None, &mut out, &mut err);
            if code == agentd::exit::CONFLICT {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            (code, String::from_utf8_lossy(&err).into_owned())
        })
        .find(|(code, _)| *code != agentd::exit::CONFLICT)
        .expect("agent.db stayed locked for 2 s");
    assert_eq!(code, agentd::exit::NOT_FOUND, "{err}");
    assert!(err.contains("agent.db"), "{err}");
}

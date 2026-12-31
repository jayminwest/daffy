//! The parts of [`Subsessions`] that the loop tests (`agent/tests/children.rs`)
//! do not reach: a subagent's view of the VM, and a worktree made again.

use std::process::Command;
use std::sync::Arc;

use daffy_core::background::{FakeUnits, SubUnit, Units};
use daffy_core::tools::ToolUser;

use super::{ENDED, Subsessions, worktree};
use crate::definition::Env;

pub(super) fn env() -> Env {
    Env {
        home: std::path::PathBuf::from("/home/me"),
        hook_owners: vec![0],
        tool_user: ToolUser::Agentd,
        units: None,
        codemode: crate::codemode::Launch::Thread,
    }
}

fn start(units: &FakeUnits, name: &str, data: &std::path::Path) {
    std::fs::create_dir_all(data).unwrap();
    let unit = SubUnit {
        name: name.into(),
        data: data.to_owned(),
        user: ToolUser::Agentd,
        fleetd: None,
        machine_key: None,
        machine_name: None,
    };
    units.start_subsession(&unit).unwrap();
}

#[test]
fn a_subagent_counts_every_subsession_on_the_vm() {
    let root = tempfile::tempdir().unwrap();
    let units = Arc::new(FakeUnits::default());
    start(&units, "daffy-sub-3", &root.path().join("sub/3"));
    start(&units, "daffy-sub-lead-7", &root.path().join("children/lead/sub/7"));
    std::fs::create_dir_all(root.path().join("sub/4")).unwrap(); // Its unit is gone.
    let lead = root.path().join("children/lead");
    let subs = Subsessions::new(units.clone(), &lead, &env(), None);
    assert_eq!(subs.on_vm().unwrap(), ["3", "lead/7"]);
    assert_eq!(subs.dir(daffy_core::Seq(7)), lead.join("sub/7"));
    assert_eq!(subs.with_dirs().unwrap(), [daffy_core::Seq(7)]);
    let agent = Subsessions::new(units, root.path(), &env(), None);
    assert_eq!(agent.on_vm().unwrap(), ["3", "lead/7"]);
    assert_eq!(agent.with_dirs().unwrap(), [daffy_core::Seq(3), daffy_core::Seq(4)]);
}

// A21: a directory that cannot be read may hold a running subsession, so
// the count fails rather than comes out short.
#[test]
fn a_sub_dir_that_cannot_be_read_fails_the_count() {
    let root = tempfile::tempdir().unwrap();
    let units = Arc::new(FakeUnits::default());
    start(&units, "daffy-sub-3", &root.path().join("sub/3"));
    let lead = root.path().join("children/lead");
    std::fs::create_dir_all(&lead).unwrap();
    std::fs::write(lead.join("sub"), b"not a directory").unwrap();
    let agent = Subsessions::new(units.clone(), root.path(), &env(), None);
    let e = agent.on_vm().unwrap_err().to_string();
    assert!(e.starts_with(&format!("{}: ", lead.join("sub").display())), "{e}");
    let subs = Subsessions::new(units, &lead, &env(), None);
    let e = subs.with_dirs().unwrap_err().to_string();
    assert!(e.starts_with(&format!("{}: ", lead.join("sub").display())), "{e}");
    std::fs::remove_file(lead.join("sub")).unwrap();
    assert_eq!(agent.on_vm().unwrap(), ["3"]);
    assert_eq!(subs.with_dirs().unwrap(), []);
}

// A24: ending a subagent stops the units of its running subsessions, and
// says one whose `sub/` cannot be read; its own unit stops in either case.
#[test]
fn ending_a_subagent_stops_its_subsessions_and_says_one_it_cannot() {
    let root = tempfile::tempdir().unwrap();
    let units = Arc::new(FakeUnits::default());
    let lead = root.path().join("children/lead");
    start(&units, "daffy-sub-lead-7", &lead.join("sub/7"));
    units.start_subagent("lead", ToolUser::Agentd).unwrap();
    let subs = Subsessions::new(units.clone(), root.path(), &env(), None);
    let notes = subs.stop_subagent("lead", "done").unwrap();
    assert!(notes.is_empty(), "{notes:?}");
    assert_eq!(units.stops(), ["daffy-sub-lead-7", "daffy-child@lead.service"]);
    let ended = std::fs::read_to_string(lead.join("sub/7").join(ENDED)).unwrap();
    assert_eq!(ended, "{\"reason\":\"done\"}");
    // Its `sub/` cannot be read: a line, and its own unit stops anyway.
    std::fs::remove_dir_all(lead.join("sub")).unwrap();
    std::fs::write(lead.join("sub"), b"not a directory").unwrap();
    let notes = subs.stop_subagent("lead", "done").unwrap();
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].starts_with("its subsessions: "), "{notes:?}");
    assert_eq!(units.stops().len(), 3);
}

#[test]
fn a_worktree_that_is_there_is_used_a_taken_branch_fails_with_git_s_text_and_daffy_is_ignored() {
    let dir = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git").arg("-C").arg(dir.path()).args(args).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    };
    git(&["init", "-q"]);
    git(&[
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@example.com",
        "commit",
        "-q",
        "--allow-empty",
        "-m",
        "i",
    ]);
    // As agentd, and through a helper that does what daffy-tool-exec does
    // after its drop (macOS's temp dir is under a symlink: /var).
    let helper = ToolUser::Uid {
        uid: 901,
        gid: 901,
        exec: daffy_core::testing::tool_exec(),
        io: std::path::Path::new("/nonexistent/agentd"),
    };
    for (user, n) in [(ToolUser::Agentd, 5), (helper, 7)] {
        let (id, branch) = (format!("sub-{n}"), format!("agent/a/sub-{n}"));
        let at = worktree::dir(dir.path(), &id);
        worktree::add(user, dir.path(), &at, &branch).unwrap();
        worktree::add(user, dir.path(), &at, &branch).unwrap();
        let other = worktree::dir(dir.path(), &format!("sub-{}", n + 1));
        let e = worktree::add(user, dir.path(), &other, &branch).unwrap_err();
        assert!(
            e.starts_with(&format!("git worktree add {} -b {branch} failed: ", other.display())),
            "{e}"
        );
    }
    // The repo has no .gitignore of its own: .daffy/ ignores itself.
    assert_eq!(git(&["status", "--porcelain"]), "");
    let ignore = std::fs::read_to_string(dir.path().join(".daffy/.gitignore")).unwrap();
    assert_eq!(ignore, "*\n");
}

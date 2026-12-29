//! The "Tests" of `agentd/files.md`, one test each, plus the failures table.

use std::time::Duration;

use daffy_core::definition::RequireView;
use daffy_core::log::payloads::{
    AgentdStarted, ChangeCause, CompactionCompleted, FileHash, ModelId, Prefix,
};
use daffy_core::log::{EventKind, NewEvent};
use daffy_core::tools::{Edit, Read, ToolUser, Write};
use daffy_core::{FakeClock, Hash, Seq, Timestamp};
use serde_json::json;
use std::path::{Path, PathBuf};

use super::super::disk;
use super::{Agent, git, set_mtime};

const HOUR: i64 = 3_600_000;

#[test]
fn a_read_in_a_git_work_tree_has_the_view_and_the_header_line() {
    let mut a = Agent::new();
    let file = a.path("notes.md");
    std::fs::write(&file, "one\n").unwrap();
    git(&a.work, &["init", "-q"]);
    git(&a.work, &["add", "notes.md"]);
    git(&a.work, &["commit", "-qm", "first"]);
    let head = git(&a.work, &["rev-parse", "HEAD"]);
    set_mtime(&file, Timestamp(FakeClock::START.as_millis() - 2 * HOUR));

    let (_, out) = a.step(&Read::default(), &json!({"path": "notes.md"}));
    let out = out.unwrap();
    let view = out.view.unwrap();
    assert_eq!(view.path, file);
    assert_eq!(view.hash, FileHash::Content(Hash::of(b"one\n")));
    assert_eq!(view.size, 4);
    assert_eq!(view.mtime, (FakeClock::START.as_millis() - 2 * HOUR) * 1_000_000);
    let git_info = view.git.unwrap();
    assert_eq!((git_info.commit.as_str(), git_info.dirty), (head.as_str(), false));
    let header = out.text.lines().next().unwrap();
    assert_eq!(
        header,
        format!(
            "{} · modified 2025-12-31 22:00 +00:00 (2h ago) · git {}",
            file.display(),
            &head[..7]
        )
    );

    std::fs::write(&file, "two\n").unwrap();
    let (_, out) = a.step(&Read::default(), &json!({"path": "notes.md"}));
    assert!(out.unwrap().text.lines().next().unwrap().ends_with(" (dirty)"));
}

#[test]
fn a_file_outside_a_work_tree_has_no_git_part() {
    let mut a = Agent::new();
    std::fs::write(a.path("a.txt"), "x").unwrap();
    let (_, out) = a.step(&Read::default(), &json!({"path": "a.txt"}));
    let out = out.unwrap();
    assert_eq!(out.view.unwrap().git, None);
    assert!(!out.text.lines().next().unwrap().contains("· git"));
    let mut quiet = Agent::with(|c| c.git = false);
    std::fs::write(quiet.path("a.txt"), "x").unwrap();
    git(&quiet.work, &["init", "-q"]);
    let (_, out) = quiet.step(&Read::default(), &json!({"path": "a.txt"}));
    assert_eq!(out.unwrap().view.unwrap().git, None);
}

#[test]
fn git_runs_as_the_tool_user_and_never_as_agentd() {
    let a = Agent::new();
    let file = a.path("notes.md");
    std::fs::write(&file, "one\n").unwrap();
    git(&a.work, &["init", "-q"]);
    git(&a.work, &["add", "notes.md"]);
    git(&a.work, &["commit", "-qm", "first"]);
    let in_place = disk::git(&file, ToolUser::Agentd);
    assert!(in_place.is_some());
    // A helper that does what daffy-tool-exec does after its drop.
    let user = |exec: &'static Path| ToolUser::Uid {
        uid: 901,
        gid: 901,
        exec,
        io: Path::new("/nonexistent/agentd"),
    };
    assert_eq!(disk::git(&file, user(daffy_core::testing::tool_exec())), in_place);
    assert_eq!(disk::git(&file, user(Path::new("/nonexistent/daffy-tool-exec"))), None);
}

#[test]
fn an_edit_with_no_view_since_the_head_is_an_error_and_changes_nothing() {
    let mut a = Agent::new();
    let file = a.path("a.txt");
    std::fs::write(&file, "old").unwrap();
    let (_, out) = a.step(&Edit::default(), &json!({"path": "a.txt", "old": "old", "new": "new"}));
    let err = out.unwrap_err().0;
    assert_eq!(
        err,
        format!("you have not read {} in this context. Read it, then try again.", file.display())
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "old");
}

#[test]
fn a_bash_change_after_a_read_fails_the_edit_by_step_and_logs_file_changed_step() {
    let mut a = Agent::new();
    let file = a.path("a.txt");
    std::fs::write(&file, "alpha\n").unwrap();
    a.step(&Read::default(), &json!({"path": "a.txt"})).1.unwrap();
    let bash = a.bash();
    let (sed, out) = a.step(&bash, &json!({"command": "sed -i.bak 's/alpha/gamma/' a.txt"}));
    assert!(out.unwrap().text.ends_with("exit 0"));
    a.boundary();
    let changes = a.file_changes();
    assert_eq!(changes.len(), 1, "{changes:?}");
    let (change, step) = &changes[0];
    assert_eq!((change.cause, *step), (ChangeCause::Step, Some(sed)));
    assert_eq!(change.old_hash, Some(FileHash::Content(Hash::of(b"alpha\n"))));
    assert_eq!(change.new_hash, Some(FileHash::Content(Hash::of(b"gamma\n"))));

    let (_, out) =
        a.step(&Edit::default(), &json!({"path": "a.txt", "old": "gamma", "new": "delta"}));
    let err = out.unwrap_err().0;
    assert!(
        err.starts_with(&format!("{} changed since you last read it at ", file.display())),
        "{err}"
    );
    assert!(
        err.ends_with(&format!("(by step {sed} (bash)). Read it again, then try again.")),
        "{err}"
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "gamma\n");
    // No system item: the model ran the step.
    assert_eq!(a.system_items(), Vec::<String>::new());
    // After a new read, the edit runs.
    a.step(&Read::default(), &json!({"path": "a.txt"})).1.unwrap();
    a.step(&Edit::default(), &json!({"path": "a.txt", "old": "gamma", "new": "delta"})).1.unwrap();
    // The edit is a view: its own change is not a file_changed.
    assert_eq!(a.file_changes().len(), 1);
    a.assert_rebuild_matches();
}

#[test]
fn an_external_change_is_file_changed_external_with_one_system_item_at_the_boundary() {
    let mut a = Agent::new();
    let file = a.path("a.txt");
    std::fs::write(&file, "1").unwrap();
    a.step(&Read::default(), &json!({"path": "a.txt"})).1.unwrap();
    assert_eq!(a.boundary(), Vec::<PathBuf>::new());
    std::fs::write(&file, "22").unwrap();
    set_mtime(&file, FakeClock::START);
    assert_eq!(a.boundary(), vec![file.clone()]);
    let changes = a.file_changes();
    assert_eq!(changes.len(), 1);
    assert_eq!((changes[0].0.cause, changes[0].1), (ChangeCause::External, None));
    assert_eq!(changes[0].0.size, Some(2));
    assert_eq!(
        a.system_items(),
        vec![format!("changed outside your steps: {} (2026-01-01 00:00 +00:00)", file.display())]
    );
    // The change, its item and the item's wake_decided commit in one
    // transaction: adjacent.
    let events = a.events();
    let n = events.len();
    assert!(matches!(events[n - 3].kind, EventKind::FileChanged(_)));
    assert!(matches!(events[n - 2].kind, EventKind::InboxReceived(_)));
    assert!(matches!(events[n - 1].kind, EventKind::WakeDecided(_)));
    // The guard names the outside change.
    let (_, out) = a.step(&Edit::default(), &json!({"path": "a.txt", "old": "22", "new": "3"}));
    assert!(out.unwrap_err().0.contains("(outside your steps)"));
    // A second check finds nothing new.
    assert_eq!(a.boundary(), Vec::<PathBuf>::new());
    a.assert_rebuild_matches();
}

#[test]
fn a_change_while_agentd_is_down_is_logged_before_agentd_started() {
    let mut a = Agent::new();
    let file = a.path("a.txt");
    std::fs::write(&file, "before").unwrap();
    a.step(&Read::default(), &json!({"path": "a.txt"})).1.unwrap();
    let a_down = a.restart_after(|| std::fs::write(&file, "after").unwrap());
    let mut a = a_down;
    // Startup: files::check, then agentd_started.
    assert_eq!(a.boundary(), vec![file.clone()]);
    let started = AgentdStarted {
        binary: "agentd 0.0.0".into(),
        definition: "sha256:0123456789ab".into(),
        down_ms: 0,
        in_flight: 0,
        poisoned: 0,
    };
    a.store.append(NewEvent::new(EventKind::AgentdStarted(started))).unwrap();
    let kinds: Vec<&str> = a.events().iter().map(|e| e.kind.name()).collect();
    let changed = kinds.iter().position(|k| *k == "file_changed").unwrap();
    let start = kinds.iter().position(|k| *k == "agentd_started").unwrap();
    assert!(changed < start, "{kinds:?}");
    assert_eq!(a.file_changes()[0].0.cause, ChangeCause::External);
}

#[test]
fn a_write_that_creates_a_new_file_needs_no_view() {
    let mut a = Agent::new();
    let (_, out) = a.step(&Write::default(), &json!({"path": "new/b.txt", "content": "hi"}));
    let view = out.unwrap().view.unwrap();
    assert_eq!(view.hash, FileHash::Content(Hash::of(b"hi")));
    assert_eq!(a.tracked(), vec![a.path("new/b.txt")]);
    // The write is a view: a second write needs none.
    a.step(&Write::default(), &json!({"path": "new/b.txt", "content": "ho"})).1.unwrap();
}

#[test]
fn a_rerun_of_a_write_killed_before_step_completed_passes_the_guard() {
    let mut a = Agent::new();
    let file = a.path("a.txt");
    std::fs::write(&file, "old").unwrap();
    a.step(&Read::default(), &json!({"path": "a.txt"})).1.unwrap();
    let input = json!({"path": "a.txt", "content": "new"});
    let id = a.start(&Write::default(), &input);
    // The first attempt changed the file, then agentd was killed.
    std::fs::write(&file, "new").unwrap();
    let mut a = a.restart_after(|| ());
    let out = a.finish(&Write::default(), id, 2, &input).unwrap();
    assert_eq!(out.view.unwrap().hash, FileHash::Content(Hash::of(b"new")));
    // The rerun's view covers the change: no file_changed.
    assert_eq!(a.file_changes().len(), 0);
}

#[test]
fn with_require_view_off_an_edit_with_no_view_runs() {
    let mut a = Agent::with(|c| c.require_view = RequireView::Off);
    std::fs::write(a.path("a.txt"), "old").unwrap();
    a.step(&Edit::default(), &json!({"path": "a.txt", "old": "old", "new": "new"})).1.unwrap();
    assert_eq!(std::fs::read_to_string(a.path("a.txt")).unwrap(), "new");
}

#[test]
fn with_require_view_stale_an_edit_of_a_file_never_read_runs() {
    let mut a = Agent::with(|c| c.require_view = RequireView::Stale);
    std::fs::write(a.path("a.txt"), "old").unwrap();
    a.step(&Edit::default(), &json!({"path": "a.txt", "old": "old", "new": "new"})).1.unwrap();
    assert_eq!(std::fs::read_to_string(a.path("a.txt")).unwrap(), "new");
}

#[test]
fn with_require_view_stale_an_edit_after_a_change_is_refused_and_names_the_change() {
    let mut a = Agent::with(|c| c.require_view = RequireView::Stale);
    let file = a.path("a.txt");
    std::fs::write(&file, "alpha\n").unwrap();
    a.step(&Read::default(), &json!({"path": "a.txt"})).1.unwrap();
    let shell = a.bash();
    let (bash, out) = a.step(&shell, &json!({"command": "sed -i.bak 's/alpha/gamma/' a.txt"}));
    assert!(out.unwrap().text.ends_with("exit 0"));
    a.boundary();
    let (_, out) =
        a.step(&Edit::default(), &json!({"path": "a.txt", "old": "gamma", "new": "delta"}));
    let err = out.unwrap_err().0;
    assert!(
        err.starts_with(&format!("{} changed since you last read it at ", file.display())),
        "{err}"
    );
    assert!(
        err.ends_with(&format!("(by step {bash} (bash)). Read it again, then try again.")),
        "{err}"
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "gamma\n");
    // A read makes it current: the edit then runs.
    a.step(&Read::default(), &json!({"path": "a.txt"})).1.unwrap();
    a.step(&Edit::default(), &json!({"path": "a.txt", "old": "gamma", "new": "delta"})).1.unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "delta\n");
}

fn compaction(new_head: Seq) -> EventKind {
    let prefix = Prefix {
        definition: "sha256:0123456789ab".into(),
        model: ModelId("m".into()),
        upstream: None,
        thinking: None,
        cache_ttl: "1h".into(),
        reasoning: None,
        identity: "i".into(),
        tools: "[]".into(),
        system: None,
        plugin: None,
    };
    EventKind::CompactionCompleted(CompactionCompleted {
        started: Seq(1),
        new_head,
        prefix,
        state_version: Seq(1),
        handoff: "h".into(),
        fork_steps: 0,
        tokens: None,
    })
}

#[test]
fn a_compaction_drops_files_with_views_only_before_the_new_head() {
    let mut a = Agent::new();
    a.init_state("# state\n");
    for name in ["a.txt", "b.txt"] {
        std::fs::write(a.path(name), name).unwrap();
    }
    a.step(&Read::default(), &json!({"path": "state.md"})).1.unwrap();
    a.step(&Read::default(), &json!({"path": "a.txt"})).1.unwrap();
    let (head, _) = a.step(&Read::default(), &json!({"path": "b.txt"}));
    a.store.append(NewEvent::new(compaction(head))).unwrap();
    assert_eq!(a.tracked(), vec![a.path("b.txt"), a.path("state.md")]);
    // a.txt left the tracked set: a change to it is not an event, and an
    // edit needs a new read.
    std::fs::write(a.path("a.txt"), "changed").unwrap();
    assert_eq!(a.boundary(), Vec::<PathBuf>::new());
    let (_, out) =
        a.step(&Edit::default(), &json!({"path": "a.txt", "old": "changed", "new": "x"}));
    assert!(out.unwrap_err().0.starts_with("you have not read"));
    // state.md stays tracked, but its view is gone.
    let (_, out) =
        a.step(&Edit::default(), &json!({"path": "state.md", "old": "state", "new": "s"}));
    assert!(out.unwrap_err().0.starts_with("you have not read"));
    a.assert_rebuild_matches();
}

#[test]
fn three_files_changed_outside_at_one_boundary_make_one_system_item() {
    let mut a = Agent::new();
    let names = ["a.txt", "b.txt", "c.txt"];
    for name in names {
        std::fs::write(a.path(name), "1").unwrap();
        a.step(&Read::default(), &json!({ "path": name })).1.unwrap();
    }
    for name in names {
        std::fs::write(a.path(name), "22").unwrap();
    }
    assert_eq!(a.boundary().len(), 3);
    let items = a.system_items();
    assert_eq!(items.len(), 1, "{items:?}");
    for name in names {
        assert!(items[0].contains(&a.path(name).display().to_string()), "{}", items[0]);
    }
    assert_eq!(a.file_changes().len(), 3);
}

#[test]
fn a_tracked_path_replaced_by_a_fifo_is_gone_and_check_does_not_block() {
    let mut a = Agent::new();
    let file = a.path("a.txt");
    std::fs::write(&file, "x").unwrap();
    a.step(&Read::default(), &json!({"path": "a.txt"})).1.unwrap();
    std::fs::remove_file(&file).unwrap();
    nix::unistd::mkfifo(&file, nix::sys::stat::Mode::S_IRWXU).unwrap();
    assert_eq!(a.boundary(), vec![file.clone()]);
    let (change, _) = &a.file_changes()[0];
    assert_eq!((change.new_hash.as_ref(), change.size, change.mtime), (None, None, None));
    // The guard does not open it either.
    let (_, out) = a.step(&Edit::default(), &json!({"path": "a.txt", "old": "x", "new": "y"}));
    assert!(out.unwrap_err().0.ends_with("(fifo)"));
}

#[test]
fn a_bash_change_to_state_md_with_no_view_is_state_changed_step_with_the_text() {
    let mut a = Agent::new();
    a.init_state("# state\n");
    let bash = a.bash();
    let (id, out) =
        a.step(&bash, &json!({"command": "printf '# state\\n- new fact\\n' > state.md"}));
    out.unwrap();
    let changes = a.state_changes();
    assert_eq!(changes.len(), 2, "{changes:?}");
    let (last, step) = &changes[1];
    assert_eq!((last.cause, *step), (ChangeCause::Step, Some(id)));
    assert_eq!(last.text.as_deref(), Some("# state\n- new fact\n"));
    assert_eq!(last.hash, Hash::of(b"# state\n- new fact\n"));
    assert_eq!(a.file_changes().len(), 0);
    // The boundary finds nothing more.
    assert_eq!(a.boundary(), Vec::<PathBuf>::new());
    a.assert_rebuild_matches();
}

impl Agent {
    /// agentd stops, `while_down` runs, then agentd starts on the same DB.
    pub(super) fn restart_after(self, while_down: impl FnOnce()) -> Self {
        self.clock.advance(Duration::from_secs(60));
        while_down();
        self.restart()
    }
}

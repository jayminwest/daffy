use std::path::Path;
use std::sync::Arc;

use super::*;
use crate::log::payloads::{
    CompactionCompleted, DefinitionLoaded, FileHash, ModelId, Outcome, OutputBody, Prefix,
    StepCompleted, StepOutput, ToolOutput,
};
use crate::log::{EventKind, NewEvent, Store};
use crate::tools::FileView;
use crate::{FakeClock, Seq};

fn path(p: &Path) -> String {
    p.to_str().unwrap().to_owned()
}

/// A temp dir with `b.txt`, `a/`, `link -> b.txt`, `fifo`, mode 0640 on
/// `b.txt`; symlinks resolved, as `ls` names it.
fn tree() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::write(root.join("b.txt"), "hello\n").unwrap();
    fs::set_permissions(root.join("b.txt"), std::os::unix::fs::PermissionsExt::from_mode(0o640))
        .unwrap();
    fs::create_dir(root.join("a")).unwrap();
    std::os::unix::fs::symlink("b.txt", root.join("link")).unwrap();
    nix::unistd::mkfifo(&root.join("fifo"), nix::sys::stat::Mode::S_IRWXU).unwrap();
    (dir, root)
}

#[test]
fn ls_lists_entries_by_name_without_following_symlinks() {
    let (_dir, root) = tree();
    let l = ls(&root, LIMIT).unwrap();
    assert_eq!(l.path, path(&root));
    assert!(!l.truncated);
    let names: Vec<_> = l.entries.iter().map(|e| (e.name.as_str(), e.kind)).collect();
    assert_eq!(
        names,
        [("a", Kind::Dir), ("b.txt", Kind::File), ("fifo", Kind::Other), ("link", Kind::Symlink)]
    );
    let b = &l.entries[1];
    assert_eq!((b.size, b.mode.as_str(), b.target.as_deref()), (6, "0640", None));
    let meta = fs::metadata(root.join("b.txt")).unwrap();
    assert_eq!(b.mtime, meta.mtime() * 1_000_000_000 + meta.mtime_nsec());
    assert_eq!(l.entries[3].target.as_deref(), Some("b.txt"));
    // The link to the directory is its target.
    std::os::unix::fs::symlink(&root, root.join("a").join("up")).unwrap();
    assert_eq!(ls(&root.join("a").join("up"), LIMIT).unwrap().path, path(&root));
}

#[test]
fn ls_stops_at_the_limit_and_says_so() {
    let (_dir, root) = tree();
    let l = ls(&root, 2).unwrap();
    assert!(l.truncated);
    let names: Vec<_> = l.entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["a", "b.txt"]);
    assert!(!ls(&root, 4).unwrap().truncated);
}

#[test]
fn a_path_that_is_not_there_or_the_wrong_kind_has_a_stable_code() {
    let (_dir, root) = tree();
    let code = |r: Result<(), FilesError>| r.unwrap_err().code();
    assert_eq!(code(ls(&root.join("none"), LIMIT).map(drop)), "not_found");
    assert_eq!(code(ls(&root.join("b.txt").join("x"), LIMIT).map(drop)), "not_found");
    assert_eq!(code(ls(&root.join("b.txt"), LIMIT).map(drop)), "invalid");
    assert_eq!(code(cat(&root.join("a"), MAX).map(drop)), "invalid");
    // A FIFO is refused at once: nothing writes to it, and cat does not wait.
    assert_eq!(code(cat(&root.join("fifo"), MAX).map(drop)), "invalid");
    assert_eq!(code(ls(Path::new("relative/x"), LIMIT).map(drop)), "invalid");
    let e = cat(&root.join("none"), MAX).unwrap_err();
    assert_eq!(e.to_string(), format!("{}/none does not exist", path(&root)));
    assert!(e.hint().is_some());
}

#[test]
fn a_path_is_base64_so_a_shell_word_in_it_is_part_of_the_path() {
    let p = "/home/agent/'; rm -rf /'";
    let b64 = encode(p);
    assert!(b64.bytes().all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b)), "{b64}");
    assert_eq!(decode(&b64).unwrap(), PathBuf::from(p));
    assert_eq!(ls(&decode(&b64).unwrap(), LIMIT).unwrap_err().code(), "not_found");
    assert!(matches!(decode("not base64!"), Err(FilesError::BadPath(_))));
    assert!(matches!(decode(&encode("x/y")), Err(FilesError::BadPath(_))));
    assert!(matches!(decode(&encode("")), Err(FilesError::BadPath(_))));
    assert!(matches!(decode(&encode("/a\0b")), Err(FilesError::BadPath(_))));
    assert_eq!(decode(&encode("~/x")).unwrap(), PathBuf::from("~/x"));
}

#[test]
fn a_tilde_is_the_home_of_the_user_that_runs_it() {
    let home = home().unwrap().canonicalize().unwrap();
    assert_eq!(ls(Path::new("~"), 1).unwrap().path, path(&home));
    // One rule, for `daffy files` and for the agent's tools.
    assert_eq!(expand(Path::new("~/x"), &home), home.join("x"));
}

#[test]
fn a_leading_tilde_is_the_home_it_is_given_and_never_a_directory() {
    let home = Path::new("/home/agent");
    assert_eq!(expand(Path::new("~/notes.md"), home), PathBuf::from("/home/agent/notes.md"));
    assert_eq!(expand(Path::new("~"), home), PathBuf::from("/home/agent"));
    assert_eq!(expand(Path::new("/tmp/x"), home), PathBuf::from("/tmp/x"));
    assert_eq!(expand(Path::new("a/b"), home), PathBuf::from("a/b"));
    // Not a `~` directory under the workdir: the workdir join agentd made of
    // it before, which no view or `daffy files` answer ever names.
    assert_ne!(expand(Path::new("~/notes.md"), home), home.join("~").join("notes.md"));
}

#[test]
fn a_tilde_path_names_the_same_file_for_a_tool_and_for_daffy_files() {
    let (_dir, root) = tree();
    // `~` is the home `daffy files` resolves it to, so the file is the one
    // the view's path names, symlinks resolved (`agentd/files.md`).
    let c = cat(&expand(Path::new("~/b.txt"), &root), MAX).unwrap();
    assert_eq!(c.path, path(&root.join("b.txt")));
    // The view the tracker records is that path: the page's mark finds it.
    let v = view(&c.path, FileHash::Content(c.sha256.clone()), c.size, c.mtime);
    assert_eq!(mark(&v, c.size, c.mtime, Some(&c.sha256)), Mark::Current);
    // A definition's `~` is the same home, so its workdir and state.md are
    // the page's shortcuts too.
    assert_eq!(expand(Path::new("~"), &root), root);
}

#[test]
fn cat_gives_the_text_and_the_hash_of_the_whole_file() {
    let (_dir, root) = tree();
    let c = cat(&root.join("link"), MAX).unwrap();
    assert_eq!(c.path, path(&root.join("b.txt")));
    assert_eq!((c.size, c.binary, c.truncated), (6, false, false));
    assert_eq!(c.text.as_deref(), Some("hello\n"));
    assert_eq!(c.sha256, Hash::of(b"hello\n"));
    assert_eq!(c.mtime, ls(&root, LIMIT).unwrap().entries[1].mtime);

    // Cut inside the two bytes of "é": the half character is left out.
    fs::write(root.join("long.txt"), "abé-end").unwrap();
    let c = cat(&root.join("long.txt"), 3).unwrap();
    assert_eq!((c.size, c.truncated, c.text.as_deref()), (8, true, Some("ab")));
    assert_eq!(c.sha256, Hash::of("abé-end".as_bytes()));
    // A file bigger than one read is hashed whole.
    let big = vec![b'x'; 200_000];
    fs::write(root.join("big"), &big).unwrap();
    let c = cat(&root.join("big"), 10).unwrap();
    assert_eq!(
        (c.size, c.text.as_deref(), c.sha256),
        (200_000, Some("xxxxxxxxxx"), Hash::of(&big))
    );
}

#[test]
fn a_nul_or_bad_utf8_is_binary_with_no_text() {
    let (_dir, root) = tree();
    for (name, bytes) in [("nul", &b"a\0b"[..]), ("latin1", &b"caf\xe9!"[..])] {
        fs::write(root.join(name), bytes).unwrap();
        let c = cat(&root.join(name), MAX).unwrap();
        assert_eq!((c.binary, c.text), (true, None), "{name}");
    }
    let doc = serde_json::to_value(cat(&root.join("nul"), MAX).unwrap()).unwrap();
    assert_eq!(doc["text"], serde_json::Value::Null);
    assert_eq!(doc["git"], serde_json::Value::Null);
}

/// Runs git in `dir` with a fixed identity and no signing.
fn git_in(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn cat_names_the_head_commit_and_whether_the_file_differs() {
    let (_dir, root) = tree();
    git_in(&root, &["init", "-q"]);
    git_in(&root, &["add", "b.txt"]);
    git_in(&root, &["commit", "-qm", "one"]);
    let c = cat(&root.join("b.txt"), MAX).unwrap();
    let git = c.git.unwrap();
    assert_eq!((git.commit.len(), git.dirty), (40, false));
    fs::write(root.join("b.txt"), "changed\n").unwrap();
    assert!(cat(&root.join("b.txt"), MAX).unwrap().git.unwrap().dirty);
}

fn view(path: &str, hash: FileHash, size: u64, mtime: i64) -> FileView {
    FileView { path: path.into(), hash, size, mtime, git: None }
}

#[test]
fn a_view_is_current_while_the_file_is_as_it_saw_it() {
    let h = Hash::of(b"a");
    let v = view("/f", FileHash::Content(h.clone()), 1, 10);
    assert_eq!(mark(&v, 1, 10, None), Mark::Current);
    assert_eq!(mark(&v, 1, 11, None), Mark::Stale);
    assert_eq!(mark(&v, 1, 11, Some(&h)), Mark::Current, "the content decides when known");
    assert_eq!(mark(&v, 1, 10, Some(&Hash::of(b"b"))), Mark::Stale);
    let big = view("/f", FileHash::SizeMtime { size: 9, mtime: 10 }, 9, 10);
    assert_eq!(mark(&big, 9, 10, Some(&h)), Mark::Current);
    assert_eq!(mark(&big, 9, 12, Some(&h)), Mark::Stale);
    assert_eq!((Mark::Current.as_str(), Mark::Stale.as_str()), ("current", "stale"));
}

fn read_step(path: &str, bytes: &[u8]) -> NewEvent {
    NewEvent::new(EventKind::StepCompleted(StepCompleted {
        outcome: Outcome::Ok,
        output: StepOutput::Tool(ToolOutput {
            body: OutputBody::Text { text: "x".into() },
            is_error: false,
            view: Some(view(path, FileHash::Content(Hash::of(bytes)), 1, 1)),
            blocked_by: None,
        }),
        duration_ms: 1,
        verified: false,
    }))
}

#[test]
fn the_context_has_the_last_view_of_each_file_and_the_definitions_paths() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("pm.db");
    assert_eq!(context(&file).unwrap(), Context::default());
    let mut log = Store::create(&file, "pm", Arc::new(FakeClock::default())).unwrap();
    log.append(read_step("/w/a", b"1")).unwrap();
    log.append(read_step("/w/b", b"1")).unwrap();
    log.append(read_step("/w/a", b"2")).unwrap();
    let def = "name = \"pm\"\nidentity = \"i\"\nmodel = \"m\"\nprovider.upstream = \"x\"\n\
               tools.workdir = \"/w\"\nstate.path = \"notes/s.md\"\n";
    let loaded = DefinitionLoaded { version: "v1".into(), text: def.into() };
    log.append(NewEvent::new(EventKind::DefinitionLoaded(loaded))).unwrap();
    let c = context(&file).unwrap();
    assert_eq!(c.views.keys().collect::<Vec<_>>(), ["/w/a", "/w/b"]);
    assert_eq!(c.views["/w/a"].hash, FileHash::Content(Hash::of(b"2")));
    // Each view's seq: the step that saw it last.
    assert_eq!(c.seen.values().copied().collect::<Vec<_>>(), [Seq(3), Seq(2)]);
    assert_eq!((c.workdir.as_deref(), c.state.as_deref()), (Some("/w"), Some("/w/notes/s.md")));
    // A compaction with its head at the last view of a: b leaves the context.
    log.append(NewEvent::new(EventKind::CompactionCompleted(compacted(Seq(3))))).unwrap();
    let c = context(&file).unwrap();
    assert_eq!(c.views.keys().collect::<Vec<_>>(), ["/w/a"]);
}

fn compacted(new_head: Seq) -> CompactionCompleted {
    CompactionCompleted {
        started: new_head,
        new_head,
        prefix: Prefix {
            definition: "v1".into(),
            model: ModelId("m".into()),
            upstream: None,
            thinking: None,
            cache_ttl: "1h".into(),
            reasoning: None,
            identity: "pm".into(),
            tools: "[]".into(),
            system: None,
            plugin: None,
        },
        state_version: new_head,
        handoff: "h".into(),
        fork_steps: 0,
        tokens: None,
    }
}

//! `read`, `write` and `edit`.

use std::os::unix::fs::MetadataExt as _;

use serde_json::json;

use super::{Fixture, Refusing};
use crate::Hash;
use crate::log::payloads::FileHash;
use crate::tools::ToolUser;
use crate::tools::{Edit, Files as _, Output, PlainFiles, Read, Tool, VerifyResult, Write};

#[test]
fn a_read_of_a_3_line_file_numbers_each_line_in_6_columns_and_a_tab() {
    let fx = Fixture::with_files(Box::new(Refusing));
    std::fs::write(fx.path("a.txt"), "one\ntwo\nthree\n").unwrap();
    let out = fx.run(&Read::default(), &json!({"path": "a.txt"})).unwrap();
    let path = fx.path("a.txt").canonicalize().unwrap();
    let want = format!("{} · tracked\n     1\tone\n     2\ttwo\n     3\tthree", path.display());
    assert_eq!(out.text, want);
    let view = out.view.unwrap();
    assert_eq!(
        (view.path, view.size, view.hash),
        (path, 14, FileHash::Content(Hash::of(b"one\ntwo\nthree\n")))
    );
}

#[test]
fn read_takes_offset_and_limit_in_lines() {
    let fx = Fixture::new();
    std::fs::write(fx.path("a.txt"), "1\n2\n3\n4\n5").unwrap();
    let out = fx.run(&Read::default(), &json!({"path": "a.txt", "offset": 2, "limit": 2})).unwrap();
    assert!(out.text.ends_with("\n     2\t2\n     3\t3"), "{}", out.text);
    let err = fx.run(&Read::default(), &json!({"path": "a.txt", "offset": 9})).unwrap_err();
    assert!(err.0.starts_with("offset 9 is past the end of"), "{err}");
    std::fs::write(fx.path("empty"), "").unwrap();
    assert_eq!(
        fx.run(&Read::default(), &json!({"path": "empty"})).unwrap().text.lines().count(),
        1
    );
}

#[test]
fn a_read_of_a_fifo_is_an_error_and_does_not_block() {
    let fx = Fixture::new();
    let fifo = fx.path("pipe");
    nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::S_IRWXU).unwrap();
    let err = fx.run(&Read::default(), &json!({"path": "pipe"})).unwrap_err();
    assert_eq!(err.0, format!("{} is not a text file (fifo)", fifo.display()));
    let edit =
        fx.run(&Edit::default(), &json!({"path": "pipe", "old": "a", "new": "b"})).unwrap_err();
    assert!(edit.0.ends_with("(fifo)"), "{edit}");
}

#[test]
fn read_refuses_directories_binary_and_missing_files() {
    let fx = Fixture::new();
    std::fs::create_dir(fx.path("d")).unwrap();
    std::fs::write(fx.path("bin"), b"a\0b").unwrap();
    std::fs::write(fx.path("latin1"), b"caf\xe9").unwrap();
    let err = |p: &str| fx.run(&Read::default(), &json!({"path": p})).unwrap_err().0;
    assert!(err("d").ends_with("is not a text file (directory)"));
    assert!(err("bin").ends_with("is not a text file (binary)"));
    assert!(err("latin1").ends_with("is not a text file (binary)"));
    assert!(err("nope").contains("nope does not exist. Check the path"));
}

#[test]
fn an_absolute_path_is_used_as_it_is() {
    let fx = Fixture::new();
    let other = tempfile::tempdir().unwrap();
    let abs = other.path().join("x.txt");
    std::fs::write(&abs, "hi").unwrap();
    let out = fx.run(&Read::default(), &json!({"path": abs.to_str().unwrap()})).unwrap();
    assert!(out.text.ends_with("     1\thi"));
}

#[test]
fn a_tilde_path_is_under_the_tool_users_home_not_the_workdir() {
    let fx = Fixture::new();
    let at = ToolUser::Agentd.home().join(".daffy-no-such-file");
    let err = fx.run(&Read::default(), &json!({"path": "~/.daffy-no-such-file"})).unwrap_err().0;
    assert!(err.starts_with(format!("{} ", at.display()).as_str()), "{err}");
}

#[test]
fn write_creates_parents_and_reports_the_bytes() {
    let fx = Fixture::new();
    let out = fx.run(&Write::default(), &json!({"path": "a/b/c.txt", "content": "héllo"})).unwrap();
    let path = fx.path("a/b/c.txt");
    assert_eq!(out.text, format!("wrote 6 bytes to {}", path.display()));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "héllo");
    assert_eq!(out.view.unwrap().hash, FileHash::Content(Hash::of("héllo".as_bytes())));
}

#[test]
fn a_kill_during_write_leaves_the_old_or_the_new_content() {
    // A kill before the rename leaves only a temp file: the target keeps its
    // old content. The rename swaps the whole file: a new inode, never a
    // file truncated in place. A temp file a killed attempt left behind
    // does not change the target.
    use std::os::unix::fs::PermissionsExt as _;
    let fx = Fixture::new();
    let path = fx.path("f.txt");
    std::fs::write(&path, "old content").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
    let before = std::fs::metadata(&path).unwrap().ino();
    std::fs::write(fx.path(".f.txt.daffy-7-1.tmp"), "half writ").unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "old content");
    fx.run(&Write::default(), &json!({"path": "f.txt", "content": "new content"})).unwrap();
    let meta = std::fs::metadata(&path).unwrap();
    assert_ne!(meta.ino(), before, "replaced by rename");
    assert_eq!(meta.permissions().mode() & 0o777, 0o640, "keeps permissions");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "new content");
    let left: Vec<_> = std::fs::read_dir(fx.workdir()).unwrap().collect();
    assert_eq!(left.len(), 1, "no temp file left");
}

#[test]
fn write_through_a_symlink_changes_the_target_and_keeps_the_link() {
    let fx = Fixture::new();
    std::fs::write(fx.path("target.txt"), "old").unwrap();
    std::os::unix::fs::symlink(fx.path("target.txt"), fx.path("link")).unwrap();
    fx.run(&Write::default(), &json!({"path": "link", "content": "new"})).unwrap();
    assert_eq!(std::fs::read_to_string(fx.path("target.txt")).unwrap(), "new");
    assert!(std::fs::symlink_metadata(fx.path("link")).unwrap().file_type().is_symlink());
    // A link whose target cannot be reached is an error, not a new file.
    std::os::unix::fs::symlink(fx.path("gone/x"), fx.path("dangling")).unwrap();
    let e = fx.run(&Write::default(), &json!({"path": "dangling", "content": "x"})).unwrap_err();
    assert!(e.0.contains("dangling does not exist"), "{e}");
    assert!(std::fs::symlink_metadata(fx.path("dangling")).unwrap().file_type().is_symlink());
}

#[test]
fn write_and_edit_run_the_guard_first() {
    let fx = Fixture::with_files(Box::new(Refusing));
    std::fs::write(fx.path("f.txt"), "keep").unwrap();
    let w = fx.run(&Write::default(), &json!({"path": "f.txt", "content": "x"})).unwrap_err();
    assert!(w.0.starts_with("you have not read"), "{w}");
    let e =
        fx.run(&Edit::default(), &json!({"path": "f.txt", "old": "keep", "new": "x"})).unwrap_err();
    assert!(e.0.starts_with("you have not read"), "{e}");
    assert_eq!(std::fs::read_to_string(fx.path("f.txt")).unwrap(), "keep");
    assert!(fx.run(&Write::default(), &json!({"path": "/", "content": "x"})).is_err());
}

#[test]
fn edit_with_old_that_occurs_twice_is_an_error_and_the_file_does_not_change() {
    let fx = Fixture::new();
    std::fs::write(fx.path("f.txt"), "a x a").unwrap();
    let err =
        fx.run(&Edit::default(), &json!({"path": "f.txt", "old": "a", "new": "b"})).unwrap_err();
    let shown = fx.path("f.txt");
    assert_eq!(
        err.0,
        format!(
            "2 matches for old in {}. Give more context so that old occurs once.",
            shown.display()
        )
    );
    assert_eq!(std::fs::read_to_string(&shown).unwrap(), "a x a");
    let none =
        fx.run(&Edit::default(), &json!({"path": "f.txt", "old": "zz", "new": "b"})).unwrap_err();
    assert!(none.0.starts_with("0 matches"));
    let empty =
        fx.run(&Edit::default(), &json!({"path": "f.txt", "old": "", "new": "b"})).unwrap_err();
    assert!(empty.0.starts_with("old is empty"));
}

#[test]
fn edit_replaces_the_one_match() {
    let fx = Fixture::new();
    std::fs::write(fx.path("f.txt"), "fn a() {}\nfn b() {}\n").unwrap();
    let out =
        fx.run(&Edit::default(), &json!({"path": "f.txt", "old": "fn b", "new": "fn c"})).unwrap();
    assert_eq!(out.text, format!("edited {}", fx.path("f.txt").display()));
    assert_eq!(std::fs::read_to_string(fx.path("f.txt")).unwrap(), "fn a() {}\nfn c() {}\n");
    assert!(out.view.is_some());
}

#[test]
fn edit_verify_asks_the_file_whether_the_edit_happened() {
    let fx = Fixture::new();
    let v = |old: &str, new: &str| {
        Edit::default().verify(&json!({"path": "f.txt", "old": old, "new": new}), &fx.ctx())
    };
    std::fs::write(fx.path("f.txt"), "alpha beta").unwrap();
    assert!(matches!(v("gamma", "beta"), VerifyResult::Happened(Output { view: Some(_), .. })));
    assert_eq!(v("alpha", "zeta"), VerifyResult::NotHappened);
    assert_eq!(v("gamma", "zeta"), VerifyResult::CannotTell);
    // new contains old: old stays present after the edit.
    assert_eq!(v("beta", "beta two"), VerifyResult::NotHappened);
    std::fs::write(fx.path("f.txt"), "alpha beta two").unwrap();
    assert_eq!(v("beta", "beta two"), VerifyResult::CannotTell);
    assert_eq!(
        Edit::default().verify(&json!({"path": "missing", "old": "a", "new": "b"}), &fx.ctx()),
        VerifyResult::CannotTell
    );
    assert_eq!(Edit::default().verify(&json!({}), &fx.ctx()), VerifyResult::CannotTell);
    assert_eq!(Read::default().verify(&json!({}), &fx.ctx()), VerifyResult::CannotTell);
}

#[test]
fn plain_files_views_without_a_guard() {
    let fx = Fixture::new();
    std::fs::write(fx.path("f"), "x").unwrap();
    let view = PlainFiles.view(&fx.path("f"), crate::Seq(1)).unwrap();
    assert_eq!(PlainFiles.header(&view), view.path.display().to_string());
    assert!(view.mtime > 0 && view.git.is_none());
    assert!(PlainFiles.view(&fx.path("missing"), crate::Seq(1)).is_err());
    assert_eq!(PlainFiles.guard(&fx.path("f"), None), Ok(()));
    let json = serde_json::to_value(&view).unwrap();
    assert_eq!(crate::wire::null_path(&json), None);
}

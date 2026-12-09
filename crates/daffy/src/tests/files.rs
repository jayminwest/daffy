//! `daffy files` (`fleetd/dashboard.md`, "Files"): the disk only, with no
//! agentd and no fleetd, as fleetd runs it through `daffy-exe-api`.

use std::path::{Path, PathBuf};

use daffy_core::Hash;
use daffy_core::files::encode;

use super::{daffy, json, path};
use crate::output::exit;

/// A directory with `notes.md`, `sub/` and `link -> notes.md`; symlinks
/// resolved.
fn tree() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::write(root.join("notes.md"), "one\ntwo\n").unwrap();
    std::fs::create_dir(root.join("sub")).unwrap();
    std::os::unix::fs::symlink("notes.md", root.join("link")).unwrap();
    (dir, root)
}

fn b64(p: &Path) -> String {
    encode(path(p))
}

#[test]
fn ls_by_base64_answers_the_entries_in_the_envelope_with_no_agentd() {
    let (_dir, root) = tree();
    // --data names no agentd: files never looks.
    let r = daffy(&["--json", "--data", "/nonexistent", "files", "ls", "--path-b64", &b64(&root)]);
    assert_eq!(r.code, exit::OK, "{}", r.out);
    let doc = json(&r);
    assert_eq!((doc["success"].as_bool(), doc["command"].as_str()), (Some(true), Some("files ls")));
    assert_eq!(doc["path"], path(&root));
    assert_eq!(doc["truncated"], false);
    let entries = doc["entries"].as_array().unwrap();
    let names: Vec<_> = entries.iter().map(|e| e["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["link", "notes.md", "sub"]);
    assert_eq!(entries[0]["kind"], "symlink");
    assert_eq!(entries[0]["target"], "notes.md");
    assert_eq!(entries[1]["size"], 8);
    assert!(entries[1]["mtime"].as_i64().unwrap() > 0 && entries[1]["mode"].is_string());

    let r = daffy(&["files", "ls", path(&root), "--limit", "1"]);
    assert_eq!(r.code, exit::OK, "{}", r.err);
    assert!(r.out.ends_with("  link -> notes.md\n"), "{}", r.out);
    assert_eq!(r.out.lines().count(), 1);
    assert!(r.err.contains("has more than 1 entries"), "{}", r.err);
    let r = daffy(&["files", "ls", path(&root)]);
    assert!(r.out.contains("  sub/\n") || r.out.ends_with("  sub/\n"), "{}", r.out);
}

#[test]
fn cat_answers_the_text_its_hash_and_whether_it_was_cut() {
    let (_dir, root) = tree();
    let doc = json(&daffy(&["--json", "files", "cat", "--path-b64", &b64(&root.join("link"))]));
    assert_eq!(doc["command"], "files cat");
    assert_eq!(doc["path"], path(&root.join("notes.md")));
    assert_eq!(doc["text"], "one\ntwo\n");
    assert_eq!(doc["sha256"], Hash::of(b"one\ntwo\n").as_str());
    assert_eq!((doc["binary"].as_bool(), doc["truncated"].as_bool()), (Some(false), Some(false)));
    assert!(doc.get("git").is_some(), "git is null, not missing: {doc}");

    let r = daffy(&["--json", "files", "cat", path(&root.join("notes.md")), "--max", "3"]);
    let doc = json(&r);
    assert_eq!((doc["text"].as_str(), doc["truncated"].as_bool()), (Some("one"), Some(true)));
    assert_eq!(doc["size"], 8);
    assert_eq!(r.err, "", "--json: no warning outside the envelope");

    let r = daffy(&["files", "cat", path(&root.join("notes.md"))]);
    assert_eq!((r.code, r.out.as_str()), (exit::OK, "one\ntwo\n"));
    std::fs::write(root.join("bin"), b"\0\x01").unwrap();
    let r = daffy(&["files", "cat", path(&root.join("bin"))]);
    assert!(r.out.contains(": binary, 2 bytes, sha256:"), "{}", r.out);
}

#[test]
fn a_path_with_shell_words_is_one_path_that_is_not_found() {
    let (_dir, root) = tree();
    let evil = format!("{}/'; rm -rf /'", path(&root));
    let r = daffy(&["--json", "files", "ls", "--path-b64", &encode(&evil)]);
    assert_eq!(r.code, exit::NOT_FOUND, "{}", r.out);
    let doc = json(&r);
    assert_eq!((doc["success"].as_bool(), doc["code"].as_str()), (Some(false), Some("not_found")));
    assert_eq!(doc["error"], format!("{evil} does not exist"));
    assert!(doc["hint"].is_string());
    assert!(root.join("notes.md").exists());
}

#[test]
fn a_wrong_path_or_kind_is_invalid_and_no_path_is_usage() {
    let (_dir, root) = tree();
    for args in [
        vec!["files", "ls", "relative"],
        vec!["files", "ls", "--path-b64", "%%%"],
        vec!["files", "ls", path(&root.join("notes.md"))],
        vec!["files", "cat", path(&root.join("sub"))],
    ] {
        let r = daffy(&args);
        assert_eq!(r.code, exit::INVALID, "{args:?}: {}", r.err);
        assert!(r.err.starts_with("✗ "), "{}", r.err);
    }
    assert_eq!(daffy(&["files", "ls"]).code, exit::USAGE);
    let r = daffy(&["files", "ls", "/x", "--path-b64", "eA=="]);
    assert_eq!(r.code, exit::USAGE, "{}", r.err);
}

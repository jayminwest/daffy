//! The pre-push hook (`scripts/hooks/pre-push`) that check:ci-parity holds
//! to `check-all --linux`: when it gates a push and when it refuses one.

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use super::{HOOK, LINUX};

/// A scratch repository whose `origin/main` is one commit of code, with
/// a fake `cargo` that records its arguments in `ran`.
struct Repo {
    dir: std::path::PathBuf,
    base: String,
}

impl Repo {
    fn new(name: &str) -> Repo {
        let dir =
            std::env::temp_dir().join(format!("daffy-pre-push-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        let cargo = dir.join("bin/cargo");
        std::fs::write(&cargo, "#!/bin/sh\necho \"$@\" > \"$(dirname \"$0\")/../ran\"\n").unwrap();
        std::fs::set_permissions(&cargo, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::create_dir(dir.join("repo")).unwrap();
        let mut repo = Repo { dir, base: String::new() };
        repo.git(&["init", "-q"]);
        repo.base = repo.commit("src.rs");
        repo.git(&["update-ref", "refs/remotes/origin/main", &repo.base]);
        repo
    }

    fn command(&self, program: &Path) -> std::process::Command {
        let mut cmd = std::process::Command::new(program);
        for (k, _) in std::env::vars().filter(|(k, _)| k.starts_with("GIT_")) {
            cmd.env_remove(k);
        }
        let path = std::env::var("PATH").unwrap_or_default();
        cmd.env("PATH", format!("{}:{path}", self.dir.join("bin").display()))
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .current_dir(self.dir.join("repo"));
        cmd
    }

    fn git(&self, args: &[&str]) -> String {
        let out = self
            .command(Path::new("git"))
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    /// Commits a change to each of `files`; returns the commit.
    fn commit(&self, files: &str) -> String {
        for f in files.split(' ') {
            let path = self.dir.join("repo").join(f);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let old = std::fs::read_to_string(&path).unwrap_or_default();
            std::fs::write(&path, old + "x\n").unwrap();
        }
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", files]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// Runs the hook for a push of `refs` (`<local sha> <remote sha>`
    /// each); returns the fake cargo's arguments, or None if no gates ran,
    /// or the hook's stderr if it refused the push.
    fn push(&self, refs: &[(&str, &str)]) -> Result<Option<String>, String> {
        use std::io::Write as _;
        let _ = std::fs::remove_file(self.dir.join("ran"));
        let hook = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(HOOK);
        let mut child = self
            .command(&hook)
            .args(["origin", "https://example.com/r.git"])
            .stdin(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        for (local, remote) in refs {
            writeln!(stdin, "refs/heads/main {local} refs/heads/main {remote}").unwrap();
        }
        drop(stdin);
        let out = child.wait_with_output().unwrap();
        let ran = std::fs::read_to_string(self.dir.join("ran")).ok();
        if !out.status.success() {
            assert_eq!(ran, None, "gates ran for a refused push");
            return Err(String::from_utf8_lossy(&out.stderr).into_owned());
        }
        Ok(ran.map(|s| s.trim().to_owned()))
    }
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

const ZERO: &str = "0000000000000000000000000000000000000000";

#[test]
fn the_pre_push_hook_skips_a_push_of_only_tracker_commits() {
    let repo = Repo::new("tracker");
    repo.commit(".seeds/issues.jsonl");
    let head = repo.commit(".seeds/plans.jsonl .seeds/issues.jsonl");
    assert_eq!(repo.push(&[(&head, &repo.base)]), Ok(None));
    assert_eq!(repo.push(&[(ZERO, &repo.base)]), Ok(None), "a deleted ref");
    assert_eq!(repo.push(&[(&repo.base, ZERO)]), Ok(None), "a new ref at a pushed commit");
    std::fs::write(repo.dir.join("repo/src.rs"), "dirty\n").unwrap();
    assert_eq!(repo.push(&[(&head, &repo.base)]), Ok(None), "ungated, so may be dirty");
}

#[test]
fn the_pre_push_hook_gates_a_push_with_any_other_commit() {
    let repo = Repo::new("code");
    repo.commit("src.rs");
    let head = repo.commit(".seeds/issues.jsonl");
    let gates = Ok(Some(LINUX.trim_start_matches("cargo ").to_owned()));
    assert_eq!(repo.push(&[(&head, &repo.base)]), gates);
    assert_eq!(repo.push(&[(ZERO, &repo.base), (&head, ZERO)]), gates, "a new ref");
    repo.git(&["tag", "-a", "-m", "t", "v1"]);
    let tag = repo.git(&["rev-parse", "v1"]);
    assert_eq!(repo.push(&[(&tag, ZERO)]), gates, "an annotated tag of HEAD");
    std::fs::write(repo.dir.join("repo/.seeds/issues.jsonl"), "dirty\n").unwrap();
    std::fs::write(repo.dir.join("repo/.seeds/new.jsonl"), "new\n").unwrap();
    assert_eq!(repo.push(&[(&head, &repo.base)]), gates, "tracker changes not in HEAD");
}

#[test]
fn the_pre_push_hook_refuses_to_gate_a_sha_that_is_not_head() {
    let repo = Repo::new("not-head");
    let pushed = repo.commit("src.rs");
    let head = repo.commit("lib.rs");
    let err = repo.push(&[(&pushed, &repo.base)]).unwrap_err();
    assert!(err.contains(&format!("refs/heads/main is {}, not HEAD", &pushed[..12])), "{err}");
    assert!(repo.push(&[(&head, &repo.base), (&pushed, ZERO)]).is_err(), "one of two refs");
    repo.git(&["checkout", "-q", &pushed]);
    assert!(repo.push(&[(&pushed, &repo.base)]).unwrap().is_some(), "checked out");
}

#[test]
fn the_pre_push_hook_refuses_to_gate_a_checkout_with_changes_not_in_head() {
    let repo = Repo::new("dirty");
    let head = repo.commit("src.rs");
    let tree = repo.dir.join("repo");
    std::fs::write(tree.join("src.rs"), "edited\n").unwrap();
    let err = repo.push(&[(&head, &repo.base)]).unwrap_err();
    assert!(err.contains("changes not in HEAD"), "{err}");
    repo.git(&["add", "src.rs"]);
    assert!(repo.push(&[(&head, &repo.base)]).is_err(), "a staged change");
    repo.git(&["reset", "-q", "--hard"]);
    std::fs::write(tree.join("new.rs"), "new\n").unwrap();
    assert!(repo.push(&[(&head, &repo.base)]).is_err(), "an untracked file");
    std::fs::remove_file(tree.join("new.rs")).unwrap();
    assert!(repo.push(&[(&head, &repo.base)]).unwrap().is_some(), "clean again");
}

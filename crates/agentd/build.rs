// Sets `DAFFY_COMMIT` for `agentd --version` and `agentd_started`: the
// build's commit, 12 hex digits (`agentd/vm.md`, "Deploy"). The Nix build
// has no `.git`, so the flake passes `DAFFY_COMMIT`; a cargo build in a
// checkout asks git; anything else is `unknown`.

use std::path::Path;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-env-changed=DAFFY_COMMIT");
    let commit = std::env::var("DAFFY_COMMIT")
        .ok()
        .filter(|c| !c.is_empty())
        .or_else(git_commit)
        .unwrap_or_else(|| "unknown".to_owned());
    println!("cargo:rustc-env=DAFFY_COMMIT={commit}");
}

/// `HEAD` as 12 hex digits. Reruns when `HEAD` or the branch it names
/// moves.
fn git_commit() -> Option<String> {
    let commit = git(&["rev-parse", "--short=12", "HEAD"])?;
    for file in ["HEAD", "packed-refs"] {
        watch(&git(&["rev-parse", "--git-path", file])?);
    }
    if let Some(branch) = git(&["symbolic-ref", "-q", "HEAD"]) {
        watch(&git(&["rev-parse", "--git-path", &branch])?);
    }
    Some(commit)
}

/// A file that changes the commit. A missing one would rerun every build.
fn watch(path: &str) {
    if Path::new(path).exists() {
        println!("cargo:rerun-if-changed={path}");
    }
}

/// The trimmed stdout of a successful `git` run in this crate, if any.
fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    let text = text.trim();
    (out.status.success() && !text.is_empty()).then(|| text.to_owned())
}

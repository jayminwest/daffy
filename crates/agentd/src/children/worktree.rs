//! A child's git worktree (`core/children.md`, "Tools", A12): `git worktree
//! add <tools.workdir>/.daffy/worktrees/<id> -b agent/<parent>/<id>`, run as
//! the tool user (mx-31b016), so the child edits its own checkout. agentd
//! itself never enters `tools.workdir`: it may be closed to all but the
//! tool user (a clone is `0700` under the unit's `UMask`). `.daffy/` holds
//! a `.gitignore` of `*`, so the parent repo's `git status` never lists
//! the worktrees, whatever the repo's own `.gitignore` says.

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt as _;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};

use daffy_core::tools::ToolUser;

/// The worktree of child `id` (`sub-<step_id>`) under `workdir`.
#[must_use]
pub fn dir(workdir: &Path, id: &str) -> PathBuf {
    workdir.join(DIR).join("worktrees").join(id)
}

/// The directory of every child's worktree, under `tools.workdir`.
const DIR: &str = ".daffy";

/// Makes `<workdir>/.daffy/.gitignore` of `*` as `user`, unless one is
/// there: git then ignores `.daffy/` and all in it, the file included.
fn ignore(user: ToolUser, workdir: &Path) -> Result<(), String> {
    const SCRIPT: &str =
        "mkdir -p -- \"$1\" && { [ -e \"$1/.gitignore\" ] || printf '*\\n' > \"$1/.gitignore\"; }";
    let dir = workdir.join(DIR);
    let fail = |e: &dyn std::fmt::Display| format!("cannot make {}/.gitignore: {e}", dir.display());
    let mut cmd = user.command("bash");
    cmd.args(["--noprofile", "--norc", "-c", SCRIPT, "daffy-ignore"]).arg(&dir);
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    let out = user.spawn(&mut cmd).and_then(std::process::Child::wait_with_output);
    let out = out.map_err(|e| fail(&e))?;
    if out.status.success() {
        return Ok(());
    }
    Err(fail(&String::from_utf8_lossy(&out.stderr).trim()))
}

/// `git -C <dir> <args>` as `user`.
fn git(user: ToolUser, dir: &Path, args: &[&str]) -> Result<Output, String> {
    let mut cmd = user.command("git");
    cmd.arg("-C").arg(dir).args(args).stdin(Stdio::null());
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let child = user.spawn(&mut cmd).map_err(|e| format!("cannot run git: {e}"))?;
    child.wait_with_output().map_err(|e| format!("cannot run git: {e}"))
}

/// Adds the worktree `at` on a new branch `branch` of the repository of
/// `workdir`, with `.daffy/` ignored ([`ignore`]). A worktree already at
/// `at` (an earlier attempt of the same spawn) is used as it is.
///
/// # Errors
///
/// `workdir` is not in a git repository (the text names the fix), the
/// tool user cannot make `.daffy/.gitignore`, or git refuses the worktree.
pub fn add(user: ToolUser, workdir: &Path, at: &Path, branch: &str) -> Result<(), String> {
    let inside = git(user, workdir, &["rev-parse", "--is-inside-work-tree"])?;
    if !inside.status.success() || inside.stdout.trim_ascii() != b"true" {
        return Err(format!(
            "tools.workdir {} is not a git repository. Pass worktree = false to share it.",
            workdir.display()
        ));
    }
    ignore(user, workdir)?;
    if listed(user, workdir, at)? {
        return Ok(());
    }
    let at_text = at.to_string_lossy();
    let out = git(user, workdir, &["worktree", "add", &at_text, "-b", branch])?;
    if out.status.success() {
        return Ok(());
    }
    Err(format!(
        "git worktree add {at_text} -b {branch} failed: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    ))
}

/// Whether `git worktree list` has a worktree at `at`.
fn listed(user: ToolUser, workdir: &Path, at: &Path) -> Result<bool, String> {
    let out = git(user, workdir, &["worktree", "list", "--porcelain"])?;
    let text = String::from_utf8_lossy(&out.stdout);
    let real = real_path(user, at);
    Ok(text.lines().filter_map(|l| l.strip_prefix("worktree ")).any(|p| {
        let p = Path::new(p);
        p == at || real.as_deref() == Some(p)
    }))
}

/// `dir` with its symlinks resolved, as `user` sees it (`pwd -P` in it):
/// `None` if `user` cannot enter it. agentd may not be able to: the tool
/// user's directories can be closed to it.
fn real_path(user: ToolUser, dir: &Path) -> Option<PathBuf> {
    let mut cmd = user.command("pwd");
    cmd.arg("-P").current_dir(dir).stdin(Stdio::null());
    cmd.stdout(Stdio::piped()).stderr(Stdio::null());
    let out = user.spawn(&mut cmd).ok()?.wait_with_output().ok()?;
    let line = out.stdout.strip_suffix(b"\n")?;
    out.status.success().then(|| OsString::from_vec(line.to_vec()).into())
}

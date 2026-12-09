//! What the tracker reads from git: the HEAD commit of a viewed file's work
//! tree and whether the file differs from it. The tracker's reads of the
//! files themselves are the tool user's (`daffy_core::tools::ToolUser::seen`),
//! and so is git: it runs as the tool user (`ToolUser::command`), so the
//! kernel checks its reads as that user, and git's ownership check
//! (`safe.directory`) passes for a work tree the tool user owns.

use std::path::Path;
use std::process::Stdio;

use daffy_core::tools::{GitInfo, ToolUser};

/// The HEAD commit of the work tree that holds `path`, and whether the file
/// differs from HEAD (changed, untracked or ignored), as git run by `user`
/// sees them. `None` if `path` is not in a work tree with a commit, or git
/// cannot tell.
pub(super) fn git(path: &Path, user: ToolUser) -> Option<GitInfo> {
    let (dir, name) = (path.parent()?, path.file_name()?);
    let run = |args: &[&std::ffi::OsStr]| {
        let mut cmd = user.command("git");
        cmd.arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let out = user.spawn(&mut cmd).ok()?.wait_with_output().ok()?;
        out.status.success().then_some(out.stdout)
    };
    let head = run(&["rev-parse".as_ref(), "--verify".as_ref(), "-q".as_ref(), "HEAD".as_ref()])?;
    let commit = String::from_utf8(head).ok()?.trim().to_owned();
    let mut spec = std::ffi::OsString::from(":(literal)");
    spec.push(name);
    let status = run(&[
        "status".as_ref(),
        "--porcelain".as_ref(),
        "--ignored".as_ref(),
        "--".as_ref(),
        spec.as_os_str(),
    ])?;
    Some(GitInfo { commit, dirty: !status.is_empty() })
}

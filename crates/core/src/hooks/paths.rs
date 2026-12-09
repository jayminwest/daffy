//! The startup check that the agent cannot write a hook (`core/hooks.md`,
//! "Definition"; `agentd/startup.md`). Hooks are policy, not containment:
//! a hook that the agent can change is no guard.

use std::fs;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use crate::definition::{self, FieldError, HookPoint};

/// Who may own a hook file: the owners the agent cannot act as, and the
/// directory the agent writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trust {
    /// uids that may own a hook file and each of its parent directories.
    pub owners: Vec<u32>,
    /// `tools.workdir`, resolved. Nothing in it can be a hook.
    pub workdir: PathBuf,
}

impl Trust {
    /// Before M3: root-owned files only.
    #[must_use]
    pub fn root(workdir: PathBuf) -> Self {
        Self { owners: vec![0], workdir }
    }
}

const VALID: &str = "a path that the agent cannot write: in a root-owned directory, \
                     not writable by group or others, outside tools.workdir";

/// Checks every hook path of `hooks`: `cmd[0]` (found in `hooks.path` if it
/// has no `/`) and each of its parent directories; each other element of
/// `cmd` that is an absolute path; and the `#!` interpreter of `cmd[0]`.
/// Each failure, or a missing file, is one [`FieldError`] that names the
/// path and its owner. Empty: every path is safe.
#[must_use]
pub fn check_paths(hooks: &definition::Hooks, trust: &Trust) -> Vec<FieldError> {
    let mut errors = Vec::new();
    for point in HookPoint::ALL {
        for (i, hook) in hooks.points.get(&point).into_iter().flatten().enumerate() {
            let at = format!("hooks.{}[{i}].cmd", point.as_str());
            for (j, arg) in hook.cmd.iter().enumerate() {
                let field = format!("{at}[{j}]");
                let path = if j == 0 {
                    let Some(p) = resolve(arg, &hooks.path) else {
                        let problem = format!("{arg} is not in hooks.path ({})", hooks.path);
                        errors.push(error(&field, arg, problem));
                        continue;
                    };
                    p
                } else if arg.starts_with('/') {
                    PathBuf::from(arg)
                } else {
                    continue;
                };
                if let Err(problem) = check(&path, trust) {
                    errors.push(error(&field, arg, problem));
                    continue;
                }
                if j == 0
                    && let Some(interp) = interpreter(&path)
                    && let Err(problem) = check(&interp, trust)
                {
                    errors.push(error(&field, arg, format!("its #! interpreter: {problem}")));
                }
            }
        }
    }
    errors
}

fn error(field: &str, value: &str, problem: String) -> FieldError {
    FieldError {
        field: field.to_owned(),
        value: Some(format!("{value:?}")),
        problem,
        valid: Some(VALID.into()),
    }
}

/// `cmd[0]` as the hook runs it: as it is with a `/`, else the first file
/// of that name in `hooks.path`.
fn resolve(exe: &str, path: &str) -> Option<PathBuf> {
    if exe.contains('/') {
        return Some(PathBuf::from(exe));
    }
    path.split(':').map(|dir| Path::new(dir).join(exe)).find(|p| p.is_file())
}

/// The interpreter of a `#!` script: the first word after `#!`.
fn interpreter(path: &Path) -> Option<PathBuf> {
    let mut head = [0u8; 256];
    let n = fs::File::open(path).and_then(|mut f| std::io::Read::read(&mut f, &mut head)).ok()?;
    let text = String::from_utf8_lossy(head.get(..n)?);
    let line = text.strip_prefix("#!")?.lines().next()?;
    line.split_whitespace().next().map(PathBuf::from)
}

/// `Err(problem)` if the agent can write `path`, a directory above it, or
/// the file a symlink on the way leads to, or if `path` does not exist.
fn check(path: &Path, trust: &Trust) -> Result<(), String> {
    let real =
        fs::canonicalize(path).map_err(|e| format!("{} cannot be read: {e}", path.display()))?;
    let workdir = fs::canonicalize(&trust.workdir).unwrap_or_else(|_| trust.workdir.clone());
    if real.starts_with(&workdir) {
        return Err(format!(
            "{} is in tools.workdir ({}), which the agent can write",
            real.display(),
            workdir.display()
        ));
    }
    // The directories above the path as written: a symlink in one of them
    // can be replaced. Then the real file and every directory above it.
    let written = path.ancestors().skip(1).filter(|p| !p.as_os_str().is_empty());
    for p in written.chain(real.ancestors()) {
        let meta = fs::metadata(p).map_err(|e| format!("{} cannot be read: {e}", p.display()))?;
        let (uid, mode) = (meta.uid(), meta.permissions().mode());
        if !trust.owners.contains(&uid) {
            return Err(format!(
                "{} is owned by uid {uid}, which the agent can write",
                p.display()
            ));
        }
        // A sticky directory lets only an entry's owner replace it.
        let sticky = meta.is_dir() && mode & 0o1000 != 0;
        if mode & 0o022 != 0 && !sticky {
            return Err(format!(
                "{} (owner uid {uid}) is writable by group or others: mode {:o}",
                p.display(),
                mode & 0o7777
            ));
        }
    }
    Ok(())
}

//! [`ToolUser`]: the uid that runs every tool effect (`agentd/vm.md`, "How a
//! tool runs as `agent`"). With [`ToolUser::Agentd`] (macOS, M0-M2) tools
//! run as agentd and nothing here does anything. With [`ToolUser::Uid`]
//! (Linux, `agentd --tool-user`) agentd holds no capability to change its
//! uid. Every effect goes through `exec`, the one program that may drop to
//! the tool user (`daffy-tool-exec`); it takes the uid from its own root
//! config, never from agentd:
//!
//! - a process: `exec <program> <args>` ([`ToolUser::command`]), which
//!   enters its working directory as the tool user ([`ToolUser::spawn`]);
//! - file IO: `exec <io> tool-io`, one [`FileOp`] as JSON on stdin and its
//!   result as JSON on stdout ([`serve_io`]). The kernel checks every open
//!   as the tool user; no path check stands in for it. The file tracker's
//!   reads ([`ToolUser::stats`], [`ToolUser::seen`], [`ToolUser::bytes`])
//!   are such requests too, and so is the kill of a tool's process group
//!   ([`ToolUser::kill_group`]): agentd holds no capability to read the
//!   tool user's files or to signal its processes.
//!
//! An identity that cannot be entered fails the effect. The effect never
//! runs as agentd instead.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use nix::errno::Errno;
use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use serde::{Deserialize, Serialize};

use super::disk::{self, Seen, Stat};
use super::read::Content;
use super::{Image, ToolError, read, tool_env, write};
use crate::Seq;

/// The argument after `io` that serves one [`FileOp`] (`agentd tool-io`).
pub const IO_COMMAND: &str = "tool-io";

/// Who runs tool effects. Fixed for the process: agentd's `--tool-user`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ToolUser {
    /// agentd's own uid: no `--tool-user`.
    #[default]
    Agentd,
    /// A separate unprivileged user (Linux only).
    Uid {
        uid: u32,
        /// The user's primary group; its only group while a tool runs.
        gid: u32,
        /// The helper that drops to the user, then runs its arguments.
        exec: &'static Path,
        /// A program that serves one [`FileOp`] when run with
        /// [`IO_COMMAND`]: agentd's own binary.
        io: &'static Path,
    },
}

impl ToolUser {
    /// A command that runs `program` as this user, with `no_new_privs`
    /// (`agentd/vm.md`, invariant 11). For [`ToolUser::Uid`] the process is
    /// `exec`, which drops to the user, sets it, and then becomes `program`
    /// (same pid, so a kill of its group reaches the tool). For
    /// [`ToolUser::Agentd`] the process sets it before its `exec` (Linux
    /// only: macOS has no such flag).
    #[must_use]
    pub fn command(self, program: &str) -> Command {
        match self {
            Self::Agentd => {
                let mut cmd = Command::new(program);
                no_new_privs(&mut cmd);
                cmd
            }
            Self::Uid { exec, .. } => {
                let mut cmd = Command::new(exec);
                cmd.arg(program);
                cmd
            }
        }
    }

    /// Spawns `cmd`, a command of this user's helper. For [`ToolUser::Uid`]
    /// its environment also goes in [`tool_env::VAR`]: the helper's
    /// wrapper loses some variables (`TMPDIR`, ...), and the helper gives
    /// the program all of them back after its drop. Its working directory
    /// (`current_dir`) goes in [`tool_env::CWD`]: the helper enters it as
    /// the user, so it may be one that only the user can enter.
    ///
    /// # Errors
    ///
    /// The process cannot start.
    pub fn spawn(self, cmd: &mut Command) -> std::io::Result<std::process::Child> {
        if let Self::Uid { .. } = self {
            tool_env::pass(cmd);
        }
        cmd.spawn()
    }

    /// The home of this user: the `~` of a tool's path (`core/tools.md`,
    /// "Paths"). For [`ToolUser::Uid`] the home in `/etc/passwd`, which is
    /// what `daffy files` resolves `~` to when it runs as that user
    /// (`fleetd/dashboard.md`, "Files"); for [`ToolUser::Agentd`] this
    /// process's `HOME`, the home of the user that runs the effect. Never
    /// agentd's `HOME` for a separate user: on a VM that is
    /// `/var/lib/daffy`, which the tool user cannot read (`agentd/vm.md`). A
    /// user with no home gets `/`.
    #[must_use]
    pub fn home(self) -> PathBuf {
        match self {
            Self::Agentd => {
                let own = std::env::var_os("HOME").filter(|home| !home.is_empty());
                own.map_or_else(|| passwd_home(nix::unistd::geteuid().as_raw()), PathBuf::from)
            }
            Self::Uid { uid, .. } => passwd_home(uid),
        }
    }

    /// `path` as this user's tools use it (`core/tools.md`, "Paths"): a
    /// leading `~` is [`ToolUser::home`], a relative path resolves against
    /// `workdir`, and an absolute path stays as it is.
    #[must_use]
    pub fn resolve(self, workdir: &Path, path: &str) -> PathBuf {
        let path = Path::new(path);
        if path.starts_with("~") {
            crate::files::expand(path, &self.home())
        } else {
            workdir.join(path)
        }
    }

    /// The text of the regular file at `path`, read as this user.
    pub(crate) fn read_text(self, path: &Path) -> Result<String, ToolError> {
        match self.io(FileOp::ReadText { path: path.to_owned() })? {
            FileOut::Text(text) => Ok(text),
            other => Err(self.unexpected(&other)),
        }
    }

    /// The content of the regular file at `path`, read as this user: its
    /// text, or the image of an image file (`core/tools.md`, "`read` of an
    /// image").
    pub(crate) fn read_file(self, path: &Path) -> Result<Content, ToolError> {
        match self.io(FileOp::ReadFile { path: path.to_owned() })? {
            FileOut::Text(text) => Ok(Content::Text(text)),
            FileOut::Image(image) => Ok(Content::Image(image)),
            other => Err(self.unexpected(&other)),
        }
    }

    /// [`FileOp::Replace`] as this user.
    pub(crate) fn replace(
        self,
        path: &Path,
        content: String,
        step_id: Seq,
        attempt: u32,
    ) -> Result<(), ToolError> {
        self.done(FileOp::Replace { path: path.to_owned(), content, step_id, attempt })
    }

    /// [`FileOp::Edit`] as this user.
    pub(crate) fn edit(
        self,
        path: &Path,
        old: String,
        new: String,
        step_id: Seq,
        attempt: u32,
    ) -> Result<(), ToolError> {
        self.done(FileOp::Edit { path: path.to_owned(), old, new, step_id, attempt })
    }

    /// [`FileOp::ReadOrCreate`] as this user.
    pub(crate) fn read_or_create(self, path: &Path) -> Result<Vec<u8>, ToolError> {
        match self.io(FileOp::ReadOrCreate { path: path.to_owned() })? {
            FileOut::Bytes(bytes) => Ok(bytes),
            other => Err(self.unexpected(&other)),
        }
    }

    /// [`FileOp::CreateIfAbsent`] as this user: whether it wrote the file.
    pub(crate) fn create_if_absent(
        self,
        path: &Path,
        tmp: &Path,
        content: String,
    ) -> Result<bool, ToolError> {
        let op = FileOp::CreateIfAbsent { path: path.to_owned(), tmp: tmp.to_owned(), content };
        match self.io(op)? {
            FileOut::Made(made) => Ok(made),
            other => Err(self.unexpected(&other)),
        }
    }

    /// The stat of each regular file of `paths`, as [`disk`] gives it, in
    /// one request: `None` for a path that is gone, that this user cannot
    /// reach, or that is not a regular file.
    ///
    /// # Errors
    ///
    /// The request cannot run as this user.
    pub fn stats(self, paths: &[PathBuf]) -> Result<Vec<Option<Stat>>, ToolError> {
        match self.io(FileOp::Stats { paths: paths.to_vec() })? {
            FileOut::Stats(stats) if stats.len() == paths.len() => Ok(stats),
            other => Err(self.unexpected(&other)),
        }
    }

    /// The path of `path` with every symlink resolved, and its hash and
    /// stat (over `max_hash_bytes`, its size and mtime), read as this user.
    ///
    /// # Errors
    ///
    /// A text that names the path when it cannot be resolved, is gone,
    /// unreadable or not a regular file; or the request cannot run.
    pub fn seen(self, path: &Path, max_hash_bytes: u64) -> Result<(PathBuf, Seen), String> {
        match self.io(FileOp::Seen { path: path.to_owned(), max_hash_bytes }).map_err(|e| e.0)? {
            FileOut::Seen { path, seen } => Ok((path, seen)),
            other => Err(self.unexpected(&other).0),
        }
    }

    /// The bytes and stat of the regular file at `path`, read as this user:
    /// `None` if it is gone, unreadable or not a regular file.
    ///
    /// # Errors
    ///
    /// The request cannot run as this user.
    pub fn bytes(self, path: &Path) -> Result<Option<(Vec<u8>, Stat)>, ToolError> {
        match self.io(FileOp::Bytes { path: path.to_owned() })? {
            FileOut::File(file) => Ok(file),
            other => Err(self.unexpected(&other)),
        }
    }

    /// Kills every process of the process group `group` (a tool's) that
    /// this user may signal. For [`ToolUser::Uid`] agentd cannot signal the
    /// user's processes itself: it asks whether the group has a process
    /// (signal 0, which says so even when it may not signal it), and if so
    /// the kill is a request as the user. A kill that fails leaves the
    /// group; nothing else is to be done.
    pub fn kill_group(self, group: Pid) {
        if let Self::Uid { .. } = self {
            if killpg(group, None) == Err(Errno::ESRCH) {
                return;
            }
            let _ = self.done(FileOp::Kill { group: group.as_raw() });
        } else {
            let _ = killpg(group, Signal::SIGKILL);
        }
    }

    /// Whether this user can create files in `dir` (`agentd/vm.md`,
    /// "Config"). Always for [`ToolUser::Agentd`].
    ///
    /// # Errors
    ///
    /// A text that names the uid and the reason.
    pub fn check_writable(self, dir: &Path) -> Result<(), String> {
        let Self::Uid { uid, .. } = self else { return Ok(()) };
        self.done(FileOp::Writable { dir: dir.to_owned() })
            .map_err(|e| format!("the tool user (uid {uid}) cannot write it: {e}"))
    }

    fn done(self, op: FileOp) -> Result<(), ToolError> {
        match self.io(op)? {
            FileOut::Done => Ok(()),
            other => Err(self.unexpected(&other)),
        }
    }

    fn unexpected(self, out: &FileOut) -> ToolError {
        self.cannot(&format!("the file IO gave the wrong kind of answer: {out:?}"))
    }

    fn cannot(self, why: &str) -> ToolError {
        let uid = match self {
            Self::Agentd => nix::unistd::getuid().as_raw(),
            Self::Uid { uid, .. } => uid,
        };
        ToolError(format!("cannot run as tool user uid {uid}: {why}"))
    }

    /// Runs `op` as this user: in place for [`ToolUser::Agentd`], else in
    /// `exec <io> tool-io`.
    fn io(self, op: FileOp) -> Result<FileOut, ToolError> {
        let Self::Uid { exec, io, .. } = self else { return op.run().map_err(ToolError) };
        let request = serde_json::to_vec(&op).map_err(|e| self.cannot(&e.to_string()))?;
        let mut cmd = Command::new(exec);
        cmd.arg(io)
            .arg(IO_COMMAND)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child =
            self.spawn(&mut cmd).map_err(|e| self.cannot(&format!("{}: {e}", exec.display())))?;
        if let Some(mut stdin) = child.stdin.take() {
            // A child that fails before it reads gives EPIPE here; its
            // status and stderr below say why.
            let _ = stdin.write_all(&request);
        }
        let out = child.wait_with_output().map_err(|e| self.cannot(&e.to_string()))?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(self.cannot(&format!("{}: {}", out.status, err.trim())));
        }
        let answer: Result<FileOut, String> = serde_json::from_slice(&out.stdout)
            .map_err(|e| self.cannot(&format!("the file IO's answer is not valid: {e}")))?;
        answer.map_err(ToolError)
    }
}

/// The home of `uid` in `/etc/passwd`, or `/` if it has none: the `~` of a
/// tool's path (`core/tools.md`, "Paths").
fn passwd_home(uid: u32) -> PathBuf {
    crate::files::home_of(uid).unwrap_or_else(|| PathBuf::from("/"))
}

/// Sets `no_new_privs` in the process of `cmd`, between its `fork` and its
/// `exec`: no setuid program or file capability that it runs gains a
/// privilege.
#[cfg(target_os = "linux")]
#[expect(unsafe_code, reason = "pre_exec has no safe form; the hook makes one prctl call")]
fn no_new_privs(cmd: &mut Command) {
    use std::os::unix::process::CommandExt as _;
    // SAFETY: the hook runs in the child after `fork`; it allocates nothing
    // and makes one prctl(2) call, which is async-signal-safe.
    unsafe {
        cmd.pre_exec(|| nix::sys::prctl::set_no_new_privs().map_err(std::io::Error::from));
    }
}

/// macOS has no `no_new_privs`.
#[cfg(not(target_os = "linux"))]
fn no_new_privs(_: &mut Command) {}

/// `agentd tool-io`, as the tool user: runs the [`FileOp`] in `request`
/// and returns its result as JSON, an error text included.
#[must_use]
pub fn serve_io(request: &[u8]) -> Vec<u8> {
    let answer: Result<FileOut, String> = serde_json::from_slice::<FileOp>(request)
        .map_err(|e| format!("the file IO request is not valid: {e}"))
        .and_then(FileOp::run);
    serde_json::to_vec(&answer).unwrap_or_default()
}

/// One file effect of a tool, `state::init` or `state::restore`, run as
/// the tool user. A request is self-contained: the identity is the
/// process's, so the op does all its IO in one process.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum FileOp {
    /// `read`: the text of a regular file.
    ReadText { path: PathBuf },
    /// `read`: the text of a regular file, or the image of an image file.
    ReadFile { path: PathBuf },
    /// `write`: replace the content (temp file, then rename).
    Replace { path: PathBuf, content: String, step_id: Seq, attempt: u32 },
    /// `edit`: replace the one occurrence of `old` with `new`.
    Edit { path: PathBuf, old: String, new: String, step_id: Seq, attempt: u32 },
    /// `state::init`: the bytes at `path`, or an empty file made there.
    ReadOrCreate { path: PathBuf },
    /// `state::restore`: unless something is at `path`, writes `content`
    /// to `tmp` and renames it to `path`.
    CreateIfAbsent { path: PathBuf, tmp: PathBuf, content: String },
    /// The tool user can create files in `dir`.
    Writable { dir: PathBuf },
    /// The file tracker: the stat of each path.
    Stats { paths: Vec<PathBuf> },
    /// The file tracker: the path resolved, and its hash and stat.
    Seen { path: PathBuf, max_hash_bytes: u64 },
    /// The file tracker: the bytes and stat of `state.md`.
    Bytes { path: PathBuf },
    /// `SIGKILL` to the process group of a tool.
    Kill { group: i32 },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum FileOut {
    Text(String),
    Image(Image),
    Bytes(Vec<u8>),
    Made(bool),
    Done,
    Stats(Vec<Option<Stat>>),
    Seen { path: PathBuf, seen: Seen },
    File(Option<(Vec<u8>, Stat)>),
}

impl FileOp {
    fn run(self) -> Result<FileOut, String> {
        let fail = |e: ToolError| e.0;
        match self {
            Self::ReadText { path } => read::read_text(&path).map(FileOut::Text).map_err(fail),
            Self::ReadFile { path } => match read::read_file(&path, true).map_err(fail)? {
                Content::Text(text) => Ok(FileOut::Text(text)),
                Content::Image(image) => Ok(FileOut::Image(image)),
            },
            Self::Replace { path, content, step_id, attempt } => {
                write::replace(&path, content.as_bytes(), step_id, attempt).map_err(fail)?;
                Ok(FileOut::Done)
            }
            Self::Edit { path, old, new, step_id, attempt } => {
                let text = read::read_text(&path).map_err(fail)?;
                let n = text.matches(&old).count();
                if n != 1 {
                    return Err(format!(
                        "{n} matches for old in {}. Give more context so that old occurs once.",
                        path.display()
                    ));
                }
                let changed = text.replacen(&old, &new, 1);
                write::replace(&path, changed.as_bytes(), step_id, attempt).map_err(fail)?;
                Ok(FileOut::Done)
            }
            Self::ReadOrCreate { path } => match std::fs::read(&path) {
                Ok(bytes) => Ok(FileOut::Bytes(bytes)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    std::fs::write(&path, b"").map_err(|e| io(&path, "write", &e))?;
                    Ok(FileOut::Bytes(Vec::new()))
                }
                Err(e) => Err(io(&path, "read", &e)),
            },
            Self::CreateIfAbsent { path, tmp, content } => {
                if std::fs::symlink_metadata(&path).is_ok() {
                    return Ok(FileOut::Made(false));
                }
                std::fs::write(&tmp, content).map_err(|e| io(&tmp, "write", &e))?;
                std::fs::rename(&tmp, &path).map_err(|e| io(&path, "write", &e))?;
                Ok(FileOut::Made(true))
            }
            Self::Writable { dir } => {
                use nix::unistd::{AccessFlags, access};
                access(&dir, AccessFlags::W_OK | AccessFlags::X_OK)
                    .map_err(|e| std::io::Error::from(e).to_string())?;
                Ok(FileOut::Done)
            }
            Self::Stats { paths } => {
                Ok(FileOut::Stats(paths.iter().map(|p| disk::stat(p)).collect()))
            }
            Self::Seen { path, max_hash_bytes } => {
                let path = path.canonicalize().map_err(|e| io(&path, "view", &e))?;
                let seen = disk::seen(&path, max_hash_bytes)?;
                Ok(FileOut::Seen { path, seen })
            }
            Self::Bytes { path } => Ok(FileOut::File(disk::bytes(&path))),
            Self::Kill { group } => match killpg(Pid::from_raw(group), Signal::SIGKILL) {
                Ok(()) | Err(Errno::ESRCH) => Ok(FileOut::Done),
                Err(e) => Err(format!("cannot kill process group {group}: {e}")),
            },
        }
    }
}

fn io(path: &Path, what: &str, e: &std::io::Error) -> String {
    format!("cannot {what} {}: {e}", path.display())
}

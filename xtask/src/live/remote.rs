//! Where a live check runs a command: on a VM over `ssh <vm>.exe.xyz`, on
//! the exe.dev CLI (`ssh exe.dev`), or on the operator's machine. The
//! checks see only [`Shell`], so their logic runs offline against a fake.

use std::path::PathBuf;
use std::process::{Command, Stdio};

/// A place to run a shell command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// An exe.dev VM; exe.dev logs in as the operator (`exedev`).
    Vm(String),
    /// This machine, in the repo root (for `curl` to a public URL, `gh`).
    Local,
}

impl Target {
    /// The name in messages: the ssh host, or `local`.
    pub fn label(&self) -> String {
        match self {
            Self::Vm(vm) => host(vm),
            Self::Local => "local".into(),
        }
    }
}

/// The ssh host of VM `vm`.
pub fn host(vm: &str) -> String {
    format!("{vm}.exe.xyz")
}

/// What a command printed and how it ended.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Output {
    /// The exit code; `None` when a signal ended it.
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    pub fn ok(&self) -> bool {
        self.code == Some(0)
    }

    /// The last non-empty line of stderr: the error a tool printed.
    pub fn error_line(&self) -> &str {
        self.stderr.lines().rev().map(str::trim).find(|l| !l.is_empty()).unwrap_or("")
    }
}

/// Runs `script` (one `sh` command line) on a target.
pub trait Shell {
    /// # Errors
    ///
    /// The command could not start (no `ssh`). A remote failure is an
    /// [`Output`] with its exit code; ssh's own failure is code 255.
    fn run(&self, target: &Target, script: &str) -> Result<Output, String>;
}

/// The real shell: `ssh` for a VM, `sh -c` here.
pub struct Ssh {
    pub root: PathBuf,
}

/// No prompt (fail instead of asking for a password or a host key), a
/// short connect timeout, and a dead link noticed within a minute.
const SSH_OPTIONS: &[&str] = &[
    "-o",
    "BatchMode=yes",
    "-o",
    "ConnectTimeout=15",
    "-o",
    "ServerAliveInterval=15",
    "-o",
    "ServerAliveCountMax=4",
];

/// exe.dev's ssh runs a command in busybox `sh` with its own `PATH`, which
/// has none of NixOS's: no `sudo`, `curl`, `systemctl` or `daffy`. Every
/// VM command gets NixOS's wrappers and system profile first.
pub const VM_PATH: &str = "/run/wrappers/bin:/run/current-system/sw/bin";

/// `script` as a VM runs it: with [`VM_PATH`] first in `PATH`.
pub fn on_vm(script: &str) -> String {
    format!("PATH={VM_PATH}:$PATH; export PATH; {script}")
}

impl Ssh {
    /// The command that runs `script` on `target`.
    pub fn command(&self, target: &Target, script: &str) -> Command {
        match target {
            Target::Vm(vm) => {
                let mut c = Command::new("ssh");
                c.args(SSH_OPTIONS).arg(host(vm)).arg("--").arg(on_vm(script));
                c
            }
            Target::Local => {
                let mut c = Command::new("sh");
                c.arg("-c").arg(script).current_dir(&self.root);
                c
            }
        }
    }
}

impl Shell for Ssh {
    fn run(&self, target: &Target, script: &str) -> Result<Output, String> {
        let out = self
            .command(target, script)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("cannot run a command for {}: {e}", target.label()))?;
        Ok(Output {
            code: out.status.code(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }
}

/// `s` as one `sh` word.
pub fn quote(s: &str) -> String {
    if !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_./:=@%+,".contains(&b)) {
        return s.to_owned();
    }
    format!("'{}'", s.replace('\'', r"'\''"))
}

//! `daffy enroll` (`fleetd/self-hosted.md`, "One-time enrollment"): a thin
//! wrapper that runs `agentd enroll` and passes its answer through. The
//! key and the join token stay between the operator and agentd: nothing
//! here prints either.

use std::ffi::OsString;
use std::io::{self, BufRead, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use clap::Args;

use crate::output::{Ctx, Failure, exit};

/// `daffy enroll`: enroll this machine with fleetd and save its key.
#[derive(Debug, Clone, Args)]
pub struct EnrollArgs {
    /// fleetd's private `:8081` base URL
    #[arg(long, value_name = "URL")]
    pub fleet_url: String,
    /// The machine name to enroll
    #[arg(long, value_name = "NAME")]
    pub machine: String,
    /// The one-time join token
    #[arg(long, value_name = "TOKEN")]
    pub join_token: Option<String>,
    /// A file holding the join token (`-` for one line on stdin)
    #[arg(long, value_name = "PATH")]
    pub join_token_file: Option<PathBuf>,
    /// Where agentd writes the machine key (0600); default: agentd's
    #[arg(long, value_name = "PATH")]
    pub key_path: Option<PathBuf>,
}

impl EnrollArgs {
    /// The arguments for `agentd enroll ...`, checked here so a missing or
    /// doubled token is a usage error before anything runs.
    ///
    /// # Errors
    ///
    /// A usage message naming the bad flag.
    pub fn agentd_args(&self) -> Result<Vec<OsString>, String> {
        let fleet_url = self.fleet_url.trim();
        if fleet_url.is_empty() {
            return Err("--fleet-url is empty".to_owned());
        }
        let machine = self.machine.trim();
        if machine.is_empty() {
            return Err("--machine is empty".to_owned());
        }
        let mut argv: Vec<OsString> = vec!["enroll".into()];
        argv.extend(["--fleet-url".into(), OsString::from(fleet_url)]);
        argv.extend(["--machine".into(), OsString::from(machine)]);
        match (&self.join_token, &self.join_token_file) {
            (Some(token), None) => {
                let token = token.trim();
                if token.is_empty() || !token.bytes().all(|b| b.is_ascii_graphic()) {
                    return Err("--join-token must be non-empty printable ASCII".to_owned());
                }
                argv.extend(["--join-token".into(), OsString::from(token)]);
            }
            (None, Some(path)) => {
                if path.as_os_str().is_empty() {
                    return Err("--join-token-file is empty".to_owned());
                }
                argv.extend(["--join-token-file".into(), path.as_os_str().to_owned()]);
            }
            _ => return Err("give exactly one of --join-token or --join-token-file".to_owned()),
        }
        if let Some(path) = &self.key_path {
            if path.as_os_str().is_empty() {
                return Err("--key-path is empty".to_owned());
            }
            argv.extend(["--key-path".into(), path.as_os_str().to_owned()]);
        }
        Ok(argv)
    }
}

/// `agentd` next to this `daffy`, else `agentd` on `PATH`.
fn find_agentd() -> PathBuf {
    if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_owned)) {
        let next = dir.join("agentd");
        if next.is_file() {
            return next;
        }
    }
    PathBuf::from("agentd")
}

/// Runs `agentd enroll ...` for `args`; its exit code.
pub fn execute(
    args: &EnrollArgs,
    mut input: Box<dyn BufRead + Send>,
    ctx: &mut Ctx<'_>,
) -> io::Result<u8> {
    let flags = match args.agentd_args() {
        Ok(flags) => flags,
        Err(message) => {
            return ctx.fail(&Failure::usage(&message, "run 'daffy enroll --help'".into()));
        }
    };
    let agentd = find_agentd();
    let mut cmd = Command::new(&agentd);
    cmd.args(&flags).stdout(Stdio::piped()).stderr(Stdio::piped());
    let stdin_token = args.join_token_file.as_deref() == Some(Path::new("-"));
    if stdin_token {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => return ctx.fail(&spawn_failure(&agentd, &e)),
    };
    if stdin_token && let Some(mut stdin) = child.stdin.take() {
        let mut line = String::new();
        input.read_line(&mut line)?;
        stdin.write_all(line.as_bytes())?;
    }
    let out = child.wait_with_output()?;
    ctx.out.write_all(&out.stdout)?;
    let err = String::from_utf8_lossy(&out.stderr);
    let err = err.trim();
    if !err.is_empty() {
        ctx.notice(err)?;
    }
    Ok(out.status.code().and_then(|c| u8::try_from(c).ok()).unwrap_or(exit::ERROR))
}

/// A failure to start `agentd`.
fn spawn_failure(agentd: &Path, e: &io::Error) -> Failure {
    Failure {
        code: "internal".into(),
        message: format!("cannot run {}: {e}", agentd.display()),
        hint: Some("put agentd next to daffy or on PATH".into()),
        exit: exit::ERROR,
        data: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args() -> EnrollArgs {
        EnrollArgs {
            fleet_url: "https://fleet.example.invalid".into(),
            machine: "vm-1".into(),
            join_token: Some("tok-123".into()),
            join_token_file: None,
            key_path: None,
        }
    }

    fn strings(argv: Vec<OsString>) -> Vec<String> {
        argv.into_iter().map(|a| a.into_string().unwrap()).collect()
    }

    #[test]
    fn agentd_args_forwards_the_flags() {
        let argv = strings(args().agentd_args().unwrap());
        assert_eq!(
            argv,
            [
                "enroll",
                "--fleet-url",
                "https://fleet.example.invalid",
                "--machine",
                "vm-1",
                "--join-token",
                "tok-123",
            ]
        );
        let mut with = args();
        with.join_token = None;
        with.join_token_file = Some(PathBuf::from("/tmp/token"));
        with.key_path = Some(PathBuf::from("/tmp/machine.key"));
        let argv = strings(with.agentd_args().unwrap());
        assert_eq!(
            argv,
            [
                "enroll",
                "--fleet-url",
                "https://fleet.example.invalid",
                "--machine",
                "vm-1",
                "--join-token-file",
                "/tmp/token",
                "--key-path",
                "/tmp/machine.key",
            ]
        );
    }

    #[test]
    fn agentd_args_rejects_a_missing_or_doubled_token() {
        let mut both = args();
        both.join_token_file = Some(PathBuf::from("/tmp/token"));
        assert!(both.agentd_args().unwrap_err().contains("exactly one"));
        let mut none = args();
        none.join_token = None;
        assert!(none.agentd_args().unwrap_err().contains("exactly one"));
        for bad in ["", "   ", "two words"] {
            let mut a = args();
            a.join_token = Some(bad.into());
            assert!(a.agentd_args().is_err(), "{bad:?}");
        }
        let mut a = args();
        a.fleet_url = "  ".into();
        assert!(a.agentd_args().unwrap_err().contains("--fleet-url"));
        let mut a = args();
        a.machine = String::new();
        assert!(a.agentd_args().unwrap_err().contains("--machine"));
    }
}

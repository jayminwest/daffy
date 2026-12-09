//! The environment of a tool process run through `daffy-tool-exec`
//! (`agentd/vm.md`, "The environment of a tool").
//!
//! The helper's NixOS wrapper holds file capabilities, so the kernel runs
//! it in secure-exec mode (`AT_SECURE`), and glibc's loader removes every
//! variable on its unsafe list (`TMPDIR`, `TZDIR`, `LD_*`, `LOCPATH`,
//! `RES_OPTIONS`, ...) before the helper's `main`. So agentd also gives
//! the whole environment the tool gets in one variable, [`VAR`], whose
//! name is on no such list. After its drop, with no capability left, the
//! helper decodes it ([`decode`]) and runs the program with exactly that
//! environment. It may hold any variable: it reaches only the tool user's
//! process, which its caller could run with any environment anyway.
//!
//! The format: each variable as `NAME=VALUE` and a NUL, all of them as
//! lowercase hex. Any bytes go through (an environment string has no NUL).

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::process::Command;

/// The variable that carries the environment through the helper.
pub const VAR: &str = "DAFFY_TOOL_ENV";

/// The variable that carries the working directory through the helper: an
/// absolute path, which the helper enters after its drop.
pub const CWD: &str = "DAFFY_TOOL_CWD";

/// The variables of agentd's own unit that systemd also sets for the unit
/// of each background job, to that unit's values.
const UNIT_VARS: [&str; 3] = ["INVOCATION_ID", "JOURNAL_STREAM", "SYSTEMD_EXEC_PID"];

/// The environment of a background job: a foreground `bash`'s (this
/// process's, without `BASH_ENV`), without [`VAR`], [`CWD`] and the
/// variables that systemd sets for the job's own unit (`core/step.md`,
/// "Backgrounded tools").
#[must_use]
pub fn of_job() -> BTreeMap<OsString, OsString> {
    let mut env: BTreeMap<OsString, OsString> = std::env::vars_os().collect();
    for name in UNIT_VARS.iter().chain(&[VAR, CWD, "BASH_ENV"]) {
        env.remove(OsStr::new(name));
    }
    env
}

/// Sets [`VAR`] on `cmd` to the environment its process would get: this
/// process's, with `cmd`'s own changes. A working directory of `cmd` moves
/// to [`CWD`] (made absolute against this process's), and the helper's own
/// is `/`.
pub(crate) fn pass(cmd: &mut Command) {
    let mut env: BTreeMap<OsString, OsString> = std::env::vars_os().collect();
    for (name, value) in cmd.get_envs() {
        match value {
            Some(value) => env.insert(name.to_owned(), value.to_owned()),
            None => env.remove(name),
        };
    }
    env.remove(OsStr::new(VAR));
    env.remove(OsStr::new(CWD));
    cmd.env(VAR, encode(&env));
    match cmd.get_current_dir().map(std::path::Path::to_path_buf) {
        Some(dir) => {
            // Relative only when this process's own is gone: the helper
            // refuses it.
            let dir = std::path::absolute(&dir).unwrap_or(dir);
            cmd.env(CWD, dir).current_dir("/");
        }
        None => {
            cmd.env_remove(CWD);
        }
    }
}

/// `env` in the format of [`VAR`].
#[must_use]
pub fn encode(env: &BTreeMap<OsString, OsString>) -> String {
    let mut out = String::new();
    for (name, value) in env {
        for b in name.as_bytes().iter().chain(b"=").chain(value.as_bytes()).chain(b"\0") {
            let _ = write!(out, "{b:02x}");
        }
    }
    out
}

/// The variables in `text`, in the format of [`VAR`].
///
/// # Errors
///
/// `text` is not that format: odd length, not hex, or an entry with no
/// `=` or no NUL at its end.
pub fn decode(text: &OsStr) -> Result<Vec<(OsString, OsString)>, String> {
    let hex = text.as_bytes();
    if !hex.len().is_multiple_of(2) {
        return Err(format!("{VAR} has an odd length"));
    }
    let digit = |c: u8| char::from(c).to_digit(16).ok_or_else(|| format!("{VAR} is not hex"));
    let mut bytes = Vec::with_capacity(hex.len() / 2);
    for [hi, lo] in hex.as_chunks::<2>().0 {
        let byte = digit(*hi)? * 16 + digit(*lo)?;
        bytes.push(u8::try_from(byte).map_err(|_| format!("{VAR} is not hex"))?);
    }
    let Some(body) = bytes.strip_suffix(b"\0") else {
        return if bytes.is_empty() {
            Ok(Vec::new())
        } else {
            Err(format!("{VAR}: no NUL at the end"))
        };
    };
    body.split(|&b| b == 0)
        .map(|entry| {
            let at = entry
                .iter()
                .position(|&b| b == b'=')
                .filter(|&at| at > 0)
                .ok_or_else(|| format!("{VAR}: an entry with no NAME="))?;
            let (name, value) = (&entry[..at], &entry[at + 1..]);
            Ok((OsString::from_vec(name.to_vec()), OsString::from_vec(value.to_vec())))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn any_environment_goes_through_and_back() {
        let env: BTreeMap<OsString, OsString> = [
            ("TMPDIR", b"/tmp/x".to_vec()),
            ("LD_LIBRARY_PATH", b"/a:/b".to_vec()),
            ("EMPTY", Vec::new()),
            ("EQ", b"a=b=c".to_vec()),
            ("BYTES", vec![0xff, b'\n', 0x80]),
        ]
        .into_iter()
        .map(|(k, v)| (OsString::from(k), OsString::from_vec(v)))
        .collect();
        let text = encode(&env);
        let back: BTreeMap<_, _> = decode(OsStr::new(&text)).unwrap().into_iter().collect();
        assert_eq!(back, env);
        assert_eq!(decode(OsStr::new("")), Ok(Vec::new()));
    }

    #[test]
    fn a_text_that_is_not_the_format_is_an_error() {
        for bad in ["4", "zz", "413d", "3d6100", "41"] {
            assert!(decode(OsStr::new(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_job_gets_this_process_s_environment_without_bash_env_and_the_unit_s_own() {
        let env = of_job();
        assert_eq!(env.get(OsStr::new("HOME")), std::env::var_os("HOME").as_ref());
        for name in ["BASH_ENV", VAR, CWD, "INVOCATION_ID", "JOURNAL_STREAM", "SYSTEMD_EXEC_PID"] {
            assert!(!env.contains_key(OsStr::new(name)), "{name}");
        }
    }

    #[test]
    fn pass_gives_the_environment_with_the_command_s_changes() {
        let mut cmd = Command::new("true");
        cmd.env("DAFFY_TEST_SET", "1").env_remove("PATH").env(VAR, "stale");
        pass(&mut cmd);
        let text = cmd.get_envs().find(|(k, _)| *k == VAR).and_then(|(_, v)| v).unwrap();
        let env: BTreeMap<_, _> = decode(text).unwrap().into_iter().collect();
        assert_eq!(env.get(OsStr::new("DAFFY_TEST_SET")), Some(&OsString::from("1")));
        assert!(!env.contains_key(OsStr::new("PATH")) && !env.contains_key(OsStr::new(VAR)));
        let home = std::env::var_os("HOME");
        assert_eq!(env.get(OsStr::new("HOME")), home.as_ref(), "the rest is inherited");
        assert_eq!(cmd.get_current_dir(), None);
        let cwd = cmd.get_envs().find(|(k, _)| *k == CWD);
        assert_eq!(cwd, Some((OsStr::new(CWD), None)), "removed: no directory, none passed on");
    }

    #[test]
    fn pass_moves_the_working_directory_to_cwd_and_starts_the_helper_in_root() {
        let mut cmd = Command::new("true");
        cmd.current_dir("/home/agent/repo").env(CWD, "/stale");
        pass(&mut cmd);
        assert_eq!(cmd.get_current_dir(), Some(std::path::Path::new("/")));
        let cwd = cmd.get_envs().find(|(k, _)| *k == CWD).and_then(|(_, v)| v);
        assert_eq!(cwd, Some(OsStr::new("/home/agent/repo")));
        let text = cmd.get_envs().find(|(k, _)| *k == VAR).and_then(|(_, v)| v).unwrap();
        let env: BTreeMap<_, _> = decode(text).unwrap().into_iter().collect();
        assert!(!env.contains_key(OsStr::new(CWD)), "the program does not get it");
        // A relative directory is made absolute against this process's.
        let mut cmd = Command::new("true");
        cmd.current_dir("work");
        pass(&mut cmd);
        let cwd = cmd.get_envs().find(|(k, _)| *k == CWD).and_then(|(_, v)| v).unwrap();
        assert_eq!(cwd, std::env::current_dir().unwrap().join("work").as_os_str());
    }
}

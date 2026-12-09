//! `daffy-tool-exec <program> [<arg>...]`: runs `program` as the tool user
//! (`agentd/vm.md`, "How a tool runs as `agent`"). agentd holds no
//! capability to change its uid; this is the one program on an agent VM
//! that can. Its NixOS wrapper (`/run/wrappers/bin/daffy-tool-exec`, mode
//! `0510 root:daffy`) gives it `CAP_SETUID` and `CAP_SETGID` and clears
//! the loader's environment variables.
//!
//! It takes the user from `/etc/daffy/tool-user` (`<uid> <gid>`, root's),
//! never from its caller, so its caller can only ever become that user.
//! It sets the groups, gid and uid, clears every capability, sets
//! `no_new_privs` (so no setuid program or file capability that `program`
//! runs gains a privilege), checks that each change took, then `exec`s
//! `program` (same pid). Before the drop it
//! reads one file; it never runs code of its caller's choice with a
//! capability.
//!
//! The wrapper runs in secure-exec mode, so glibc drops `TMPDIR`, `LD_*`
//! and the rest of its unsafe list. agentd gives the whole environment in
//! `DAFFY_TOOL_ENV` (`daffy_core::tools::tool_env`): after the drop,
//! `program` gets exactly that environment. Without it, `program` gets
//! this process's. The working directory comes in `DAFFY_TOOL_CWD`
//! (`tool_env::CWD`): it enters it after the drop, so the kernel checks
//! the change as the tool user, and agentd needs no access to the
//! directory. Without it, `program` starts in this process's.
//!
//! Exit 125: the tool user cannot be entered; 126/127: `program` cannot run
//! (126 also when its working directory cannot be entered).

use std::ffi::{OsStr, OsString};
use std::io::Write as _;
use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::{Command, ExitCode};

use daffy_core::tools::tool_env;

/// The tool user: the NixOS module writes it (`daffy.toolUser`).
const CONFIG: &str = "/etc/daffy/tool-user";

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let Some(program) = args.next() else {
        fail("usage: daffy-tool-exec <program> [<arg>...]");
        return ExitCode::from(2);
    };
    let rest: Vec<OsString> = args.collect();
    if let Err(e) = enter() {
        fail(&format!("cannot become the tool user: {e}"));
        return ExitCode::from(125);
    }
    if let Some(dir) = std::env::var_os(tool_env::CWD)
        && let Err(e) = enter_dir(Path::new(&dir))
    {
        fail(&format!("cannot run {}: {e}", program.to_string_lossy()));
        return ExitCode::from(126);
    }
    let mut cmd = match command(&program, rest, std::env::var_os(tool_env::VAR)) {
        Ok(cmd) => cmd,
        Err(e) => {
            fail(&format!("cannot run {}: {e}", program.to_string_lossy()));
            return ExitCode::from(126);
        }
    };
    let e = cmd.exec();
    fail(&format!("cannot run {}: {e}", program.to_string_lossy()));
    ExitCode::from(if e.kind() == std::io::ErrorKind::NotFound { 127 } else { 126 })
}

/// `program` with `args`, and the environment in `carried` (agentd's
/// `DAFFY_TOOL_ENV`) when there is one. Called after the drop.
fn command(
    program: &OsStr,
    args: Vec<OsString>,
    carried: Option<OsString>,
) -> Result<Command, String> {
    let mut cmd = Command::new(program);
    cmd.args(args).env_remove(tool_env::CWD);
    if let Some(text) = carried {
        cmd.env_clear().envs(tool_env::decode(&text)?);
    }
    Ok(cmd)
}

/// Enters `dir`, an absolute path, as the user this process now is.
/// Called after the drop.
fn enter_dir(dir: &Path) -> Result<(), String> {
    if !dir.is_absolute() {
        return Err(format!("{} is not an absolute path", dir.display()));
    }
    std::env::set_current_dir(dir).map_err(|e| format!("cannot enter {}: {e}", dir.display()))
}

fn fail(text: &str) {
    let _ = writeln!(std::io::stderr(), "daffy-tool-exec: {text}");
}

/// Reads [`CONFIG`] and drops to its user.
fn enter() -> Result<(), String> {
    let (uid, gid) = config()?;
    sys::drop_to(uid, gid)
}

/// `<uid> <gid>` from [`CONFIG`], which must be root's and writable by
/// root only.
fn config() -> Result<(u32, u32), String> {
    use std::io::Read as _;
    use std::os::unix::fs::MetadataExt as _;
    let fail = |e: std::io::Error| format!("{CONFIG}: {e}");
    let mut file = std::fs::File::open(CONFIG).map_err(fail)?;
    let meta = file.metadata().map_err(fail)?;
    if !trusted(meta.uid(), meta.mode()) {
        return Err(format!("{CONFIG} must be a file of root's that only root can write"));
    }
    let mut text = String::new();
    file.read_to_string(&mut text).map_err(fail)?;
    parse(&text).map_err(|e| format!("{CONFIG}: {e}"))
}

/// A config file is root's, and neither its group nor others can write it.
fn trusted(owner: u32, mode: u32) -> bool {
    owner == 0 && mode & 0o022 == 0
}

/// `<uid> <gid>`: two numbers, neither 0.
fn parse(text: &str) -> Result<(u32, u32), String> {
    let ids: Vec<&str> = text.split_whitespace().collect();
    let [uid, gid] = ids[..] else {
        return Err(format!("{text:?} is not \"<uid> <gid>\""));
    };
    let number = |s: &str| s.parse::<u32>().map_err(|_| format!("{s:?} is not a number"));
    let (uid, gid) = (number(uid)?, number(gid)?);
    if uid == 0 || gid == 0 {
        return Err("the tool user may not be root or group root".into());
    }
    Ok((uid, gid))
}

#[cfg(target_os = "linux")]
#[expect(unsafe_code, reason = "capset and the ambient prctl have no safe wrapper in nix")]
mod sys {
    use nix::libc;
    use nix::sys::prctl::{get_no_new_privs, set_no_new_privs};
    use nix::unistd::{Gid, Uid, getgroups, getresgid, getresuid, setgroups, setresgid, setresuid};

    #[repr(C)]
    struct CapHeader {
        version: u32,
        pid: i32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct CapData {
        effective: u32,
        permitted: u32,
        inheritable: u32,
    }

    const CAP_VERSION_3: u32 = 0x2008_0522;
    /// prctl reads each argument as an unsigned long.
    const ZERO: libc::c_ulong = 0;

    fn os(what: &str) -> impl Fn(nix::Error) -> String + '_ {
        move |e| format!("{what}: {e}")
    }

    /// Groups, gid, uid (all three ids), then no capability in any set,
    /// then `no_new_privs`. A change between two non-zero uids keeps
    /// capabilities, so they are cleared here; the checks after make a
    /// missed step fail, not run.
    pub(super) fn drop_to(uid: u32, gid: u32) -> Result<(), String> {
        let (u, g) = (Uid::from_raw(uid), Gid::from_raw(gid));
        setgroups(&[g]).map_err(os("setgroups"))?;
        setresgid(g, g, g).map_err(os("setresgid"))?;
        setresuid(u, u, u).map_err(os("setresuid"))?;
        // SAFETY: plain syscalls with integer arguments and live structs.
        unsafe {
            let all = libc::c_ulong::from(libc::PR_CAP_AMBIENT_CLEAR_ALL.unsigned_abs());
            if libc::prctl(libc::PR_CAP_AMBIENT, all, ZERO, ZERO, ZERO) != 0 {
                return Err(format!("clear ambient: {}", std::io::Error::last_os_error()));
            }
            let mut header = CapHeader { version: CAP_VERSION_3, pid: 0 };
            let data = [CapData::default(); 2];
            if libc::syscall(libc::SYS_capset, &raw mut header, data.as_ptr()) != 0 {
                return Err(format!("capset: {}", std::io::Error::last_os_error()));
            }
            let mut now = [CapData { effective: 1, permitted: 1, inheritable: 1 }; 2];
            if libc::syscall(libc::SYS_capget, &raw mut header, now.as_mut_ptr()) != 0
                || now.iter().any(|d| d.effective | d.permitted | d.inheritable != 0)
            {
                return Err("capabilities remain after capset".into());
            }
        }
        set_no_new_privs().map_err(os("no_new_privs"))?;
        if !get_no_new_privs().map_err(os("no_new_privs"))? {
            return Err("no_new_privs did not take".into());
        }
        let ids = getresuid().map_err(os("getresuid"))?;
        let gids = getresgid().map_err(os("getresgid"))?;
        let groups = getgroups().map_err(os("getgroups"))?;
        if [ids.real, ids.effective, ids.saved] != [u; 3]
            || [gids.real, gids.effective, gids.saved] != [g; 3]
            || groups != [g]
        {
            return Err(format!("the ids did not change to {uid}:{gid}"));
        }
        Ok(())
    }
}

#[cfg(not(target_os = "linux"))]
mod sys {
    pub(super) fn drop_to(_uid: u32, _gid: u32) -> Result<(), String> {
        Err("a tool user needs Linux".into())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::ffi::{OsStr, OsString};
    use std::path::Path;

    use daffy_core::tools::tool_env;

    use super::{command, enter_dir, parse, trusted};

    #[test]
    fn the_program_gets_exactly_the_carried_environment() {
        let env: BTreeMap<OsString, OsString> =
            [("TMPDIR", "/tmp/t"), ("PATH", "/bin")].map(|(k, v)| (k.into(), v.into())).into();
        let text = tool_env::encode(&env);
        let cmd = command(OsStr::new("bash"), vec!["-c".into()], Some(text.into())).unwrap();
        assert_eq!(cmd.get_args().collect::<Vec<_>>(), ["-c"]);
        let set: BTreeMap<OsString, OsString> =
            cmd.get_envs().filter_map(|(k, v)| Some((k.to_owned(), v?.to_owned()))).collect();
        assert_eq!(set, env);
        assert!(command(OsStr::new("bash"), Vec::new(), Some("zz".into())).is_err());
        let plain = command(OsStr::new("bash"), Vec::new(), None).unwrap();
        let changes: Vec<_> = plain.get_envs().collect();
        assert_eq!(changes, [(OsStr::new(tool_env::CWD), None)], "this process's, without CWD");
    }

    #[test]
    fn the_working_directory_is_an_absolute_path_entered_or_an_error_that_names_it() {
        assert!(
            enter_dir(Path::new("work")).unwrap_err().ends_with("work is not an absolute path")
        );
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing");
        let err = enter_dir(&missing).unwrap_err();
        assert!(err.starts_with(&format!("cannot enter {}: ", missing.display())), "{err}");
    }

    #[test]
    fn the_config_is_two_ids_neither_root() {
        assert_eq!(parse("901 901\n"), Ok((901, 901)));
        assert_eq!(parse(" 901\t902 "), Ok((901, 902)));
        for bad in ["", "901", "901 901 0", "x 901", "-1 901", "0 901", "901 0"] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn only_a_config_that_only_root_can_write_is_trusted() {
        assert!(trusted(0, 0o100_444) && trusted(0, 0o100_644));
        assert!(!trusted(900, 0o100_444), "daffy's");
        assert!(!trusted(0, 0o100_664) && !trusted(0, 0o100_646));
    }
}

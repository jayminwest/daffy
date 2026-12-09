//! `daffy fleet edge-secret init|show|rotate|retire` (`fleetd/auth.md`,
//! "Edge secret", daffy-435929): root's files on the fleet VM, no fleetd
//! socket. The secret is 32 random bytes in hex. Only `show` prints it, to
//! stdout and nothing else, for `ssh exe.dev integrations edit fleetd
//! --bearer -`; every other command and error names only the files.
//!
//! - `/etc/daffy/edge-secret`: the current secret (root, 0600).
//! - `/etc/daffy/edge-secret.previous`: the previous one, during a
//!   rotation. fleetd accepts both; `retire` empties it.
//! - A missing or blank file is no secret, for every command as for fleetd.
//!
//! fleetd reads both at start (`LoadCredential=`), so `rotate` and `retire`
//! restart it, and check first that `fleetd.service` runs. `retire` also
//! reads fleetd's records of the last match of each secret
//! (`edge::MATCHED_CURRENT_FILE` in its data directory): it refuses until
//! fleetd has started since the current one was made (fleetd empties its
//! records at start), the current one has passed an agent request since,
//! and the previous one has passed none for [`QUIET`] seconds ([`gate`]).

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read as _, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use clap::Subcommand;
use daffy_core::control::ErrorBody;
use daffy_core::fleet::auth::edge::{self, Matched};
use serde_json::json;

use crate::client::Remote;
use crate::output::{Ctx, Output};

/// Where the secrets are (`edge::SECRET_FILE`'s directory).
pub const DIR: &str = "/etc/daffy";

/// The bytes of a secret, before hex.
const BYTES: usize = 32;

/// The temp file of a new current secret, in [`DIR`].
const NEXT: &str = ".edge-secret.new";

/// fleetd's unit.
const UNIT: &str = "fleetd.service";

/// How long, in seconds, the previous secret must have passed no request
/// before `retire`: fleetd writes its records at most once a minute.
pub const QUIET: u64 = 600;

#[derive(Subcommand)]
pub enum EdgeSecretCommand {
    /// Make the edge secret in /etc/daffy/edge-secret (root, 0600); prints only the file name
    Init,
    /// Write the current edge secret to stdout and nothing else; prints nothing and fails unless it is 64 lowercase hex digits
    Show,
    /// Make a new current secret, keep the old one as the previous (still accepted), restart fleetd
    Rotate,
    /// Remove the previous secret once fleetd saw exe.dev send the new one, restart fleetd
    Retire {
        /// Retire without fleetd's records of the new secret (no agent sends requests, say)
        #[arg(long)]
        force: bool,
    },
}

/// The current and the previous secret's files in `dir`.
fn files(dir: &Path) -> (PathBuf, PathBuf) {
    (dir.join(edge::CREDENTIAL), dir.join(edge::PREVIOUS_CREDENTIAL))
}

fn remote(code: &str, error: String, hint: &str) -> Remote {
    Remote(ErrorBody::new(code, error, Some(hint.to_owned())))
}

/// An IO error on `path` as a failure that names the file, never its text.
fn io_error(path: &Path, e: &io::Error) -> Remote {
    let hint = if e.kind() == io::ErrorKind::PermissionDenied {
        "run it as root: sudo daffy fleet edge-secret ..."
    } else {
        "check /etc/daffy on the fleet VM (docs/runbooks/edge-secret.md)"
    };
    remote("internal", format!("{}: {}", path.display(), e.kind()), hint)
}

fn not_found(current: &Path) -> Remote {
    remote(
        "not_found",
        format!("no edge secret in {}", current.display()),
        "make it with sudo daffy fleet edge-secret init",
    )
}

/// The secret in `path`, trimmed; `None` when it is missing or blank.
fn read_secret(path: &Path) -> Result<Option<String>, Remote> {
    match fs::read_to_string(path) {
        Ok(text) if text.trim().is_empty() => Ok(None),
        Ok(text) => Ok(Some(text.trim().to_owned())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_error(path, &e)),
    }
}

/// A new secret: [`BYTES`] bytes of `/dev/urandom`, in lowercase hex.
fn generate() -> io::Result<String> {
    use std::fmt::Write as _;
    let mut bytes = [0_u8; BYTES];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    let mut hex = String::with_capacity(2 * BYTES);
    for b in bytes {
        let _ = write!(hex, "{b:02x}");
    }
    Ok(hex)
}

/// `text` in the temp file [`NEXT`] of `dir`, mode 0600, synced.
fn write_next(dir: &Path, text: &str) -> Result<PathBuf, Remote> {
    let next = dir.join(NEXT);
    let _ = fs::remove_file(&next);
    write_new(&next, text).map_err(|e| io_error(&next, &e))?;
    Ok(next)
}

/// A new secret ([`generate`]), as a failure that names its source.
fn new_secret() -> Result<String, Remote> {
    generate().map_err(|e| io_error(Path::new("/dev/urandom"), &e))
}

/// Writes `text` and a newline to the new file `path`, mode 0600, synced;
/// fails if it exists.
fn write_new(path: &Path, text: &str) -> io::Result<()> {
    let mut f = OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?;
    f.write_all(text.as_bytes())?;
    f.write_all(b"\n")?;
    f.sync_all()
}

/// Syncs `dir`, so its renames survive a crash.
fn sync_dir(dir: &Path) -> Result<(), Remote> {
    fsync(dir).map_err(|e| io_error(dir, &e))
}

fn fsync(path: &Path) -> io::Result<()> {
    File::open(path)?.sync_all()
}

/// The modification time of `path`.
fn modified(path: &Path) -> io::Result<SystemTime> {
    fs::metadata(path)?.modified()
}

/// `init`: the current secret in `dir`, which must have none yet (a blank
/// file is none, as for `show` and fleetd: it is replaced). Gives its path.
///
/// # Errors
///
/// `conflict` when it has one; the IO error, with its path.
pub fn init(dir: &Path) -> Result<PathBuf, Remote> {
    let (current, _) = files(dir);
    if read_secret(&current)?.is_some() {
        return Err(remote(
            "conflict",
            format!("{} exists", current.display()),
            "keep it, or make a new one with sudo daffy fleet edge-secret rotate",
        ));
    }
    let next = write_next(dir, &new_secret()?)?;
    fs::rename(&next, &current).map_err(|e| io_error(&current, &e))?;
    sync_dir(dir)?;
    Ok(current)
}

/// `show`: the current secret in `dir`, trimmed; only exactly 64
/// lowercase hex digits, so a pipe to exe.dev never gets another text.
///
/// # Errors
///
/// `not_found` with no secret, `invalid` with another text (not shown);
/// the IO error, with its path.
pub fn show(dir: &Path) -> Result<String, Remote> {
    let (current, _) = files(dir);
    let secret = read_secret(&current)?.ok_or_else(|| not_found(&current))?;
    if !edge::is_secret(&secret) {
        return Err(remote(
            "invalid",
            format!("{}: not 64 lowercase hex digits", current.display()),
            "make a new one with sudo daffy fleet edge-secret rotate (docs/runbooks/edge-secret.md)",
        ));
    }
    Ok(secret)
}

/// `rotate`'s files: a new current secret in `dir`, the old one as the
/// previous. Refused while a previous one exists: at most two secrets.
///
/// # Errors
///
/// `not_found` with no current secret, `conflict` with a previous one;
/// the IO error, with its path.
pub fn rotate(dir: &Path) -> Result<(), Remote> {
    let (current, previous) = files(dir);
    read_secret(&current)?.ok_or_else(|| not_found(&current))?;
    if read_secret(&previous)?.is_some() {
        return Err(remote(
            "conflict",
            format!("{} exists: a rotation is under way", previous.display()),
            "install the current secret at exe.dev, then sudo daffy fleet edge-secret retire",
        ));
    }
    let next = write_next(dir, &new_secret()?)?;
    fs::rename(&current, &previous).map_err(|e| io_error(&previous, &e))?;
    fs::rename(&next, &current).map_err(|e| io_error(&current, &e))?;
    sync_dir(dir)
}

/// `retire`'s file: empties the previous secret in `dir` (an empty file,
/// 0600, is no secret; the file stays, since `LoadCredential=` fails
/// fleetd's start on a missing one). `false` when there was none.
///
/// # Errors
///
/// The IO error, with its path.
pub fn retire(dir: &Path) -> Result<bool, Remote> {
    let (_, previous) = files(dir);
    if read_secret(&previous)?.is_none() {
        return Ok(false);
    }
    let next = write_next(dir, "")?;
    fs::rename(&next, &previous).map_err(|e| io_error(&previous, &e))?;
    sync_dir(dir)?;
    Ok(true)
}

fn unix(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

/// One of fleetd's match records in `data`: its unix time; `None` when
/// missing or unreadable.
fn last_match(data: &Path, m: Matched) -> Option<u64> {
    fs::read_to_string(data.join(edge::matched_file(m))).ok()?.trim().parse().ok()
}

/// `retire`'s gate, at `now`, on the secrets in `dir`, fleetd's records in
/// its data directory `data`, and `started`, the unix time fleetd's unit
/// last became active (`ActiveEnterTimestamp`; `None` when unknown).
///
/// - fleetd must have started at or after the current secret was made (its
///   file's time). fleetd empties its records at start, so then a record of
///   the current secret is of this one. An older fleetd (a rotate whose
///   restart failed, or a request just before it) holds the old secret as
///   its current one, and its record says nothing of the new one.
/// - The current secret must have passed an agent request since it was
///   made, and the previous one none for [`QUIET`] seconds.
///
/// Else exe.dev may still send the previous one, and retiring it would
/// refuse every agent.
///
/// # Errors
///
/// `conflict` when the gate is shut; the IO error on the current file.
pub fn gate(dir: &Path, data: &Path, started: Option<u64>, now: SystemTime) -> Result<(), Remote> {
    let (current, _) = files(dir);
    let made = unix(modified(&current).map_err(|e| io_error(&current, &e))?);
    if started.is_none_or(|at| at < made) {
        return Err(stale(started, made));
    }
    if last_match(data, Matched::Current).is_none_or(|at| at < made) {
        return Err(remote(
            "conflict",
            format!(
                "fleetd has no record in {} of an agent request with the current secret since \
                 it was made: exe.dev may not have it",
                data.display()
            ),
            "install it at exe.dev (docs/runbooks/edge-secret.md, \"Rotation\"), wait a minute \
             for the agents' requests, then retire again",
        ));
    }
    let previous = last_match(data, Matched::Previous).filter(|at| *at >= made);
    let ago = previous.map(|at| unix(now).saturating_sub(at));
    if let Some(ago) = ago.filter(|ago| *ago < QUIET) {
        return Err(remote(
            "conflict",
            format!(
                "the previous secret passed an agent request {ago}s ago: exe.dev still sends it"
            ),
            "check the bearer at exe.dev (ssh exe.dev integrations list); retire once the previous \
             one has passed nothing for 10 minutes",
        ));
    }
    Ok(())
}

/// The gate's refusal when fleetd last started at `started` (unix; `None`:
/// unknown), before `made`, the current secret's time.
fn stale(started: Option<u64>, made: u64) -> Remote {
    let since = started.map_or_else(|| "an unknown time".to_owned(), |at| format!("unix {at}"));
    remote(
        "conflict",
        format!(
            "{UNIT} has been active since {since}, before the current secret was made (unix \
             {made}): it may hold the old secret as its current one, so its records say \
             nothing of the new one"
        ),
        "sudo systemctl restart fleetd, check systemctl is-active fleetd, wait a minute for the \
         agents' requests, then retire again",
    )
}

/// The unix time in the output of `systemctl show --timestamp=unix` of
/// `ActiveEnterTimestamp` (`ActiveEnterTimestamp=@<secs>`); `None` for
/// none (never active) or another text.
#[must_use]
pub fn active_since(show: &str) -> Option<u64> {
    let value = show.lines().find_map(|l| l.trim().strip_prefix("ActiveEnterTimestamp="))?;
    value.trim().strip_prefix('@')?.parse().ok()
}

/// The verdict on `systemctl show -p LoadState -p ActiveState` of fleetd:
/// it must be loaded and active.
///
/// # Errors
///
/// `not_found` when the unit is not loaded, `internal` when it is not
/// active; each with the next step.
pub fn unit_ready(show: &str) -> Result<(), Remote> {
    let state =
        |key: &str| show.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('=')).unwrap_or("");
    match (state("LoadState"), state("ActiveState")) {
        ("loaded", "active") => Ok(()),
        ("loaded", active) => Err(remote(
            "internal",
            format!("{UNIT} is {active:?}, not active: nothing changed"),
            "start it (sudo systemctl start fleetd; journalctl -u fleetd -n 50), then again",
        )),
        (load, _) => Err(remote(
            "not_found",
            format!("{UNIT} is not loaded (LoadState={load:?}): nothing changed"),
            "run it on the fleet VM, where fleetd.service runs",
        )),
    }
}

/// The output of `systemctl show <args> fleetd.service`.
fn unit_show(args: &[&str]) -> Result<String, Remote> {
    let out = Command::new("systemctl").arg("show").args(args).arg(UNIT).output().map_err(|e| {
        remote("internal", format!("systemctl: {}", e.kind()), "run it on the fleet VM")
    })?;
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// [`unit_ready`] of the running system.
fn unit_check() -> Result<(), Remote> {
    unit_ready(&unit_show(&["-p", "LoadState", "-p", "ActiveState"])?)
}

/// [`active_since`] of the running system: when fleetd last started.
fn unit_started() -> Result<Option<u64>, Remote> {
    Ok(active_since(&unit_show(&["--timestamp=unix", "-p", "ActiveEnterTimestamp"])?))
}

/// `systemctl restart fleetd.service`, so fleetd loads the files again,
/// then [`unit_check`]. `changed` says what is on disk now, for the error.
fn restart(changed: &str) -> Result<(), Remote> {
    let hint = "fleetd may be down, or run with the secrets it had: check journalctl -u fleetd \
                -n 50, then sudo systemctl restart fleetd (docs/runbooks/edge-secret.md)";
    let fail = |why: String| remote("internal", format!("{changed}, but {why}"), hint);
    match Command::new("systemctl").args(["restart", UNIT]).status() {
        Ok(s) if s.success() => {}
        Ok(s) => return Err(fail(format!("systemctl restart fleetd: {s}"))),
        Err(e) => return Err(fail(format!("systemctl: {}", e.kind()))),
    }
    unit_check().map_err(|e| fail(e.0.error))
}

/// Runs `command` on the files in [`DIR`]; `fleet` is fleetd's data
/// directory, for `retire`'s [`gate`]. `show` writes the secret itself (no
/// newline, no envelope) and gives `None`.
///
/// # Errors
///
/// As each command; a fleetd that does not run; a failed restart.
pub fn execute(
    command: &EdgeSecretCommand,
    fleet: &Path,
    ctx: &mut Ctx<'_>,
) -> anyhow::Result<Option<Output>> {
    let dir = Path::new(DIR);
    let (current, previous) = files(dir);
    let (data, human) = match command {
        EdgeSecretCommand::Init => {
            let path = init(dir)?;
            (json!({ "file": path }), path.display().to_string())
        }
        EdgeSecretCommand::Show => {
            let secret = show(dir)?;
            ctx.out.write_all(secret.as_bytes())?;
            ctx.out.flush()?;
            return Ok(None);
        }
        EdgeSecretCommand::Rotate => {
            unit_check()?;
            rotate(dir)?;
            restart(&format!("new secret in {}", current.display()))?;
            let human = rotated(&current, &previous);
            (json!({ "file": current, "previous": previous, "restarted": true }), human)
        }
        EdgeSecretCommand::Retire { force } => {
            if read_secret(&previous)?.is_some() {
                if *force {
                    ctx.info("--force: fleetd's records not checked")?;
                } else {
                    gate(dir, fleet, unit_started()?, SystemTime::now())?;
                }
                unit_check()?;
            }
            let removed = retire(dir)?;
            if removed {
                restart(&format!("emptied {}", previous.display()))?;
            } else {
                ctx.info(&format!("no {}: nothing to retire", previous.display()))?;
            }
            let human = if removed {
                format!("emptied {}: the previous secret is retired", previous.display())
            } else {
                String::new()
            };
            (json!({ "removed": removed, "restarted": removed }), human)
        }
    };
    Ok(Some(Output::new(data, human)))
}

/// What `rotate` says: the files and the next step, no secret.
fn rotated(current: &Path, previous: &Path) -> String {
    format!(
        "new secret in {}; the old one in {} stays accepted; fleetd restarted.\nnext: install it \
         at exe.dev (docs/runbooks/edge-secret.md, \"Rotation\"), then sudo daffy fleet \
         edge-secret retire",
        current.display(),
        previous.display()
    )
}

#[cfg(test)]
mod tests;

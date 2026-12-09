//! `cargo xtask check-all --linux`: check-all on Linux, as CI runs it. On a
//! Linux host it is check-all. Elsewhere it runs check-all in a container of
//! `xtask/linux.Dockerfile` (CI's OS release, toolchain and tools, as a
//! non-root user), so Linux-only code, timing and kernel limits are tested
//! before a push. The pre-push hook runs it.
//!
//! The checkout is mounted read-only; `target/` and the cargo registry are
//! docker volumes, so a warm run rebuilds only what changed and the host's
//! `target/` is never touched. The image is tagged by a hash of the
//! Dockerfile and the pins, and built once per change of either. The Nix
//! store and cache (check:vm-script) are volumes per image tag. A worktree's
//! git directory and the checkout are also mounted read-only at their host
//! paths, so Nix reads the checkout as git, as on the host.
//!
//! Each run first removes the images and cache volumes no checkout is likely
//! to use again (`prune`: an old image of another tag, a target volume of a
//! removed worktree, a Nix volume of a removed image) and then checks the
//! Docker disk's free space, so a full disk fails early with a hint, not as
//! a gate failure.

use std::io::Write;
use std::os::fd::AsFd;
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};

use crate::{files, pins};

mod prune;

const DOCKERFILE: &str = "xtask/linux.Dockerfile";
const HINT: &str = "hint: install and start Docker (or colima), or run on Linux; \
                    `cargo xtask check-all` runs the gates natively";
const DISK_HINT: &str = "hint: `docker system df` shows what uses the disk; \
                         `docker image prune` and `docker volume rm <name>` free it";
/// Under this free share of the Docker disk, check-all warns.
const DISK_WARN: u64 = 15;
/// Under this free share, check-all stops: agentd tests raise `disk_low`
/// under 10% (spec/core/log.md, `limits.disk_alert`).
const DISK_FAIL: u64 = 10;
const PREFIX: &str = "daffy-check-";

/// Why check-all --linux could not run, and what to do.
struct Fail {
    msg: String,
    hint: &'static str,
}

impl From<String> for Fail {
    fn from(msg: String) -> Self {
        Self { msg, hint: HINT }
    }
}

pub fn check_all(root: &Path, bail: bool, native: impl FnOnce() -> ExitCode) -> ExitCode {
    if cfg!(target_os = "linux") {
        return native();
    }
    match in_container(root, bail) {
        Ok(code) => code,
        Err(Fail { msg, hint }) => {
            eprintln!("✗ check-all --linux: {msg}\n  {hint}");
            ExitCode::FAILURE
        }
    }
}

fn in_container(root: &Path, bail: bool) -> Result<ExitCode, Fail> {
    match Command::new("docker").args(["info", "--format", "{{.ServerVersion}}"]).output() {
        Err(e) => return Err(format!("cannot run docker: {e}").into()),
        Ok(o) if !o.status.success() => return Err(String::from("docker is not running").into()),
        Ok(_) => {}
    }
    let image = image(root)?;
    let volume = |name: &str, at: &str| format!("{PREFIX}{name}:{at}");
    let checkout = format!("{}:/work:ro", root.display());
    let target = format!("target-{}", hash(&root.to_string_lossy()));
    let nix = image.trim_start_matches("daffy-check:");
    prune::prune(root, &image);
    prune::create_target(root, &target);
    disk(&image, &target)?;
    let mut cmd = Command::new("docker");
    cmd.args(["run", "--rm", "--init", "-v", &checkout])
        .args(["-v", &volume(&target, "/work/target")])
        .args(["-v", &volume("registry", "/home/runner/.cargo/registry")])
        .args(["-v", &volume("git", "/home/runner/.cargo/git")])
        .args(["-v", &volume(&format!("nix-{nix}"), "/nix")])
        .args(["-v", &volume(&format!("nix-cache-{nix}"), "/home/runner/.cache/nix")]);
    // A worktree's git dir names the checkout by its host path; libgit2
    // (Nix) opens that path, so the checkout is there too.
    if let Some(git) = outside_git_dir(root) {
        cmd.args(["-v", &format!("{git}:{git}:ro")]);
        cmd.args(["-v", &format!("{}:{}:ro", root.display(), root.display())]);
    }
    // Some engines (colima) show a bind mount's root as owned by root, not
    // by `runner`, and libgit2 (Nix) then refuses to open the checkout. The
    // container is thrown away and the checkout is read-only, so trust every
    // path in it.
    cmd.args(["-e", "CHECK_ALL_VERBOSE", "-w", "/work", &image]).args([
        "sh",
        "-c",
        "git config --global --add safe.directory '*' && exec \"$@\"",
        "sh",
        "cargo",
        "xtask",
        "check-all",
    ]);
    if bail {
        cmd.arg("--bail");
    }
    let status = cmd.status().map_err(|e| format!("cannot run docker: {e}"))?;
    Ok(if status.success() { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

/// The repository's git directory when it is outside `root` (a worktree).
fn outside_git_dir(root: &Path) -> Option<String> {
    let out = Command::new("git")
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .current_dir(root)
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let dir = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (!Path::new(&dir).starts_with(root)).then_some(dir)
}

/// The image's tag; builds it when no image has the tag.
fn image(root: &Path) -> Result<String, String> {
    let dockerfile = files::read(root, DOCKERFILE).map_err(|e| e.join("; "))?;
    let toolchain = pins::toolchain(root).map_err(|e| e.join("; "))?;
    let args = [
        format!("RUST={}", toolchain.channel),
        format!("COMPONENTS={}", toolchain.components.join(",")),
        format!("TOOLS={}", pins::tools(" ")),
        format!("NIX={}", pins::NIX),
    ];
    let key = format!("{dockerfile}\n{}", args.join("\n"));
    let tag = format!("daffy-check:{:016x}", fnv(key.as_bytes()));
    let have = Command::new("docker")
        .args(["image", "inspect", &tag])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if have {
        return Ok(tag);
    }
    eprintln!("check-all --linux: building {tag} from {DOCKERFILE} (once per pin change)");
    let mut build = Command::new("docker");
    build.args(["build", "--tag", &tag]);
    for a in &args {
        build.args(["--build-arg", a]);
    }
    // No build context: the Dockerfile copies nothing. Its output goes to
    // stderr; stdout stays the gate lines.
    let mut child = build
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::from(
            std::io::stderr().as_fd().try_clone_to_owned().map_err(|e| e.to_string())?,
        ))
        .spawn()
        .map_err(|e| format!("cannot run docker build: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(dockerfile.as_bytes()).map_err(|e| format!("docker build: {e}"))?;
    }
    let status = child.wait().map_err(|e| format!("docker build: {e}"))?;
    if status.success() { Ok(tag) } else { Err(format!("docker build of {DOCKERFILE} failed")) }
}

/// Stops early when the Docker disk is too full for the gates; warns when
/// it is close.
fn disk(image: &str, target: &str) -> Result<(), Fail> {
    let mount = format!("{PREFIX}{target}:/t");
    let args = ["run", "--rm", "-v", &mount, "--entrypoint", "df", image, "-Pk", "/t"];
    let free = run("docker", &args).ok().as_deref().and_then(free_percent);
    match free.map(disk_check) {
        Some(Err(fail)) => return Err(fail),
        Some(Ok(Some(warning))) => eprintln!("{warning}"),
        Some(Ok(None)) => {}
        None => eprintln!("check-all --linux: warning: cannot read the docker disk's free space"),
    }
    Ok(())
}

/// The verdict on `free` percent of the Docker disk: a failure, a warning or
/// nothing.
fn disk_check(free: u64) -> Result<Option<String>, Fail> {
    if free < DISK_FAIL {
        return Err(Fail {
            msg: format!(
                "disk_low: the docker disk has {free}% free; the gates need {DISK_FAIL}% \
                 (agentd tests raise disk_low under it)"
            ),
            hint: DISK_HINT,
        });
    }
    Ok((free < DISK_WARN).then(|| {
        format!(
            "check-all --linux: warning: the docker disk has {free}% free; \
             under {DISK_FAIL}% check-all stops\n  {DISK_HINT}"
        )
    }))
}

/// The free percent of the filesystem in `df -Pk` output.
fn free_percent(df: &str) -> Option<u64> {
    let fields: Vec<&str> = df.lines().nth(1)?.split_whitespace().collect();
    let size: u64 = fields.get(1)?.parse().ok()?;
    let avail: u64 = fields.get(3)?.parse().ok()?;
    (size > 0).then(|| avail * 100 / size)
}

/// Runs a command; its stdout on success.
fn run(program: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new(program)
        .args(args)
        .stderr(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run {program}: {e}"))?;
    if !out.status.success() {
        return Err(format!("{program} {} failed", args.first().unwrap_or(&"")));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The hash a target volume's name carries for a checkout path.
fn hash(path: &str) -> String {
    format!("{:016x}", fnv(path.as_bytes()))
}

fn is_hash(s: &str) -> bool {
    s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// FNV-1a: a stable 64-bit hash for cache keys.
fn fnv(bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x100_0000_01b3))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fnv_is_stable() {
        assert_eq!(fnv(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv(b"a"), 0xaf63_dc4c_8601_ec8c);
    }

    #[test]
    fn the_disk_check_fails_under_10_and_warns_under_15_percent() {
        assert!(
            disk_check(9).is_err_and(|f| f.msg.starts_with("disk_low:") && f.hint == DISK_HINT)
        );
        assert!(disk_check(14).is_ok_and(|w| w.is_some_and(|w| w.contains("docker system df"))));
        assert!(disk_check(15).is_ok_and(|w| w.is_none()));
    }

    #[test]
    fn free_percent_reads_df_output() {
        let df = "Filesystem 1024-blocks Used Available Capacity Mounted on\n\
                  /dev/vda1 1000 870 130 87% /t\n";
        assert_eq!(free_percent(df), Some(13));
        assert_eq!(free_percent("Filesystem\n"), None);
        assert_eq!(free_percent(""), None);
    }
}

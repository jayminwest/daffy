//! Test support for the workspace's tests, with the `test-support` feature
//! (each crate's `[dev-dependencies]` turn it on). Never in a release build.

use std::fs::{File, TryLockError};
use std::net::TcpListener;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

/// The first port [`unused_port`] gives.
const FIRST: u32 = 20_000;
/// How many ports [`unused_port`] can give.
const COUNT: u32 = 12_000;

/// A local port that no listener holds now and that no other caller of this
/// function, in this process or another, gets while this process runs: for a
/// URL a test keeps across a restart, or one where nothing listens.
///
/// The port is outside the ephemeral range of Linux (32768-60999) and macOS
/// (49152-65535), so no bind to port 0 takes it. A port from a bind to port 0
/// that a test frees goes back to that range, where another test's bind to
/// port 0 can take it first (daffy-80e8, daffy-e7bf).
///
/// Test binaries run as separate processes at once (other crates, other
/// worktrees, `check-all` gates side by side). Each call takes an exclusive
/// lock on `<tmp>/daffy-test-ports/<port>` and holds it until the process
/// exits, so a port one process has is skipped by every other.
///
/// # Panics
///
/// The lock directory cannot be made, or every port is taken.
#[must_use]
#[expect(
    clippy::panic,
    clippy::expect_used,
    reason = "a test helper that cannot give a port fails the test loudly"
)]
pub fn unused_port() -> u16 {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    static HELD: Mutex<Vec<File>> = Mutex::new(Vec::new());
    let dir = std::env::temp_dir().join("daffy-test-ports");
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
    // Processes start apart, so they seldom try the same ports.
    let start = std::process::id().wrapping_mul(7919);
    for _ in 0..COUNT {
        let n = start.wrapping_add(NEXT.fetch_add(1, Ordering::Relaxed)) % COUNT;
        let port = u16::try_from(FIRST + n).expect("FIRST + COUNT fits in u16");
        let path = dir.join(port.to_string());
        let lock = File::options().create(true).truncate(false).write(true).open(&path);
        let lock = lock.unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => continue,
            Err(TryLockError::Error(e)) => panic!("{}: {e}", path.display()),
        }
        if TcpListener::bind(("127.0.0.1", port)).is_ok() {
            HELD.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(lock);
            return port;
        }
    }
    panic!("no unused port in {FIRST}-{}", FIRST + COUNT - 1);
}

/// A stand-in for `daffy-tool-exec` that does what it does after its drop:
/// it enters the directory in `DAFFY_TOOL_CWD` (`tools::tool_env::CWD`),
/// then runs its arguments. It does not drop: it runs as the test. The
/// script is `<tmp>/daffy-test-tool-exec-<hash>`, which every test process
/// shares (written beside it, then renamed into place).
///
/// # Panics
///
/// The script cannot be written.
#[must_use]
#[expect(clippy::expect_used, reason = "a test helper that cannot be made fails the test loudly")]
pub fn tool_exec() -> &'static std::path::Path {
    use std::os::unix::fs::PermissionsExt as _;
    static PATH: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    PATH.get_or_init(|| {
        let cwd = crate::tools::tool_env::CWD;
        let script = format!(
            "#!/bin/sh\nif [ -n \"${{{cwd}+x}}\" ]; then\n  \
             cd \"${cwd}\" || exit 126\n  unset {cwd}\nfi\nexec \"$@\"\n"
        );
        let hash = crate::Hash::of(script.as_bytes());
        let dir = std::env::temp_dir();
        let path = dir.join(format!("daffy-test-tool-exec-{}", &hash.hex()[..12]));
        if !path.exists() {
            let tmp = dir.join(format!("daffy-test-tool-exec.{}", std::process::id()));
            std::fs::write(&tmp, script).expect("the script");
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))
                .expect("its mode");
            std::fs::rename(&tmp, &path).expect("the script in place");
        }
        path
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unused_ports_are_distinct_free_and_outside_the_ephemeral_ranges() {
        let ports: Vec<u16> = (0..20).map(|_| unused_port()).collect();
        let mut sorted = ports.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), ports.len());
        for p in ports {
            assert!((20_000..32_000).contains(&p), "{p}");
            TcpListener::bind(("127.0.0.1", p)).unwrap();
        }
    }

    #[test]
    fn a_port_another_holder_has_locked_is_skipped() {
        let first = unused_port();
        // The next call's lock on `first` is another open file: flock refuses it.
        let path = std::env::temp_dir().join("daffy-test-ports").join(first.to_string());
        let other = File::open(&path).unwrap();
        assert!(matches!(other.try_lock(), Err(TryLockError::WouldBlock)));
    }
}

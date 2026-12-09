//! agentd's stderr for its threads: the journal on a VM. [`Stderr`] writes
//! straight to fd 2 and takes no lock of `std::io::stderr()`, so no thread
//! that holds that lock (a `StderrLock` that lives as long as `main`) can
//! stop a line from another thread. A thread that waits for that lock
//! waits forever, and it may hold the store or the background watch.

use std::io::{self, Write};
use std::sync::Arc;

use daffy_core::hooks::Sink;

/// fd 2, with no lock. Each `write` is one `write(2)`.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct Stderr;

impl Write for Stderr {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        nix::unistd::write(io::stderr(), buf).map_err(io::Error::from)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The [`Sink`] of agentd's lines: each line and its newline in one write.
pub(crate) fn sink() -> Sink {
    Arc::new(|line: &str| {
        let mut bytes = Vec::with_capacity(line.len() + 1);
        bytes.extend_from_slice(line.as_bytes());
        bytes.push(b'\n');
        let _ = Stderr.write_all(&bytes);
    })
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;

    /// `main` once held `io::stderr().lock()` for its whole life, and the
    /// sink took the same lock: the background watcher's first error line
    /// blocked it for good, so a pause never froze a job.
    #[test]
    fn a_line_goes_out_while_another_thread_holds_the_stderr_lock() {
        let held = io::stderr().lock();
        let (done, wait) = mpsc::channel();
        std::thread::spawn(move || {
            sink()("agentd test: a line while the stderr lock is held");
            let _ = done.send(());
        });
        let sent = wait.recv_timeout(Duration::from_secs(10));
        drop(held);
        assert!(sent.is_ok(), "the sink waited for the stderr lock");
    }
}

//! A secret from stdin, never from argv: argv shows in `ps` and lands in
//! the shell's history. At a terminal the text is not echoed.

use std::io::{self, BufRead, IsTerminal};
use std::os::fd::AsFd;

use crate::output::Ctx;

/// One line of `input` without its line end. When stdin is a terminal it
/// prints `prompt` on stderr and turns echo off while the line is read.
pub fn read_line(input: &mut dyn BufRead, ctx: &mut Ctx<'_>, prompt: &str) -> io::Result<String> {
    let stdin = io::stdin();
    let mut line = if stdin.is_terminal() {
        ctx.notice(prompt)?;
        hidden(&stdin, input)?
    } else {
        let mut line = String::new();
        input.read_line(&mut line)?;
        line
    };
    let end = line.trim_end_matches('\n').trim_end_matches('\r').len();
    line.truncate(end);
    Ok(line)
}

/// One line of `input` with the echo of terminal `tty` off. The echo
/// comes back also when the read fails.
fn hidden(tty: impl AsFd, input: &mut dyn BufRead) -> io::Result<String> {
    use nix::sys::termios::{LocalFlags, SetArg, tcgetattr, tcsetattr};
    let old = tcgetattr(&tty).map_err(io::Error::from)?;
    let mut quiet = old.clone();
    quiet.local_flags.remove(LocalFlags::ECHO);
    tcsetattr(&tty, SetArg::TCSANOW, &quiet).map_err(io::Error::from)?;
    let mut line = String::new();
    let read = input.read_line(&mut line);
    let _ = tcsetattr(&tty, SetArg::TCSANOW, &old);
    read.map(|_| line)
}

#[cfg(test)]
mod tests {
    use std::io::{BufReader, Read, Write};
    use std::time::{Duration, Instant};

    use nix::sys::termios::{LocalFlags, tcgetattr};

    use super::*;

    fn echo(tty: impl AsFd) -> bool {
        tcgetattr(tty).unwrap().local_flags.contains(LocalFlags::ECHO)
    }

    #[test]
    fn a_secret_typed_at_a_terminal_is_not_echoed_and_the_echo_comes_back() {
        let pty = nix::pty::openpty(None, None).unwrap();
        let mut master = std::fs::File::from(pty.master);
        let tty = std::fs::File::from(pty.slave);
        assert!(echo(&tty));
        let (reader, input) = (tty.try_clone().unwrap(), tty.try_clone().unwrap());
        let read = std::thread::spawn(move || hidden(&reader, &mut BufReader::new(input)));
        // Type only once the echo is off: the terminal echoes at input time.
        let start = Instant::now();
        while echo(&tty) {
            assert!(start.elapsed() < Duration::from_secs(10), "the echo stays on");
            std::thread::sleep(Duration::from_millis(5));
        }
        master.write_all(b"xoxe-secret\n").unwrap();
        assert_eq!(read.join().unwrap().unwrap(), "xoxe-secret\n");
        assert!(echo(&tty), "the echo is back after the read");
        // Nothing came back to the terminal's screen.
        let flags = nix::fcntl::fcntl(&master, nix::fcntl::FcntlArg::F_GETFL).unwrap();
        let flags = nix::fcntl::OFlag::from_bits_truncate(flags) | nix::fcntl::OFlag::O_NONBLOCK;
        nix::fcntl::fcntl(&master, nix::fcntl::FcntlArg::F_SETFL(flags)).unwrap();
        let mut shown = [0_u8; 64];
        let n = master.read(&mut shown).unwrap_or(0);
        assert!(!String::from_utf8_lossy(&shown[..n]).contains("secret"), "echoed");
    }

    #[test]
    fn a_failed_read_at_a_terminal_still_turns_the_echo_back_on() {
        struct Broken;
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::other("gone"))
            }
        }
        let pty = nix::pty::openpty(None, None).unwrap();
        let tty = std::fs::File::from(pty.slave);
        assert!(hidden(&tty, &mut BufReader::new(Broken)).is_err());
        assert!(echo(&tty));
    }
}

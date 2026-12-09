//! The `fleetd` daemon on the fleet VM. All logic is in the library.

use std::io;
use std::process::ExitCode;

fn main() -> ExitCode {
    // No `lock()`: a lock held for the whole run would stop every line
    // that another thread writes to stdout or stderr (as in agentd).
    ExitCode::from(fleetd::run(std::env::args_os(), &mut io::stdout(), &mut io::stderr()))
}

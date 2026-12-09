//! The `agentd` daemon: runs exactly one agent. All logic is in the library.

use std::io;
use std::process::ExitCode;

use daffy_core::provider::ApiKey;

fn main() -> ExitCode {
    // Step 0 (`agentd/startup.md`): take the key before any thread starts.
    #[expect(unsafe_code, reason = "the key leaves the environment before any thread starts")]
    // SAFETY: `main` has started no thread yet.
    let key = unsafe { ApiKey::take_from_env() }.ok();
    // No `lock()`: a lock held for the whole run would stop every line
    // that another thread writes to stdout or stderr.
    ExitCode::from(agentd::run(std::env::args_os(), key, &mut io::stdout(), &mut io::stderr()))
}

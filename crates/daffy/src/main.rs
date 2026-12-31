//! The `daffy` CLI: a thin front end over `daffy-core` and agentd's control
//! socket. It turns argv into socket requests and answers into the output
//! contract in docs/cli.md.

mod chat;
mod cli;
mod client;
mod commands;
mod def;
mod edge_secret;
mod enroll;
mod files;
mod fleet;
mod fleet_command;
mod git;
mod github;
mod machine;
mod output;
mod proc;
mod proc_logs;
mod replica;
mod secret;
mod stream;
mod supervise;
#[cfg(test)]
mod tests;
mod tools;

use std::io::{self, BufReader, IsTerminal};
use std::process::ExitCode;

fn main() -> ExitCode {
    let color = output::color_enabled(
        std::env::var_os("NO_COLOR").is_some(),
        std::env::var("FORCE_COLOR").ok().as_deref(),
        io::stdout().is_terminal(),
    );
    // No `lock()`: a lock held for the whole run would stop every line
    // that another thread writes to stdout or stderr (as in agentd).
    let io = cli::Io {
        input: Box::new(BufReader::new(io::stdin())),
        out: &mut io::stdout(),
        err: &mut io::stderr(),
        color,
    };
    ExitCode::from(cli::run(std::env::args_os(), io))
}

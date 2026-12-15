//! The `daffy-tui` binary: the process's ends for `daffy_tui::run`.

use std::io::{self, IsTerminal};
use std::process::ExitCode;

fn main() -> ExitCode {
    let terminal = io::stdout().is_terminal() && io::stdin().is_terminal();
    let color = io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    let io = daffy_tui::Io { out: &mut io::stdout(), err: &mut io::stderr(), color, terminal };
    ExitCode::from(daffy_tui::run(std::env::args_os(), io))
}

//! `agentd codemode`: the child that runs one `codemode` script
//! (`core/codemode.md`, "Process"; `agentd/vm.md`). agentd runs it as the
//! tool user, `daffy-tool-exec <agentd> codemode`. It has no DB, no network
//! and no file access: it reads a `start` line and answers on stdin, and
//! writes calls, console lines and `done` on stdout ([`protocol`]). agentd
//! logs, sends and answers every call; the child never sends one itself.

mod child;
mod gateway;
mod memory;
mod procedure;
pub mod protocol;
mod sandbox;
mod script;
mod tools;

use std::io::{BufRead, Write};

pub use child::Launch;
pub(crate) use child::{Child, Heard};
pub use gateway::{Gateway, Parts};
pub use procedure::RUNTIME as PROC_RUNTIME;
pub use sandbox::{RUNTIME, Wire, run};
pub use tools::{Reach, add_tools};

use protocol::{Answer, FromChild, ProcIn, ToChild};

/// The argument that runs the child (`agentd codemode`).
pub const COMMAND: &str = "codemode";

/// Runs the child over `input` and `output`: the `start` line, then the
/// script to its `done` line.
///
/// # Errors
///
/// No `start` line, a bad line, or a pipe that broke: the child exits
/// non-zero with the text.
pub fn serve(mut input: Box<dyn BufRead>, output: Box<dyn Write>) -> Result<(), String> {
    let start = match protocol::read_line::<ToChild>(&mut input)? {
        Some(ToChild::Start(start)) => start,
        Some(_) => return Err("the first line is not a start line".into()),
        None => return Err("no start line".into()),
    };
    run(&start, Box::new(Lines { input, output })).map(|_| ())
}

/// The [`Wire`] of JSON lines on a pipe.
struct Lines {
    input: Box<dyn BufRead>,
    output: Box<dyn Write>,
}

impl Wire for Lines {
    fn send(&mut self, line: &FromChild) -> Result<(), String> {
        protocol::write_line(&mut self.output, line)
    }

    fn receive(&mut self) -> Result<Answer, String> {
        match protocol::read_line::<ToChild>(&mut self.input)? {
            Some(ToChild::Result(answer)) => Ok(answer),
            Some(ToChild::Start(_)) => Err("a second start line".into()),
            Some(_) => Err("a procedure line to a codemode script".into()),
            None => Err("the input ended before every call was answered".into()),
        }
    }

    fn receive_proc(&mut self) -> Result<ProcIn, String> {
        match protocol::read_line::<ToChild>(&mut self.input)? {
            Some(ToChild::Answer(answer)) => Ok(ProcIn::Answer(answer)),
            Some(ToChild::RunStep(step)) => Ok(ProcIn::RunStep(step.n)),
            Some(ToChild::Start(_)) => Err("a second start line".into()),
            Some(ToChild::Result(_)) => Err("a codemode answer to a procedure".into()),
            None => Err("the input ended before every call was answered".into()),
        }
    }
}

#[cfg(test)]
mod parent_tests;
#[cfg(test)]
mod tests;

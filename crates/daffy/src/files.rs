//! `daffy files` (`fleetd/dashboard.md`, "Files"): a read-only look at
//! this VM's files as the user that runs it. No socket, no agentd: the
//! core reads the disk ([`daffy_core::files`]). fleetd runs it on an agent
//! VM as `agent`, through `daffy-exe-api`, with `--path-b64 --json`.

use std::fmt::Write as _;
use std::path::PathBuf;

use clap::{Args, Subcommand};
use daffy_core::Timestamp;
use daffy_core::control::ErrorBody;
use daffy_core::files::{self, Content, FilesError, Kind, Listing};
use daffy_core::timefmt::{self, Zone};

use crate::client::Remote;
use crate::output::{Ctx, Output};

#[derive(Subcommand)]
pub enum FilesCommand {
    /// List a directory: one line per entry, by name
    Ls {
        #[command(flatten)]
        path: PathArg,
        /// At most this many entries
        #[arg(long, value_name = "N", default_value_t = files::LIMIT)]
        limit: u32,
    },
    /// Print a file's text: the first --max bytes
    Cat {
        #[command(flatten)]
        path: PathArg,
        /// At most this many bytes of text
        #[arg(long, value_name = "BYTES", default_value_t = files::MAX)]
        max: u64,
    },
}

/// The path: an argument, or `--path-b64` (no shell quoting needed).
#[derive(Args)]
pub struct PathArg {
    /// An absolute path, or one that starts with ~
    #[arg(required_unless_present = "path_b64", conflicts_with = "path_b64")]
    path: Option<PathBuf>,
    /// The path as base64 of its bytes
    #[arg(long, value_name = "B64")]
    path_b64: Option<String>,
}

impl PathArg {
    fn get(&self) -> Result<PathBuf, FilesError> {
        match (&self.path, &self.path_b64) {
            (_, Some(b64)) => files::decode(b64),
            (Some(p), None) => files::checked(p.clone()),
            (None, None) => Err(FilesError::BadPath("give a path".into())),
        }
    }
}

impl FilesCommand {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Ls { .. } => "files ls",
            Self::Cat { .. } => "files cat",
        }
    }
}

fn remote(e: &FilesError) -> anyhow::Error {
    Remote(ErrorBody::new(e.code(), e.to_string(), e.hint())).into()
}

/// Runs `command` on this VM's disk.
pub fn execute(command: &FilesCommand, ctx: &mut Ctx<'_>) -> anyhow::Result<Output> {
    match command {
        FilesCommand::Ls { path, limit } => {
            let l = path.get().and_then(|p| files::ls(&p, *limit)).map_err(|e| remote(&e))?;
            if l.truncated {
                ctx.warn(&format!(
                    "{} has more than {limit} entries: these are the first",
                    l.path
                ))?;
            }
            let human = listing(&l);
            Ok(Output::new(serde_json::to_value(&l)?, human))
        }
        FilesCommand::Cat { path, max } => {
            let c = path.get().and_then(|p| files::cat(&p, *max)).map_err(|e| remote(&e))?;
            if c.truncated {
                ctx.warn(&format!("{} has {} bytes: these are the first {max}", c.path, c.size))?;
            }
            let human = content(&c);
            Ok(Output::new(serde_json::to_value(&c)?, human))
        }
    }
}

/// `<mode>  <size>  <time UTC>  <name>`, `/` after a directory and
/// ` -> <target>` after a symlink.
fn listing(l: &Listing) -> String {
    let mut out = String::new();
    for e in &l.entries {
        let at = timefmt::absolute(Timestamp(e.mtime / 1_000_000), &Zone::utc());
        let tail = match (e.kind, &e.target) {
            (Kind::Dir, _) => "/".to_owned(),
            (_, Some(t)) => format!(" -> {t}"),
            _ => String::new(),
        };
        let _ = writeln!(out, "{}  {:>10}  {at}  {}{tail}", e.mode, e.size, e.name);
    }
    out.trim_end().to_owned()
}

/// The text as it is; for a binary file, one line that says so.
fn content(c: &Content) -> String {
    match &c.text {
        Some(text) => text.strip_suffix('\n').unwrap_or(text).to_owned(),
        None => format!("{}: binary, {} bytes, {}", c.path, c.size, c.sha256),
    }
}

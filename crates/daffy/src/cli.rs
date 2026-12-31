//! Argv in, exit code out. All IO goes through the [`Io`] passed to [`run`], so
//! tests drive the whole CLI in-process. Add a command: a `Command` variant (its
//! doc comment is its help), a `name` arm and an arm in `commands::execute`.

use std::ffi::OsString;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

use clap::builder::styling::{AnsiColor, Styles};
use clap::error::ErrorKind;
use clap::{CommandFactory, Parser, Subcommand};
use serde_json::json;

use crate::client::{Client, Options};
use crate::commands;
use crate::def::{self, DefCommand};
use crate::edge_secret;
use crate::enroll;
use crate::files::{self, FilesCommand};
use crate::fleet::{self, FleetClient};
use crate::git::{self, GitCommand};
use crate::github::{self, GithubCommand, KeyCommand};
use crate::machine::{self, MachineCommand};
use crate::output::{Ctx, Failure, Output, exit};
use crate::proc::{self, ProcCommand};
use crate::replica::{self, ReplicaCommand};
use crate::supervise::{self, FleetCommand};
use crate::tools::{self, ToolsCommand};

const STYLES: Styles = Styles::styled()
    .header(AnsiColor::White.on_default().bold())
    .usage(AnsiColor::White.on_default().bold())
    .literal(AnsiColor::Green.on_default())
    .placeholder(AnsiColor::BrightBlack.on_default());

#[derive(Parser)]
#[command(
    name = "daffy",
    about = "A minimal runtime for running fleets of durable agents, each in its own VM.",
    version,
    disable_version_flag = true,
    disable_help_subcommand = true,
    styles = STYLES,
    help_template = "{name} v{version} — {about}\n\n{usage-heading} {usage}\n\n{all-args}{after-help}",
    after_help = "Run 'daffy <command> --help' for command-specific help."
)]
#[expect(clippy::struct_excessive_bools, reason = "independent global flags")]
struct Cli {
    /// Machine-readable JSON output
    #[arg(long, global = true)]
    json: bool,
    /// Silence progress and confirmations
    #[arg(short, long, global = true)]
    quiet: bool,
    /// Extra diagnostics on stderr
    #[arg(long, global = true)]
    verbose: bool,
    /// Print the version
    #[arg(short = 'v', long)]
    version: bool,
    /// The agent's data directory [default: /var/lib/daffy on an agent VM, else ~/.daffy]
    #[arg(long, global = true, value_name = "DIR")]
    data: Option<PathBuf>,
    /// fleetd's data directory, for the fleet VM's commands [default: /var/lib/fleetd]
    #[arg(long, global = true, value_name = "DIR")]
    fleet: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
pub enum Command {
    #[command(flatten)]
    Agent(AgentCommand),
    /// Agent definitions in fleetd (on the fleet VM)
    Def {
        #[command(subcommand)]
        command: DefCommand,
    },
    /// Procedures in fleetd: versions, enable, runs (on the fleet VM)
    Proc {
        #[command(subcommand)]
        command: ProcCommand,
    },
    /// Restore an agent's log from its fleetd replica (on the fleet VM)
    Restore { agent: String },
    /// Agent replicas in fleetd (on the fleet VM)
    Replica {
        #[command(subcommand)]
        command: ReplicaCommand,
    },
    /// Supervise the fleet: status, kill switch, budget, holds, alerts (on the fleet VM)
    Fleet {
        #[command(subcommand)]
        command: FleetCommand,
    },
    /// The tool gateway: backends, the catalog, each agent's grants and calls (on the fleet VM)
    Tools {
        #[command(subcommand)]
        command: ToolsCommand,
    },
    /// Which repos each agent's git reaches through fleetd (on the fleet VM)
    Git {
        #[command(subcommand)]
        command: GitCommand,
    },
    /// The fleet's GitHub App: status, and the App's private key (fleetd/github-app.md)
    Github {
        #[command(subcommand)]
        command: GithubCommand,
    },
    /// The machines that may enroll and sign :8081 requests (on the fleet VM)
    Machine {
        #[command(subcommand)]
        command: MachineCommand,
    },
    /// Read this VM's files as your user: list a directory, print a file. Only reads
    Files {
        #[command(subcommand)]
        command: FilesCommand,
    },
    /// Enroll this machine with fleetd and save its machine key (fleetd/self-hosted.md)
    Enroll(enroll::EnrollArgs),
}

/// The commands on agentd's control socket.
#[derive(Subcommand)]
pub enum AgentCommand {
    /// Send one message to the agent
    Send {
        /// The message; several words are joined with spaces
        #[arg(required = true, num_args = 1..)]
        text: Vec<String>,
    },
    /// Send each line of stdin and print the conversation
    Chat {
        /// Also print the conversation after this seq
        #[arg(long, value_name = "SEQ")]
        since: Option<u64>,
        /// Also print a line for each step
        #[arg(long)]
        steps: bool,
    },
    /// Pause the agent: no step starts until 'daffy resume'
    Pause {
        /// Why; the log and 'daffy status' show it
        reason: Vec<String>,
    },
    /// Resume a paused agent
    Resume,
    /// Print what the agent does now
    Status,
    /// Print events from the agent's log
    Log {
        /// Only events after this seq
        #[arg(long, value_name = "SEQ", default_value_t = 0)]
        since: u64,
        /// Keep printing new events
        #[arg(long)]
        follow: bool,
        /// Only these event kinds, comma-separated
        #[arg(long, value_name = "K,...", value_delimiter = ',')]
        kinds: Vec<String>,
        /// Only the kinds of these groups (the dashboard log's filter bar), comma-separated
        #[arg(long, visible_alias = "group", value_name = "G,...", value_delimiter = ',')]
        groups: Vec<String>,
    },
    /// Ask for a compaction of the agent's context
    Compact {
        /// Compact now; the agent must be paused
        #[arg(long)]
        emergency: bool,
        /// Why
        reason: Vec<String>,
    },
    /// Remove a secret from every event before the head, and from the replica.
    /// The exact text is one line of stdin, not shown at a terminal; the log
    /// keeps '[purged]' in its place
    Purge {
        /// Why; the log keeps it, never the text
        #[arg(long, required = true)]
        reason: String,
    },
}

impl Command {
    fn name(&self) -> &'static str {
        match self {
            Self::Agent(c) => c.name(),
            Self::Def { command } => command.name(),
            Self::Proc { command } => command.name(),
            Self::Restore { .. } => "restore",
            Self::Replica { command } => command.name(),
            Self::Fleet { command } => command.name(),
            Self::Tools { command } => command.name(),
            Self::Git { command } => command.name(),
            Self::Github { command } => command.name(),
            Self::Machine { command } => command.name(),
            Self::Files { command } => command.name(),
            Self::Enroll(_) => "enroll",
        }
    }

    /// Writes its output as it goes: no envelope with `--json`.
    fn streams(&self) -> bool {
        matches!(
            self,
            Self::Agent(AgentCommand::Chat { .. } | AgentCommand::Log { follow: true, .. })
                | Self::Proc { command: ProcCommand::Logs { follow: true, .. } }
        )
    }
}

impl AgentCommand {
    fn name(&self) -> &'static str {
        match self {
            Self::Send { .. } => "send",
            Self::Chat { .. } => "chat",
            Self::Pause { .. } => "pause",
            Self::Resume => "resume",
            Self::Status => "status",
            Self::Log { .. } => "log",
            Self::Compact { .. } => "compact",
            Self::Purge { .. } => "purge",
        }
    }
}

/// The streams of one run.
pub struct Io<'a> {
    /// stdin, for `daffy chat`.
    pub input: Box<dyn BufRead + Send>,
    pub out: &'a mut dyn Write,
    pub err: &'a mut dyn Write,
    pub color: bool,
}

/// Argv in, exit code out, with the default client options.
pub fn run<I, T>(args: I, io: Io<'_>) -> u8
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    run_with(args, io, Options::default())
}

/// As [`run`], with the client's `opts`.
pub fn run_with<I, T>(args: I, io: Io<'_>, opts: Options) -> u8
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let args: Vec<OsString> = args.into_iter().map(Into::into).collect();
    let json = args.iter().any(|a| a == "--json");
    let Io { input, out, err, color } = io;
    let result = match Cli::try_parse_from(&args) {
        Ok(cli) => dispatch(&cli, input, Ctx::new(out, err, cli.json, color), opts),
        Err(e) => parse_error(&e, Ctx::new(out, err, json, color)),
    };
    // A closed stdout (`| head`) is success, not a crash.
    result.unwrap_or_else(|e| {
        if e.kind() == io::ErrorKind::BrokenPipe { exit::OK } else { exit::ERROR }
    })
}

/// fleetd's data directory: `--fleet`, else [`fleet::DEFAULT_DIR`].
fn fleet_dir(cli: &Cli) -> PathBuf {
    cli.fleet.clone().unwrap_or_else(|| PathBuf::from(fleet::DEFAULT_DIR))
}

fn dispatch(
    cli: &Cli,
    input: Box<dyn BufRead + Send>,
    mut ctx: Ctx<'_>,
    opts: Options,
) -> io::Result<u8> {
    ctx.quiet = cli.quiet;
    ctx.verbose = cli.verbose;
    if cli.version {
        return version(&mut ctx);
    }
    let Some(command) = &cli.command else {
        let help = Cli::command().render_help();
        let text = if ctx.color { help.ansi().to_string() } else { help.to_string() };
        write!(ctx.out, "{text}")?;
        return Ok(exit::OK);
    };
    ctx.command = command.name();
    ctx.stream = command.streams();
    let command = match command {
        Command::Agent(command) => command,
        // The disk only: no socket, no data directory.
        Command::Files { command } => {
            let output = files::execute(command, &mut ctx);
            return finish(output.map(Some), &mut ctx);
        }
        // Root's files on the fleet VM, not fleetd's socket.
        Command::Fleet { command: FleetCommand::EdgeSecret { command } } => {
            let output = edge_secret::execute(command, &fleet_dir(cli), &mut ctx);
            return finish(output, &mut ctx);
        }
        // The operator's machine and ssh, not fleetd's socket.
        Command::Github {
            command: GithubCommand::Key { command: KeyCommand::Install(install) },
        } => {
            let output = github::install(install, &mut ctx);
            return finish(output.map(Some), &mut ctx);
        }
        // agentd enroll, through the agentd next to this daffy or on PATH.
        Command::Enroll(args) => return enroll::execute(args, input, &mut ctx),
        fleet_command => {
            let dir = fleet_dir(cli);
            ctx.debug(&format!("fleetd directory {}", dir.display()))?;
            let fleet = FleetClient::new(&dir, opts);
            let output = match fleet_command {
                Command::Def { command } => def::execute(command, &fleet, &mut ctx),
                Command::Proc { command } => {
                    return finish(proc::execute(command, &fleet, &mut ctx), &mut ctx);
                }
                Command::Restore { agent } => replica::restore(agent, &fleet),
                Command::Replica { command } => replica::execute(command, &fleet),
                Command::Fleet { command } => supervise::execute(command, &fleet, &mut ctx),
                Command::Tools { command } => tools::execute(command, &fleet, &mut ctx),
                Command::Git { command } => git::execute(command, &fleet, &mut ctx),
                Command::Github { command: GithubCommand::Status } => github::status(&fleet),
                Command::Github { .. } => unreachable!("key install runs before fleetd"),
                Command::Machine { command } => machine::execute(command, &fleet),
                Command::Agent(_) | Command::Files { .. } | Command::Enroll(_) => {
                    unreachable!("matched above")
                }
            };
            return finish(output.map(Some), &mut ctx);
        }
    };
    let data = match data_dir(cli.data.as_deref()) {
        Ok(data) => data,
        Err(f) => return ctx.fail(&f),
    };
    ctx.debug(&format!("data directory {}", data.display()))?;
    let client = Client::new(&data, opts);
    let output = commands::execute(command, &client, input, &mut ctx);
    finish(output, &mut ctx)
}

/// Prints a command's result. `None`: it wrote its output as it went.
fn finish(output: anyhow::Result<Option<Output>>, ctx: &mut Ctx<'_>) -> io::Result<u8> {
    match output {
        Ok(Some(output)) => ctx.emit(&output),
        Ok(None) => Ok(exit::OK),
        Err(e) => match e.downcast::<io::Error>() {
            Ok(io_err) => Err(io_err),
            Err(e) => ctx.fail(&Failure::from(&e)),
        },
    }
}

/// An agent VM's data directory (`agentd/vm.md`, "Paths").
const VM_DATA: &str = "/var/lib/daffy";

/// `--data`, else [`VM_DATA`] if that directory exists (an agent VM), else
/// `~/.daffy`.
fn data_dir(given: Option<&Path>) -> Result<PathBuf, Failure> {
    default_data(given, Path::new(VM_DATA), std::env::var_os("HOME"))
}

fn default_data(
    given: Option<&Path>,
    vm: &Path,
    home: Option<OsString>,
) -> Result<PathBuf, Failure> {
    if let Some(d) = given {
        return Ok(d.to_owned());
    }
    if vm.is_dir() {
        return Ok(vm.to_owned());
    }
    match home {
        Some(home) => Ok(PathBuf::from(home).join(".daffy")),
        None => Err(Failure::usage("HOME is not set", "pass --data <dir>".into())),
    }
}

fn version(ctx: &mut Ctx) -> io::Result<u8> {
    let v = env!("CARGO_PKG_VERSION");
    if !ctx.json {
        writeln!(ctx.out, "{v}")?;
        return Ok(exit::OK);
    }
    ctx.command = "version";
    let platform = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
    ctx.emit(&Output::new(
        json!({ "name": "daffy", "version": v, "platform": platform }),
        String::new(),
    ))
}

fn parse_error(e: &clap::Error, mut ctx: Ctx) -> io::Result<u8> {
    if matches!(e.kind(), ErrorKind::DisplayHelp | ErrorKind::DisplayVersion) {
        let text = if ctx.color { e.render().ansi().to_string() } else { e.render().to_string() };
        write!(ctx.out, "{text}")?;
        return Ok(exit::OK);
    }
    let rendered = e.render().to_string();
    let mut lines = rendered.lines().map(str::trim).filter(|l| !l.is_empty());
    let message = lines.next().unwrap_or("invalid arguments").trim_start_matches("error: ");
    let tip = lines.find_map(|l| l.strip_prefix("tip: "));
    let hint = tip.map_or_else(|| "run 'daffy --help'".to_string(), str::to_string);
    ctx.fail(&Failure::usage(message, hint))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_data_dir_is_the_flag_then_the_vm_s_then_home_s() {
        let dir = tempfile::tempdir().unwrap();
        let (vm, none) = (dir.path(), dir.path().join("none"));
        let home = || Some(OsString::from("/home/me"));
        let flag = Path::new("/x");
        assert_eq!(default_data(Some(flag), vm, home()).unwrap(), flag);
        assert_eq!(default_data(None, vm, None).unwrap(), vm);
        assert_eq!(default_data(None, &none, home()).unwrap(), Path::new("/home/me/.daffy"));
        assert!(default_data(None, &none, None).is_err());
    }
}

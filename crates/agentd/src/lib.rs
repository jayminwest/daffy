//! agentd: the daemon on an agent's VM. It runs exactly one agent and is the
//! only writer to that agent's DB. It owns the IO the core leaves out:
//! files, processes and the startup sequence (`agentd/startup.md`). One
//! `pub mod` line per module.

pub mod agent;
pub mod channels;
pub mod children;
mod cli;
pub mod codemode;
pub mod definition;
pub mod exit;
pub mod files;
pub mod init;
pub mod machine_auth;
pub mod plugin;
pub mod proc;
pub mod processes;
pub mod relay;
pub mod replication;
pub mod startup;
mod stderr;
pub mod subsession;
mod systemd;

use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use daffy_core::hooks::Sink;
use daffy_core::provider::ApiKey;
use daffy_core::step::TokioSleep;
use daffy_core::{Clock, SystemClock};

use crate::children::subagent::check_parent;
use crate::cli::{codemode_child, model, supervise, tool_io, tool_user};
use crate::definition::Env;
use crate::machine_auth::MachineSigner;
use crate::machine_auth::cli::MachineArgs;
use crate::startup::Options;

/// `<semver> (<commit>)`. The commit is the build's: `build.rs` takes
/// `DAFFY_COMMIT` (the flake sets it), else `git`, else `unknown`.
macro_rules! version {
    () => {
        concat!(env!("CARGO_PKG_VERSION"), " (", env!("DAFFY_COMMIT"), ")")
    };
}

/// What `agentd --version` prints after the name.
pub const VERSION: &str = version!();

/// Version and commit, for `agentd_started` and `daffy status`.
pub const BINARY: &str = concat!("agentd ", version!());

#[derive(Parser)]
#[command(
    name = "agentd",
    version = VERSION,
    about = "Run one durable agent.",
    args_conflicts_with_subcommands = true
)]
struct Cli {
    /// The agent's data directory
    #[arg(long, value_name = "DIR")]
    data: Option<PathBuf>,
    /// Run every tool effect as this user (Linux only)
    #[arg(long, value_name = "USER")]
    tool_user: Option<String>,
    /// The only user the control socket answers (the VM's `exedev`); default: agentd's own
    #[arg(long, value_name = "USER")]
    operator: Option<String>,
    /// fleetd's URL through the fleetd integration (on a VM): sync the definition from it
    /// and replicate the log to it
    #[arg(long, value_name = "URL")]
    fleetd: Option<String>,
    /// A subagent's (daffy-child@): its log must name this parent agent
    #[arg(long, value_name = "AGENT")]
    parent: Option<String>,
    /// Sign fleetd `:8081` requests with this machine key (`0600`, PKCS#8)
    #[command(flatten)]
    machine: MachineArgs,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Make a new agent in a data directory
    Init {
        /// The agent's data directory
        #[arg(long, value_name = "DIR")]
        data: PathBuf,
        /// The user that will run tools: it must be able to write tools.workdir
        #[arg(long, value_name = "USER")]
        tool_user: Option<String>,
    },
    /// Start the unit of a background job as the tool user. Only
    /// `daffy-bg-start@<step_id>.service` runs it, as root
    #[command(name = "bg-start")]
    BgStart {
        /// The agent's data directory
        #[arg(long, value_name = "DIR")]
        data: PathBuf,
        /// The user that runs the job
        #[arg(long, value_name = "USER")]
        tool_user: String,
        /// The step id of the job
        step_id: String,
    },
    /// Start the unit of a subsession. Only `daffy-sub-start@<instance>.service`
    /// runs it, as root
    #[command(name = "sub-start")]
    SubStart(systemd::SubStart),
    /// Run a subsession to its end on a data directory with its job file.
    /// Only its unit `daffy-sub-<step_id>` runs it
    Subsession {
        /// The subsession's data directory
        #[arg(long, value_name = "DIR")]
        data: PathBuf,
        /// Run every tool effect as this user (Linux only)
        #[arg(long, value_name = "USER")]
        tool_user: Option<String>,
        /// The only user the control socket answers; default: agentd's own
        #[arg(long, value_name = "USER")]
        operator: Option<String>,
        /// fleetd's URL through the fleetd integration: replicate the log to it
        #[arg(long, value_name = "URL")]
        fleetd: Option<String>,
        /// Sign fleetd `:8081` requests with this machine key (`0600`, PKCS#8)
        #[command(flatten)]
        machine: MachineArgs,
    },
    /// Run one pass of a procedure run on its VM (core/procedure.md, "The runner").
    /// Only its unit `daffy-proc.service` runs it
    Proc {
        /// fleetd's URL through the fleetd integration
        #[arg(long, value_name = "URL")]
        fleetd: String,
        /// Run every tool effect and the script as this user (Linux only)
        #[arg(long, value_name = "USER")]
        tool_user: Option<String>,
        /// Where the agent calls' data directories go
        #[arg(long, value_name = "DIR", default_value = proc::ROOT)]
        root: PathBuf,
        /// Sign fleetd `:8081` requests with this machine key (`0600`, PKCS#8)
        #[command(flatten)]
        machine: MachineArgs,
    },
    /// Run one agent call of a procedure to its end on a data directory
    /// with its call file. Only `agentd proc` runs it
    #[command(name = "proc-call", hide = true)]
    ProcCall {
        /// The call's data directory
        #[arg(long, value_name = "DIR")]
        data: PathBuf,
        /// Run every tool effect as this user (Linux only)
        #[arg(long, value_name = "USER")]
        tool_user: Option<String>,
        /// fleetd's URL through the fleetd integration: replicate the log to it
        #[arg(long, value_name = "URL")]
        fleetd: Option<String>,
        /// Sign fleetd `:8081` requests with this machine key (`0600`, PKCS#8)
        #[command(flatten)]
        machine: MachineArgs,
    },
    /// Serve one file IO request of a tool (stdin to stdout). agentd runs
    /// it as the tool user, through `daffy-tool-exec`
    #[command(name = "tool-io", hide = true)]
    ToolIo,
    /// Run one codemode script (JSON lines on stdin and stdout). agentd
    /// runs it as the tool user, through `daffy-tool-exec`
    #[command(name = "codemode", hide = true)]
    Codemode,
    /// Relay the tool user's git to the github integration (agentd/git.md)
    #[command(name = "git-relay")]
    GitRelay {
        /// The loopback address to listen on, for example 127.0.0.1:7418
        #[arg(long, value_name = "ADDR")]
        listen: std::net::SocketAddr,
        /// The integration host and optional path prefix, for example
        /// `https://github.int.exe.xyz` or `https://example.invalid/v1/git`
        #[arg(long, value_name = "URL")]
        upstream: String,
        /// Sign upstream requests with this machine key (`0600`, PKCS#8)
        #[command(flatten)]
        machine: MachineArgs,
    },
    /// Enroll this machine with fleetd and save its key (`fleetd/self-hosted.md`)
    Enroll(machine_auth::cli::Enroll),
    /// Enroll an ephemeral pass from its EC2 `user_data` (`fleetd/self-hosted.md`)
    #[command(name = "pass-bootstrap")]
    PassBootstrap(machine_auth::cli::PassBootstrap),
    /// Fetch a fleetd `:8081` URL with Ed25519 machine-key signing (`fleetd/self-hosted.md`)
    #[command(name = "signed-get")]
    SignedGet(machine_auth::cli::SignedGet),
}

/// Runs agentd with `args` (argv, program name first) and returns the exit
/// code. `key` is step 0: the caller reads and removes `OPENROUTER_API_KEY`
/// before it starts any thread.
#[expect(clippy::too_many_lines, reason = "top-level CLI subcommand dispatch")]
pub fn run<I, T>(args: I, key: Option<ApiKey>, out: &mut dyn Write, err: &mut dyn Write) -> u8
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(e) => {
            if e.use_stderr() {
                let _ = write!(err, "{}", e.render());
                return exit::USAGE;
            }
            let _ = write!(out, "{}", e.render());
            return exit::OK;
        }
    };
    match cli.command {
        Some(Command::ToolIo) => return tool_io(out, err),
        Some(Command::SubStart(args)) => return args.run(err),
        Some(Command::Codemode) => return codemode_child(err),
        Some(Command::Enroll(args)) => return args.run(out, err),
        Some(Command::PassBootstrap(args)) => return args.run(out, err),
        Some(Command::SignedGet(args)) => return args.run(out, err),
        Some(Command::GitRelay { listen, upstream, machine }) => {
            return git_relay(listen, &upstream, &machine, err);
        }
        _ => {}
    }
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let machine = machine_args(&cli);
    let signer = match signer_for(&machine, clock.clone(), err) {
        Ok(signer) => signer,
        Err(code) => return code,
    };
    let Some(env) = env_of(&cli, err) else { return exit::USAGE };
    match (cli.command, cli.data) {
        (Some(Command::Init { data, .. }), _) => match init::init(&data, &clock, &env) {
            Ok(text) => {
                let _ = write!(out, "{text}");
                exit::OK
            }
            Err(e) => {
                e.write(err);
                e.code
            }
        },
        (Some(Command::BgStart { data, step_id, .. }), _) => {
            match systemd::launch(&data, env.tool_user, &step_id) {
                Ok(()) => exit::OK,
                Err(e) => {
                    let _ = writeln!(err, "agentd: bg-start {step_id}: {e}");
                    exit::ERROR
                }
            }
        }
        (Some(Command::Proc { fleetd, tool_user, root, .. }), _) => {
            match proc::serve(
                &fleetd,
                tool_user,
                env.tool_user,
                root,
                &env.codemode,
                &machine,
                signer,
            ) {
                Ok(text) => {
                    let _ = writeln!(err, "agentd: proc: {text}");
                    exit::OK
                }
                Err(e) => {
                    let _ = writeln!(err, "agentd: proc: {e}");
                    exit::ERROR
                }
            }
        }
        (Some(Command::ProcCall { data, fleetd, .. }), _) => {
            let mut env = env;
            env.units = None;
            let operator_uid = daffy_core::operator::uid(None).unwrap_or(0);
            match proc::call::create(&data, fleetd.as_deref(), &clock, &env) {
                Ok(prepared) => {
                    let subsession = Some(prepared);
                    let process = Process {
                        data,
                        fleetd,
                        operator_uid,
                        clock,
                        env,
                        subsession,
                        machine,
                        signer,
                    };
                    serve(process, key, err)
                }
                Err(e) => {
                    e.write(err);
                    e.code
                }
            }
        }
        (Some(Command::Subsession { data, operator, fleetd, .. }), _) => {
            let process = Process {
                data,
                fleetd,
                operator_uid: 0,
                clock,
                env,
                subsession: None,
                machine,
                signer,
            };
            subsession(process, operator.as_deref(), key, err)
        }
        (None, Some(data)) => match daffy_core::operator::uid(cli.operator.as_deref()) {
            Ok(_)
                if let Some(Err(e)) =
                    cli.parent.as_deref().map(|p| check_parent(&data, p, &clock)) =>
            {
                e.write(err);
                e.code
            }
            Ok(operator_uid) => {
                let process = Process {
                    data,
                    fleetd: cli.fleetd,
                    operator_uid,
                    clock,
                    env,
                    subsession: None,
                    machine,
                    signer,
                };
                serve(process, key, err)
            }
            Err(e) => {
                let _ = writeln!(err, "{}", daffy_core::operator::usage("agentd", &e));
                exit::USAGE
            }
        },
        (
            Some(
                Command::ToolIo
                | Command::Codemode
                | Command::GitRelay { .. }
                | Command::SubStart(_)
                | Command::Enroll(_)
                | Command::PassBootstrap(_)
                | Command::SignedGet(_),
            ),
            _,
        ) => exit::ERROR,
        (None, None) => {
            let _ = writeln!(err, "agentd: no data directory\nhint: run `agentd --data <dir>`");
            exit::USAGE
        }
    }
}

/// The machine flags of `cli`: the subcommand's, or the top-level ones.
fn machine_args(cli: &Cli) -> MachineArgs {
    match &cli.command {
        Some(
            Command::Subsession { machine, .. }
            | Command::Proc { machine, .. }
            | Command::ProcCall { machine, .. }
            | Command::GitRelay { machine, .. },
        ) => machine.clone(),
        Some(
            Command::Init { .. }
            | Command::BgStart { .. }
            | Command::ToolIo
            | Command::Codemode
            | Command::SubStart(_)
            | Command::Enroll(_)
            | Command::PassBootstrap(_)
            | Command::SignedGet(_),
        )
        | None => cli.machine.clone(),
    }
}

/// The tool user's environment of `cli`; its error is one line on `err`.
fn env_of(cli: &Cli, err: &mut dyn Write) -> Option<Env> {
    let name = match &cli.command {
        Some(
            Command::Init { tool_user, .. }
            | Command::Subsession { tool_user, .. }
            | Command::Proc { tool_user, .. }
            | Command::ProcCall { tool_user, .. },
        ) => tool_user.as_deref(),
        Some(Command::BgStart { tool_user, .. }) => Some(tool_user.as_str()),
        Some(
            Command::ToolIo
            | Command::Codemode
            | Command::GitRelay { .. }
            | Command::SubStart(_)
            | Command::Enroll(_)
            | Command::PassBootstrap(_)
            | Command::SignedGet(_),
        )
        | None => cli.tool_user.as_deref(),
    };
    match tool_user(name) {
        Ok(user) => Some(Env::of_process(user)),
        Err(e) => {
            let _ = writeln!(err, "agentd: {e}");
            None
        }
    }
}

/// Loads the machine signer of `machine`; its error is one line on `err`.
fn signer_for(
    machine: &MachineArgs,
    clock: Arc<dyn Clock>,
    err: &mut dyn Write,
) -> Result<Option<MachineSigner>, u8> {
    machine.load(clock).map_err(|e| {
        let _ = writeln!(err, "agentd: {e}");
        exit::ERROR
    })
}

/// `agentd git-relay`: loads its machine signer and serves until stopped.
fn git_relay(
    listen: std::net::SocketAddr,
    upstream: &str,
    machine: &MachineArgs,
    err: &mut dyn Write,
) -> u8 {
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    match signer_for(machine, clock, err) {
        Ok(signer) => relay::run(listen, upstream, signer, err),
        Err(code) => code,
    }
}

/// The helper that drops to the tool user: the NixOS wrapper of
/// `daffy-tool-exec`, which only group `daffy` may run (`agentd/vm.md`).
pub const TOOL_EXEC: &str = "/run/wrappers/bin/daffy-tool-exec";

/// Where background jobs of a tool user write their output and exit code:
/// root's, so no path that systemd opens as root runs through `<data>`
/// (`agentd/vm.md`, "Paths").
pub const JOB_OUTPUT: &str = "/var/lib/daffy-bg";

/// What `agentd --data <dir>` was given, checked.
struct Process {
    data: PathBuf,
    fleetd: Option<String>,
    operator_uid: u32,
    clock: Arc<dyn Clock>,
    env: Env,
    /// `agentd subsession`: its log, made.
    subsession: Option<subsession::Prepared>,
    /// `--machine-key` and `--machine-name`: passed to subsessions and calls.
    machine: MachineArgs,
    /// Signs fleetd `:8081` requests when `--machine-key` is set.
    signer: Option<MachineSigner>,
}

/// `agentd subsession --data <dir>`: the log of its job, then the loop to
/// its end. A subsession's `bash` starts no background job: a job unit is
/// named by its step id, and its step ids would name its parent's.
fn subsession(
    mut p: Process,
    operator: Option<&str>,
    key: Option<ApiKey>,
    err: &mut dyn Write,
) -> u8 {
    p.operator_uid = match daffy_core::operator::uid(operator) {
        Ok(uid) => uid,
        Err(e) => {
            let _ = writeln!(err, "{}", daffy_core::operator::usage("agentd", &e));
            return exit::USAGE;
        }
    };
    p.env.units = None;
    match subsession::create(&p.data, &p.clock, &p.env) {
        Ok(prepared) => serve(Process { subsession: Some(prepared), ..p }, key, err),
        Err(e) => {
            e.write(err);
            e.code
        }
    }
}

/// `agentd --data <dir>`: the startup sequence, then the loop until SIGTERM.
fn serve(p: Process, key: Option<ApiKey>, err: &mut dyn Write) -> u8 {
    #[cfg(feature = "failpoints")]
    let p =
        Process { env: processes::wire(p.env, &p.data, p.fleetd.as_deref(), &p.subsession), ..p };
    let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            let _ = writeln!(err, "agentd: cannot start the tokio runtime: {e}");
            return exit::ERROR;
        }
    };
    let stderr: Sink = stderr::sink();
    let model = match model(key) {
        Ok(m) => m,
        Err(e) => {
            let _ = writeln!(err, "agentd: {e}");
            return exit::ERROR;
        }
    };
    let options = Options {
        data: p.data,
        binary: BINARY.to_owned(),
        operator_uid: p.operator_uid,
        clock: p.clock,
        model,
        sleep: Arc::new(TokioSleep),
        stderr,
        env: p.env,
        fleetd: p.fleetd,
        exit: Box::new(|| std::process::exit(i32::from(exit::OK))),
        disk: daffy_core::log::DiskSpace::of,
        subsession: p.subsession,
        watch_every: Some(agent::POLL),
        machine: p.machine,
        signer: p.signer,
    };
    let code = runtime.block_on(supervise(options, err));
    runtime.shutdown_background();
    code
}

/// The environment variable that names the kill harness's scripted model
/// responses (a JSON array of responses). Read only in a `failpoints` build.
pub const SCRIPT_VAR: &str = "DAFFY_SCRIPT";

#[cfg(test)]
mod tests;

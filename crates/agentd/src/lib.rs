//! agentd: the daemon on an agent's VM. It runs exactly one agent and is the
//! only writer to that agent's DB. It owns the IO the core leaves out:
//! files, processes and the startup sequence (`agentd/startup.md`). One
//! `pub mod` line per module.

pub mod agent;
pub mod channels;
pub mod children;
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
use daffy_core::tools::ToolUser;
use daffy_core::{Clock, SystemClock};

use crate::agent::Model;
use crate::children::subagent::check_parent;
use crate::definition::Env;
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
    },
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
        Some(Command::GitRelay { listen, upstream }) => return relay::run(listen, &upstream, err),
        _ => {}
    }
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let name = match &cli.command {
        Some(
            Command::Init { tool_user, .. }
            | Command::Subsession { tool_user, .. }
            | Command::Proc { tool_user, .. }
            | Command::ProcCall { tool_user, .. },
        ) => tool_user.as_deref(),
        Some(Command::BgStart { tool_user, .. }) => Some(tool_user.as_str()),
        Some(
            Command::ToolIo | Command::Codemode | Command::GitRelay { .. } | Command::SubStart(_),
        )
        | None => cli.tool_user.as_deref(),
    };
    let env = match tool_user(name) {
        Ok(user) => Env::of_process(user),
        Err(e) => {
            let _ = writeln!(err, "agentd: {e}");
            return exit::USAGE;
        }
    };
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
        (Some(Command::Proc { fleetd, tool_user, root }), _) => {
            match proc::serve(&fleetd, tool_user, env.tool_user, root, &env.codemode) {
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
                    let process = Process { data, fleetd, operator_uid, clock, env, subsession };
                    serve(process, key, err)
                }
                Err(e) => {
                    e.write(err);
                    e.code
                }
            }
        }
        (Some(Command::Subsession { data, operator, fleetd, .. }), _) => {
            let process = Process { data, fleetd, operator_uid: 0, clock, env, subsession: None };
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
                | Command::SubStart(_),
            ),
            _,
        ) => exit::ERROR,
        (None, None) => {
            let _ = writeln!(err, "agentd: no data directory\nhint: run `agentd --data <dir>`");
            exit::USAGE
        }
    }
}

/// The helper that drops to the tool user: the NixOS wrapper of
/// `daffy-tool-exec`, which only group `daffy` may run (`agentd/vm.md`).
pub const TOOL_EXEC: &str = "/run/wrappers/bin/daffy-tool-exec";

/// Where background jobs of a tool user write their output and exit code:
/// root's, so no path that systemd opens as root runs through `<data>`
/// (`agentd/vm.md`, "Paths").
pub const JOB_OUTPUT: &str = "/var/lib/daffy-bg";

/// `agentd tool-io`: one file IO request of a tool from stdin, its
/// answer to `out`.
fn tool_io(out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    let mut request = Vec::new();
    if let Err(e) = std::io::Read::read_to_end(&mut std::io::stdin(), &mut request) {
        let _ = writeln!(err, "agentd: tool-io: cannot read the request: {e}");
        return exit::ERROR;
    }
    match out.write_all(&daffy_core::tools::serve_io(&request)) {
        Ok(()) => exit::OK,
        Err(e) => {
            let _ = writeln!(err, "agentd: tool-io: cannot write the answer: {e}");
            exit::ERROR
        }
    }
}

/// `agentd codemode`: one script, JSON lines on this process's stdin and
/// stdout (the sandbox's host functions need `'static` pipes, so not
/// `run`'s `out`).
fn codemode_child(err: &mut dyn Write) -> u8 {
    let input = Box::new(std::io::stdin().lock());
    match codemode::serve(input, Box::new(std::io::stdout())) {
        Ok(()) => exit::OK,
        Err(e) => {
            let _ = writeln!(err, "agentd: codemode: {e}");
            exit::ERROR
        }
    }
}

/// `--tool-user <name>` as a uid and gid (`agentd/vm.md`, "Users"), entered
/// through [`TOOL_EXEC`]; file IO runs in this binary's `tool-io`. No name:
/// tools run as agentd.
fn tool_user(name: Option<&str>) -> Result<ToolUser, String> {
    let Some(name) = name else { return Ok(ToolUser::Agentd) };
    if !cfg!(target_os = "linux") {
        return Err(format!(
            "--tool-user {name}: a tool user needs Linux\nhint: run agentd without --tool-user; tools then run as agentd's user"
        ));
    }
    match nix::unistd::User::from_name(name) {
        Ok(Some(u)) if u.uid.is_root() || u.uid == nix::unistd::getuid() => Err(format!(
            "--tool-user {name}: uid {} is root or agentd's own uid\nhint: give an unprivileged user that is not agentd's",
            u.uid
        )),
        Ok(Some(u)) => {
            let io = std::env::current_exe().map_err(|e| {
                format!(
                    "--tool-user {name}: cannot find agentd's own binary: {e}\nhint: check /proc"
                )
            })?;
            Ok(ToolUser::Uid {
                uid: u.uid.as_raw(),
                gid: u.gid.as_raw(),
                exec: std::path::Path::new(TOOL_EXEC),
                io: io.leak(),
            })
        }
        Ok(None) => Err(format!(
            "--tool-user {name}: no such user\nhint: create the user (NixOS option daffy.toolUser), or give an existing one"
        )),
        Err(e) => Err(format!(
            "--tool-user {name}: cannot look up the user: {e}\nhint: check /etc/passwd and NSS"
        )),
    }
}

/// What `agentd --data <dir>` was given, checked.
struct Process {
    data: PathBuf,
    fleetd: Option<String>,
    operator_uid: u32,
    clock: Arc<dyn Clock>,
    env: Env,
    /// `agentd subsession`: its log, made.
    subsession: Option<subsession::Prepared>,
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
    };
    let code = runtime.block_on(supervise(options, err));
    runtime.shutdown_background();
    code
}

/// Listens for SIGTERM and SIGINT, then startup, then the loop until the
/// first of them; the exit code. A signal that comes during startup is
/// kept: startup completes, and the loop stops at its first step boundary,
/// before any step (`agentd/startup.md`, "Stop during startup").
pub(crate) async fn supervise(options: Options, err: &mut dyn Write) -> u8 {
    let stop = match stop_signal() {
        Ok(stop) => stop,
        Err(e) => {
            let _ = writeln!(err, "agentd: cannot listen for SIGTERM: {e}");
            return exit::ERROR;
        }
    };
    let mut agent = match startup::start(options, &tokio::runtime::Handle::current()) {
        Ok(agent) => agent,
        Err(e) => {
            e.write(err);
            return e.code;
        }
    };
    let shared = agent.shared().clone();
    let mut stop = Box::pin(stop);
    if std::future::poll_fn(|cx| std::task::Poll::Ready(stop.as_mut().poll(cx))).await.is_ready() {
        shared.request_stop();
    } else {
        tokio::spawn(async move {
            stop.await;
            shared.request_stop();
        });
    }
    match agent.run().await {
        Ok(()) => exit::OK,
        Err(e) => {
            let _ = writeln!(
                err,
                "agentd: the loop stopped: {e}\nhint: fix the cause; the next start recovers"
            );
            exit::ERROR
        }
    }
}

/// The environment variable that names the kill harness's scripted model
/// responses (a JSON array of responses). Read only in a `failpoints` build.
pub const SCRIPT_VAR: &str = "DAFFY_SCRIPT";

/// Where model calls go: `OpenRouter` with the key of step 0.
#[cfg(not(feature = "failpoints"))]
#[expect(clippy::unnecessary_wraps, reason = "the failpoints build can fail here")]
fn model(key: Option<ApiKey>) -> Result<Model, String> {
    Ok(Model::OpenRouter(key))
}

/// Where model calls go. In the kill harness build, `DAFFY_SCRIPT` replaces
/// the model with `provider::Script` over that file; its step order is in
/// `<file>.state`.
#[cfg(feature = "failpoints")]
fn model(key: Option<ApiKey>) -> Result<Model, String> {
    let Some(path) = std::env::var_os(SCRIPT_VAR).map(PathBuf::from) else {
        return Ok(Model::OpenRouter(key));
    };
    let text = std::fs::read_to_string(&path)
        .map_err(|e| format!("cannot read {SCRIPT_VAR} {}: {e}", path.display()))?;
    let responses = serde_json::from_str(&text).map_err(|e| {
        format!("{SCRIPT_VAR} {} is not a JSON array of responses: {e}", path.display())
    })?;
    let mut state = path.into_os_string();
    state.push(".state");
    Ok(Model::Fixed(Arc::new(daffy_core::provider::Script::new(responses, state))))
}

/// The first SIGTERM or SIGINT (`agentd/loop.md`, "Stop"). It listens from
/// this call on: a signal that comes before the future is polled is kept.
/// Call it on a runtime.
fn stop_signal() -> std::io::Result<impl Future<Output = ()> + Send + 'static> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut term = signal(SignalKind::terminate())?;
    let mut int = signal(SignalKind::interrupt())?;
    Ok(async move {
        tokio::select! {
            _ = term.recv() => {}
            _ = int.recv() => {}
        }
    })
}

#[cfg(test)]
mod tests;

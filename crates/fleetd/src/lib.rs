//! fleetd: the daemon on the fleet VM (`spec/fleetd/`). It owns `fleet.db`
//! and serves agents (private port), procedure triggers (public port) and the operator
//! (control socket). Domain logic is in `daffy_core::fleet` and the core
//! modules each feature calls; this crate is the IO around it.
//!
//! Each capability is a [`Feature`] in `features/`, mounted by [`start`]
//! from [`features::FEATURES`]. One `pub mod` line per module.

pub mod attribution;
pub mod changes;
pub mod edge;
pub mod exe_api;
pub mod exit;
pub mod feature;
pub mod features;
pub mod fleet;
pub mod github_app;
pub mod html;
pub mod http;
pub mod machines;
pub mod model_key;
pub mod notify;
pub mod proxy_auth;
mod serve;
mod socket;
pub mod start;
pub mod vm_driver;

use std::ffi::OsString;
use std::io::Write;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use clap::Parser;
use daffy_core::units::{Percent, Size};

pub use feature::{Feature, Parts, no_recover};
pub use fleet::{Fleet, blocking};
pub use start::{Fleetd, Options, start};

/// `<semver> (<commit>)`, as agentd's: `build.rs` takes `DAFFY_COMMIT`
/// (the flake sets it), else `git`, else `unknown`.
macro_rules! version {
    () => {
        concat!(env!("CARGO_PKG_VERSION"), " (", env!("DAFFY_COMMIT"), ")")
    };
}

/// What `fleetd --version` prints after the name.
pub const VERSION: &str = version!();

/// Version and commit, for `fleetd_started` and the `version` op.
pub const BINARY: &str = concat!("fleetd ", version!());

#[derive(Parser)]
#[command(
    name = "fleetd",
    version = VERSION,
    about = "Serve a fleet of agents: model proxy, definitions, replicas, supervision."
)]
struct Cli {
    /// fleetd's data directory
    #[arg(long, value_name = "DIR", default_value = "/var/lib/fleetd")]
    data: PathBuf,
    /// The private port: the agent API (/v1/)
    #[arg(long, value_name = "ADDR", default_value = "0.0.0.0:8000")]
    listen: SocketAddr,
    /// The public port: the procedures' trigger URLs (POST /proc/<name>)
    #[arg(long, value_name = "ADDR", default_value = "0.0.0.0:8001")]
    public_listen: SocketAddr,
    /// The only user the control socket answers (the fleet VM's `exedev`); default: fleetd's own
    #[arg(long, value_name = "USER")]
    operator: Option<String>,
    /// The public port as triggers reach it; default: https://<host name>.exe.xyz
    #[arg(long, value_name = "URL")]
    public_url: Option<String>,
    /// exe.dev user ids that may use the dashboard (`daffy.fleet.operators`), with those of
    /// `<data>/operators`; each `"<id>"` or `"<id> ro"` (read-only)
    #[arg(long, value_name = "ID,...", value_delimiter = ',')]
    operators: Vec<String>,
    /// The dashboard's origin, for the write check; default: https://<host name>.exe.xyz:8000
    #[arg(long, value_name = "URL")]
    dashboard_url: Option<String>,
    /// The daffy-exe-api integration (exe.dev's /exec)
    #[arg(long, value_name = "URL", default_value = "https://daffy-exe-api.int.exe.xyz")]
    exe_api_url: String,
    /// The model upstream: the `llm` integration's Anthropic-shape endpoint
    #[arg(
        long,
        value_name = "URL",
        default_value = "https://llm.int.exe.xyz/openrouter/v1/messages"
    )]
    upstream: String,
    /// The model key the proxy sends as `Authorization: Bearer`; default: `$CREDENTIALS_DIRECTORY/model-key`
    #[arg(long, value_name = "FILE")]
    model_key_file: Option<PathBuf>,
    /// How long a model call waits for the agent's replica (`proxy.replica_wait`)
    #[arg(long, value_name = "DURATION", default_value = "5s", value_parser = duration)]
    replica_wait: Duration,
    /// How often fleetd asks exe.dev for the VMs' states (`supervision.vm_poll`)
    #[arg(long, value_name = "DURATION", default_value = "60s", value_parser = duration)]
    vm_poll: Duration,
    /// An agent with no request for this long is silent (`supervision.silent_after`)
    #[arg(long, value_name = "DURATION", default_value = "90s", value_parser = duration)]
    silent_after: Duration,
    /// An alert of the same agent and code within this is not pushed again (`supervision.alert_quiet`)
    #[arg(long, value_name = "DURATION", default_value = "10m", value_parser = duration)]
    alert_quiet: Duration,
    /// An upstream outage this old raises `provider_down` (`supervision.provider_down_after`)
    #[arg(long, value_name = "DURATION", default_value = "2m", value_parser = duration)]
    provider_down_after: Duration,
    /// The `notify` integration: alerts to the operator's devices
    #[arg(long, value_name = "URL", default_value = "https://notify.int.exe.xyz/")]
    notify_url: String,
    /// Free space of the data directory's filesystem under which fleetd raises `disk_low`
    #[arg(long, value_name = "PERCENT", default_value = "10%", value_parser = percent)]
    disk_alert: Percent,
    /// Log lines per page of the dashboard (`dashboard.page_events`)
    #[arg(long, value_name = "N", default_value = "200", value_parser = clap::value_parser!(u32).range(1..))]
    dashboard_page_events: u32,
    /// The dashboard's live-update keep-alive (`dashboard.ping`)
    #[arg(long, value_name = "DURATION", default_value = "15s", value_parser = positive)]
    dashboard_ping: Duration,
    /// Bytes of one file the dashboard shows (`dashboard.file_max`)
    #[arg(long, value_name = "SIZE", default_value = "256KB", value_parser = size)]
    dashboard_file_max: Size,
    /// Entries of one directory the dashboard lists (`dashboard.dir_max`)
    #[arg(long, value_name = "N", default_value = "1000", value_parser = clap::value_parser!(u32).range(1..))]
    dashboard_dir_max: u32,
    /// The longest message from the dashboard's send box
    #[arg(long, value_name = "SIZE", default_value = "64KB", value_parser = size)]
    dashboard_max_text: Size,
    /// Lines of a long text before `show all`, 3 or more (`dashboard.clamp_lines`)
    #[arg(long, value_name = "N", default_value = "12", value_parser = clap::value_parser!(u32).range(3..))]
    dashboard_clamp_lines: u32,
    /// Rows a page of a table of messages or versions (`dashboard.page_rows`)
    #[arg(long, value_name = "N", default_value = "50", value_parser = clap::value_parser!(u32).range(1..))]
    dashboard_page_rows: u32,
    /// A JSON value larger than this is closed (`dashboard.json_collapse`)
    #[arg(long, value_name = "SIZE", default_value = "1KB", value_parser = size)]
    dashboard_json_collapse: Size,
    /// How long a tool call waits for its backend before `unknown` (`gateway.call_timeout`)
    #[arg(long, value_name = "DURATION", default_value = "120s", value_parser = positive)]
    gateway_call_timeout: Duration,
    /// The cap of a stored tool call result (`gateway.max_result`)
    #[arg(long, value_name = "SIZE", default_value = "256KB", value_parser = size)]
    gateway_max_result: Size,
    /// How often fleetd refreshes each tool backend's catalog (`gateway.refresh_every`)
    #[arg(long, value_name = "DURATION", default_value = "24h", value_parser = positive)]
    gateway_refresh_every: Duration,
    /// Hosts a tool backend URL may have; `*.<suffix>` for any under it (`gateway.backend_hosts`)
    #[arg(long, value_name = "HOST,...", value_delimiter = ',', default_value = BACKEND_HOSTS)]
    gateway_backend_hosts: Vec<String>,
    /// The highest `limit` of `fleet.alerts` and `fleet.events` (`fleet_tools.max_rows`)
    #[arg(long, value_name = "N", default_value = "200", value_parser = clap::value_parser!(u32).range(1..))]
    fleet_tools_max_rows: u32,
    /// The GitHub App's id (`daffy.fleet.githubApp.appId`); none: no App
    #[arg(long, value_name = "ID")]
    github_app_id: Option<u64>,
    /// GitHub's REST API (`daffy.fleet.githubApp.apiUrl`)
    #[arg(long, value_name = "URL", default_value = "https://api.github.com")]
    github_api_url: String,
    /// GitHub's git host (`daffy.fleet.githubApp.gitUrl`)
    #[arg(long, value_name = "URL", default_value = "https://github.com")]
    github_git_url: String,
    /// A token with less left is not used (`github.refresh_before`)
    #[arg(long, value_name = "DURATION", default_value = "10m", value_parser = positive)]
    github_refresh_before: Duration,
    /// The gateway token's permissions (`github.gateway_permissions`); default: the spec's
    #[arg(long, value_name = "NAME=ACCESS,...", value_delimiter = ',', value_parser = permission)]
    github_gateway_permissions: Vec<(String, String)>,
    /// Hosts a `github-app` tool backend URL may have (`github.mcp_hosts`)
    #[arg(
        long,
        value_name = "HOST,...",
        value_delimiter = ',',
        default_value = "api.githubcopilot.com"
    )]
    github_mcp_hosts: Vec<String>,
    /// Refuse a request with `X-Exedev-Source-Vm` and no right edge secret (`daffy.fleet.edgeSecret.enforce`)
    #[arg(long)]
    edge_secret_enforce: bool,
    /// The edge secret; default: `$CREDENTIALS_DIRECTORY/edge-secret`
    #[arg(long, value_name = "FILE")]
    edge_secret: Option<PathBuf>,
    /// The previous edge secret, during a rotation; default: `$CREDENTIALS_DIRECTORY/edge-secret.previous`
    #[arg(long, value_name = "FILE")]
    edge_secret_previous: Option<PathBuf>,
    #[command(flatten)]
    proxy: proxy_auth::Args,
    #[command(flatten)]
    proc: features::procedure_vms::ProcArgs,
    #[command(flatten)]
    vm: vm_driver::settings::VmDriverArgs,
}

/// `gateway.backend_hosts`' default.
const BACKEND_HOSTS: &str = daffy_core::fleet::gateway::backends::HOSTS;

/// `github.gateway_permissions`' default (`fleetd/github-app.md`).
const GATEWAY_PERMISSIONS: &str = "contents=write,pull_requests=write,issues=write,checks=read,\
                                   statuses=read,actions=read,metadata=read";

/// One `<name>=<read|write>` of `--github-gateway-permissions`.
fn permission(s: &str) -> Result<(String, String), String> {
    match s.trim().split_once('=') {
        Some((name, access @ ("read" | "write"))) if !name.is_empty() => {
            Ok((name.to_owned(), access.to_owned()))
        }
        _ => Err(format!("{s}: give <name>=read or <name>=write")),
    }
}

/// `--github-gateway-permissions`, or its default when not given.
fn gateway_permissions(given: &[(String, String)]) -> std::collections::BTreeMap<String, String> {
    if !given.is_empty() {
        return given.iter().cloned().collect();
    }
    GATEWAY_PERMISSIONS.split(',').filter_map(|p| permission(p).ok()).collect()
}

fn duration(s: &str) -> Result<Duration, String> {
    daffy_core::units::parse_duration(s).map_err(|e| e.to_string())
}

/// The host name: the default of `--fleet-vm`.
fn host_name() -> Result<String, String> {
    nix::unistd::gethostname()
        .map(|h| h.to_string_lossy().into_owned())
        .map_err(|e| format!("fleetd: cannot read the host name: {e}\nhint: give --fleet-vm"))
}

/// A duration over zero: a keep-alive of 0 would never wait.
fn positive(s: &str) -> Result<Duration, String> {
    duration(s).and_then(|d| if d.is_zero() { Err("must be more than 0".into()) } else { Ok(d) })
}

fn percent(s: &str) -> Result<Percent, String> {
    Percent::parse(s).map_err(|e| e.to_string())
}

fn size(s: &str) -> Result<Size, String> {
    Size::parse(s).map_err(|e| e.to_string())
}

/// fleetd's settings: the fleet role's options (`fleetd/supervision.md`,
/// "NixOS options") that features read. Each feature adds its fields.
#[derive(Debug, Clone)]
pub struct Settings {
    /// The public port's URL, as `POST /proc/<name>` callers reach it:
    /// `https://<fleet>.exe.xyz`, no trailing `/` (`fleetd/procedures.md`).
    pub public_url: String,
    /// The `daffy-exe-api` integration (`agentd/vm.md`, "Integrations").
    pub exe_api_url: String,
    /// The model upstream, the `llm` integration (`fleetd/model-proxy.md`).
    pub upstream: String,
    /// The provider key the model proxy sends as `Authorization: Bearer`
    /// to [`Settings::upstream`] only; `None`: no `Authorization` header.
    /// Its `Debug` is redacted.
    pub model_key: Option<model_key::ModelKey>,
    /// `proxy.replica_wait`: check 4's wait for the replica.
    pub replica_wait: Duration,
    /// `supervision.vm_poll`: how often fleetd runs `ls --json`.
    pub vm_poll: Duration,
    /// `supervision.silent_after`: 3 x `replication.heartbeat`.
    pub silent_after: Duration,
    /// `supervision.alert_quiet`.
    pub alert_quiet: Duration,
    /// `supervision.provider_down_after`: an upstream outage this old
    /// raises the fleet's `provider_down` alert (`fleetd/model-proxy.md`).
    pub provider_down_after: Duration,
    /// The `notify` integration (`POST /`).
    pub notify_url: String,
    /// The free space of `<data>`'s filesystem under which fleetd raises
    /// `disk_low` on the fleet.
    pub disk_alert: Percent,
    /// The operators of the dashboard (`fleetd/auth.md`, "Operators"):
    /// `daffy.fleet.operators` and those of `<data>/operators`, each with
    /// its role. Empty: nobody.
    pub operators: daffy_core::fleet::auth::Operators,
    /// `daffy.fleet.dashboardUrl`: port 8000 as the operator's browser
    /// reaches it, no trailing `/`. Its origin is the only one a write may
    /// come from.
    pub dashboard_url: String,
    /// `dashboard.page_events`: log lines per page (`fleetd/dashboard.md`,
    /// "NixOS options").
    pub page_events: u32,
    /// `dashboard.ping`: the SSE keep-alive; a page with no message for 2 x
    /// `ping` shows `live: disconnected`.
    pub ping: Duration,
    /// `dashboard.file_max`: the bytes of one file the files page shows.
    pub file_max: Size,
    /// `dashboard.dir_max`: the entries of one directory the files page lists.
    pub dir_max: u32,
    /// `daffy.fleet.dashboardMaxText`: the longest message from the send box.
    pub max_text: Size,
    /// `dashboard.clamp_lines`: the lines of a prose value shown before
    /// `show all`; a table cell shows a third (`fleetd/dashboard-design.md`,
    /// "Clamp").
    pub clamp_lines: u32,
    /// `dashboard.page_rows`: the rows a page of a table of messages or
    /// versions; a smaller `page_events` caps it ("Paging").
    pub page_rows: u32,
    /// `dashboard.json_collapse`: a JSON value larger than this is closed.
    pub json_collapse: Size,
    /// `gateway.call_timeout`: the wait for a backend's answer before a
    /// call is `unknown` (`fleetd/gateway.md`, "NixOS options").
    pub call_timeout: Duration,
    /// `gateway.max_result`: the cap of a stored call result.
    pub max_result: Size,
    /// `gateway.refresh_every`: how often each backend's catalog is
    /// refreshed.
    pub refresh_every: Duration,
    /// `gateway.backend_hosts`: the hosts a backend URL may have.
    pub backend_hosts: Vec<String>,
    /// `fleet_tools.max_rows`: the highest `limit` of `fleet.alerts` and
    /// `fleet.events` (`fleetd/fleet-tools.md`, "Config").
    pub fleet_tools_max_rows: u32,
    /// How long a stop waits for the HTTP requests in flight
    /// (`fleetd/supervision.md`, "Stop").
    pub drain: Duration,
    /// The fleet's GitHub App (`fleetd/github-app.md`); `None`: no App id.
    pub github: Option<github_app::Config>,
    /// The edge secrets fleetd accepts (`fleetd/auth.md`, "Edge secret"):
    /// none until `daffy fleet edge-secret init`.
    pub edge_secrets: daffy_core::fleet::auth::edge::EdgeSecrets,
    /// `daffy.fleet.edgeSecret.enforce`: refuse a request with
    /// `X-Exedev-Source-Vm` and no right secret; `false` logs and answers.
    pub edge_enforce: bool,
    /// Self-hosted listener and reverse-proxy operator auth settings.
    pub proxy: proxy_auth::Config,
    /// `daffy.fleet.proc.*`: the run VMs (`fleetd/procedures.md`, "Run VMs").
    pub proc: features::procedure_vms::ProcSettings,
    /// The VM driver (`--vm-driver`): `exe-dev` by default, or `aws`.
    pub vm_driver: vm_driver::settings::VmDriverSettings,
}

impl Settings {
    /// The defaults, with the public port at `public_url` and the
    /// dashboard on port 8000 of the same host.
    #[must_use]
    pub fn new(public_url: impl Into<String>) -> Self {
        let public_url = public_url.into().trim_end_matches('/').to_owned();
        Self {
            dashboard_url: format!("{public_url}:8000"),
            operators: daffy_core::fleet::auth::Operators::default(),
            public_url,
            exe_api_url: "https://daffy-exe-api.int.exe.xyz".into(),
            upstream: "https://llm.int.exe.xyz/openrouter/v1/messages".into(),
            model_key: None,
            replica_wait: Duration::from_secs(5),
            vm_poll: Duration::from_mins(1),
            silent_after: Duration::from_secs(90),
            alert_quiet: Duration::from_mins(10),
            provider_down_after: Duration::from_mins(2),
            notify_url: "https://notify.int.exe.xyz/".into(),
            disk_alert: Percent(10),
            page_events: 200,
            ping: Duration::from_secs(15),
            file_max: Size(256 * 1024),
            dir_max: 1000,
            max_text: Size(64 * 1024),
            clamp_lines: 12,
            page_rows: 50,
            json_collapse: Size(1024),
            call_timeout: Duration::from_mins(2),
            max_result: Size(256 * 1024),
            refresh_every: Duration::from_hours(24),
            backend_hosts: vec![BACKEND_HOSTS.to_owned()],
            fleet_tools_max_rows: 200,
            drain: Duration::from_secs(5),
            github: None,
            edge_secrets: daffy_core::fleet::auth::edge::EdgeSecrets::default(),
            edge_enforce: false,
            proxy: proxy_auth::Config::default(),
            proc: features::procedure_vms::ProcSettings::default(),
            vm_driver: vm_driver::settings::VmDriverSettings::default(),
        }
    }
}

/// Runs fleetd with `args` (argv, program name first) until SIGTERM or
/// SIGINT, and returns the exit code.
pub fn run<I, T>(args: I, out: &mut dyn Write, err: &mut dyn Write) -> u8
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let args: Vec<OsString> = args.into_iter().map(Into::into).collect();
    if args.get(1).and_then(|a| a.to_str()) == Some("github-app") {
        return github_app::check::main(&args[1..], out, err);
    }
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
    let operator_uid = match daffy_core::operator::uid(cli.operator.as_deref()) {
        Ok(uid) => uid,
        Err(e) => {
            let _ = writeln!(err, "{}", daffy_core::operator::usage("fleetd", &e));
            return exit::USAGE;
        }
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(r) => r,
        Err(e) => {
            let _ = writeln!(err, "fleetd: cannot start the tokio runtime: {e}");
            return exit::ERROR;
        }
    };
    let host = || match nix::unistd::gethostname() {
        Ok(host) => Ok(format!("https://{}.exe.xyz", host.to_string_lossy())),
        Err(e) => Err(format!(
            "fleetd: cannot read the host name: {e}\nhint: give --public-url and --dashboard-url"
        )),
    };
    let settings = match settings(&cli, host) {
        Ok(s) => s,
        Err(e) => {
            let _ = writeln!(err, "{e}");
            return exit::USAGE;
        }
    };
    // Written once fleetd has started, so a failed start's error comes first.
    let note = edge::note(&settings.edge_secrets, settings.edge_enforce);
    let proxy_note = proxy_auth::note(&settings.proxy.proxy_secrets);
    let options = Options {
        data: cli.data,
        listen: cli.listen,
        public_listen: cli.public_listen,
        agent_listen: cli.proxy.agent_listen,
        operator_uid,
        clock: Arc::new(daffy_core::SystemClock),
        features: features::FEATURES,
        settings,
    };
    runtime.block_on(async {
        let fleetd = match start(options).await {
            Ok(f) => f,
            Err(e) => {
                e.write(err);
                return e.code;
            }
        };
        if let Some(note) = note {
            let _ = writeln!(err, "{note}");
        }
        if let Some(note) = proxy_note {
            let _ = writeln!(err, "{note}");
        }
        let code = match stop_signal().await {
            Ok(()) => exit::OK,
            Err(e) => {
                let _ = writeln!(err, "fleetd: cannot wait for signals: {e}");
                exit::ERROR
            }
        };
        fleetd.stop().await;
        code
    })
}

/// The settings of `cli`. `host` gives `https://<host name>.exe.xyz`, for
/// the public and dashboard URLs not given; it is called only then. The
/// operators are `--operators` and those of `<data>/operators`.
fn settings(cli: &Cli, host: impl FnOnce() -> Result<String, String>) -> Result<Settings, String> {
    let (public_url, dashboard_url) = match (&cli.public_url, &cli.dashboard_url) {
        (Some(p), Some(d)) => (p.clone(), d.clone()),
        (p, d) => {
            let h = host()?;
            let dashboard = d.clone().unwrap_or_else(|| format!("{h}:8000"));
            (p.clone().unwrap_or(h), dashboard)
        }
    };
    let operators = operators_of(cli)?;
    let credentials = std::env::var_os("CREDENTIALS_DIRECTORY").map(PathBuf::from);
    Ok(Settings {
        operators,
        dashboard_url: dashboard_url.trim_end_matches('/').to_owned(),
        exe_api_url: cli.exe_api_url.trim_end_matches('/').to_owned(),
        upstream: cli.upstream.clone(),
        model_key: model_key::load(cli.model_key_file.as_deref(), credentials.as_deref())?,
        replica_wait: cli.replica_wait,
        vm_poll: cli.vm_poll,
        silent_after: cli.silent_after,
        alert_quiet: cli.alert_quiet,
        provider_down_after: cli.provider_down_after,
        notify_url: cli.notify_url.clone(),
        disk_alert: cli.disk_alert,
        page_events: cli.dashboard_page_events,
        ping: cli.dashboard_ping,
        file_max: cli.dashboard_file_max,
        dir_max: cli.dashboard_dir_max,
        max_text: cli.dashboard_max_text,
        clamp_lines: cli.dashboard_clamp_lines,
        page_rows: cli.dashboard_page_rows,
        json_collapse: cli.dashboard_json_collapse,
        call_timeout: cli.gateway_call_timeout,
        max_result: cli.gateway_max_result,
        refresh_every: cli.gateway_refresh_every,
        backend_hosts: cli
            .gateway_backend_hosts
            .iter()
            .map(|h| h.trim().to_owned())
            .filter(|h| !h.is_empty())
            .collect(),
        github: cli.github_app_id.map(|app_id| github_app::Config {
            app_id,
            api_url: cli.github_api_url.trim_end_matches('/').to_owned(),
            git_url: cli.github_git_url.trim_end_matches('/').to_owned(),
            refresh_before: cli.github_refresh_before,
            gateway_permissions: gateway_permissions(&cli.github_gateway_permissions),
            mcp_hosts: cli
                .github_mcp_hosts
                .iter()
                .map(|h| h.trim().to_owned())
                .filter(|h| !h.is_empty())
                .collect(),
            credentials: credentials.clone(),
        }),
        edge_secrets: edge::load(&edge::paths(
            cli.edge_secret.clone(),
            cli.edge_secret_previous.clone(),
            credentials.as_deref(),
        )),
        edge_enforce: cli.edge_secret_enforce,
        proxy: cli.proxy.config(cli.listen, credentials.as_deref())?,
        fleet_tools_max_rows: cli.fleet_tools_max_rows,
        proc: cli.proc.settings(credentials.as_deref(), host_name)?,
        vm_driver: cli.vm.settings(credentials.as_deref())?,
        ..Settings::new(public_url)
    })
}

/// The operators of `--operators` and `<data>/operators`
/// (`fleetd/auth.md`, "Operators"), both together, `ro` winning. A
/// malformed entry stops the start with the entry and a hint, so a typo
/// never silently grants a write or drops a line; so does a file fleetd
/// cannot read. No file: only the flag.
fn operators_of(cli: &Cli) -> Result<daffy_core::fleet::auth::Operators, String> {
    use daffy_core::fleet::auth::{self, Operators};
    let mut ops = Operators::default();
    ops.add_items(&cli.operators).map_err(|e| bad_entry(&e, "--operators"))?;
    let path = cli.data.join(auth::OPERATORS_FILE);
    match std::fs::read_to_string(&path) {
        Ok(text) => ops.add_text(&text).map_err(|e| bad_entry(&e, &path.display().to_string()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(format!(
                "fleetd: cannot read {}: {e}\nhint: make it a text file fleetd can read \
                 (0644), one \"<id>\" or \"<id> ro\" per line",
                path.display()
            ));
        }
    }
    Ok(ops)
}

/// `e` as a start error: the offending entry, where it was written, and a
/// hint.
fn bad_entry(e: &daffy_core::fleet::auth::EntryError, source: &str) -> String {
    format!(
        "fleetd: bad operator entry in {source}: {e}\nhint: write \"<id>\" for a full operator or \
         \"<id> ro\" for a read-only one"
    )
}

async fn stop_signal() -> std::io::Result<()> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut term = signal(SignalKind::terminate())?;
    let mut int = signal(SignalKind::interrupt())?;
    tokio::select! {
        _ = term.recv() => {}
        _ = int.recv() => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests;

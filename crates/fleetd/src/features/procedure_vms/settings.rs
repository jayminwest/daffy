//! The procedure VMs' settings: the `daffy.fleet.proc.*` options of
//! `fleetd/procedures.md`, "NixOS options", that this feature reads, each
//! the fleetd flag of the same name.

use std::path::{Path, PathBuf};
use std::time::Duration;

use daffy_core::fleet::procedures::Rules;
use daffy_core::procedure::vms::{DEFAULT_SIZE, VmSize};
use daffy_core::units::Size;

/// The flags, flattened into fleetd's command line.
#[derive(clap::Args, Debug)]
pub(crate) struct ProcArgs {
    /// Run procedures: make run VMs through daffy-exe-proc (`daffy.fleet.proc.enable`)
    #[arg(long)]
    proc_enable: bool,
    /// The daffy-exe-proc integration (exe.dev's /exec for run VMs)
    #[arg(long, value_name = "URL", default_value = EXE_PROC_URL)]
    proc_exe_url: String,
    /// This fleet VM's name, the prefix of each run VM's (`daffy.fleetVm`); default: the host name
    #[arg(long, value_name = "NAME")]
    fleet_vm: Option<String>,
    /// The run VMs' image without its tag; fleetd adds its own build (`daffy.fleet.proc.image`)
    #[arg(long, value_name = "IMAGE")]
    proc_image: Option<String>,
    /// <user>:<token> for new --registry-auth; default: `$CREDENTIALS_DIRECTORY/registry-auth`, if there
    #[arg(long, value_name = "FILE")]
    proc_registry_auth: Option<PathBuf>,
    /// The values vm.size may take, each with its new flags: <name>[:cpu=<n>][:memory=<n>GB][:disk=<n>GB] (`daffy.fleet.proc.sizes`)
    #[arg(long, value_name = "SIZE,...", value_delimiter = ',', default_value = "default", value_parser = VmSize::parse)]
    proc_sizes: Vec<VmSize>,
    /// Passes in starting or running at once, fleet-wide (`daffy.fleet.proc.maxVms`)
    #[arg(long, value_name = "N", default_value = "3", value_parser = clap::value_parser!(u32).range(1..))]
    proc_max_vms: u32,
    /// From new to the runner's first request (`daffy.fleet.proc.bootTimeout`)
    #[arg(long, value_name = "DURATION", default_value = "5m", value_parser = crate::positive)]
    proc_boot_timeout: Duration,
    /// How often fleetd removes run VMs with no live pass (`daffy.fleet.proc.sweepEvery`)
    #[arg(long, value_name = "DURATION", default_value = "5m", value_parser = crate::positive)]
    proc_sweep_every: Duration,
    /// The runner's heartbeat (`daffy.fleet.proc.heartbeat`)
    #[arg(long, value_name = "DURATION", default_value = "10s", value_parser = crate::positive)]
    proc_heartbeat: Duration,
    /// No heartbeat for this long: the pass is lost (`daffy.fleet.proc.lostAfter`)
    #[arg(long, value_name = "DURATION", default_value = "60s", value_parser = crate::positive)]
    proc_lost_after: Duration,
    /// The largest limits.timeout a procedure may give (`daffy.fleet.proc.maxTimeout`)
    #[arg(long, value_name = "DURATION", default_value = "6h", value_parser = crate::positive)]
    proc_max_timeout: Duration,
    /// The largest procedure file (`daffy.fleet.proc.maxFile`)
    #[arg(long, value_name = "SIZE", default_value = "256KB", value_parser = positive_size)]
    proc_max_file: Size,
    /// The largest trigger URL body (`daffy.fleet.proc.maxBody`)
    #[arg(long, value_name = "SIZE", default_value = "256KB", value_parser = positive_size)]
    proc_max_body: Size,
    /// The largest run result, step value or journal result (`daffy.fleet.proc.maxResult`)
    #[arg(long, value_name = "SIZE", default_value = "64KB", value_parser = positive_size)]
    proc_max_result: Size,
    /// Live trigger URL tokens per procedure (`daffy.fleet.proc.maxTokens`)
    #[arg(long, value_name = "N", default_value = "5", value_parser = clap::value_parser!(u32).range(1..))]
    proc_max_tokens: u32,
    /// Trigger URL requests a minute per procedure (`daffy.fleet.proc.urlRate`)
    #[arg(long, value_name = "N", default_value = "60", value_parser = clap::value_parser!(u32).range(1..))]
    proc_url_rate: u32,
    /// Runs in a chain of triggers (`daffy.fleet.proc.maxDepth`)
    #[arg(long, value_name = "N", default_value = "3", value_parser = clap::value_parser!(u32).range(1..))]
    proc_max_depth: u32,
}

const EXE_PROC_URL: &str = "https://daffy-exe-proc.int.exe.xyz";

/// The registry credential's name in `$CREDENTIALS_DIRECTORY`
/// (`LoadCredential`, as `github-app.pem`).
const REGISTRY_AUTH: &str = "registry-auth";

/// A size over 0 that fits in memory: a cap of 0 would refuse everything.
fn positive_size(s: &str) -> Result<Size, String> {
    let size = crate::size(s)?;
    match usize::try_from(size.0) {
        Ok(0) => Err("must be more than 0".into()),
        Ok(_) => Ok(size),
        Err(_) => Err(format!("{s}: too large")),
    }
}

/// The settings of [`super`], in [`crate::Settings`]`.proc`.
#[derive(Debug, Clone)]
pub struct ProcSettings {
    /// Off: no VM is made and no sweep runs.
    pub enable: bool,
    /// The `daffy-exe-proc` integration, no trailing `/`.
    pub exe_proc_url: String,
    /// `daffy.fleetVm`: a run VM is `<fleet_vm>-r<run>-pass<pass>`.
    pub fleet_vm: String,
    /// The image without its tag.
    pub image: String,
    /// The image's tag: fleetd's own build (`DAFFY_COMMIT`).
    pub build: String,
    /// The file with `<user>:<token>` for `--registry-auth`, read at each
    /// `new`; none, or no such file: a public image.
    pub registry_auth: Option<PathBuf>,
    /// The values `vm.size` may take, each with its flags of `new`.
    pub sizes: Vec<VmSize>,
    pub max_vms: u32,
    pub boot_timeout: Duration,
    pub sweep_every: Duration,
    /// The runner's heartbeat, `heartbeat_ms` of `GET /v1/proc/run`;
    /// read by the runner's dispatch (daffy-88b574).
    pub heartbeat: Duration,
    /// No heartbeat for this long: the pass is lost; more than
    /// [`Self::heartbeat`]. Read by lost-run handling (daffy-40e261).
    pub lost_after: Duration,
    /// The largest `limits.timeout`: a save's [`Rules`].
    pub max_timeout: Duration,
    /// The largest procedure file, in bytes: a save's [`Rules`].
    pub max_file: usize,
    /// The largest trigger URL body, in bytes; read by the trigger URL
    /// (daffy-8f2a87).
    pub max_body: usize,
    /// The cap of a run's result, a step's value and a journal result, in
    /// bytes; read by the runner's journal calls (daffy-88b574).
    pub max_result: usize,
    /// Live trigger URL tokens per procedure; read by the trigger URL
    /// (daffy-8f2a87).
    pub max_tokens: u32,
    /// Trigger URL requests a minute per procedure; read by the trigger
    /// URL (daffy-8f2a87).
    pub url_rate: u32,
    /// Runs in a chain of triggers ("Loops"); read by the triggers
    /// (daffy-f565dd, daffy-8f2a87).
    pub max_depth: u32,
}

impl ProcSettings {
    /// The options a procedure save checks a text against.
    #[must_use]
    pub fn rules(&self) -> Rules {
        let sizes = self.sizes.iter().map(|s| s.name.clone()).collect();
        Rules { sizes, max_timeout: self.max_timeout, max_file: self.max_file }
    }
}

impl Default for ProcSettings {
    fn default() -> Self {
        Self {
            enable: false,
            exe_proc_url: EXE_PROC_URL.into(),
            fleet_vm: String::new(),
            image: String::new(),
            build: env!("DAFFY_COMMIT").into(),
            registry_auth: None,
            sizes: vec![VmSize::default_size()],
            max_vms: 3,
            boot_timeout: Duration::from_mins(5),
            sweep_every: Duration::from_mins(5),
            heartbeat: Duration::from_secs(10),
            lost_after: Duration::from_mins(1),
            max_timeout: Duration::from_hours(6),
            max_file: 256 * 1024,
            max_body: 256 * 1024,
            max_result: 64 * 1024,
            max_tokens: 5,
            url_rate: 60,
            max_depth: 3,
        }
    }
}

impl ProcArgs {
    /// The settings of these flags. `host` is the host name, asked only
    /// when procedures are on and `--fleet-vm` is not given.
    ///
    /// # Errors
    ///
    /// `--proc-enable` without `--proc-image`; a `--proc-lost-after` not
    /// over `--proc-heartbeat`; a size named twice; no host name.
    pub(crate) fn settings(
        &self,
        credentials: Option<&Path>,
        host: impl FnOnce() -> Result<String, String>,
    ) -> Result<ProcSettings, String> {
        let image = self.proc_image.clone().unwrap_or_default();
        if self.proc_enable && image.trim().is_empty() {
            return Err(
                "fleetd: --proc-enable needs --proc-image\nhint: set daffy.fleet.proc.image".into(),
            );
        }
        if self.proc_lost_after <= self.proc_heartbeat {
            return Err(format!(
                "fleetd: --proc-lost-after ({:?}) must be more than --proc-heartbeat ({:?})\n\
                 hint: raise daffy.fleet.proc.lostAfter or lower daffy.fleet.proc.heartbeat",
                self.proc_lost_after, self.proc_heartbeat
            ));
        }
        let mut names: Vec<&str> = self.proc_sizes.iter().map(|s| s.name.as_str()).collect();
        names.sort_unstable();
        if let Some(twice) = names.windows(2).find_map(|w| match w {
            [a, b] if a == b => Some(*a),
            _ => None,
        }) {
            return Err(format!(
                "fleetd: --proc-sizes names {twice} twice\nhint: give each of daffy.fleet.proc.sizes once"
            ));
        }
        // `default` is the size of a meta that names none: always there.
        let mut sizes = self.proc_sizes.clone();
        if !sizes.iter().any(|s| s.name == DEFAULT_SIZE) {
            sizes.push(VmSize::default_size());
        }
        let fleet_vm = match (&self.fleet_vm, self.proc_enable) {
            (Some(name), _) => name.clone(),
            (None, true) => host()?,
            (None, false) => String::new(),
        };
        let registry_auth = self
            .proc_registry_auth
            .clone()
            .or_else(|| credentials.map(|dir| dir.join(REGISTRY_AUTH)));
        Ok(ProcSettings {
            enable: self.proc_enable,
            exe_proc_url: self.proc_exe_url.trim_end_matches('/').to_owned(),
            fleet_vm,
            image: image.trim().to_owned(),
            registry_auth,
            sizes,
            max_vms: self.proc_max_vms,
            boot_timeout: self.proc_boot_timeout,
            sweep_every: self.proc_sweep_every,
            heartbeat: self.proc_heartbeat,
            lost_after: self.proc_lost_after,
            max_timeout: self.proc_max_timeout,
            max_file: bytes(self.proc_max_file),
            max_body: bytes(self.proc_max_body),
            max_result: bytes(self.proc_max_result),
            max_tokens: self.proc_max_tokens,
            url_rate: self.proc_url_rate,
            max_depth: self.proc_max_depth,
            ..ProcSettings::default()
        })
    }
}

/// A size [`positive_size`] passed: it fits in a `usize`.
fn bytes(size: Size) -> usize {
    usize::try_from(size.0).unwrap_or(usize::MAX)
}

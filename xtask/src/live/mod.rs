//! `cargo xtask vm-live`: the tests marked **live** in the specs, run
//! against real exe.dev VMs (`spec/decisions.md` P8, `spec/milestones.md`
//! M3). Only the edge can prove them: the `X-Exedev-Source-Vm` header, the
//! public port, the `llm`, `notify` and `daffy-exe-api` integrations, Slack,
//! and the kill switch, restore and deploy on a real VM.
//!
//! Not a gate: check-all never runs it, and it needs live VMs. It reaches
//! them only over `ssh <vm>.exe.xyz` ([`remote::Ssh`]), as the operator.
//! Read-only by default: tests that post (Slack, notify, model calls) need
//! `--write`; the kill switch, restore, deploy and a child cascade need
//! `--destructive`.
//! Each check sees only a [`remote::Shell`], so its logic is tested offline.

mod cascade;
mod children;
mod dashboard;
mod destructive;
mod direct;
mod edge;
mod facts;
mod gateway;
mod git;
mod nightly;
mod options;
mod parse;
mod pm;
mod primitives;
mod procs;
mod procs_resume;
mod quiz;
mod read;
mod registry;
mod remote;
mod report;
#[cfg(test)]
mod tests;
mod token;
mod write;

use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

pub use options::{Options, USAGE, options};
pub use primitives::child_faults;
pub use registry::TESTS;
use remote::{Output, Shell, Target};
pub use report::{Outcome, Status, count, json, list, text};
pub use token::{Print, vm_token};

/// Who may run a test.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tier {
    /// Reads only.
    Read,
    /// Posts: Slack messages, a notify push, model calls that cost money.
    Write,
    /// Changes the fleet: kill switch, restore, deploy and reboot.
    Destructive,
}

impl Tier {
    pub fn name(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::Destructive => "destructive",
        }
    }
}

/// A VM role a test talks to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Fleet,
    Agent1,
    Agent2,
    /// `daffy-pm`: it exists only once M6 provisions it, so preflight does
    /// not ask for it and its tests skip when it does not answer ([`pm::reach`]).
    Pm,
}

/// Why a test did not pass: a failure, or a skip (a missing flag, or a
/// precondition the run must not change).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fail {
    pub skip: bool,
    pub detail: String,
    pub hint: Option<String>,
}

impl Fail {
    pub fn new(detail: impl Into<String>) -> Self {
        Self { skip: false, detail: detail.into(), hint: None }
    }

    pub fn skip(detail: impl Into<String>) -> Self {
        Self { skip: true, detail: detail.into(), hint: None }
    }

    #[must_use]
    pub fn hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }
}

/// A pass with its evidence, or why not.
pub type Check = Result<String, Fail>;

/// One live test. `name` is stable: `--only` and the milestone record use it.
pub struct Test {
    pub name: &'static str,
    pub tier: Tier,
    pub proves: &'static str,
    pub vms: &'static [Role],
    pub run: fn(&Ctx) -> Check,
}

/// What a test gets: the shell, the options, a nonce for this run, and
/// the clock and the operator's terminal, both fakes in tests.
pub struct Ctx<'a> {
    pub shell: &'a dyn Shell,
    pub opts: &'a Options,
    pub nonce: String,
    pub pause: &'a dyn Fn(Duration),
    pub say: &'a dyn Fn(&str),
}

impl Ctx<'_> {
    pub fn vm(&self, role: Role) -> &str {
        match role {
            Role::Fleet => &self.opts.fleet,
            Role::Agent1 => &self.opts.agent1,
            Role::Agent2 => &self.opts.agent2,
            Role::Pm => &self.opts.pm,
        }
    }

    pub fn fleet(&self) -> &str {
        self.vm(Role::Fleet)
    }

    pub fn agents(&self) -> [&str; 2] {
        [self.vm(Role::Agent1), self.vm(Role::Agent2)]
    }

    /// Runs `script` on `target`; ssh's own failure (255) is a [`Fail`].
    pub fn run(&self, target: &Target, script: &str) -> Result<Output, Fail> {
        let out = self.shell.run(target, script).map_err(Fail::new)?;
        if out.code == Some(255) && matches!(target, Target::Vm(_)) {
            return Err(unreachable(&target.label(), out.error_line()));
        }
        Ok(out)
    }

    /// Runs `script` on VM `vm`.
    pub fn on(&self, vm: &str, script: &str) -> Result<Output, Fail> {
        self.run(&Target::Vm(vm.to_owned()), script)
    }

    /// `daffy --json <args>` on `vm`: the envelope's data.
    pub fn daffy(&self, vm: &str, args: &str) -> Result<Value, Fail> {
        let out = self.on(vm, &format!("daffy --json {args}"))?;
        parse::envelope(&out.stdout).map_err(|e| {
            let f = Fail::new(format!("{vm}: daffy {args}: {} ({})", e.error, e.code));
            match e.hint {
                Some(h) => f.hint(h),
                None => f,
            }
        })
    }

    /// Calls `f` every `every` until it gives `Some`, at most for `opts.wait`.
    pub fn poll<T>(
        &self,
        every: Duration,
        mut f: impl FnMut() -> Result<Option<T>, Fail>,
    ) -> Result<Option<T>, Fail> {
        let tries = (self.opts.wait.as_millis() / every.as_millis().max(1)).max(1);
        for i in 0..tries {
            if let Some(v) = f()? {
                return Ok(Some(v));
            }
            if i + 1 < tries {
                (self.pause)(every);
            }
        }
        Ok(None)
    }
}

pub fn unreachable(host: &str, error: &str) -> Fail {
    Fail::new(format!("cannot reach {host} over ssh: {error}")).hint(format!(
        "check that `ssh exe.dev ls` lists it and that `ssh {host} true` works (your key is on exe.dev); \
         name the VMs with --fleet/--agent-1/--agent-2 or DAFFY_LIVE_*"
    ))
}

/// The tests `opts` selects, in order.
pub fn selected(opts: &Options) -> Vec<&'static Test> {
    TESTS.iter().filter(|t| opts.only.is_empty() || opts.only.iter().any(|n| n == t.name)).collect()
}

/// The flag `t` still needs under `opts`, if any.
pub fn missing_flag(t: &Test, opts: &Options) -> Option<&'static str> {
    match t.tier {
        Tier::Read => None,
        Tier::Write if opts.write || opts.destructive => None,
        Tier::Destructive if opts.destructive => None,
        Tier::Write => Some("--write"),
        Tier::Destructive => Some("--destructive"),
    }
}

/// Checks that every VM the runnable tests need answers ssh.
///
/// # Errors
///
/// One [`Fail`] per VM that does not.
pub fn preflight(c: &Ctx, tests: &[&Test]) -> Result<(), Vec<Fail>> {
    let mut vms: Vec<&str> = Vec::new();
    for t in tests.iter().filter(|t| missing_flag(t, c.opts).is_none()) {
        for role in t.vms.iter().filter(|r| **r != Role::Pm) {
            let vm = c.vm(*role);
            if !vms.contains(&vm) {
                vms.push(vm);
            }
        }
    }
    let errors: Vec<Fail> = vms
        .into_iter()
        .filter_map(|vm| match c.on(vm, "true") {
            Ok(out) if out.ok() => None,
            Ok(out) => Some(unreachable(&remote::host(vm), out.error_line())),
            Err(f) => Some(f),
        })
        .collect();
    if errors.is_empty() { Ok(()) } else { Err(errors) }
}

/// Runs `tests`; a test that needs a flag is skipped.
pub fn run(c: &Ctx, tests: &[&Test], clock: &dyn Fn() -> Instant) -> Vec<Outcome> {
    tests
        .iter()
        .map(|t| {
            let start = clock();
            let result = match missing_flag(t, c.opts) {
                Some(flag) => Err(Fail::skip(format!("needs {flag}"))),
                None => (t.run)(c),
            };
            let secs = clock().duration_since(start).as_secs_f64();
            let (status, detail, hint) = match result {
                Ok(detail) => (Status::Pass, detail, None),
                Err(f) if f.skip => (Status::Skip, f.detail, f.hint),
                Err(f) => (Status::Fail, f.detail, f.hint),
            };
            Outcome { name: t.name, tier: t.tier, status, detail, hint, secs }
        })
        .collect()
}

/// `cargo xtask vm-live <args>`.
pub fn cli(root: &Path, args: &[String]) -> ExitCode {
    if args.iter().any(|a| a == "--help" || a == "-h") {
        print!("{USAGE}\n\n{}", list());
        return ExitCode::SUCCESS;
    }
    let opts = match options(args, &|k| std::env::var(k).ok()) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("✗ {e}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    if opts.list {
        print!("{}", list());
        return ExitCode::SUCCESS;
    }
    let shell = remote::Ssh { root: root.to_path_buf() };
    let say = |s: &str| eprintln!("{s}");
    let c =
        Ctx { shell: &shell, opts: &opts, nonce: nonce(), pause: &std::thread::sleep, say: &say };
    let tests = selected(&opts);
    if let Err(fails) = preflight(&c, &tests) {
        return unreachable_exit(&opts, &fails);
    }
    let outcomes = run(&c, &tests, &Instant::now);
    if opts.json {
        println!("{}", json(&outcomes));
    } else {
        print!("{}", text(&outcomes));
    }
    if count(&outcomes, &Status::Fail) == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

fn unreachable_exit(opts: &Options, fails: &[Fail]) -> ExitCode {
    if opts.json {
        let errors: Vec<&str> = fails.iter().map(|f| f.detail.as_str()).collect();
        let hint = fails.first().and_then(|f| f.hint.clone());
        println!(
            "{}",
            json!({"success": false, "command": "vm-live", "code": "unreachable",
                   "error": errors.join("; "), "hint": hint})
        );
    } else {
        for f in fails {
            eprintln!("✗ {}", f.detail);
        }
        if let Some(h) = fails.first().and_then(|f| f.hint.as_deref()) {
            eprintln!("  hint: {h}");
        }
    }
    ExitCode::FAILURE
}

/// A word unique to this run, so a check finds its own message.
fn nonce() -> String {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    format!("vmlive{:x}{:x}", t, std::process::id())
}

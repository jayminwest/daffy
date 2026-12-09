//! `cargo xtask vm-live` flags, with `DAFFY_LIVE_*` variables as defaults.

use std::time::Duration;

use super::TESTS;

/// The run's settings: flags, else `DAFFY_LIVE_*` variables.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[expect(clippy::struct_excessive_bools, reason = "independent flags")]
pub struct Options {
    pub fleet: String,
    pub agent1: String,
    pub agent2: String,
    /// The PM agent's VM (`spec/agents/pm.md`): the `pm-*` tests.
    pub pm: String,
    pub only: Vec<String>,
    pub json: bool,
    pub list: bool,
    pub write: bool,
    pub destructive: bool,
    /// The 12-hex build the VMs must run (`agent-boot`).
    pub commit: Option<String>,
    /// The 12-hex build `deploy` switches agent-2 to.
    pub deploy: Option<String>,
    /// The Slack conversation id of the Slack tests (`C…`).
    pub slack_channel: Option<String>,
    /// An http-proxy integration URL whose upstream answers `{secs}`
    /// seconds after the request (`gateway-idle`).
    pub slow_url: Option<String>,
    /// The `<owner>/<repo>` where `gateway-write` opens and closes an issue,
    /// and that the `git-*` tests reach through daffy-pm's integration.
    pub github_repo: Option<String>,
    /// How long a test waits for an agent or the operator.
    pub wait: Duration,
}

/// The VMs of the live fleet. exe.dev VM names are global, so `fleet`,
/// `agent-1` and `agent-2` belong to other accounts.
pub const FLEET_VM: &str = "daffy-fleet";
pub const AGENT_1_VM: &str = "daffy-agent-1";
pub const AGENT_2_VM: &str = "daffy-agent-2";
pub const PM_VM: &str = "daffy-pm";

pub const USAGE: &str = "usage: cargo xtask vm-live [--fleet <vm>] [--agent-1 <vm>] [--agent-2 <vm>] [--pm <vm>] \
[--only <name,...>] [--json] [--write] [--destructive] [--commit <sha12>] [--deploy <sha12>] \
[--slack-channel <C…>] [--slow-url <url with {secs}>] [--github-repo <owner/repo>] [--wait <secs>] \
| cargo xtask vm-live --list
VMs: daffy-fleet, daffy-agent-1, daffy-agent-2, daffy-pm unless named
env: DAFFY_LIVE_FLEET, DAFFY_LIVE_AGENT_1, DAFFY_LIVE_AGENT_2, DAFFY_LIVE_PM, DAFFY_LIVE_COMMIT, DAFFY_LIVE_SLACK_CHANNEL, \
DAFFY_LIVE_SLOW_URL, DAFFY_LIVE_GITHUB_REPO";

/// `args` (after `vm-live`), with `env` for what a flag does not set.
///
/// # Errors
///
/// A usage error.
pub fn options(args: &[String], env: &dyn Fn(&str) -> Option<String>) -> Result<Options, String> {
    let mut o = Options {
        fleet: env("DAFFY_LIVE_FLEET").unwrap_or_else(|| FLEET_VM.into()),
        agent1: env("DAFFY_LIVE_AGENT_1").unwrap_or_else(|| AGENT_1_VM.into()),
        agent2: env("DAFFY_LIVE_AGENT_2").unwrap_or_else(|| AGENT_2_VM.into()),
        pm: env("DAFFY_LIVE_PM").unwrap_or_else(|| PM_VM.into()),
        commit: env("DAFFY_LIVE_COMMIT"),
        slack_channel: env("DAFFY_LIVE_SLACK_CHANNEL"),
        slow_url: env("DAFFY_LIVE_SLOW_URL"),
        github_repo: env("DAFFY_LIVE_GITHUB_REPO"),
        wait: Duration::from_secs(300),
        ..Options::default()
    };
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        let mut value = || it.next().cloned().ok_or_else(|| format!("{flag} needs a value"));
        match flag.as_str() {
            "--fleet" => o.fleet = value()?,
            "--agent-1" => o.agent1 = value()?,
            "--agent-2" => o.agent2 = value()?,
            "--pm" => o.pm = value()?,
            "--only" => o.only.extend(value()?.split(',').map(str::to_owned)),
            "--commit" => o.commit = Some(sha12(&value()?)?),
            "--deploy" => o.deploy = Some(sha12(&value()?)?),
            "--slack-channel" => o.slack_channel = Some(value()?),
            "--slow-url" => o.slow_url = Some(value()?),
            "--github-repo" => o.github_repo = Some(value()?),
            "--wait" => {
                let v = value()?;
                let secs = v.parse().map_err(|_| format!("--wait takes seconds, not '{v}'"))?;
                o.wait = Duration::from_secs(secs);
            }
            "--json" => o.json = true,
            "--list" => o.list = true,
            "--write" => o.write = true,
            "--destructive" => o.destructive = true,
            other => return Err(format!("unknown flag '{other}'")),
        }
    }
    for name in &o.only {
        if !TESTS.iter().any(|t| t.name == name) {
            return Err(format!("unknown live test '{name}'; run `cargo xtask vm-live --list`"));
        }
    }
    let vms = [
        ("--fleet", &o.fleet),
        ("--agent-1", &o.agent1),
        ("--agent-2", &o.agent2),
        ("--pm", &o.pm),
    ];
    for (flag, vm) in vms {
        if vm.is_empty() {
            return Err(format!("{flag} needs a VM name"));
        }
    }
    if let Some(c) = &o.commit {
        o.commit = Some(sha12(c)?);
    }
    Ok(o)
}

fn sha12(s: &str) -> Result<String, String> {
    let ok = s.len() >= 12 && s.bytes().all(|b| b.is_ascii_hexdigit());
    if ok {
        Ok(s[..12].to_ascii_lowercase())
    } else {
        Err(format!("'{s}' is not a commit (12+ hex digits)"))
    }
}

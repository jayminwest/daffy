//! A run's VMs on exe.dev (`fleetd/procedures.md`, "Run VMs"; K4, K10):
//! their names, the command lines fleetd sends to `daffy-exe-proc`, the
//! reading of `ls --json`, and the sweep's choice. Pure: fleetd's
//! `procedure_vms` feature does the IO.
//!
//! fleetd makes and removes only VMs with tag [`TAG`] and a name of
//! [`vm_name`]'s form (invariant 1): [`sweep`] never picks another.

use std::collections::BTreeSet;

use serde_json::Value;

use super::journal::RunId;

/// The tag of every VM fleetd makes for a pass. A `daffy-exe-proc` token
/// bound to it reaches no other VM (K10).
pub const TAG: &str = "daffy-proc";

/// The VM of `run`'s `pass`: `<fleetVm>-r<run>-pass<pass>`. Not `-p<pass>`:
/// exe.dev refuses a VM name that ends `-p<digits>` (422, "this VM name is
/// not available"; seen live 2026-12-05).
#[must_use]
pub fn vm_name(fleet_vm: &str, run: RunId, pass: u32) -> String {
    format!("{fleet_vm}-r{run}-pass{pass}")
}

/// The run and pass of `name` if it has [`vm_name`]'s form for
/// `fleet_vm`, exactly: no leading zero, no suffix.
#[must_use]
pub fn parse_name(fleet_vm: &str, name: &str) -> Option<(RunId, u32)> {
    let rest = name.strip_prefix(fleet_vm)?.strip_prefix("-r")?;
    let (run, pass) = rest.split_once("-pass")?;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !digits(run) || !digits(pass) {
        return None;
    }
    let (run, pass) = (RunId(run.parse().ok()?), pass.parse().ok()?);
    (vm_name(fleet_vm, run, pass) == name).then_some((run, pass))
}

/// One VM of `ls --json`: its name and tags.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub name: String,
    /// Each without a `tag:` prefix.
    pub tags: Vec<String>,
}

impl Listed {
    /// Whether it has [`TAG`].
    #[must_use]
    pub fn tagged(&self) -> bool {
        self.tags.iter().any(|t| t == TAG)
    }
}

/// The VMs of `ls --json`. As `supervision::status::vms`, the list may be
/// at the top or under any key, and a VM's name `name` or `vm_name`.
/// Tags are `tags` (a list, or one string split on commas and spaces) or
/// `tag`; `tag:daffy-proc` reads as `daffy-proc`.
///
/// # Errors
///
/// Output that is not JSON or has no list of VMs.
pub fn listed(text: &str) -> Result<Vec<Listed>, String> {
    let v: Value =
        serde_json::from_str(text).map_err(|e| format!("exe.dev ls --json is not JSON: {e}"))?;
    let list = match &v {
        Value::Array(list) => Some(list),
        Value::Object(map) => map.values().find_map(Value::as_array),
        _ => None,
    };
    let list = list.ok_or("exe.dev ls --json has no list of VMs")?;
    Ok(list.iter().filter_map(one).collect())
}

fn one(vm: &Value) -> Option<Listed> {
    let name = ["name", "vm_name"].iter().find_map(|k| vm.get(*k).and_then(Value::as_str))?;
    let words = |v: &Value| -> Vec<String> {
        match v {
            Value::Array(items) => {
                items.iter().filter_map(Value::as_str).map(str::to_owned).collect()
            }
            Value::String(s) => s.split([',', ' ']).map(str::to_owned).collect(),
            _ => Vec::new(),
        }
    };
    let mut tags: Vec<String> =
        ["tags", "tag"].iter().filter_map(|k| vm.get(*k)).flat_map(words).collect();
    for t in &mut tags {
        *t = t.trim().trim_start_matches("tag:").to_owned();
    }
    tags.retain(|t| !t.is_empty());
    Some(Listed { name: name.to_owned(), tags })
}

/// A value `vm.size` may take (`daffy.fleet.proc.sizes`) and the flags of
/// `new` it stands for. exe.dev's `new` has no size flag; it has
/// `--cpu`, `--memory` and `--disk`, each defaulting to the plan's. A
/// size with none of them passes no flag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmSize {
    /// `[a-z0-9-]+`: what a meta's `vm.size` names.
    pub name: String,
    /// `--cpu`: CPUs, over 0.
    pub cpu: Option<u32>,
    /// `--memory`: `<n>` or `<n>GB` (`<n>G`), over 0.
    pub memory: Option<String>,
    /// `--disk`: as `memory`.
    pub disk: Option<String>,
}

impl VmSize {
    /// [`DEFAULT_SIZE`] with exe.dev's own defaults.
    #[must_use]
    pub fn default_size() -> Self {
        Self { name: DEFAULT_SIZE.into(), cpu: None, memory: None, disk: None }
    }

    /// One size of `--proc-sizes`: `<name>[:cpu=<n>][:memory=<n>GB][:disk=<n>GB]`,
    /// for example `large:cpu=4:memory=8GB:disk=40GB`.
    ///
    /// # Errors
    ///
    /// A bad name, an unknown or repeated key, or a value that is not a
    /// count over 0 (with `G`/`GB` for memory and disk).
    pub fn parse(s: &str) -> Result<Self, String> {
        let mut parts = s.trim().split(':');
        let name = parts.next().unwrap_or_default();
        let named = !name.is_empty()
            && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if !named {
            return Err(format!("{s}: a size's name is [a-z0-9-]+"));
        }
        let mut size = Self { name: name.into(), cpu: None, memory: None, disk: None };
        for part in parts {
            let (key, value) =
                part.split_once('=').ok_or_else(|| format!("{s}: {part} is not <key>=<value>"))?;
            let wrong = || bad(s, key, value);
            let twice = match key {
                "cpu" => size.cpu.replace(count(value).ok_or_else(wrong)?).is_some(),
                "memory" => size.memory.replace(gigabytes(value).ok_or_else(wrong)?).is_some(),
                "disk" => size.disk.replace(gigabytes(value).ok_or_else(wrong)?).is_some(),
                _ => return Err(format!("{s}: {key} is not cpu, memory or disk")),
            };
            if twice {
                return Err(format!("{s}: {key} is given twice"));
            }
        }
        Ok(size)
    }

    /// The flags of `new`, each with a leading space; empty for none.
    fn flags(&self) -> String {
        let cpu = self.cpu.map(|n| n.to_string());
        let flags = [("--cpu", &cpu), ("--memory", &self.memory), ("--disk", &self.disk)];
        flags.iter().filter_map(|(flag, v)| v.as_ref().map(|v| format!(" {flag} {v}"))).collect()
    }
}

fn bad(s: &str, key: &str, value: &str) -> String {
    let want = if key == "cpu" { "a count over 0" } else { "<n> or <n>GB, over 0" };
    format!("{s}: {key}={value} is not {want}")
}

/// A count over 0.
fn count(v: &str) -> Option<u32> {
    v.parse::<u32>().ok().filter(|n| *n > 0 && v.bytes().all(|b| b.is_ascii_digit()))
}

/// `<n>`, `<n>G` or `<n>GB` with `n` over 0, as exe.dev reads it.
fn gigabytes(v: &str) -> Option<String> {
    let n = v.strip_suffix("GB").or_else(|| v.strip_suffix('G')).unwrap_or(v);
    count(n).map(|_| v.to_owned())
}

/// What `new` makes: the pass's VM from fleetd's own build of the image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewVm<'a> {
    pub name: &'a str,
    /// `daffy.fleet.proc.image`, without a tag.
    pub image: &'a str,
    /// fleetd's build, the image's tag: a pass runs the build fleetd runs.
    pub build: &'a str,
    /// `<user>:<token>` for `--registry-auth`; `None`: a public image.
    pub registry_auth: Option<&'a str>,
    /// The procedure's `vm.size`, as its flags.
    pub size: &'a VmSize,
}

/// The `vm.size` of a meta that names none.
pub const DEFAULT_SIZE: &str = "default";

/// The `new` command line of `vm`. `/exec` has no stdin and no quoting,
/// so every value is one word.
///
/// # Errors
///
/// A value that is empty or holds white space or a quote; the text names
/// the field, never the credential.
pub fn new_command(vm: &NewVm<'_>) -> Result<String, String> {
    let word =
        |s: &str| !s.is_empty() && !s.chars().any(|c| c.is_whitespace() || "'\"\\".contains(c));
    let fields = [("name", vm.name), ("image", vm.image), ("build", vm.build)];
    for (field, value) in fields {
        if !word(value) {
            return Err(format!("the VM's {field} {value:?} is not one word"));
        }
    }
    let mut cmd = format!("new --name {} --image {}:{}", vm.name, vm.image, vm.build);
    cmd.push_str(&vm.size.flags());
    if let Some(auth) = vm.registry_auth {
        if !word(auth) {
            return Err("the registry credential is not one word <user>:<token>".into());
        }
        cmd.push_str(" --registry-auth ");
        cmd.push_str(auth);
    }
    cmd.push_str(" --tag ");
    cmd.push_str(TAG);
    Ok(cmd)
}

/// The `rm` command line of `vm`.
#[must_use]
pub fn rm_command(vm: &str) -> String {
    format!("rm {vm}")
}

/// A VM the sweep removes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Doomed {
    pub vm: String,
    pub run: RunId,
    pub pass: u32,
}

/// The VMs to remove: tag [`TAG`], a name of [`vm_name`]'s form for
/// `fleet_vm`, and a pass not in `live` (ended, or no such row).
#[must_use]
pub fn sweep(fleet_vm: &str, listed: &[Listed], live: &BTreeSet<(RunId, u32)>) -> Vec<Doomed> {
    listed
        .iter()
        .filter(|vm| vm.tagged())
        .filter_map(|vm| {
            let (run, pass) = parse_name(fleet_vm, &vm.name)?;
            (!live.contains(&(run, pass))).then(|| Doomed { vm: vm.name.clone(), run, pass })
        })
        .collect()
}

/// The live passes whose VM `ls` does not list: lost ("Lost passes").
#[must_use]
pub fn unlisted(
    fleet_vm: &str,
    listed: &[Listed],
    live: &BTreeSet<(RunId, u32)>,
) -> Vec<(RunId, u32)> {
    let names: BTreeSet<&str> = listed.iter().map(|vm| vm.name.as_str()).collect();
    live.iter()
        .filter(|(run, pass)| !names.contains(vm_name(fleet_vm, *run, *pass).as_str()))
        .copied()
        .collect()
}

#[cfg(test)]
#[path = "vms_tests.rs"]
mod tests;

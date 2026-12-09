//! The pinned environment of the gates: the CI runner's OS, the Rust
//! toolchain (`rust-toolchain.toml`), the cargo tools the gates call and Nix.
//! CI (`ci.yml`), the Linux image (`xtask/linux.Dockerfile`, built by
//! `check-all --linux`) and the gates themselves read them here, and
//! check:ci-parity holds the workflows to them. Bump a pin here only.

use std::path::Path;
use std::process::Command;

use crate::files;

/// `runs-on` of every CI job that runs the gates; the Linux image is
/// `FROM` the same release.
pub const RUNNER: &str = "ubuntu-24.04";

/// The cargo tools the gates run, at the version CI installs
/// (`taiki-e/install-action` `tool:`) and the Linux image builds.
pub const TOOLS: [(&str, &str); 4] = [
    ("cargo-machete", "0.9.2"),
    ("cargo-deny", "0.20.2"),
    ("cargo-llvm-cov", "0.9.1"),
    ("cargo-nextest", "0.9.102"),
];

/// The Nix that check:vm-script runs: CI installs it (`install_url:`), the
/// Linux image installs it, and a host must have it. The linters it runs
/// come from `flake.lock`, not from this pin.
pub const NIX: &str = "2.35.3";

/// The installer of [`NIX`], as CI's `install_url:` and the image fetch it.
pub fn nix_install_url() -> String {
    format!("https://releases.nixos.org/nix/nix-{NIX}/install")
}

/// Fails unless `nix --version` ends in [`NIX`]. Determinate Nix prints
/// `nix (Determinate Nix x.y.z) <nix version>`; the last word is the pin.
pub fn nix() -> Result<(), Vec<String>> {
    let hint = format!("hint: install Nix {NIX}: curl -L {} | sh", nix_install_url());
    let out = Command::new("nix")
        .arg("--version")
        .output()
        .map_err(|e| vec![format!("cannot run `nix`: {e}; {hint}")])?;
    let text = String::from_utf8_lossy(&out.stdout);
    let have = text.split_whitespace().last().unwrap_or_default();
    if have == NIX {
        Ok(())
    } else {
        Err(vec![format!("nix is {have:?}; the gates pin {NIX} (xtask/src/pins.rs); {hint}")])
    }
}

/// The Linux image's `FROM` for [`RUNNER`]: `ubuntu-24.04` is `ubuntu:24.04`.
pub fn runner_image() -> String {
    RUNNER.replacen('-', ":", 1)
}

/// [`TOOLS`] as `name@version`, joined by `sep`.
pub fn tools(sep: &str) -> String {
    TOOLS.iter().map(|(n, v)| format!("{n}@{v}")).collect::<Vec<_>>().join(sep)
}

/// `rust-toolchain.toml`: its channel and components.
pub struct Toolchain {
    pub channel: String,
    pub components: Vec<String>,
}

pub fn toolchain(root: &Path) -> Result<Toolchain, Vec<String>> {
    let text = files::read(root, "rust-toolchain.toml")?;
    let value = |key: &str| {
        text.lines()
            .find_map(|l| l.trim().strip_prefix(key)?.trim_start().strip_prefix('='))
            .map(str::trim)
    };
    let channel = value("channel").map(|c| c.trim_matches('"').to_owned());
    let components = value("components").map(|c| {
        c.trim_matches(['[', ']'])
            .split(',')
            .map(|s| s.trim().trim_matches('"').to_owned())
            .filter(|s| !s.is_empty())
            .collect()
    });
    match (channel, components) {
        (Some(channel), Some(components)) => Ok(Toolchain { channel, components }),
        _ => Err(vec!["rust-toolchain.toml: no `channel` or `components` line".into()]),
    }
}

/// Fails unless `cargo <tool> --version` is its pinned version.
pub fn tool(name: &str) -> Result<(), Vec<String>> {
    let Some((_, want)) = TOOLS.iter().find(|(n, _)| *n == name) else {
        return Err(vec![format!("{name} is not pinned in xtask/src/pins.rs")]);
    };
    let hint = format!("hint: cargo install --locked {name}@{want}");
    // `cargo-machete --version` works only direct (under `cargo run` the
    // `cargo machete` form misreads its argv); `cargo-llvm-cov` only as
    // `cargo llvm-cov`.
    let sub = name.strip_prefix("cargo-").unwrap_or(name);
    let direct = Command::new(name).arg("--version").output();
    let out = match direct {
        Ok(o) if o.status.success() => o,
        _ => Command::new("cargo")
            .args([sub, "--version"])
            .output()
            .map_err(|e| vec![format!("cannot run `{name}`: {e}; {hint}")])?,
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let have = version(name, &text);
    if have == *want {
        Ok(())
    } else {
        Err(vec![format!("{name} is {have:?}; the gates pin {want} (xtask/src/pins.rs); {hint}")])
    }
}

/// The version in `<tool> --version` output: the first word of its first
/// line that is not the tool's name. Tools print `[name ]version[ (build)]`.
fn version<'a>(name: &str, text: &'a str) -> &'a str {
    let sub = name.strip_prefix("cargo-").unwrap_or(name);
    let words = text.lines().next().unwrap_or_default().split_whitespace();
    words.into_iter().find(|w| *w != name && *w != sub).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_runner_names_its_image() {
        assert_eq!(runner_image(), "ubuntu:24.04");
        assert!(tools(",").starts_with("cargo-machete@"));
        assert!(nix_install_url().ends_with(&format!("/nix-{NIX}/install")));
    }

    #[test]
    fn reads_the_version_each_tool_prints() {
        assert_eq!(version("cargo-machete", "0.9.2\n"), "0.9.2");
        assert_eq!(version("cargo-deny", "cargo-deny 0.20.2\n"), "0.20.2");
        assert_eq!(version("cargo-llvm-cov", "cargo-llvm-cov 0.9.1\n"), "0.9.1");
        let nextest = "cargo-nextest 0.9.102 (c0f0b7051 2025-08-03)\nrelease: 0.9.102\n";
        assert_eq!(version("cargo-nextest", nextest), "0.9.102");
        assert_eq!(version("cargo-deny", ""), "");
    }

    #[test]
    fn the_repo_toolchain_parses() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let t = toolchain(root).unwrap();
        assert!(t.channel.starts_with("1."), "{}", t.channel);
        assert!(t.components.iter().any(|c| c == "clippy"));
    }
}

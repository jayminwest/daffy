//! check:vm-script: what fails a NixOS VM test before any VM boots, on the
//! host of the gates. Two steps:
//!
//! - `nix flake check --no-build --all-systems`: every flake output
//!   evaluates, the drivers and VMs of the tests in `ci.yml` included.
//! - `nix build .#checks.<host>.vm-script` (`nix/tests/lint.nix`): the test
//!   driver's own checks on each testScript (`ty check`, then
//!   `ruff check --select F`, at the versions of `flake.lock`), plus ruff on
//!   the Python helpers the VMs run. A failure here is the failure the
//!   driver build in `ci.yml` would give.
//!
//! Building the VMs and running the tests stays in `ci.yml` (job `vm-tests`): it needs an
//! x86_64-linux builder with KVM.

use std::path::Path;
use std::process::Command;

use crate::pins;

pub fn check(root: &Path) -> Result<String, Vec<String>> {
    pins::nix()?;
    let host = host()?;
    nix(root, &["flake", "check", "--no-build", "--all-systems"])?;
    nix(root, &["build", "--no-link", &format!(".#checks.{host}.vm-script")])?;
    Ok(format!(
        "check:vm-script: the flake evaluates; the VM test scripts pass the test driver's ty and ruff ({host})"
    ))
}

/// The Nix system of this host, as `flake.nix` names it.
fn host() -> Result<String, Vec<String>> {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        "linux" => "linux",
        other => return Err(vec![format!("check:vm-script: no Nix system for OS {other:?}")]),
    };
    Ok(format!("{}-{os}", std::env::consts::ARCH))
}

/// Runs `nix <args>` in `root`, quiet on success. On failure each line of its
/// stderr is an error line, so check-all shows the linter's findings.
fn nix(root: &Path, args: &[&str]) -> Result<(), Vec<String>> {
    let out = Command::new("nix")
        .args(["--extra-experimental-features", "nix-command flakes"])
        .args(["--option", "warn-dirty", "false", "--option", "log-lines", "200"])
        .args(args)
        .current_dir(root)
        .output()
        .map_err(|e| vec![format!("cannot run `nix`: {e}")])?;
    if out.status.success() {
        return Ok(());
    }
    let mut errors = vec![format!("`nix {}` exited with {}", args.join(" "), out.status)];
    errors.extend(
        String::from_utf8_lossy(&out.stderr)
            .lines()
            .map(str::trim_end)
            .filter(|l| !l.trim().is_empty())
            .filter(|l| {
                !["warning:", "these ", "building '", "  /nix/store/"]
                    .iter()
                    .any(|p| l.starts_with(p))
            })
            .map(str::to_owned),
    );
    Err(errors)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_host_is_a_nix_system() {
        let host = host().unwrap();
        assert!(host.ends_with("-darwin") || host.ends_with("-linux"), "{host}");
    }
}

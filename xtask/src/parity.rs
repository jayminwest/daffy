//! check:ci-parity: CI runs exactly `cargo xtask check-all` and the pre-push
//! hook runs it on Linux (`--linux`), so local and CI gates match by construction. Every `run:` step in
//! the `check-all` job of each workflow in [`GATED`] (`ci.yml`, and `release.yml`
//! before it tags) must be that one line; setup belongs in `uses:` steps. The
//! workflows' other jobs (vm-tests, the release builds) are not held.
//!
//! The environment matches too (`pins.rs`): each `check-all` job `runs-on` the
//! pinned runner, installs the toolchain of `rust-toolchain.toml`, the
//! pinned tool versions and the pinned Nix (`install_url:`); the Linux image is `FROM` the runner's release,
//! pinned by digest; and the pre-push hook runs `check-all --linux`, so a
//! Linux-only failure stops a push, not CI.
//!
//! Every `uses:` in every `.github/workflows/*.yml` names a full 40-hex commit
//! SHA with a `# <version>` comment, so a moved tag cannot change what CI runs
//! (local `./` actions and `docker://` images excepted).
//!
//! `ci.yml`'s publish steps never run part-way ([`publish`]).

use std::path::Path;

use crate::files;
use crate::pins::{self, Toolchain};

mod publish;

const COMMAND: &str = "cargo xtask check-all";
const JOB: &str = "check-all";
/// The workflows whose `check-all` job runs the gates: each must have one.
const GATED: [&str; 2] = ["ci.yml", "release.yml"];
const HOOK: &str = "scripts/hooks/pre-push";
const LINUX: &str = "cargo xtask check-all --linux";
const DOCKERFILE: &str = "xtask/linux.Dockerfile";

pub fn check(root: &Path) -> Result<String, Vec<String>> {
    let mut errors = Vec::new();
    let mut runs = 0;
    let toolchain = pins::toolchain(root)?;
    let dir = root.join(".github/workflows");
    let mut workflows: Vec<String> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| is_yaml(n))
        .collect();
    workflows.sort();
    for name in &workflows {
        let rel = format!(".github/workflows/{name}");
        let text = files::read(root, &rel)?;
        errors.extend(unpinned_uses(&text).into_iter().map(|(line, uses)| {
            format!(
                "{rel}:{line}: `uses: {uses}` is not pinned by commit; write `owner/repo@<40-hex sha> # vX.Y.Z`"
            )
        }));
        if name == "ci.yml" {
            errors.extend(publish::check(&rel, &text));
        }
        if !GATED.contains(&name.as_str()) {
            continue;
        }
        let Some(text) = job(&text, JOB) else {
            errors.push(format!("{rel}: no `{JOB}` job; it must run `{COMMAND}`"));
            continue;
        };
        let (n, bad) = run_steps(&text);
        if n == 0 {
            errors.push(format!("{rel}: the `{JOB}` job does not run `{COMMAND}`"));
        }
        runs += n;
        errors.extend(environment(&text, &toolchain).into_iter().map(|e| format!("{rel}: {e}")));
        errors.extend(bad.into_iter().map(|(line, cmd)| {
            format!("{rel}:{line}: CI runs `{cmd}`; CI may only run `{COMMAND}` (put the check in a gate)")
        }));
    }
    for name in GATED.iter().filter(|n| !workflows.iter().any(|w| w == *n)) {
        errors
            .push(format!(".github/workflows/{name} is missing; its `{JOB}` job runs `{COMMAND}`"));
    }
    if !files::read(root, HOOK)?.contains(LINUX) {
        errors.push(format!("{HOOK} does not run `{LINUX}`"));
    }
    let from = format!("FROM {}@sha256:", pins::runner_image());
    if !files::read(root, DOCKERFILE)?.lines().any(|l| l.starts_with(&from)) {
        errors.push(format!(
            "{DOCKERFILE} is not `{from}<digest>`; it must be the release of the CI runner ({})",
            pins::RUNNER
        ));
    }
    if errors.is_empty() {
        Ok(format!(
            "check:ci-parity: {runs} CI step(s) run `{COMMAND}` on {} with Rust {}",
            pins::RUNNER,
            toolchain.channel
        ))
    } else {
        Err(errors)
    }
}

/// The workflow with every line outside job `name` blanked, so line numbers
/// still match the file; `None` without that job. The job runs from its
/// `<name>:` line under `jobs:` to the next line indented no deeper.
pub fn job(workflow: &str, name: &str) -> Option<String> {
    let indent = |l: &str| l.len() - l.trim_start().len();
    let lines: Vec<&str> = workflow.lines().collect();
    let jobs = lines.iter().position(|l| l.trim_end() == "jobs:")?;
    let body: Vec<(usize, &str)> = lines
        .iter()
        .copied()
        .enumerate()
        .skip(jobs + 1)
        .filter(|(_, l)| !l.trim().is_empty())
        .collect();
    let depth = indent(body.first()?.1);
    let key = format!("{name}:");
    let mut at = body.iter().skip_while(|(_, l)| indent(l) != depth || l.trim() != key);
    let start = at.next()?.0;
    let end = at.find(|(_, l)| indent(l) <= depth).map_or(lines.len(), |(i, _)| *i);
    let kept =
        lines.iter().enumerate().map(|(i, l)| if (start..end).contains(&i) { *l } else { "" });
    Some(kept.collect::<Vec<_>>().join("\n"))
}

/// Counts the `run:` steps that are exactly the gate command, and returns the
/// others as `(line number, command)`.
pub fn run_steps(workflow: &str) -> (usize, Vec<(usize, String)>) {
    let mut ok = 0;
    let mut bad = Vec::new();
    for (i, line) in workflow.lines().enumerate() {
        let t = line.trim_start().trim_start_matches("- ").trim_start();
        let Some(cmd) = t.strip_prefix("run:") else { continue };
        let cmd = cmd.split(" #").next().unwrap_or_default().trim();
        if cmd == COMMAND || cmd == format!("{COMMAND} --bail") {
            ok += 1;
        } else {
            bad.push((i + 1, cmd.to_string()));
        }
    }
    (ok, bad)
}

/// The `uses:` steps that do not name a full 40-hex commit SHA with a
/// trailing `# <version>` comment, as `(line number, uses value)`. A local
/// action (`./`) and a `docker://` image need no SHA.
pub fn unpinned_uses(workflow: &str) -> Vec<(usize, String)> {
    let mut bad = Vec::new();
    for (i, line) in workflow.lines().enumerate() {
        let t = line.trim_start().trim_start_matches("- ").trim_start();
        let Some(v) = t.strip_prefix("uses:") else { continue };
        let (value, comment) = match v.split_once(" #") {
            Some((value, comment)) => (value, comment.trim()),
            None => (v, ""),
        };
        let value = value.trim().trim_matches(|c| c == '"' || c == '\'');
        if value.starts_with("./") || value.starts_with("docker://") {
            continue;
        }
        let sha = value.rsplit_once('@').map_or("", |(_, r)| r);
        let full = sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit());
        if !full || comment.is_empty() {
            bad.push((i + 1, value.to_string()));
        }
    }
    bad
}

/// The pins that a workflow breaks: `runs-on`, the `dtolnay/rust-toolchain`
/// version (the `# <version>` comment after its SHA) and its `components:`, the `tool:` list of `taiki-e/install-action`
/// and the `install_url:` of `cachix/install-nix-action`.
pub fn environment(workflow: &str, toolchain: &Toolchain) -> Vec<String> {
    let mut errors = Vec::new();
    let mut seen = (false, false, false, false);
    let tools = pins::tools(",");
    let nix = pins::nix_install_url();
    for (i, line) in workflow.lines().enumerate() {
        let full = line.trim_start().trim_start_matches("- ").trim_start();
        let t = full.split(" #").next().unwrap_or_default().trim_end();
        let mut want = |what: &str, have: &str, want: &str| {
            if have != want {
                errors.push(format!("{}: {what} is `{have}`; the pin is `{want}`", i + 1));
            }
        };
        if let Some(v) = t.strip_prefix("runs-on:") {
            seen.0 = true;
            want("runs-on", v.trim(), pins::RUNNER);
        } else if let Some(v) = full.strip_prefix("uses: dtolnay/rust-toolchain@") {
            seen.1 = true;
            let version = v.split_once(" #").map_or(v, |(_, c)| c);
            want("the toolchain", version.trim(), &toolchain.channel);
        } else if let Some(v) = t.strip_prefix("components:") {
            let have: Vec<&str> = v.split(',').map(str::trim).collect();
            want("components", &have.join(","), &toolchain.components.join(","));
        } else if let Some(v) = t.strip_prefix("tool:") {
            seen.2 = true;
            want("tool", v.trim(), &tools);
        } else if let Some(v) = t.strip_prefix("install_url:") {
            seen.3 = true;
            want("install_url", v.trim(), &nix);
        }
    }
    for (ok, what) in [
        (seen.0, "runs-on"),
        (seen.1, "dtolnay/rust-toolchain"),
        (seen.2, "tool:"),
        (seen.3, "install_url:"),
    ] {
        if !ok {
            errors.push(format!("no `{what}` line: CI must pin it (xtask/src/pins.rs)"));
        }
    }
    errors
}

fn is_yaml(name: &str) -> bool {
    Path::new(name)
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("yml") || e.eq_ignore_ascii_case("yaml"))
}

#[cfg(test)]
mod hook_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_the_gate_command() {
        let wf = "steps:\n  - uses: actions/checkout@v6\n  - run: cargo xtask check-all\n";
        assert_eq!(run_steps(wf), (1, vec![]));
    }

    fn toolchain() -> Toolchain {
        Toolchain { channel: "1.99.0".into(), components: vec!["clippy".into(), "rustfmt".into()] }
    }

    #[test]
    fn a_workflow_on_the_pins_passes() {
        let wf = format!(
            "    runs-on: {}\n      - uses: dtolnay/rust-toolchain@{SHA} # 1.99.0\n          components: clippy, rustfmt\n          tool: {}\n          install_url: {}\n",
            pins::RUNNER,
            pins::tools(","),
            pins::nix_install_url()
        );
        assert_eq!(environment(&wf, &toolchain()), Vec::<String>::new());
    }

    #[test]
    fn a_drifted_or_missing_pin_fails() {
        let wf = "    runs-on: ubuntu-latest\n      - uses: dtolnay/rust-toolchain@ff7f6a3374ce205788da40198ec918bd5d67aea7 # 1.98.0\n          components: clippy\n          install_url: https://releases.nixos.org/nix/nix-2.0/install\n";
        let errors = environment(wf, &toolchain());
        assert_eq!(errors.len(), 5, "{errors:?}");
        assert!(errors[0].starts_with("1: runs-on is `ubuntu-latest`"), "{errors:?}");
        assert!(
            errors[3]
                .starts_with("4: install_url is `https://releases.nixos.org/nix/nix-2.0/install`"),
            "{errors:?}"
        );
        assert!(errors[4].contains("no `tool:` line"), "{errors:?}");
    }

    const SHA: &str = "ff7f6a3374ce205788da40198ec918bd5d67aea7";

    #[test]
    fn uses_pinned_by_full_sha_with_a_version_pass() {
        let wf = format!(
            "steps:\n  - uses: actions/checkout@{SHA} # v6.1.0\n  - uses: \"o/r/.github/workflows/x.yml@{SHA}\" # v1\n  - uses: ./.github/actions/setup\n  - uses: docker://alpine:3.20\n  - name: no step\n"
        );
        assert_eq!(unpinned_uses(&wf), Vec::<(usize, String)>::new());
    }

    #[test]
    fn the_release_workflow_is_held_as_ci_is() {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let root = std::env::temp_dir().join(format!("daffy-parity-{}", std::process::id()));
        let wf = ".github/workflows";
        for f in ["rust-toolchain.toml", HOOK, DOCKERFILE, &format!("{wf}/ci.yml")] {
            std::fs::create_dir_all(root.join(f).parent().unwrap()).unwrap();
            std::fs::copy(repo.join(f), root.join(f)).unwrap();
        }
        let release = files::read(repo, &format!("{wf}/release.yml")).unwrap();
        let missing = check(&root).unwrap_err();
        assert_eq!(
            missing,
            [format!("{wf}/release.yml is missing; its `{JOB}` job runs `{COMMAND}`")]
        );
        let drifted = release.replacen("runs-on: ubuntu-24.04", "runs-on: ubuntu-latest", 1);
        std::fs::write(root.join(wf).join("release.yml"), drifted).unwrap();
        let errors = check(&root).unwrap_err();
        assert!(
            errors.len() == 1 && errors[0].contains("runs-on is `ubuntu-latest`"),
            "{errors:?}"
        );
        std::fs::write(root.join(wf).join("release.yml"), release).unwrap();
        assert!(check(&root).is_ok(), "{:?}", check(&root));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_tag_a_short_sha_or_a_missing_version_fails() {
        let wf = format!(
            "  - uses: actions/checkout@v6\n  - uses: actions/checkout@{}\n  - uses: actions/checkout@{SHA}\n  - uses: actions/checkout # v6\n  - uses: actions/checkout@{SHA}0 # v6\n",
            &SHA[..12]
        );
        let lines: Vec<usize> = unpinned_uses(&wf).into_iter().map(|(l, _)| l).collect();
        assert_eq!(lines, vec![1, 2, 3, 4, 5]);
        assert_eq!(unpinned_uses(&wf)[0].1, "actions/checkout@v6");
    }

    const WORKFLOW: &str = "\
name: CI
jobs:
  check-all:
    runs-on: ubuntu-24.04
    steps:
      - run: cargo xtask check-all
  # The VM tests.
  vm-tests:
    steps:
      - run: nix flake check
  check-all-extra:
    steps:
      - run: cargo test
";

    #[test]
    fn only_the_check_all_job_is_held() {
        let held = job(WORKFLOW, "check-all").unwrap();
        assert_eq!(held.lines().filter(|l| !l.is_empty()).count(), 4, "{held:?}");
        assert_eq!(run_steps(&held), (1, vec![]));
        assert_eq!(held.lines().nth(3), Some("    runs-on: ubuntu-24.04"));
        assert!(job(WORKFLOW, "release").is_none());
        assert!(job("name: CI\n", "check-all").is_none());
    }

    #[test]
    fn an_extra_step_in_the_check_all_job_fails_on_its_line() {
        let wf = WORKFLOW.replace(
            "      - run: cargo xtask check-all\n",
            "      - run: cargo xtask check-all\n      - run: cargo test\n",
        );
        let (ok, bad) = run_steps(&job(&wf, "check-all").unwrap());
        assert_eq!(ok, 1);
        assert_eq!(bad, vec![(7, "cargo test".to_string())]);
    }

    #[test]
    fn rejects_other_and_multiline_steps() {
        let wf = "  - run: cargo test\n  - run: |\n      cargo xtask check-all\n";
        let (ok, bad) = run_steps(wf);
        assert_eq!(ok, 0);
        assert_eq!(bad, vec![(1, "cargo test".to_string()), (2, "|".to_string())]);
    }
}

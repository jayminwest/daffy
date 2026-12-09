//! check:kill: the kill harness (`crates/kill-harness`) runs 50 kills in at
//! most 5 min on every commit (O25). `cargo xtask kill [--kills N] [--seed S]`
//! runs it with other arguments; the nightly workflow runs 1000 kills.
//!
//! It builds the test binaries (agentd with the `failpoints` feature) in a
//! target directory of their own, so no failpoint reaches `target/debug`.

use std::path::Path;
use std::process::{Command, ExitCode, Stdio};

/// The test build's target directory, under the workspace root.
const TARGET: &str = "target/failpoints";
/// 50 kills in at most 5 min (`spec/milestones.md`, "Test setup").
const GATE: &[&str] = &["--kills", "50", "--budget", "300"];

pub fn check(root: &Path) -> Result<String, Vec<String>> {
    run(root, GATE)
}

/// `cargo xtask kill <args>`: the harness with `args`, output streamed.
pub fn cli(root: &Path, args: &[String]) -> ExitCode {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match run(root, &args) {
        Ok(summary) => {
            println!("{summary}");
            ExitCode::SUCCESS
        }
        Err(errors) => {
            for e in errors {
                eprintln!("{e}");
            }
            ExitCode::FAILURE
        }
    }
}

fn run(root: &Path, args: &[&str]) -> Result<String, Vec<String>> {
    let target = root.join(TARGET);
    let build = Command::new("cargo")
        .args(["build", "--locked", "-p", "agentd", "-p", "daffy", "-p", "kill-harness"])
        .args(["--features", "agentd/failpoints"])
        .env("CARGO_TARGET_DIR", &target)
        .current_dir(root)
        .status();
    match build {
        Ok(s) if s.success() => {}
        Ok(s) => return Err(vec![format!("building the kill harness exited with {s}")]),
        Err(e) => return Err(vec![format!("cannot run cargo: {e}")]),
    }
    let harness = target.join("debug").join("kill-harness");
    let out = Command::new(&harness)
        .args(args)
        .current_dir(root)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| vec![format!("cannot run {}: {e}", harness.display())])?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).lines().map(str::to_owned).collect())
    }
}

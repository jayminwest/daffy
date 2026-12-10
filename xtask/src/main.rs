//! Quality gates. `cargo xtask check-all` runs every gate. It is the verify
//! command, and CI runs exactly it. `check-all --linux` runs it on Linux as
//! CI does (in a container on other hosts); the pre-push hook runs that. `cargo xtask <gate>`
//! runs one gate with its full output; `cargo xtask --list` lists them.
//!
//! check-all output contract: one aligned `✓|✗ gate (N.Ns)` line per gate, a
//! one-line tally on success, and on failure only each failing gate's error
//! lines plus a re-run hint. `CHECK_ALL_VERBOSE=1` streams everything; `--bail`
//! stops at the first failure. The gates in `CONCURRENT` start first and run
//! alongside the others; their lines still print in `GATES` order.
#![expect(clippy::print_stdout, clippy::print_stderr, reason = "xtask is a terminal tool")]

mod agents;
mod ahead;
mod audit;
mod conflicts;
mod coverage;
mod dashui;
mod debt;
mod files;
mod kill;
mod linux;
mod live;
mod parity;
mod pins;
mod shots;
mod size;
mod vm;

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::Instant;

use ahead::Ahead;

/// A gate passes with a one-line summary or fails with error lines.
type Gate = fn(&Path) -> Result<String, Vec<String>>;

/// Ordered: cheap static gates first, then tests + coverage, the kill
/// harness and the VM test scripts, the parity meta-gate last.
const GATES: &[(&str, Gate)] = &[
    ("lint", lint),
    ("check:agents", agents::check),
    ("check:deps", deps),
    ("check:size", size::check),
    ("check:debt", debt::check),
    ("check:dash-ui", dashui::check),
    ("check:coverage", coverage::check),
    ("check:kill", kill::check),
    ("check:vm-script", vm::check),
    ("check:ci-parity", parity::check),
];

/// Gates check-all starts before the first gate, to run alongside the cargo
/// gates: they never touch `target/`, so they neither wait on cargo's build
/// lock nor change what it builds. `CHECK_ALL_VERBOSE=1` runs them in turn,
/// so streamed output does not interleave.
const CONCURRENT: &[&str] = &["check:vm-script"];

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let root = repo_root();
    match args.first().map(String::as_str) {
        Some("check-all") => {
            let bail = args.iter().any(|a| a == "--bail");
            if args.iter().any(|a| a == "--linux") {
                linux::check_all(&root, bail, || check_all(&root, bail))
            } else {
                check_all(&root, bail)
            }
        }
        Some("kill") => kill::cli(&root, &args[1..]),
        Some("dash-ui") => dashui::cli(&root, &args[1..]),
        // Not a gate: it needs a local Chrome (spec/fleetd/dashboard.md, "Look").
        Some("dash-shots") => shots::cli(&root, &args[1..]),
        // Not a gate (spec/decisions.md L5): it needs a local Chrome.
        Some("dash-audit") => audit::cli(&root, &args[1..]),
        // Not a gate: it needs live exe.dev VMs (spec/decisions.md P8).
        Some("vm-live") => live::cli(&root, &args[1..]),
        Some("--list") => {
            for (name, _) in GATES {
                println!("{name}");
            }
            ExitCode::SUCCESS
        }
        Some(name) => {
            if let Some((_, gate)) = GATES.iter().find(|(n, _)| *n == name) {
                ahead::watch();
                run_one(&root, *gate)
            } else {
                eprintln!("✗ unknown gate '{name}'; run `cargo xtask --list`");
                ExitCode::from(2)
            }
        }
        None => {
            eprintln!(
                "usage: cargo xtask check-all [--bail] [--linux] | cargo xtask <gate> | cargo xtask --list \
                 | cargo xtask kill [--kills N] [--seed S] | cargo xtask vm-live --help \
                 | cargo xtask dash-ui --tighten | cargo xtask dash-shots | cargo xtask dash-audit [--url <base>] [--pages <file>] [--open] [--json]"
            );
            ExitCode::from(2)
        }
    }
}

fn repo_root() -> PathBuf {
    // A prebuilt xtask (flake `packages.xtask`, daffy-db597a) was compiled in
    // a build sandbox that is gone: DAFFY_REPO names the clone, else the
    // working directory if the compiled path is missing.
    if let Some(repo) = std::env::var_os("DAFFY_REPO") {
        return PathBuf::from(repo);
    }
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let root = manifest.parent().map_or(manifest.clone(), Path::to_path_buf);
    if root.join("Cargo.toml").is_file() {
        return root;
    }
    std::env::current_dir().unwrap_or(root)
}

fn run_one(root: &Path, gate: Gate) -> ExitCode {
    match gate(root) {
        Ok(summary) => {
            println!("{summary}");
            ExitCode::SUCCESS
        }
        Err(errors) => {
            for e in errors {
                eprintln!("error: {e}");
            }
            ExitCode::FAILURE
        }
    }
}

struct Outcome {
    gate: &'static str,
    ok: bool,
    output: String,
}

fn check_all(root: &Path, bail: bool) -> ExitCode {
    let verbose = std::env::var("CHECK_ALL_VERBOSE").is_ok_and(|v| v == "1");
    let width = GATES.iter().map(|(n, _)| n.len()).max().unwrap_or(0);
    let Ok(exe) = std::env::current_exe() else {
        eprintln!("✗ cannot locate the xtask binary");
        return ExitCode::FAILURE;
    };
    let start = Instant::now();
    // A gate that cannot start early runs in turn, and fails there if it must.
    let mut ahead: Vec<Ahead> = if verbose {
        Vec::new()
    } else {
        CONCURRENT
            .iter()
            .filter_map(|g| Ahead::start(g, gate_command(&exe, root, g)).ok())
            .collect()
    };
    let mut outcomes = Vec::new();
    for (gate, _) in GATES {
        if verbose {
            println!("\n── {gate} ──");
        }
        let (outcome, took) = if let Some(i) = ahead.iter().position(|a| a.gate == *gate) {
            ahead.swap_remove(i).finish()
        } else {
            let t = Instant::now();
            (spawn_gate(&exe, root, gate, verbose), t.elapsed())
        };
        let mark = if outcome.ok { "✓" } else { "✗" };
        println!("{mark} {gate:width$} ({:.1}s)", took.as_secs_f64());
        let failed = !outcome.ok;
        outcomes.push(outcome);
        if failed && bail {
            break;
        }
    }
    for a in ahead {
        a.stop();
    }
    let failures: Vec<&Outcome> = outcomes.iter().filter(|o| !o.ok).collect();
    if failures.is_empty() {
        println!(
            "\n{}/{} gates passed ({:.1}s)",
            outcomes.len(),
            GATES.len(),
            start.elapsed().as_secs_f64()
        );
        return ExitCode::SUCCESS;
    }
    let names: Vec<&str> = failures.iter().map(|f| f.gate).collect();
    eprintln!("\n{} gate(s) failed: {}\n", failures.len(), names.join(", "));
    for f in failures {
        eprintln!("── {} ──", f.gate);
        for line in signatures(&f.output) {
            eprintln!("  {}", clip(&line, 200));
        }
        eprintln!(
            "  ↳ re-run: cargo xtask {}  (or CHECK_ALL_VERBOSE=1 cargo xtask check-all)",
            f.gate
        );
    }
    ExitCode::FAILURE
}

fn gate_command(exe: &Path, root: &Path, gate: &str) -> Command {
    let mut cmd = Command::new(exe);
    cmd.arg(gate).current_dir(root);
    cmd
}

fn spawn_gate(exe: &Path, root: &Path, gate: &'static str, verbose: bool) -> Outcome {
    let mut cmd = gate_command(exe, root, gate);
    if verbose {
        let ok = cmd.status().is_ok_and(|s| s.success());
        return Outcome { gate, ok, output: String::new() };
    }
    match cmd.stdin(Stdio::null()).output() {
        Ok(out) => Outcome {
            gate,
            ok: out.status.success(),
            output: format!(
                "{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ),
        },
        Err(e) => Outcome { gate, ok: false, output: format!("error: cannot run gate: {e}") },
    }
}

/// The failure-relevant lines of a gate's output, without colour codes:
/// compiler, test and gate errors when there are any, else the last 25
/// non-empty lines.
fn signatures(output: &str) -> Vec<String> {
    const MARKERS: &[&str] =
        &["error", "✗", "---- ", "test result: FAILED", "Diff in ", "assertion", "left:", "right:"];
    let lines: Vec<String> = output
        .lines()
        .map(|l| plain(l).trim_end().to_string())
        .filter(|l| !l.trim().is_empty())
        .collect();
    let hits: Vec<String> = lines
        .iter()
        .filter(|l| {
            let t = l.trim_start();
            MARKERS.iter().any(|m| t.starts_with(m)) || t.contains("panicked at")
        })
        .take(50)
        .cloned()
        .collect();
    if hits.is_empty() { lines[lines.len().saturating_sub(25)..].to_vec() } else { hits }
}

/// `line` without ANSI escapes (`ESC [ ... m`). CI runs cargo with
/// `CARGO_TERM_COLOR=always`, so a clippy `error` line starts with a colour
/// code and would not match a marker.
fn plain(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            for e in chars.by_ref() {
                if e.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// `line` cut to `max` chars; rustc and cargo echo whole command lines on failure.
fn clip(line: &str, max: usize) -> String {
    match line.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", &line[..at]),
        None => line.to_string(),
    }
}

/// Runs a command in `root` with inherited output; a non-zero exit is one error line.
fn run(root: &Path, program: &str, args: &[&str]) -> Result<(), Vec<String>> {
    let status = Command::new(program).args(args).current_dir(root).status();
    match status {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(vec![format!("`{program} {}` exited with {s}", args.join(" "))]),
        Err(e) => Err(vec![format!("cannot run `{program}`: {e}")]),
    }
}

fn lint(root: &Path) -> Result<String, Vec<String>> {
    run(root, "cargo", &["fmt", "--all", "--check"])?;
    run(
        root,
        "cargo",
        &["clippy", "--workspace", "--all-targets", "--locked", "--", "-D", "warnings"],
    )?;
    // The failpoints of the kill harness build exist only with the feature.
    run(
        root,
        "cargo",
        &[
            "clippy",
            "--workspace",
            "--all-targets",
            "--all-features",
            "--locked",
            "--",
            "-D",
            "warnings",
        ],
    )?;
    Ok("lint: fmt and clippy clean, with and without features".into())
}

fn deps(root: &Path) -> Result<String, Vec<String>> {
    pins::tool("cargo-machete")?;
    pins::tool("cargo-deny")?;
    // Direct, not `cargo machete`: under `cargo run` it misreads its own argv.
    run(root, "cargo-machete", &[])?;
    run(root, "cargo", &["deny", "--locked", "check"])?;
    Ok("check:deps: no unused, vulnerable or disallowed dependencies".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signatures_prefer_error_lines() {
        let out =
            "Compiling x\nerror[E0425]: cannot find value\n  --> src/lib.rs:1:1\nwarning: y\n";
        assert_eq!(signatures(out), vec!["error[E0425]: cannot find value"]);
    }

    #[test]
    fn signatures_see_coloured_error_lines() {
        let out = concat!(
            "\u{1b}[0m\u{1b}[1m\u{1b}[91merror\u{1b}[0m\u{1b}[1m: this function has too many lines",
            "\u{1b}[0m\n  --> a.rs:1:1\n",
        );
        assert_eq!(signatures(out), vec!["error: this function has too many lines"]);
    }

    #[test]
    fn signatures_keep_the_values_of_a_failed_assertion() {
        let out = "thread 't' panicked at a.rs:1:5:\nassertion `left == right` failed\n  left: 277\n right: 300\nnote: x\n";
        assert_eq!(signatures(out).len(), 4, "{:?}", signatures(out));
    }

    #[test]
    fn clip_cuts_long_lines_on_a_char_boundary() {
        assert_eq!(clip("ab✓d", 3), "ab✓…");
        assert_eq!(clip("abc", 3), "abc");
    }

    #[test]
    fn signatures_fall_back_to_the_tail() {
        let out = (0..40).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n");
        let sig = signatures(&out);
        assert_eq!(sig.len(), 25);
        assert_eq!(sig.last().map(String::as_str), Some("line 39"));
    }

    #[test]
    fn gate_names_are_unique_and_parity_is_last() {
        let names: Vec<&str> = GATES.iter().map(|(n, _)| *n).collect();
        let mut sorted = names.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), names.len());
        assert_eq!(names.last(), Some(&"check:ci-parity"));
    }

    #[test]
    fn concurrent_gates_are_gates_and_not_parity() {
        for c in CONCURRENT {
            assert!(GATES.iter().any(|(n, _)| n == c), "{c}");
            assert_ne!(*c, "check:ci-parity");
        }
    }

    #[test]
    fn vm_live_and_dash_shots_are_not_gates() {
        assert!(
            GATES.iter().all(|(n, _)| {
                !n.contains("live") && !n.contains("shots") && !n.contains("audit")
            })
        );
    }
}

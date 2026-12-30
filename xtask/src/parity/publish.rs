//! The publish steps of `ci.yml` (job `vm-tests`, on `workflow_dispatch`):
//! what keeps them from running early or part-way.
//!
//! - A step publishes when its text names a release (`gh release`), the
//!   registry (`ghcr.io`) or the signing key (`NIX_SIGNING_KEY`). Only
//!   `vm-tests` has such steps, each after its [`WAIT`] step (which polls
//!   until check-all has passed), with no `if:` that runs it after a failed
//!   step (`always()`, `cancelled()`, `failure()`); [`WAIT`] has no
//!   `continue-on-error`.
//! - Every `cancel-in-progress:` is `false` or [`CANCEL`], so a newer push
//!   cancels a pull request or main CI run but never a started
//!   `workflow_dispatch` publish run, whose publish steps cannot be undone.

use super::job;

/// The only `cancel-in-progress:` value but `false`: cancel non-publish runs.
pub const CANCEL: &str = "${{ github.event_name != 'workflow_dispatch' }}";
/// The step of `vm-tests` that every publish step follows.
pub const WAIT: &str = "Wait for check-all";
const JOB: &str = "vm-tests";
const PUBLISHES: [&str; 3] = ["gh release", "ghcr.io", "NIX_SIGNING_KEY"];
/// `if:` functions that run a step after an earlier one failed.
const OVERRIDES: [&str; 3] = ["always()", "cancelled()", "failure()"];

/// The errors of `ci.yml` (at `rel`).
pub fn check(rel: &str, workflow: &str) -> Vec<String> {
    let mut errors = order(rel, workflow);
    for (i, line) in workflow.lines().enumerate() {
        let Some(v) = code(line).trim().strip_prefix("cancel-in-progress:") else { continue };
        let v = v.trim();
        if v != "false" && v != CANCEL {
            errors.push(format!(
                "{rel}:{}: cancel-in-progress is `{v}`; write `{CANCEL}` (a newer push must never cancel a started publish run)",
                i + 1
            ));
        }
    }
    errors
}

/// A step of a job: its first line (1-based), its `name:` and `if:`, and
/// its lines without comments.
struct Step {
    line: usize,
    name: String,
    cond: String,
    text: Vec<String>,
}

impl Step {
    fn has(&self, key: &str) -> bool {
        self.text.iter().any(|l| l.trim_start().trim_start_matches("- ").starts_with(key))
    }

    fn publishes(&self) -> bool {
        self.text.iter().any(|l| publishes(l))
    }
}

fn publishes(line: &str) -> bool {
    PUBLISHES.iter().any(|p| line.contains(p))
}

/// `line` without its comment; empty for a comment line.
fn code(line: &str) -> &str {
    if line.trim_start().starts_with('#') { "" } else { line.split(" #").next().unwrap_or("") }
}

/// The steps of a job (the workflow with every other line blanked, as
/// [`job`] returns it): each runs from a `- ` line at the indent of the
/// first line under `steps:` to the next.
fn steps(job: &str) -> Vec<Step> {
    let indent = |l: &str| l.len() - l.trim_start().len();
    let lines: Vec<&str> = job.lines().collect();
    let Some(from) = lines.iter().position(|l| l.trim() == "steps:") else { return Vec::new() };
    let Some(depth) =
        lines[from + 1..].iter().find(|l| !code(l).trim().is_empty()).map(|l| indent(l))
    else {
        return Vec::new();
    };
    let mut out: Vec<Step> = Vec::new();
    for (i, line) in lines.iter().enumerate().skip(from + 1) {
        let c = code(line);
        if c.trim().is_empty() {
            continue;
        }
        if indent(c) < depth {
            break;
        }
        if indent(c) == depth && c.trim_start().starts_with("- ") {
            out.push(Step { line: i + 1, name: String::new(), cond: String::new(), text: vec![] });
        }
        let Some(step) = out.last_mut() else { continue };
        let key = c.trim_start().trim_start_matches("- ");
        if indent(c) <= depth + 2 {
            if let Some(v) = key.strip_prefix("name:") {
                v.trim().clone_into(&mut step.name);
            } else if let Some(v) = key.strip_prefix("if:") {
                v.trim().clone_into(&mut step.cond);
            }
        }
        step.text.push(c.to_owned());
    }
    out
}

/// The publish steps run only after [`WAIT`], and in `vm-tests` only.
fn order(rel: &str, workflow: &str) -> Vec<String> {
    let Some(vm) = job(workflow, JOB) else {
        return vec![format!("{rel}: no `{JOB}` job; its publish steps follow `{WAIT}`")];
    };
    let mut errors: Vec<String> = workflow
        .lines()
        .zip(vm.lines().chain(std::iter::repeat("")))
        .enumerate()
        .filter(|(_, (line, held))| held.is_empty() && publishes(code(line)))
        .map(|(i, _)| {
            format!("{rel}:{}: publishes outside `{JOB}`, where only `{WAIT}` lets it", i + 1)
        })
        .collect();
    let steps = steps(&vm);
    let Some(wait) = steps.iter().position(|s| s.name == WAIT) else {
        errors
            .push(format!("{rel}: `{JOB}` has no step `{WAIT}`; the publish steps must follow it"));
        return errors;
    };
    if steps[wait].has("continue-on-error:") {
        errors.push(format!("{rel}:{}: `{WAIT}` may not continue on error", steps[wait].line));
    }
    for (i, step) in steps.iter().enumerate().filter(|(_, s)| s.publishes()) {
        if i < wait {
            errors.push(format!(
                "{rel}:{}: step `{}` publishes before `{WAIT}`",
                step.line, step.name
            ));
        }
        if let Some(f) = OVERRIDES.iter().find(|f| step.cond.contains(*f)) {
            errors.push(format!(
                "{rel}:{}: step `{}` publishes with `if: {}`; `{f}` runs it after `{WAIT}` failed",
                step.line, step.name, step.cond
            ));
        }
    }
    errors
}

#[cfg(test)]
mod tests {
    use super::*;

    const CI_YML: &str = "ci.yml";
    const CI: &str = "\
# A comment may name gh release and ghcr.io.
jobs:
  check-all:
    steps:
      - run: cargo xtask check-all
  vm-tests:
    permissions:
      contents: write # gh release
    steps:
      - uses: actions/checkout@v6
      # Not a step: gh release
      - name: NixOS VM tests
        run: nix flake check
      - name: Wait for check-all
        if: github.event_name == 'push'
        run: gh api jobs
      - name: Push images
        if: steps.current.outputs.publish == 'true'
        run: |
          skopeo copy x docker://ghcr.io/o/daffy-agent:sha
      - name: Publish build-<sha12>
        run: gh release create build-sha
      - name: Push to Attic
        if: ${{ !cancelled() }}
        run: attic push
";

    fn lines(errors: &[String]) -> Vec<String> {
        errors.iter().map(|e| e.split(':').nth(1).unwrap().trim().to_owned()).collect()
    }

    #[test]
    fn cancellation_on_pull_requests_only_passes() {
        let wf = format!("concurrency:\n  group: ci\n  cancel-in-progress: {CANCEL}\n{CI}");
        assert_eq!(check(CI_YML, &wf), Vec::<String>::new());
        let wf = format!("concurrency:\n  cancel-in-progress: false # never\n{CI}");
        assert_eq!(check(CI_YML, &wf), Vec::<String>::new());
    }

    #[test]
    fn cancelling_a_main_run_fails() {
        let wf = CI.replace(
            "    steps:\n      - uses",
            "    concurrency:\n      cancel-in-progress: ${{ github.ref != 'x' || true }}\n    steps:\n      - uses",
        );
        let wf = format!("concurrency:\n  cancel-in-progress: true\n{wf}");
        assert_eq!(lines(&check(CI_YML, &wf)), ["2", "12"]);
    }

    #[test]
    fn publish_steps_after_the_wait_pass() {
        assert_eq!(check(CI_YML, CI), Vec::<String>::new());
        let steps = steps(&job(CI, JOB).unwrap());
        let names: Vec<&str> = steps.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            ["", "NixOS VM tests", WAIT, "Push images", "Publish build-<sha12>", "Push to Attic"]
        );
        assert_eq!(steps[2].line, 14);
        assert_eq!(steps[3].cond, "steps.current.outputs.publish == 'true'");
    }

    #[test]
    fn a_publish_step_before_the_wait_fails_on_its_line() {
        let wf = CI.replace(
            "      - name: NixOS VM tests\n",
            "      - name: Early\n        run: gh release create x\n      - name: NixOS VM tests\n",
        );
        assert_eq!(
            check(CI_YML, &wf),
            ["ci.yml:12: step `Early` publishes before `Wait for check-all`"]
        );
    }

    #[test]
    fn a_publish_step_that_outlives_a_failed_wait_fails() {
        let wf = CI.replace("if: steps.current.outputs.publish == 'true'", "if: always()");
        assert_eq!(lines(&check(CI_YML, &wf)), ["17"]);
        let wf =
            CI.replace("run: gh api jobs", "run: gh api jobs\n        continue-on-error: true");
        assert_eq!(lines(&check(CI_YML, &wf)), ["14"]);
    }

    #[test]
    fn no_wait_step_or_a_publish_outside_vm_tests_fails() {
        let wf = CI.replace("Wait for check-all", "Wait");
        assert_eq!(
            lines(&check(CI_YML, &wf)),
            ["`vm-tests` has no step `Wait for check-all`; the publish steps must follow it"]
        );
        let wf = CI.replace("- run: cargo xtask check-all", "- run: gh release list");
        assert_eq!(
            check(CI_YML, &wf),
            ["ci.yml:5: publishes outside `vm-tests`, where only `Wait for check-all` lets it"]
        );
        assert_eq!(
            check(CI_YML, "jobs:\n  check-all:\n    steps: []\n"),
            ["ci.yml: no `vm-tests` job; its publish steps follow `Wait for check-all`"]
        );
    }
}

//! The run's report: text by default, one JSON document with `--json`.

use std::fmt::Write as _;

use serde_json::{Value, json};

use super::{TESTS, Tier};

/// A test's result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Pass,
    Fail,
    Skip,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    pub name: &'static str,
    pub tier: Tier,
    pub status: Status,
    pub detail: String,
    pub hint: Option<String>,
    pub secs: f64,
}

pub fn count(outcomes: &[Outcome], s: &Status) -> usize {
    outcomes.iter().filter(|o| o.status == *s).count()
}

/// The text report: one line per test, a hint under a failure, a tally.
pub fn text(outcomes: &[Outcome]) -> String {
    let width = outcomes.iter().map(|o| o.name.len()).max().unwrap_or(0);
    let mut out = String::new();
    for o in outcomes {
        let (mark, detail) = match o.status {
            Status::Pass => ("✓", o.detail.clone()),
            Status::Fail => ("✗", o.detail.clone()),
            Status::Skip => ("-", format!("skipped: {}", o.detail)),
        };
        let _ = writeln!(out, "{mark} {:width$} ({:.1}s)  {detail}", o.name, o.secs);
        if let Some(h) = &o.hint {
            let _ = writeln!(out, "    hint: {h}");
        }
    }
    let _ = writeln!(
        out,
        "\nvm-live: {} passed, {} failed, {} skipped",
        count(outcomes, &Status::Pass),
        count(outcomes, &Status::Fail),
        count(outcomes, &Status::Skip)
    );
    out
}

/// The `--json` report: one document.
pub fn json(outcomes: &[Outcome]) -> Value {
    let tests: Vec<Value> = outcomes
        .iter()
        .map(|o| {
            let status = match o.status {
                Status::Pass => "pass",
                Status::Fail => "fail",
                Status::Skip => "skip",
            };
            json!({"name": o.name, "tier": o.tier.name(), "status": status,
                   "detail": o.detail, "hint": o.hint, "secs": (o.secs * 10.0).round() / 10.0})
        })
        .collect();
    json!({
        "success": count(outcomes, &Status::Fail) == 0,
        "command": "vm-live",
        "passed": count(outcomes, &Status::Pass),
        "failed": count(outcomes, &Status::Fail),
        "skipped": count(outcomes, &Status::Skip),
        "tests": tests,
    })
}

/// The `--list` text: name, tier, what it proves.
pub fn list() -> String {
    let width = TESTS.iter().map(|t| t.name.len()).max().unwrap_or(0);
    TESTS.iter().fold(String::new(), |mut out, t| {
        let _ = writeln!(out, "{:width$}  {:11}  {}", t.name, t.tier.name(), t.proves);
        out
    })
}

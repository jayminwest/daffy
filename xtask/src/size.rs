//! `check:size`: a production `.rs` file stays within `limit` SLOC (non-blank,
//! non-comment lines outside its inline test modules) and its inline test
//! modules within `test_limit` lines. A file compiled only under `cfg(test)`
//! stays within `test_limit` lines. Exceptions in
//! `budgets/file-size-budgets.json` need a `reason`, only shrink, and never pass
//! `hard_cap` for production files.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::files;

mod classify;
pub mod sloc;
#[cfg(test)]
mod tests;

const BUDGETS: &str = "budgets/file-size-budgets.json";

/// Parsed `budgets/file-size-budgets.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub limit: u64,
    pub hard_cap: u64,
    pub test_limit: u64,
    pub budgets: BTreeMap<String, Budget>,
}

/// One reviewed exception in `budgets`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Budget {
    pub limit: u64,
    pub reason: String,
}

/// One measured file. `count` is all lines of a test-only file and the SLOC
/// of a production file, whose inline test modules have `inline_test` lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Measured {
    pub path: String,
    pub is_test: bool,
    pub count: u64,
    pub inline_test: u64,
}

pub fn check(root: &Path) -> Result<String, Vec<String>> {
    let config = parse_config(&files::read_json(root, BUDGETS)?)?;
    let mut sources = Vec::new();
    for path in files::under(root, &["crates", "xtask"], &["rs"]) {
        let src = files::read(root, &path)?;
        sources.push((path, src));
    }
    let files = measure(&sources);
    let errors = evaluate(&files, &config);
    if errors.is_empty() {
        Ok(format!("check:size: {} files within budget", files.len()))
    } else {
        Err(errors)
    }
}

/// Measures every `(path, source)`. Which files are test-only depends on the
/// declarations in the others, so it takes them all.
#[must_use]
pub fn measure(sources: &[(String, String)]) -> Vec<Measured> {
    let known: BTreeSet<&str> = sources.iter().map(|(path, _)| path.as_str()).collect();
    let scans: Vec<sloc::Counts> = sources.iter().map(|(_, src)| sloc::scan(src)).collect();
    let mut test_only = classify::TestOnly::default();
    for ((path, _), scan) in sources.iter().zip(&scans) {
        for decl in &scan.test_mods {
            test_only.declare(path, decl, &known);
        }
    }
    sources
        .iter()
        .zip(&scans)
        .map(|((path, src), scan)| {
            let is_test = test_only.contains(path);
            let (count, inline_test) =
                if is_test { (src.lines().count() as u64, 0) } else { (scan.prod, scan.test) };
            Measured { path: path.clone(), is_test, count, inline_test }
        })
        .collect()
}

pub fn parse_config(raw: &serde_json::Value) -> Result<Config, Vec<String>> {
    let mut errors = Vec::new();
    let num = |key: &str, errs: &mut Vec<String>| -> u64 {
        if let Some(n) = raw[key].as_u64().filter(|&n| n > 0) {
            n
        } else {
            errs.push(format!("{BUDGETS}: `{key}` must be a positive integer"));
            0
        }
    };
    let limit = num("limit", &mut errors);
    let hard_cap = num("hard_cap", &mut errors);
    let test_limit = num("test_limit", &mut errors);
    if limit > 0 && hard_cap > 0 && hard_cap < limit {
        errors.push(format!("{BUDGETS}: `hard_cap` ({hard_cap}) must be >= `limit` ({limit})"));
    }
    let budgets = parse_budgets(&raw["budgets"], &mut errors);
    if errors.is_empty() {
        Ok(Config { limit, hard_cap, test_limit, budgets })
    } else {
        Err(errors)
    }
}

fn parse_budgets(raw: &serde_json::Value, errors: &mut Vec<String>) -> BTreeMap<String, Budget> {
    let mut out = BTreeMap::new();
    let Some(map) = raw.as_object() else {
        errors.push(format!("{BUDGETS}: `budgets` must be an object"));
        return out;
    };
    for (file, entry) in map {
        let Some(limit) = entry["limit"].as_u64().filter(|&n| n > 0) else {
            errors.push(format!("{BUDGETS}: `{file}` needs a positive integer `limit`"));
            continue;
        };
        let Some(reason) = entry["reason"].as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            errors.push(format!("{BUDGETS}: `{file}` needs a non-empty `reason`"));
            continue;
        };
        out.insert(file.clone(), Budget { limit, reason: reason.to_owned() });
    }
    out
}

#[must_use]
pub fn evaluate(files: &[Measured], config: &Config) -> Vec<String> {
    let mut errors = Vec::new();
    for f in files {
        check_file(f, config, &mut errors);
    }
    for file in config.budgets.keys() {
        let default =
            files.iter().find(|f| f.path == *file).map(|f| (f.count, default_of(f, config)));
        if default.is_none_or(|(count, default)| count <= default.0) {
            errors.push(format!(
                "stale entry {file} in {BUDGETS} (gone or within the default); delete it"
            ));
        }
    }
    errors
}

/// The default limit of `f` and its unit.
fn default_of(f: &Measured, config: &Config) -> (u64, &'static str) {
    if f.is_test { (config.test_limit, "lines") } else { (config.limit, "SLOC") }
}

fn check_file(f: &Measured, config: &Config, errors: &mut Vec<String>) {
    let (default, unit) = default_of(f, config);
    match config.budgets.get(&f.path) {
        Some(b) => {
            if !f.is_test && b.limit > config.hard_cap {
                errors.push(format!(
                    "{BUDGETS}: {} budget {} exceeds hard_cap of {} SLOC",
                    f.path, b.limit, config.hard_cap
                ));
            }
            if f.count > b.limit {
                errors.push(format!(
                    "{} has {} {unit}, over its budget of {}; extract a cohesive module",
                    f.path, f.count, b.limit
                ));
            }
        }
        None if f.count > default => errors.push(format!(
            "{} has {} {unit}, over the {default}-{unit} limit; extract a cohesive module",
            f.path, f.count
        )),
        None => {}
    }
    if f.inline_test > config.test_limit {
        errors.push(format!(
            "{} has {} lines of inline tests, over the {}-line test limit; move them to a test file",
            f.path, f.inline_test, config.test_limit
        ));
    }
}

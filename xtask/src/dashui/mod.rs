//! `check:dash-ui` (`spec/fleetd/dashboard-design.md`, invariants 8, 9, 10
//! and 16): pages write markup only through the dashboard's `ui` module,
//! and the classes the code writes, the rules of `daffy.css` and the spec's
//! class vocabulary agree. What the code does not meet yet is in
//! `budgets/dash-ui-budgets.json`, which only falls: a finding the budget
//! does not hold fails with its file, line and the component to use; an
//! entry with nothing left under it passes and is reported, and
//! `cargo xtask dash-ui --tighten` writes the lower budget.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;
use std::process::ExitCode;

use crate::files;

mod budget;
mod css;
mod inlets;
mod rust;
mod spec;
#[cfg(test)]
mod tests;

use budget::Budget;

const BUDGETS: &str = "budgets/dash-ui-budgets.json";
const DASH: &str = "crates/fleetd/src/features/dashboard/";
const UI: &str = "crates/fleetd/src/features/dashboard/ui/";
const CSS: &str = "crates/fleetd/src/features/dashboard/daffy.css";
const JS: &str = "crates/fleetd/src/features/dashboard/dash.js";
const SPEC: &str = "spec/fleetd/dashboard-design.md";
/// The Rust whose string literals may write a class: fleetd, and core's log
/// line, whose tone is a class `ui::log` writes.
const WRITERS: &[&str] = &["crates/fleetd/src", "crates/core/src/logline"];

/// The listed findings: each section's name, what a finding is, and what to do.
pub const SECTIONS: &[(&str, &str, &str)] = &[
    (
        "off_spec_classes",
        "class with no row in the spec's \"Class vocabulary\"",
        "use a component's class, or add the class to the spec and to ui in one change",
    ),
    (
        "unstyled_ui_classes",
        "class the ui module writes with no rule in daffy.css",
        "give it a rule in daffy.css or stop writing it",
    ),
    ("dead_css_classes", "class selector of daffy.css that no code writes", "delete the rule"),
    ("id_rules", "daffy.css rule keyed by a page's id", "style the component, not the page"),
    (
        "off_token_spacing",
        "padding, margin or gap not on the spacing tokens (--s1 to --s5, 0, auto, an indent in ch)",
        "use a token",
    ),
    (
        "page_wrap_rules",
        "white-space or overflow-wrap set outside a content kind's or a component's rule",
        "give the value its ui::Kind; a page never sets how a value wraps",
    ),
];

/// What the gate found. `markup` and `trusted` hold, per file outside
/// `ui/`, the lines of its markup literals (with the pattern) and of its
/// `Html::trusted(` calls; `lists` holds, per section of [`SECTIONS`],
/// each finding's key and where it first is; `hard` fails with no budget.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Measured {
    pub markup: BTreeMap<String, Vec<(usize, &'static str)>>,
    pub trusted: BTreeMap<String, Vec<(usize, &'static str)>>,
    pub lists: BTreeMap<&'static str, BTreeMap<String, String>>,
    pub hard: Vec<String>,
}

/// The repo files the gate reads.
pub struct Inputs {
    /// `(path, source)` of every `.rs` file under [`WRITERS`].
    pub rust: Vec<(String, String)>,
    pub css: String,
    pub js: String,
    pub spec: String,
}

pub fn check(root: &Path) -> Result<String, Vec<String>> {
    let budget = Budget::parse(&files::read_json(root, BUDGETS)?)?;
    let found = measure(&read(root)?);
    let verdict = budget.evaluate(&found);
    if !verdict.errors.is_empty() {
        return Err(verdict.errors);
    }
    let mut out = format!(
        "check:dash-ui: {} markup literals and {} Html constructions outside ui/, {} listed findings; within {BUDGETS}",
        found.markup.values().map(Vec::len).sum::<usize>(),
        found.trusted.values().map(Vec::len).sum::<usize>(),
        found.lists.values().map(BTreeMap::len).sum::<usize>(),
    );
    if !verdict.tighten.is_empty() {
        let _ = write!(
            out,
            "\n{} budget entries can tighten (`cargo xtask dash-ui --tighten` writes them):",
            verdict.tighten.len()
        );
        for t in &verdict.tighten {
            let _ = write!(out, "\n  {t}");
        }
    }
    Ok(out)
}

/// `cargo xtask dash-ui --tighten`: lowers each budget entry to what the
/// gate finds now and drops the entries with nothing left. It never raises one.
pub fn cli(root: &Path, args: &[String]) -> ExitCode {
    if args.first().map(String::as_str) != Some("--tighten") {
        eprintln!("usage: cargo xtask dash-ui --tighten");
        return ExitCode::from(2);
    }
    let result = (|| {
        let budget = Budget::parse(&files::read_json(root, BUDGETS)?)?;
        let tight = budget.tightened(&measure(&read(root)?));
        let text = format!("{}\n", tight.to_json());
        std::fs::write(root.join(BUDGETS), text)
            .map_err(|e| vec![format!("cannot write {BUDGETS}: {e}")])
    })();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(errors) => {
            for e in errors {
                eprintln!("error: {e}");
            }
            ExitCode::FAILURE
        }
    }
}

fn read(root: &Path) -> Result<Inputs, Vec<String>> {
    let mut rust = Vec::new();
    for path in files::under(root, WRITERS, &["rs"]) {
        let src = files::read(root, &path)?;
        rust.push((path, src));
    }
    Ok(Inputs {
        rust,
        css: files::read(root, CSS)?,
        js: files::read(root, JS)?,
        spec: files::read(root, SPEC)?,
    })
}

/// Every finding of the gate over `inputs`.
#[must_use]
pub fn measure(inputs: &Inputs) -> Measured {
    let code = rust::scan(&inputs.rust);
    let sheet = css::parse(&inputs.css);
    let vocab = spec::vocabulary(&inputs.spec);
    let mut found = Measured {
        markup: code.markup,
        trusted: code.trusted,
        hard: code.style.into_iter().chain(code.inlets).collect(),
        ..Measured::default()
    };
    if vocab.is_empty() {
        found.hard.push(format!("{SPEC}: no \"Class vocabulary\" table with a class in it"));
    }
    let css_classes = sheet.classes();
    let mut written: BTreeSet<String> = code.written;
    written.extend(rust::js_classes(&inputs.js));
    let mut list = |section: &'static str, key: String, at: String| {
        found.lists.entry(section).or_default().entry(key).or_insert(at);
    };
    let used = code.ui.iter().chain(&code.pages);
    for (class, at) in used.chain(&css_classes) {
        if !vocab.contains(class) {
            list("off_spec_classes", class.clone(), at.clone());
        }
    }
    for (class, at) in &code.ui {
        if !css_classes.contains_key(class) {
            list("unstyled_ui_classes", class.clone(), at.clone());
        }
    }
    for (class, at) in &css_classes {
        if !written.contains(class) {
            list("dead_css_classes", class.clone(), at.clone());
        }
    }
    for f in sheet.findings(&vocab) {
        list(f.section, f.key, format!("{CSS}:{}", f.line));
    }
    found
}

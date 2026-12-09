//! `budgets/dash-ui-budgets.json`: what the dashboard code does not meet
//! yet. Per file, a count of markup literals and of places that make an
//! `Html` outside `ui/`; per section of [`SECTIONS`], the findings by key. Every
//! entry only falls.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};

use super::rust::hint;
use super::{BUDGETS, Measured, SECTIONS};

const COMMENT: &str = "check:dash-ui (spec/fleetd/dashboard-design.md, invariants 8 to 10 and 16): what the dashboard code does not meet yet. It only falls. `markup`: per file outside features/dashboard/ui/, the string literals that write an element (<table, <td, <th, <pre, <dl, <p, <a, <h1, …) or a class attribute; `trusted`: the places it makes an Html (Html::trusted(, Html(). The lists: classes with no row in the spec's Class vocabulary, ui classes with no daffy.css rule, daffy.css classes no code writes, rules keyed by a page's id, spacing off the tokens, white-space or overflow-wrap set by a rule that is not a component's. A finding not here fails; an entry with nothing left passes, and `cargo xtask dash-ui --tighten` lowers the file. Never raise an entry: move the page onto the ui builders.";

/// The counted sections and what they count.
const COUNTS: &[(&str, &str)] = &[("markup", "markup literals"), ("trusted", "Html constructions")];

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Budget {
    pub counts: BTreeMap<String, BTreeMap<String, u64>>,
    pub lists: BTreeMap<String, BTreeSet<String>>,
}

/// What the budget says of a measurement: the errors, and the entries that
/// can fall.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Verdict {
    pub errors: Vec<String>,
    pub tighten: Vec<String>,
}

impl Budget {
    pub fn parse(raw: &Value) -> Result<Self, Vec<String>> {
        let mut errors = Vec::new();
        let mut budget = Self::default();
        let Some(map) = raw.as_object() else {
            return Err(vec![format!("{BUDGETS}: must be an object")]);
        };
        for (key, value) in map {
            if key == "$comment" {
            } else if COUNTS.iter().any(|(c, _)| c == key) {
                budget.counts.insert(key.clone(), parse_counts(key, value, &mut errors));
            } else if SECTIONS.iter().any(|(s, _, _)| s == key) {
                budget.lists.insert(key.clone(), parse_list(key, value, &mut errors));
            } else {
                errors.push(format!("{BUDGETS}: unknown key `{key}`"));
            }
        }
        if errors.is_empty() { Ok(budget) } else { Err(errors) }
    }

    pub fn evaluate(&self, found: &Measured) -> Verdict {
        let mut v = Verdict { errors: found.hard.clone(), tighten: Vec::new() };
        for (section, what) in COUNTS {
            let budget = self.counts.get(*section).cloned().unwrap_or_default();
            let measured = counted(found, section);
            for (file, lines) in measured {
                let (n, b) = (lines.len() as u64, budget.get(file).copied().unwrap_or(0));
                if n > b {
                    v.errors.push(format!(
                        "{file}: {n} {what} outside ui/, over its budget of {b} in {BUDGETS}; move them onto the ui builders:"
                    ));
                    v.errors.extend(lines.iter().map(|(line, pattern)| {
                        format!("{file}:{line}: `{pattern}`: use {}", hint(pattern))
                    }));
                }
            }
            for (file, &b) in &budget {
                let n = measured.get(file).map_or(0, |l| l.len() as u64);
                if n < b {
                    v.tighten.push(format!("{section} {file}: {b} -> {n}"));
                }
            }
        }
        for (section, what, hint) in SECTIONS {
            let allowed = self.lists.get(*section).cloned().unwrap_or_default();
            let measured = found.lists.get(section).cloned().unwrap_or_default();
            for (key, at) in &measured {
                if !allowed.contains(key) {
                    v.errors.push(format!("{at}: {what}: `{key}`; {hint}"));
                }
            }
            for key in allowed.iter().filter(|k| !measured.contains_key(*k)) {
                v.tighten.push(format!("{section}: `{key}` is gone"));
            }
        }
        v
    }

    /// This budget lowered to `found`: each count at most what is found, an
    /// entry with nothing found dropped, nothing added.
    pub fn tightened(&self, found: &Measured) -> Self {
        let now = Self::of(found);
        let mut out = Self::default();
        for (section, budget) in &self.counts {
            let measured = now.counts.get(section);
            let kept = budget.iter().filter_map(|(file, &b)| {
                let n = measured.and_then(|m| m.get(file)).copied().unwrap_or(0);
                (n > 0).then(|| (file.clone(), n.min(b)))
            });
            out.counts.insert(section.clone(), kept.collect());
        }
        for (section, allowed) in &self.lists {
            let measured = now.lists.get(section);
            let kept = allowed.iter().filter(|k| measured.is_some_and(|m| m.contains(*k)));
            out.lists.insert(section.clone(), kept.cloned().collect());
        }
        out
    }

    /// Every finding of `found` as a budget: the baseline.
    pub fn of(found: &Measured) -> Self {
        let mut out = Self::default();
        for (section, _) in COUNTS {
            let counts = counted(found, section)
                .iter()
                .map(|(file, lines)| (file.clone(), lines.len() as u64))
                .collect();
            out.counts.insert((*section).to_owned(), counts);
        }
        for (section, _, _) in SECTIONS {
            let keys = found.lists.get(section).map(|m| m.keys().cloned().collect());
            out.lists.insert((*section).to_owned(), keys.unwrap_or_default());
        }
        out
    }

    pub fn to_json(&self) -> String {
        let mut map = Map::new();
        map.insert("$comment".into(), json!(COMMENT));
        for (section, counts) in &self.counts {
            map.insert(section.clone(), json!(counts));
        }
        for (section, keys) in &self.lists {
            map.insert(section.clone(), json!(keys));
        }
        serde_json::to_string_pretty(&Value::Object(map)).unwrap_or_default()
    }
}

fn counted<'a>(
    found: &'a Measured,
    section: &str,
) -> &'a BTreeMap<String, Vec<(usize, &'static str)>> {
    if section == "trusted" { &found.trusted } else { &found.markup }
}

fn parse_counts(key: &str, value: &Value, errors: &mut Vec<String>) -> BTreeMap<String, u64> {
    let mut out = BTreeMap::new();
    let Some(map) = value.as_object() else {
        errors.push(format!("{BUDGETS}: `{key}` must be an object of file: count"));
        return out;
    };
    for (file, n) in map {
        match n.as_u64().filter(|&n| n > 0) {
            Some(n) => {
                out.insert(file.clone(), n);
            }
            None => errors.push(format!(
                "{BUDGETS}: `{key}`.`{file}` must be a positive integer (delete a spent entry)"
            )),
        }
    }
    out
}

fn parse_list(key: &str, value: &Value, errors: &mut Vec<String>) -> BTreeSet<String> {
    let items = value.as_array().map(|a| a.iter().map(Value::as_str).collect::<Option<Vec<_>>>());
    if let Some(Some(items)) = items {
        items.into_iter().map(str::to_owned).collect()
    } else {
        errors.push(format!("{BUDGETS}: `{key}` must be a list of strings"));
        BTreeSet::new()
    }
}

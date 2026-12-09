//! The pure half of a save (`fleetd/definitions.md`, "The `version`
//! field" and "Save checks"): [`stamp`], [`check`] and the line diff of
//! `daffy def diff`.

use std::fmt::Write as _;

use crate::definition::{self, Definition, FieldError};
use crate::plugin;

use super::PROXY_URL;

/// Where every hook binary of a fleet definition lives (`core/hooks.md`).
pub const NIX_STORE: &str = "/nix/store/";

/// Each top-level line of `text` (before the first table header, outside
/// multi-line strings) with its byte offset and its bare key, if any.
fn root_lines(text: &str) -> Vec<(usize, &str, Option<&str>)> {
    let mut out = Vec::new();
    let mut offset = 0;
    let mut open: Option<&str> = None;
    for line in text.split_inclusive('\n') {
        let start = offset;
        offset += line.len();
        if open.is_none() {
            let trimmed = line.trim_start();
            if trimmed.starts_with('[') {
                break;
            }
            out.push((start, line, key_of(trimmed)));
        }
        open = strings_after(line, open);
    }
    out
}

/// The bare key of a `key = value` line.
fn key_of(line: &str) -> Option<&str> {
    let (key, _) = line.split_once('=')?;
    let key = key.trim();
    let bare =
        !key.is_empty() && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    bare.then_some(key)
}

/// The multi-line string still open at the end of `line`, given the one
/// open at its start.
fn strings_after<'a>(line: &str, mut open: Option<&'a str>) -> Option<&'a str> {
    let mut rest = line;
    loop {
        if let Some(delim) = open {
            let Some(at) = rest.find(delim) else { return open };
            rest = &rest[at + delim.len()..];
            open = None;
        } else {
            let next = ["\"\"\"", "'''"]
                .into_iter()
                .filter_map(|d| rest.find(d).map(|at| (at, d)))
                .min_by_key(|(at, _)| *at);
            let (at, delim) = next?;
            rest = &rest[at + delim.len()..];
            open = Some(delim);
        }
    }
}

/// `text` with `version = <n>`: it replaces the top-level `version` line,
/// or goes after the `name` line (at the start when there is none). No
/// other byte changes.
#[must_use]
pub fn stamp(text: &str, n: u64) -> String {
    let lines = root_lines(text);
    let line = format!("version = {n}");
    if let Some((at, old, _)) = lines.iter().find(|(_, _, k)| *k == Some("version")) {
        let body = old.trim_end_matches(['\n', '\r']);
        return format!("{}{line}{}", &text[..*at], &text[at + body.len()..]);
    }
    let Some((at, name, _)) = lines.iter().find(|(_, _, k)| *k == Some("name")) else {
        return format!("{line}\n{text}");
    };
    let end = at + name.len();
    if name.ends_with('\n') {
        format!("{}{line}\n{}", &text[..end], &text[end..])
    } else {
        format!("{}\n{line}{}", &text[..end], &text[end..])
    }
}

/// Save checks 1-4 on a stamped `text` for `agent`: [`definition::parse`],
/// `name`, hook paths in `/nix/store`, no `provider.base_url` but
/// fleetd's proxy, and JS plug-ins that compile ([`plugin::check_definition`]).
///
/// # Errors
///
/// Every [`FieldError`], in the form of `agentd/definition.md`.
pub fn check(agent: &str, text: &str) -> Result<Definition, Vec<FieldError>> {
    let def = definition::parse(text)?;
    let mut errors = Vec::new();
    if def.name != agent {
        errors.push(FieldError::new(
            "name",
            Some(&toml::Value::String(def.name.clone())),
            "is not the agent's name",
            Some(format!("\"{agent}\"")),
        ));
    }
    for (point, hooks) in &def.hooks.points {
        for (i, hook) in hooks.iter().enumerate() {
            let outside = hook.cmd.iter().enumerate().filter(|(j, arg)| {
                (*j == 0 || arg.starts_with('/')) && !arg.starts_with(NIX_STORE)
            });
            for (_, path) in outside {
                errors.push(FieldError::new(
                    &format!("hooks.{}[{i}].cmd", point.as_str()),
                    Some(&toml::Value::String(path.clone())),
                    "is not a path in /nix/store",
                    Some(format!(
                        "a path in {NIX_STORE}, for example \"{NIX_STORE}<hash>-hook/bin/hook\""
                    )),
                ));
            }
        }
    }
    let table: Option<toml::Table> = text.parse().ok();
    let base_url = table.as_ref().and_then(|t| t.get("provider")?.get("base_url").cloned());
    if let Some(url) = base_url.filter(|u| u.as_str() != Some(PROXY_URL)) {
        errors.push(FieldError::new(
            "provider.base_url",
            Some(&url),
            "is not fleetd's model proxy, the only path (O1)",
            Some(format!("\"{PROXY_URL}\", or leave it out")),
        ));
    }
    errors.extend(plugin::check_definition(&def));
    if errors.is_empty() { Ok(def) } else { Err(errors) }
}

/// The names of the fields that differ between two stored texts, without
/// `version`. A text that does not parse adds no names.
#[must_use]
pub fn changed_fields(old: &str, new: &str) -> Vec<String> {
    let (Ok(old), Ok(new)) = (definition::parse(old), definition::parse(new)) else {
        return Vec::new();
    };
    definition::diff(&old, &new).into_iter().filter(|f| f != "version").collect()
}

/// Lines of context around each change in [`line_diff`].
const CONTEXT: usize = 2;

/// A line diff of `old` and `new`: `- ` and `+ ` for removed and added
/// lines, `  ` for up to two lines of context, `@@` between hunks. Empty
/// when the texts are equal.
#[must_use]
pub fn line_diff(old: &str, new: &str) -> String {
    let (a, b): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    // lcs[i][j]: the longest common subsequence of a[i..] and b[j..].
    let mut lcs = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            lcs[i][j] =
                if a[i] == b[j] { lcs[i + 1][j + 1] + 1 } else { lcs[i + 1][j].max(lcs[i][j + 1]) };
        }
    }
    let mut ops: Vec<(char, &str)> = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < a.len() || j < b.len() {
        if i < a.len() && j < b.len() && a[i] == b[j] {
            ops.push((' ', a[i]));
            (i, j) = (i + 1, j + 1);
        } else if i < a.len() && (j == b.len() || lcs[i + 1][j] >= lcs[i][j + 1]) {
            ops.push(('-', a[i]));
            i += 1;
        } else {
            ops.push(('+', b[j]));
            j += 1;
        }
    }
    let changed: Vec<usize> =
        ops.iter().enumerate().filter(|(_, (op, _))| *op != ' ').map(|(k, _)| k).collect();
    let near = |k: usize| changed.iter().any(|c| c.abs_diff(k) <= CONTEXT);
    let mut out = String::new();
    let mut last: Option<usize> = None;
    for (k, (op, line)) in ops.iter().enumerate().filter(|(k, _)| near(*k)) {
        if last.is_some_and(|l| l + 1 != k) {
            out.push_str("@@\n");
        }
        let _ = writeln!(out, "{op} {line}");
        last = Some(k);
    }
    out
}

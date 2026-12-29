//! `[compaction]` of a definition (`core/compaction.md`): the three
//! thresholds of the definition's own model, the fork's fields, and
//! `compaction.models`, the context window that scales the thresholds under
//! a model. The runtime that reads them is `crate::compaction`.

use std::collections::BTreeMap;

use super::Compaction;
use super::read::Reader;

/// Invariant 5 needs `keep_tokens < compact_at < max_tokens`: a kept tail of
/// `compact_at` tokens or more leaves the new context over the threshold,
/// and a threshold at the ceiling leaves no room for the fork.
///
/// The three thresholds are the ones `model` runs with: `compaction.models`
/// scales them under the model's context window ("Model windows"). A value
/// the file writes is the operator's, so one at or over the window is an
/// error, never a silent scaling.
pub(super) fn build(r: &mut Reader<'_>, model: &str, models: &[String]) -> Compaction {
    let mut c = fields(r);
    c.models = windows(r, model, models);
    if let Some(&window) = c.models.get(model) {
        under_window(r, &c, model, window);
    }
    let scaled = c.thresholds_for(model);
    c.max_tokens = scaled.max_tokens;
    c.compact_at = scaled.compact_at;
    c.keep_tokens = scaled.keep_tokens;
    let pairs = [
        ("compaction.compact_at", c.compact_at, "compaction.max_tokens", c.max_tokens),
        ("compaction.keep_tokens", c.keep_tokens, "compaction.compact_at", c.compact_at),
    ];
    for (name, value, upper, limit) in pairs {
        if value >= limit {
            let v = r.get(name).cloned();
            let problem = format!("is not under {upper} ({limit})");
            r.fail(name, v.as_ref(), &problem, format!("under {limit}, or a larger {upper}"));
        }
    }
    c
}

/// `compaction.models`: `<model> = <window>`, the context window of a model
/// in tokens. Each key is the definition's own `model` or one of its
/// `children.models`, the models a child of it runs on (`core/children.md`).
fn windows(r: &mut Reader<'_>, model: &str, models: &[String]) -> BTreeMap<String, u64> {
    const NAME: &str = "compaction.models";
    const NUMBER: &str = "must be a whole number of tokens, more than 0";
    let mut out = BTreeMap::new();
    let Some(v) = r.get(NAME).cloned() else { return out };
    let Some(table) = v.as_table() else {
        let example = "{ \"anthropic/claude-haiku-4.5\" = 200000 }";
        r.fail(NAME, Some(&v), "must be a table of <model> = <window>", example);
        return out;
    };
    for (m, w) in table {
        let name = format!("{NAME}.\"{m}\"");
        match w.as_integer().and_then(|n| u64::try_from(n).ok()).filter(|n| *n > 0) {
            Some(window) if m == model || models.contains(m) => {
                out.insert(m.clone(), window);
            }
            Some(_) => r.fail(
                &name,
                Some(w),
                "names a model that is not model or in children.models",
                format!("{model}, or one of {}", models.join(", ")),
            ),
            None => r.fail(&name, Some(w), NUMBER, "200000"),
        }
    }
    out
}

/// `compaction.max_tokens` and `compaction.compact_at` written at or over
/// the context window of the definition's `model`: the window is what the
/// provider accepts, so the thresholds have to fit under it.
fn under_window(r: &mut Reader<'_>, c: &Compaction, model: &str, window: u64) {
    let max = window * 3 / 10;
    let pairs = [
        ("compaction.max_tokens", c.max_tokens, max),
        ("compaction.compact_at", c.compact_at, max * 89 / 100),
    ];
    for (name, value, example) in pairs {
        if r.get(name).is_some() && value >= window {
            let v = r.get(name).cloned();
            let problem = format!("is not under the context window of {model} ({window})");
            r.fail(name, v.as_ref(), &problem, format!("under {window}, for example {example}"));
        }
    }
}

/// Every `[compaction]` field with its default (`core/compaction.md`,
/// "Config"), before a model's window scales the thresholds.
fn fields(r: &mut Reader<'_>) -> Compaction {
    Compaction {
        max_tokens: r.int("compaction.max_tokens", 300_000u64),
        compact_at: r.int("compaction.compact_at", 267_000u64),
        keep_tokens: r.int("compaction.keep_tokens", 20_000u64),
        idle_min_tokens: r.int("compaction.idle_min_tokens", 50_000u64),
        max_steps: r.int("compaction.max_steps", 30u32),
        max_failures: r.int("compaction.max_failures", 3u32),
        models: BTreeMap::new(),
        prompt: r.opt_string("compaction.prompt", "\"Update state.md, then write a <handoff>.\""),
    }
}

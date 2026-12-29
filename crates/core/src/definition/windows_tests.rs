//! `core/compaction.md`, "Model windows": `compaction.models` scales the
//! three thresholds under a model's context window, and a value the file
//! writes at or over that window is an error.

use super::*;

/// The defaults of a model with no declared window (`core/compaction.md`,
/// "Config").
const DEFAULTS: (u64, u64, u64) = (300_000, 267_000, 20_000);

/// A definition of `model`, with `extra` after the top-level keys.
fn text(model: &str, extra: &str) -> String {
    format!(
        "name = \"pm\"\nidentity = \"You are pm.\"\nmodel = \"{model}\"\n\
         provider.upstream = \"anthropic\"\n{extra}\n"
    )
}

/// A definition of `model` whose `compaction.models` gives each pair a
/// window.
fn windows_of(model: &str, pairs: &[(&str, &str)]) -> String {
    let rows: Vec<String> = pairs.iter().map(|(m, w)| format!("\"{m}\" = {w}")).collect();
    text(model, &format!("[compaction.models]\n{}", rows.join("\n")))
}

/// A definition of `model` that may spawn `child`, whose window is `window`.
fn with_child(model: &str, child: &str, window: &str) -> String {
    let models = format!("children.models = [\"{child}\"]");
    text(model, &format!("{models}\n[compaction.models]\n\"{child}\" = {window}"))
}

/// The three thresholds that the definition's own model runs with.
fn thresholds(def: &Definition) -> (u64, u64, u64) {
    (def.compaction.max_tokens, def.compaction.compact_at, def.compaction.keep_tokens)
}

fn errors(text: &str) -> Vec<FieldError> {
    parse(text).unwrap_err()
}

#[test]
fn a_window_scales_the_three_thresholds_under_it() {
    let def = parse(&windows_of("small/model", &[("small/model", "200000")])).unwrap();
    assert_eq!(thresholds(&def), (60_000, 53_400, 4_000));
    assert!(def.compaction.compact_at < 200_000, "it compacts before the model's window");
    assert_eq!(def.compaction.models.get("small/model"), Some(&200_000));
}

#[test]
fn a_million_token_window_keeps_the_defaults() {
    let def = parse(&windows_of("big/model", &[("big/model", "1000000")])).unwrap();
    assert_eq!(thresholds(&def), DEFAULTS);
}

#[test]
fn a_window_over_the_defaults_keeps_them() {
    let def = parse(&windows_of("huge/model", &[("huge/model", "2000000")])).unwrap();
    assert_eq!(thresholds(&def), DEFAULTS);
}

#[test]
fn a_model_with_no_window_keeps_the_defaults() {
    let def = parse(&text("big/model", "")).unwrap();
    assert_eq!(thresholds(&def), DEFAULTS);
    assert!(def.compaction.models.is_empty());
    let other = def.compaction.thresholds_for("other/model");
    assert_eq!(def.compaction.thresholds_for("big/model"), other);
}

#[test]
fn a_value_under_the_scaled_one_is_kept() {
    let extra = "[compaction]\nmax_tokens = 50000\n[compaction.models]\n\"small/model\" = 200000";
    let def = parse(&text("small/model", extra)).unwrap();
    assert_eq!(thresholds(&def), (50_000, 44_500, 3_333));
}

#[test]
fn an_explicit_max_tokens_at_or_over_the_window_is_an_error() {
    let extra = "[compaction]\nmax_tokens = 300000\n[compaction.models]\n\"small/model\" = 200000";
    let e = errors(&text("small/model", extra));
    assert_eq!(e.len(), 1, "{e:?}");
    assert_eq!(e[0].field, "compaction.max_tokens");
    assert_eq!(e[0].problem, "is not under the context window of small/model (200000)");
    assert_eq!(e[0].valid.as_deref(), Some("under 200000, for example 60000"));
}

#[test]
fn an_explicit_compact_at_at_or_over_the_window_is_an_error() {
    let extra = "[compaction]\ncompact_at = 200000\n[compaction.models]\n\"small/model\" = 200000";
    let e = errors(&text("small/model", extra));
    assert_eq!(e.len(), 1, "{e:?}");
    assert_eq!(e[0].field, "compaction.compact_at");
    assert_eq!(e[0].value.as_deref(), Some("200000"));
    assert!(e[0].problem.contains("context window of small/model"), "{}", e[0]);
    assert_eq!(e[0].valid.as_deref(), Some("under 200000, for example 53400"));
}

#[test]
fn a_child_models_window_is_not_the_definitions_own() {
    let def = parse(&with_child("big/model", "small/model", "200000")).unwrap();
    assert_eq!(thresholds(&def), DEFAULTS, "the definition runs on big/model");
    let small = def.compaction.thresholds_for("small/model");
    assert_eq!((small.max_tokens, small.compact_at, small.keep_tokens), (60_000, 53_400, 4_000));
}

#[test]
fn a_window_for_a_model_the_definition_does_not_run_on_is_an_error() {
    let e = errors(&windows_of("big/model", &[("other/model", "200000")]));
    assert_eq!(e.len(), 1, "{e:?}");
    assert_eq!(e[0].field, "compaction.models.\"other/model\"");
    assert!(e[0].problem.contains("children.models"), "{}", e[0]);
    assert!(parse(&with_child("big/model", "other/model", "200000")).is_ok());
}

#[test]
fn a_window_is_a_whole_number_of_tokens_more_than_zero() {
    for v in ["\"200k\"", "0", "-1", "2000.5"] {
        let e = errors(&windows_of("big/model", &[("big/model", v)]));
        assert_eq!(e.len(), 1, "{v}: {e:?}");
        assert_eq!(e[0].field, "compaction.models.\"big/model\"", "{v}");
        assert!(e[0].problem.contains("whole number of tokens"), "{v}: {}", e[0]);
    }
}

#[test]
fn windows_are_a_table_of_models() {
    let e = errors(&text("big/model", "compaction.models = 200000"));
    assert_eq!(e.len(), 1, "{e:?}");
    assert_eq!(e[0].field, "compaction.models");
    assert!(e[0].problem.contains("must be a table"), "{}", e[0]);
}

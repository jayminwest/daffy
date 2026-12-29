//! `core/children.md`, "Model": each child model runs on the upstream its
//! parent pins it to (`children.upstreams`), in a subsession's definition,
//! a subagent's, and the subset check.

use super::subset::subset;
use super::{ChildContext, Spawn, subagent, subsession};
use crate::Seq;
use crate::context::tests::{def_text, parse};
use crate::definition;

/// A parent on `m` at `anthropic`, whose child model `cheap` runs on `deepinfra/fp8`.
fn parent_text() -> String {
    def_text(
        "[limits]\ndaily_cost = \"10\"\n[children]\nmodels = [\"m\", \"cheap\"]\n\
         upstreams = { cheap = \"deepinfra/fp8\" }",
    )
}

fn errors(extra: &str) -> Vec<String> {
    definition::parse(&def_text(extra))
        .map_or_else(|e| e.iter().map(ToString::to_string).collect(), |_| Vec::new())
}

#[test]
fn a_child_model_runs_on_its_pin_and_every_other_on_provider_upstream() {
    let p = parse(&parent_text());
    assert_eq!(p.upstream_for("cheap"), "deepinfra/fp8");
    assert_eq!(p.upstream_for("m"), "anthropic");
    assert_eq!(p.upstream_for("unlisted"), "anthropic");
    // Pinning the own model where provider.upstream pins it is no change.
    let same = def_text("[children]\nmodels = [\"m\"]\nupstreams = { m = \"anthropic\" }");
    assert_eq!(parse(&same).upstream_for("m"), "anthropic");
}

#[test]
fn a_wrong_children_upstreams_is_refused_with_the_valid_values() {
    let not_table = errors("[children]\nupstreams = \"deepinfra\"");
    assert!(not_table[0].contains("must be a table of <model> = <upstream>"), "{not_table:?}");
    let not_slug = errors("[children]\nmodels = [\"m\", \"cheap\"]\nupstreams = { cheap = 3 }");
    assert!(not_slug[0].contains("must be an OpenRouter provider slug"), "{not_slug:?}");
    let unlisted = errors("[children]\nmodels = [\"m\"]\nupstreams = { cheap = \"together\" }");
    assert!(unlisted[0].contains("not in children.models. Valid: one of m"), "{unlisted:?}");
    let own = errors("[children]\nupstreams = { m = \"together\" }");
    assert!(own[0].contains("which provider.upstream pins"), "{own:?}");
    assert!(own[0].contains("\"anthropic\", or leave it out"), "{own:?}");
}

#[test]
fn a_fresh_subsession_runs_on_its_models_pin_and_a_fork_on_the_parents() {
    let tools = vec!["read".to_owned()];
    let spawn = |context, model| Spawn {
        parent: "pm",
        step_id: Seq(12),
        task: "t",
        context,
        model,
        reasoning: None,
    };
    let fresh =
        subsession::definition(&parent_text(), &spawn(ChildContext::Fresh, "cheap"), &tools, None)
            .unwrap_or_else(|e| panic!("{e:?}"));
    let d = parse(&fresh);
    assert_eq!((d.model.as_str(), d.provider.upstream.as_str()), ("cheap", "deepinfra/fp8"));
    let fork =
        subsession::definition(&parent_text(), &spawn(ChildContext::Fork, "m"), &tools, None)
            .unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(parse(&fork).provider.upstream, "anthropic");
}

#[test]
fn a_subagent_gets_the_parents_pins_and_a_wrong_one_is_refused() {
    let p = parse(&parent_text());
    let text = "identity = \"You review.\"\nmodel = \"cheap\"\n[limits]\ndaily_cost = \"1\"\n";
    let (_, d) = subagent::definition(text, &p, "rev", None).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(d.provider.upstream, "deepinfra/fp8");
    assert_eq!(d.provider.base_url, p.provider.base_url);
    // Its own children.models take the parent's pins with them.
    let lead = "identity = \"You lead.\"\nmodel = \"m\"\n[limits]\ndaily_cost = \"1\"\n\
                [children]\nmodels = [\"m\", \"cheap\"]\n";
    let (_, d) = subagent::definition(lead, &p, "lead", None).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!((d.upstream_for("m"), d.upstream_for("cheap")), ("anthropic", "deepinfra/fp8"));
    // A pin of its own is refused, field by field.
    let wrong = format!("{text}[provider]\nupstream = \"together\"\n");
    let errs = subagent::definition(&wrong, &p, "rev", None).unwrap_err();
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert_eq!(
        errs[0].to_string(),
        "provider.upstream = \"together\": is not the upstream the parent pins cheap to. Valid: \"deepinfra/fp8\"."
    );
    let moved = format!("{lead}upstreams = {{ cheap = \"together\" }}\n");
    let errs = subagent::definition(&moved, &p, "lead", None).unwrap_err();
    let fields: Vec<&str> = errs.iter().map(|e| e.field.as_str()).collect();
    assert_eq!(fields, ["children.upstreams.\"cheap\""]);
    // subset() itself holds the rule, for fleetd's save of a child.
    let (_, ok) = subagent::definition(lead, &p, "lead", None).unwrap_or_else(|e| panic!("{e:?}"));
    let mut off = ok.clone();
    off.children.upstreams.insert("cheap".into(), "together".into());
    assert!(subset(&p, &ok).is_ok() && subset(&p, &off).is_err());
}

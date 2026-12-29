//! The subset check (`core/children.md`, "Subset", A9): a child's
//! definition is within its parent's. agentd runs it before a start and
//! fleetd again before it saves a child's definition, so the parent can
//! skip neither.

use std::time::Duration;

use super::{ChildContext, ChildPath, Kind, permit_child};
use crate::definition::{Definition, FieldError, Reasoning};
use crate::units::{Percent, Size, Usd, format_duration};

/// A limit's value as `definition.toml` writes it.
trait Toml: PartialOrd + Copy {
    fn toml(self) -> String;
}

impl Toml for u32 {
    fn toml(self) -> String {
        self.to_string()
    }
}

impl Toml for Size {
    /// Integer bytes: a size string needs a unit, and `Size` keeps none.
    fn toml(self) -> String {
        self.bytes().to_string()
    }
}

impl Toml for Percent {
    fn toml(self) -> String {
        format!("\"{self}\"")
    }
}

impl Toml for Usd {
    fn toml(self) -> String {
        format!("\"{self}\"")
    }
}

impl Toml for Duration {
    fn toml(self) -> String {
        format!("\"{}\"", format_duration(self))
    }
}

/// A list as TOML writes it.
fn list(items: &[String]) -> String {
    let quoted: Vec<String> = items.iter().map(|i| format!("{i:?}")).collect();
    format!("[{}]", quoted.join(", "))
}

/// Collects one error per field that passes its parent's value.
#[derive(Default)]
struct Check {
    errors: Vec<FieldError>,
    /// Each limit over the parent's, with the parent's value as TOML.
    over: Vec<(String, String)>,
}

impl Check {
    fn at_most<T: Toml>(&mut self, field: &str, child: T, parent: T) {
        if child > parent {
            self.over.push((field.to_owned(), parent.toml()));
            self.errors.push(FieldError {
                field: field.to_owned(),
                value: Some(child.toml()),
                problem: "is over the parent's".into(),
                valid: Some(format!("{} (the parent's) or less", parent.toml())),
            });
        }
    }

    /// An optional limit: `None` is no limit, so a child may leave it out
    /// only if its parent does.
    fn option<T: Toml>(&mut self, field: &str, child: Option<T>, parent: Option<T>) {
        match (child, parent) {
            (Some(c), Some(p)) => self.at_most(field, c, p),
            (None, Some(p)) => {
                self.over.push((field.to_owned(), p.toml()));
                self.errors.push(FieldError {
                    field: field.to_owned(),
                    value: None,
                    problem: "is not set, so it has no limit, and the parent's has one".into(),
                    valid: Some(format!("{} (the parent's) or less", p.toml())),
                });
            }
            (_, None) => {}
        }
    }

    /// Each of `child` is one of `parent`.
    fn within(&mut self, field: &str, child: &[String], parent: &[String]) {
        let extra: Vec<&str> =
            child.iter().filter(|c| !parent.contains(c)).map(String::as_str).collect();
        if !extra.is_empty() {
            self.errors.push(FieldError {
                field: field.to_owned(),
                value: Some(list(child)),
                problem: format!("has {} that the parent's does not", extra.join(", ")),
                valid: Some(format!("a subset of {} (the parent's)", list(parent))),
            });
        }
    }

    fn equals(&mut self, field: &str, child: Option<&str>, want: &str) {
        if child != Some(want) {
            self.errors.push(FieldError {
                field: field.to_owned(),
                value: child.map(|c| format!("{c:?}")),
                problem: "must be parent: a child reaches the operator through its parent (A14)"
                    .into(),
                valid: Some(format!("{want:?}")),
            });
        }
    }
}

/// Whether `child` is within `parent` (the "Subset" table): its name, a
/// subagent path under the parent's (A24), its tools,
/// model, limits and channels, and the A21 caps, which a child cannot raise.
/// Grants are fleetd's check at call time. The model rule is the one for a
/// definition that the parent writes: one of the parent's
/// `children.models`; a forked subsession gets the parent's own model from
/// [`model_for`].
///
/// # Errors
///
/// One [`FieldError`] per field outside the subset, with the child's value
/// and the parent's.
pub fn subset(parent: &Definition, child: &Definition) -> Result<(), Vec<FieldError>> {
    let errors = check(parent, child).errors;
    if errors.is_empty() { Ok(()) } else { Err(errors) }
}

/// Each limit and A21 cap of `child` over its parent's (`limits.*` but
/// `daily_cost`, which a child must set; `children.max_*`), as `(field,
/// the parent's value as TOML)`: a field the child's text leaves out is
/// capped at that value ([`super::subagent::definition`]).
#[must_use]
pub fn over(parent: &Definition, child: &Definition) -> Vec<(String, String)> {
    check(parent, child).over
}

/// [`subset`]'s errors and [`over`]'s fields.
fn check(parent: &Definition, child: &Definition) -> Check {
    let mut c = Check::default();
    let path = ChildPath::parse(&child.name).ok().filter(|p| p.kind() == Kind::Subagent);
    if path.and_then(|p| p.parent()).is_none_or(|p| p.to_string() != parent.name) {
        c.errors.push(FieldError {
            field: "name".into(),
            value: Some(format!("{:?}", child.name)),
            problem: "is not a subagent of the parent's".into(),
            valid: Some(format!("\"{}/<name>\"", parent.name)),
        });
    }
    c.within("tools.enabled", &child.tools.enabled, &parent.tools.enabled);
    if !parent.child_models().contains(&child.model) {
        let models = list(parent.child_models());
        c.errors.push(FieldError {
            field: "model".into(),
            value: Some(format!("{:?}", child.model)),
            problem: "is not in the parent's children.models".into(),
            valid: Some(format!("one of {models}")),
        });
    }
    pins(&mut c, parent, child);
    limits(&mut c, parent, child);
    let (cc, pc) = (&child.children, &parent.children);
    c.at_most("children.max_subsessions", cc.max_subsessions, pc.max_subsessions);
    c.at_most("children.max_subagents", cc.max_subagents, pc.max_subagents);
    // Left out, a child's children.models is its own model: the model
    // check above has said all there is.
    if let Some(models) = &cc.models {
        c.within("children.models", models, parent.child_models());
    }
    let parent_only = ["parent".to_owned()];
    c.within("channels.enabled", &child.channels.enabled, &parent_only);
    c.equals("operator.address", child.operator.address.as_deref(), "parent");
    c
}

/// Each model of the child runs on the upstream its parent pins it to
/// (`Definition::upstream_for`): its own model on `provider.upstream`, its
/// `children.models` on their `children.upstreams` entries.
fn pins(c: &mut Check, parent: &Definition, child: &Definition) {
    let own = std::iter::once((&child.model, "provider.upstream".to_owned()));
    let others = child
        .child_models()
        .iter()
        .filter(|m| **m != child.model)
        .map(|m| (m, format!("children.upstreams.\"{m}\"")));
    // A model the parent does not allow is refused once, by `model` or
    // `children.models`: its pin is moot.
    let allowed = parent.child_models();
    for (model, field) in own.chain(others).filter(|(m, _)| allowed.contains(m)) {
        let (has, want) = (child.upstream_for(model), parent.upstream_for(model));
        if has != want {
            c.errors.push(FieldError {
                field,
                value: Some(format!("{has:?}")),
                problem: format!("is not the upstream the parent pins {model} to"),
                valid: Some(format!("{want:?}")),
            });
        }
    }
}

/// `limits.*`: `daily_cost` set and at most the parent's, every other limit
/// at most the parent's. `budget_resume` is a mode, not an amount: [`resume`].
fn limits(c: &mut Check, parent: &Definition, child: &Definition) {
    let (l, p) = (&child.limits, &parent.limits);
    if let Some(cost) = l.daily_cost {
        c.option("limits.daily_cost", Some(cost), p.daily_cost);
    } else {
        let valid = p.daily_cost.map_or_else(
            || "an amount, for example \"5\"".to_owned(),
            |p| format!("{} (the parent's) or less", p.toml()),
        );
        c.errors.push(FieldError {
            field: "limits.daily_cost".into(),
            value: None,
            problem: "must be set: a child's budget is taken from its parent's (A9)".into(),
            valid: Some(valid),
        });
    }
    c.at_most("limits.tool_output_lines", l.tool_output_lines, p.tool_output_lines);
    c.at_most("limits.tool_output_bytes", l.tool_output_bytes, p.tool_output_bytes);
    c.at_most("limits.blob_threshold", l.blob_threshold, p.blob_threshold);
    c.at_most("limits.disk_alert", l.disk_alert, p.disk_alert);
    c.at_most("limits.envelope_items", l.envelope_items, p.envelope_items);
    c.at_most("limits.envelope_bytes", l.envelope_bytes, p.envelope_bytes);
    c.at_most("limits.handoff_bytes", l.handoff_bytes, p.handoff_bytes);
    c.at_most("limits.state_bytes", l.state_bytes, p.state_bytes);
    c.at_most("limits.search_results", l.search_results, p.search_results);
    c.at_most("limits.poison", l.poison, p.poison);
    c.at_most("limits.fleetd_wait", l.fleetd_wait, p.fleetd_wait);
    c.at_most("limits.model_retries", l.model_retries, p.model_retries);
    c.option("limits.turn_steps", l.turn_steps, p.turn_steps);
    resume(c, &l.budget_resume, &p.budget_resume);
}

/// `limits.budget_resume` (`fleetd/model-proxy.md`, "Budgets"): `"auto"`
/// resumes the path when the budget has room, `"operator"` waits for the
/// operator. A child may be `"auto"` only if its parent is: it spends the
/// parent's budget too, so the parent's wait holds for it. `"operator"` is
/// the default, so a child's text that leaves the field out passes, and
/// nothing is written into it ([`super::subagent::definition`]).
fn resume(c: &mut Check, child: &str, parent: &str) {
    if child == "auto" && parent != "auto" {
        c.errors.push(FieldError {
            field: "limits.budget_resume".into(),
            value: Some(format!("{child:?}")),
            problem: format!("resumes by itself, and the parent's is {parent:?}"),
            valid: Some(format!("{parent:?} (the parent's)")),
        });
    }
}

/// A subsession's `tools.enabled` from the spawn input's `tools`: a subset
/// of the parent's; absent, the parent's without the tools that
/// [`permit_child`] refuses in a subsession.
///
/// # Errors
///
/// The tools that are not in the parent's `tools.enabled`.
pub fn tools_for(parent: &Definition, tools: Option<&[String]>) -> Result<Vec<String>, String> {
    let enabled = &parent.tools.enabled;
    let Some(tools) = tools else {
        let usable = |t: &&String| permit_child(Kind::Subsession, t).is_ok();
        return Ok(enabled.iter().filter(usable).cloned().collect());
    };
    let extra: Vec<&str> =
        tools.iter().filter(|t| !enabled.contains(t)).map(String::as_str).collect();
    if extra.is_empty() {
        Ok(tools.to_vec())
    } else {
        Err(format!(
            "tools {} are not in your tools.enabled. Pick from: {}.",
            extra.join(", "),
            enabled.join(", ")
        ))
    }
}

/// A subsession's reasoning level from the spawn input (A9): `fresh` uses
/// the input's level, or the parent definition's; a `fork` keeps the
/// parent's, since its context and its cache are the parent's.
///
/// # Errors
///
/// A `reasoning` with `fork`.
pub fn reasoning_for(
    parent: &Definition,
    context: ChildContext,
    reasoning: Option<Reasoning>,
) -> Result<Option<Reasoning>, String> {
    match (context, reasoning) {
        (ChildContext::Fork, None) => Ok(None),
        (ChildContext::Fork, Some(_)) => {
            let level = parent.reasoning.map_or_else(|| "none".to_owned(), |r| r.to_string());
            Err(format!(
                "a forked subsession keeps your reasoning level ({level}): its context and \
                 its cache belong to it. Leave reasoning out, or use context fresh."
            ))
        }
        (ChildContext::Fresh, level) => Ok(level.or(parent.reasoning)),
    }
}

/// A subsession's model from the spawn input (A23): `fork` uses the
/// parent's, since the cache and the thinking blocks belong to one model;
/// `fresh` uses `model`, one of the parent's `children.models`, or the
/// first of them.
///
/// # Errors
///
/// A `model` with `fork`; a model that is not in `children.models`.
pub fn model_for(
    parent: &Definition,
    context: ChildContext,
    model: Option<&str>,
) -> Result<String, String> {
    let models = parent.child_models();
    match (context, model) {
        (ChildContext::Fork, None) => Ok(parent.model.clone()),
        (ChildContext::Fork, Some(_)) => Err(format!(
            "a forked subsession uses your model {}: its cache and thinking blocks belong to it. \
             Leave model out, or use context fresh.",
            parent.model
        )),
        (ChildContext::Fresh, Some(m)) if models.iter().any(|x| x == m) => Ok(m.to_owned()),
        (ChildContext::Fresh, None) if !models.is_empty() => Ok(models[0].clone()),
        (ChildContext::Fresh, _) => Err(format!(
            "model {} is not in your children.models. Use one of: {}.",
            model.unwrap_or("(none)"),
            if models.is_empty() {
                "none (children.models is empty)".into()
            } else {
                models.join(", ")
            }
        )),
    }
}

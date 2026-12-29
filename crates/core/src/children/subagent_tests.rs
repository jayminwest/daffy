//! `core/children.md`, "Subagent" and "Parent link": a subagent's
//! definition is its parent's subset with its path for a name, a log's
//! subagents come from `subagent_started`/`subagent_ended`, and a `send`
//! over the link becomes one item, cut at `children.result_max`.

use super::subagent::{Linked, PARENT, definition, link_item, links, running, subagents, unit};
use crate::Timestamp;
use crate::context::tests::{Fx, def_text, parse};
use crate::log::payloads::{SubagentEnded, SubagentStarted};
use crate::log::{EventKind, NewEvent, Source};

fn parent() -> crate::definition::Definition {
    parse(&def_text(
        "[tools]\nenabled = [\"read\", \"bash\", \"send\", \"spawn_subagent\"]\n\
         [limits]\ndaily_cost = \"10\"\n[children]\nmodels = [\"m\"]\nresult_max = 20\n",
    ))
}

const CHILD: &str = r#"
identity = "You lead."
model = "m"
[provider]
upstream = "anthropic"
[tools]
enabled = ["read"]
[limits]
daily_cost = "1"
"#;

#[test]
fn the_definition_is_named_by_its_path_and_takes_the_worktree() {
    let (text, def) = definition(CHILD, &parent(), "lead", Some("/data/children/lead/work"))
        .unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(def.name, "pm/lead");
    assert_eq!(def.tools.workdir, std::path::Path::new("/data/children/lead/work"));
    assert!(text.contains("name = \"pm/lead\""), "{text}");
    // A name in the text is replaced, not trusted.
    let (_, def) = definition(&format!("name = \"other\"\n{CHILD}"), &parent(), "lead", None)
        .unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!((def.name.as_str(), def.tools.workdir.to_str()), ("pm/lead", Some("~")));
    // The defaults: the parent link, and a state file of its own.
    assert_eq!(def.operator.address.as_deref(), Some(PARENT));
    assert_eq!(def.channels.enabled, [PARENT]);
    assert_eq!(def.state.path.file_name().unwrap(), "state-lead.md");
    let own = format!("{CHILD}[state]\npath = \"~/lead.md\"\n");
    let (_, def) = definition(&own, &parent(), "lead", None).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(def.state.path, std::path::Path::new("~/lead.md"));
    assert_eq!(unit("lead"), "daffy-child@lead.service");
}

#[test]
fn a_subagent_on_a_smaller_window_model_carries_its_window_and_thresholds() {
    // core/compaction.md, "Model windows": the child's model sets its own
    // thresholds, and it can pass the window on to its own children.
    let narrow = parse(&def_text(
        "[tools]\nenabled = [\"read\", \"spawn_subagent\"]\n\
         [limits]\ndaily_cost = \"10\"\n\
         [compaction.models]\n\"m\" = 200000\n[children]\nmodels = [\"m\"]\n",
    ));
    let (_, def) = definition(CHILD, &narrow, "lead", None).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!((def.compaction.max_tokens, def.compaction.compact_at), (60_000, 53_400));
    assert_eq!(def.compaction.keep_tokens, 4_000);
    assert!(def.compaction.compact_at < 200_000, "it compacts before the model's window");
    assert_eq!(def.compaction.models.get("m"), Some(&200_000), "its own children get it too");
    assert_eq!(parent().compaction.compact_at, 267_000, "no window: the definition's own");
}

#[test]
fn a_subagents_max_tokens_over_its_models_window_is_refused() {
    let narrow = parse(&def_text(
        "[tools]\nenabled = [\"read\", \"spawn_subagent\"]\n\
         [limits]\ndaily_cost = \"10\"\n\
         [compaction.models]\n\"m\" = 200000\n[children]\nmodels = [\"m\"]\n",
    ));
    let own = format!("{CHILD}[compaction]\nmax_tokens = 300000\n");
    let errors = definition(&own, &narrow, "lead", None).unwrap_err();
    let fields: Vec<&str> = errors.iter().map(|e| e.field.as_str()).collect();
    assert_eq!(fields, ["compaction.max_tokens"], "{errors:?}");
    assert!(errors[0].problem.contains("200000"), "{}", errors[0]);
}

// A limit or cap the child leaves out is its default capped at the
// parent's; one it sets over the parent's is still refused.
#[test]
fn a_default_over_the_parents_value_is_capped_at_it() {
    let tight = parse(&def_text(
        "[tools]\nenabled = [\"read\", \"spawn_subagent\"]\n\
         [limits]\ndaily_cost = \"10\"\npoison = 1\nturn_steps = 10\ntool_output_bytes = \"8KB\"\n\
         fleetd_wait = \"1m\"\ndisk_alert = \"5%\"\n\
         [children]\nmodels = [\"m\"]\nmax_subagents = 1\nmax_subsessions = 2\n",
    ));
    let (text, def) = definition(CHILD, &tight, "lead", None).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!((def.children.max_subagents, def.children.max_subsessions), (1, 2));
    assert_eq!((def.limits.poison, def.limits.turn_steps), (1, Some(10)));
    assert_eq!(def.limits.tool_output_bytes, tight.limits.tool_output_bytes);
    assert_eq!(
        (def.limits.fleetd_wait, def.limits.disk_alert),
        (tight.limits.fleetd_wait, tight.limits.disk_alert)
    );
    assert_eq!(def.limits.tool_output_lines, parent().limits.tool_output_lines, "under: kept");
    assert!(text.contains("max_subagents = 1"), "fleetd checks the same text: {text}");
    let mine = format!("{CHILD}[children]\nmax_subagents = 2\n");
    let errors = definition(&mine, &tight, "lead", None).unwrap_err();
    let fields: Vec<&str> = errors.iter().map(|e| e.field.as_str()).collect();
    assert_eq!(fields, ["children.max_subagents"]);
}

#[test]
fn a_definition_beyond_the_parent_is_refused_by_field() {
    let wide = CHILD.replace(r#"enabled = ["read"]"#, r#"enabled = ["read", "write"]"#);
    let errors = definition(&wide, &parent(), "lead", None).unwrap_err();
    assert!(errors.iter().any(|e| e.field == "tools.enabled"), "{errors:?}");
    let errors = definition("identity = [", &parent(), "lead", None).unwrap_err();
    assert_eq!(errors.len(), 1, "{errors:?}");
    let cli = format!("{CHILD}[operator]\naddress = \"cli\"\n");
    let errors = definition(&cli, &parent(), "lead", None).unwrap_err();
    assert!(errors.iter().any(|e| e.field == "operator.address"), "{errors:?}");
}

#[test]
fn a_child_text_may_resume_by_itself_only_over_a_parent_that_does() {
    let auto = format!("{CHILD}budget_resume = \"auto\"\n");
    let errors = definition(&auto, &parent(), "lead", None).unwrap_err();
    let fields: Vec<&str> = errors.iter().map(|e| e.field.as_str()).collect();
    assert_eq!(fields, ["limits.budget_resume"], "{errors:?}");
    // Over a parent that resumes by itself the text passes, and the mode is
    // not written into one that leaves it out: the default is the stricter.
    let mut quiet = parent();
    quiet.limits.budget_resume = "auto".into();
    let (written, def) =
        definition(&auto, &quiet, "lead", None).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(def.limits.budget_resume, "auto");
    assert!(written.contains("budget_resume = \"auto\""), "{written}");
    let (written, def) =
        definition(CHILD, &quiet, "lead", None).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(def.limits.budget_resume, "operator", "the default");
    assert!(!written.contains("budget_resume"), "{written}");
}

fn started(fx: &mut Fx, name: &str, version: &str) {
    let s = SubagentStarted { name: name.into(), definition: version.into() };
    fx.store.append(NewEvent::new(EventKind::SubagentStarted(s))).unwrap();
}

#[test]
fn the_subagents_of_a_log_and_its_link_addresses() {
    let mut fx = Fx::new();
    assert_eq!(links(fx.store.db(), "pm").unwrap(), [] as [String; 0]);
    started(&mut fx, "lead", "v1");
    fx.clock.advance(std::time::Duration::from_secs(5));
    started(&mut fx, "review", "v1");
    let ended = SubagentEnded { name: "review".into(), reason: "done".into() };
    fx.store.append(NewEvent::new(EventKind::SubagentEnded(ended))).unwrap();
    started(&mut fx, "lead", "v2");
    let all = subagents(fx.store.db()).unwrap();
    let names: Vec<_> = all.iter().map(|s| (s.name.as_str(), s.definition.as_str())).collect();
    assert_eq!(names, [("lead", "v2"), ("review", "v1")]);
    assert!(all[0].started_at < all[1].started_at, "the first start");
    assert_eq!(all[1].ended.as_ref().map(|e| e.1.as_str()), Some("done"));
    assert_eq!(running(fx.store.db()).unwrap(), ["lead"]);
    assert_eq!(links(fx.store.db(), "pm").unwrap(), ["subagent:lead"]);
    assert_eq!(links(fx.store.db(), "pm/lead").unwrap(), [PARENT]);
    assert_eq!(links(fx.store.db(), "pm/sub-4").unwrap(), [] as [String; 0]);
}

#[test]
fn a_subagents_send_is_one_item_cut_at_result_max() {
    let def = parent();
    let now = Timestamp(9_000);
    let lead = vec!["lead".to_owned()];
    let long = "word ".repeat(200);
    let msg = Linked { from: "lead", key: "pm/lead/1/7", step_id: 7, text: &long };
    let item = link_item("pm", &lead, &msg, &def, now).unwrap();
    assert_eq!(item.source, Source::new("subagent:lead"));
    assert_eq!(
        (item.sender.as_deref(), item.dedupe_key.as_str()),
        (Some("pm/lead"), "pm/lead/1/7")
    );
    assert_eq!(item.meta["cut"], true);
    assert_eq!(
        (item.meta["step_id"].as_u64(), item.meta["name"].as_str()),
        (Some(7), Some("lead"))
    );
    assert!(item.body.ends_with("Full message: step 7 of subagent lead's log.]"), "{}", item.body);
    assert!(item.body.len() < long.len());
    let short = Linked { text: "done: see notes.md", ..msg.clone() };
    let item = link_item("pm", &lead, &short, &def, now).unwrap();
    assert_eq!((item.body.as_str(), item.meta.get("cut")), ("done: see notes.md", None));
    // Only a subagent that runs reaches its parent.
    let err = link_item("pm", &[], &short, &def, now).unwrap_err();
    assert!(err.contains("not a subagent of pm"), "{err}");
}

#[test]
fn a_parents_send_reaches_only_its_subagent() {
    let def = parent();
    let msg = Linked { from: "pm", key: "pm/1/9", step_id: 9, text: "rebase first" };
    let item = link_item("pm/lead", &[], &msg, &def, Timestamp(1)).unwrap();
    assert_eq!((item.source, item.sender.as_deref()), (Source::new(PARENT), Some("pm")));
    assert_eq!(item.body, "rebase first");
    let other = Linked { from: "ops", ..msg.clone() };
    assert!(link_item("pm/lead", &[], &other, &def, Timestamp(1)).unwrap_err().contains("parent"));
    assert!(link_item("pm/sub-3", &[], &msg, &def, Timestamp(1)).is_err(), "no link");
}

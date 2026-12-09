//! The effective definition of an agent, a subagent and a subsession,
//! from replica files.

use std::sync::Arc;

use serde_json::json;

use super::*;
use crate::children::ChildContext;
use crate::log::payloads::{
    DefinitionLoaded, EffectPolicy, ModelId, StepKind, StepStarted, ToolCall,
};
use crate::log::{EventKind, NewEvent, StepLink, Store};
use crate::{Clock, FakeClock};

const PARENT: &str = "version = 4\nname = \"pm\"\nidentity = \"i\"\nmodel = \"m\"\n\
    provider.upstream = \"anthropic\"\n\
    tools.enabled = [\"bash\", \"read\", \"spawn_subsession\", \"set_timer\"]\n\
    children.models = [\"m\", \"cheap\"]\nchildren.upstreams = { cheap = \"groq\" }\n";

fn store(data: &Path, path: &str) -> Store {
    let file = replica::file(data, path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
    Store::create(&file, path, clock).unwrap()
}

fn load(log: &mut Store, text: &str) {
    let loaded = DefinitionLoaded { version: definition::version(text), text: text.into() };
    log.append(NewEvent::new(EventKind::DefinitionLoaded(loaded))).unwrap();
}

/// A spawn step of the parent and its `subsession_started`; the step id.
fn spawn(log: &mut Store, context: ChildContext, model: &str, tools: &[&str]) -> Seq {
    let call = ToolCall { model_step: Seq(1), tool_use_id: "t".into() };
    let started = StepStarted {
        kind: StepKind::Tool { name: "spawn_subsession".into(), call },
        input: json!({"task": "review the diff", "context": context}),
        policy: EffectPolicy::Verify,
        attempt: 1,
    };
    let id =
        log.append(NewEvent::new(EventKind::StepStarted(started)).step(StepLink::This)).unwrap();
    let s = SubsessionStarted {
        step_id: id,
        context,
        model: ModelId(model.into()),
        tools: tools.iter().map(|t| (*t).to_owned()).collect(),
        worktree: None,
        unit: format!("daffy-sub-{id}"),
    };
    log.append(NewEvent::new(EventKind::SubsessionStarted(s)).step(StepLink::Of(id))).unwrap();
    id
}

fn subject(path: &str) -> Subject {
    Subject::of(ChildPath::parse(path).unwrap())
}

#[test]
fn an_agents_and_a_subagents_is_the_last_definition_loaded_of_its_own_replica() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(effective(&subject("pm"), dir.path()).unwrap(), None);
    let mut pm = store(dir.path(), "pm");
    load(&mut pm, PARENT);
    let eff = effective(&subject("pm"), dir.path()).unwrap().unwrap();
    assert_eq!((eff.version(), eff.base, eff.narrowed), (Some(4), None, vec![]));
    let lead_text = PARENT.replace("\"pm\"", "\"pm/lead\"").replace("version = 4", "version = 1");
    let mut lead = store(dir.path(), "pm/lead");
    load(&mut lead, &lead_text);
    let eff = effective(&subject("pm/lead"), dir.path()).unwrap().unwrap();
    assert_eq!((eff.def.name.as_str(), eff.version()), ("pm/lead", Some(1)));
}

#[test]
fn a_subsessions_is_its_parents_at_the_spawn_step_narrowed_by_the_spawn() {
    let dir = tempfile::tempdir().unwrap();
    let mut pm = store(dir.path(), "pm");
    load(&mut pm, PARENT);
    let fork = spawn(&mut pm, ChildContext::Fork, "m", &["bash", "read"]);
    let fresh = spawn(&mut pm, ChildContext::Fresh, "cheap", &["read"]);
    load(&mut pm, &PARENT.replace("version = 4", "version = 5"));
    let eff = effective(&subject(&format!("pm/sub-{fork}")), dir.path()).unwrap().unwrap();
    let base = eff.base.clone().unwrap();
    assert_eq!((base.parent.to_string(), base.version), ("pm".to_owned(), Some(4)));
    let fields: Vec<&str> = eff.narrowed.iter().map(|n| n.field).collect();
    assert_eq!(fields, ["tools.enabled"]);
    assert_eq!(eff.narrowed[0].value.as_deref(), Some("[\"bash\", \"read\"]"));
    assert_eq!(eff.def.tools.enabled, ["bash", "read"]);
    assert!(eff.def.identity.contains("review the diff"), "{}", eff.def.identity);
    let eff = effective(&subject(&format!("pm/sub-{fresh}")), dir.path()).unwrap().unwrap();
    let fields: Vec<&str> = eff.narrowed.iter().map(|n| n.field).collect();
    assert_eq!(fields, ["model", "provider.upstream", "tools.enabled"]);
    assert_eq!((eff.def.model.as_str(), eff.def.provider.upstream.as_str()), ("cheap", "groq"));
    assert_eq!(effective(&subject("pm/sub-999"), dir.path()).unwrap(), None);
}

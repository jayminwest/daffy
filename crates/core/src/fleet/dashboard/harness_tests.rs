//! The Harness page's reads against a real store and `fleet.db`.

use serde_json::json;

use super::*;
use crate::Clock as _;
use crate::children::ChildPath;
use crate::context::tests::{Fx, def_text, round};
use crate::fleet::dashboard::fixture::fleet_db;
use crate::fleet::{AgentName, definitions};
use crate::log::StepLink;
use crate::log::payloads::{AgentPaused, HookVerdict, Outcome};

fn effective(text: &str) -> Effective {
    let def = crate::definition::parse(text).unwrap();
    Effective { text: text.to_owned(), def, base: None, narrowed: Vec::new() }
}

fn verdict(fx: &mut Fx, hook: &str, verdict: Verdict, js: Option<PluginRun>) {
    let v = HookVerdict {
        point: HookPoint::PreStep,
        hook: hook.into(),
        verdict,
        reason: format!("{verdict:?}"),
        error: None,
        duration_ms: 3,
        replaced_hash: None,
        js,
    };
    fx.append(EventKind::HookVerdict(v), StepLink::None);
}

#[test]
fn the_view_has_the_versions_the_hooks_with_their_verdicts_and_the_pause() {
    let mut fx = Fx::new();
    let dir = tempfile::tempdir().unwrap();
    let mut db = fleet_db(dir.path());
    let hooks = "[[hooks.pre_step]]\nname = \"guard\"\ncmd = [\"/bin/guard\"]\n\
                 [[hooks.pre_step]]\nname = \"quiet\"\ncmd = [\"/bin/quiet\"]\n";
    let text = format!("version = 2\n{}", def_text(hooks));
    let pm = AgentName::parse("pm").unwrap();
    definitions::add(&mut db, pm.clone(), &def_text(""), "t", "").unwrap();
    for n in 2..=3 {
        definitions::save(
            &mut db,
            pm.clone(),
            &format!("max_tokens = {n}000\n{}", def_text("")),
            "t",
            "",
        )
        .unwrap();
    }
    verdict(&mut fx, "guard", Verdict::Block, None);
    let run = PluginRun {
        source: crate::Hash::of(b"x"),
        runtime: "rt".into(),
        logs: "out: hi".into(),
        duration_ms: 2,
    };
    verdict(&mut fx, "guard", Verdict::Allow, Some(run.clone()));
    let paused = AgentPaused { by: PauseBy::Operator, reason: "look".into() };
    fx.append(EventKind::AgentPaused(paused), StepLink::None);
    let subject = Subject::of(ChildPath::from(&pm));
    let now = fx.clock.now();
    let v =
        harness_view(&fx.store, db.db(), &subject, &effective(&text), Some(Status::Paused), now)
            .unwrap();
    assert_eq!((v.running, v.latest), (Some(2), Some(3)));
    assert_eq!((v.status, v.replication, v.starts), (Some(Status::Paused), None, 0));
    let pause = v.pause.unwrap();
    assert_eq!((pause.by.as_str(), pause.reason.as_str()), ("operator", "look"));
    let names: Vec<&str> = v.hooks.iter().map(|h| h.name.as_str()).collect();
    assert_eq!(names, ["guard", "quiet"]);
    let guard = &v.hooks[0];
    assert_eq!(guard.table["cmd"], json!(["/bin/guard"]));
    assert_eq!(guard.last.as_ref().map(|l| l.verdict), Some(Verdict::Allow));
    assert_eq!(guard.last.as_ref().and_then(|l| l.js.clone()), Some(run), "the JS run");
    assert_eq!(guard.day.get("block"), Some(&1));
    assert_eq!(guard.day.get("allow"), Some(&1));
    assert_eq!(v.hooks[1].last, None);
    assert_eq!(v.last_gate.map(|g| (g.hook, g.verdict)), Some(("guard".into(), Verdict::Block)));
    assert_eq!(v.poisoned, []);
}

#[test]
fn turn_steps_counts_the_steps_of_the_current_or_last_turn() {
    let mut fx = Fx::new();
    let dir = tempfile::tempdir().unwrap();
    let db = fleet_db(dir.path());
    let subject = Subject::of(ChildPath::parse("pm").unwrap());
    let eff = effective(&def_text("[limits]\nturn_steps = 40\n"));
    let steps = |fx: &Fx| {
        harness_view(&fx.store, db.db(), &subject, &eff, None, fx.clock.now()).unwrap().turn_steps
    };
    assert_eq!(steps(&fx), 0);
    round(&mut fx, 1);
    round(&mut fx, 2);
    assert_eq!(steps(&fx), 4, "two model steps that asked for a tool, two tool steps");
    fx.model(Outcome::Ok, json!([{"type": "text", "text": "done"}]));
    assert_eq!(steps(&fx), 5, "the turn ended: its steps stay until the next one");
    round(&mut fx, 3);
    assert_eq!(steps(&fx), 2);
    let v = harness_view(&fx.store, db.db(), &subject, &eff, None, fx.clock.now()).unwrap();
    assert_eq!((v.turn_limit, v.latest, v.pause), (Some(40), None, None));
}

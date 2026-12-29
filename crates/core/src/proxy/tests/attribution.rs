//! A child's calls (M7, A10): a path's sum holds its descendants' calls,
//! and a child's call is refused by a hold or a budget of an ancestor.

use super::*;

/// A replica of child `path` that loaded `text` and has a model step for
/// `bytes`, replicated: the replica and the step.
pub(super) fn child(fx: &Fx, path: &str, text: &str, bytes: &[u8]) -> (Replica, Seq, TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let parent = crate::children::ChildPath::parse(path).unwrap().parent().unwrap().to_string();
    let db = dir.path().join("agent.db");
    let mut log = Store::create_child(&db, path, &parent, fx.clock.clone()).unwrap();
    let e = DefinitionLoaded { version: "v".into(), text: text.into() };
    log.append(NewEvent::new(EventKind::DefinitionLoaded(e))).unwrap();
    let input = ModelInput {
        model: ModelId("m4".into()),
        reasoning: None,
        request_hash: Hash::of(bytes),
        bytes: bytes.len() as u64,
    };
    let s = StepStarted {
        kind: StepKind::Model,
        input: serde_json::to_value(input).unwrap(),
        policy: EffectPolicy::Rerun,
        attempt: 1,
    };
    let step = log.append(NewEvent::new(EventKind::StepStarted(s)).step(StepLink::This)).unwrap();
    let mut replica = Replica::create(&dir.path().join("r.db"), 1, fx.clock.clone()).unwrap();
    let push = batch(&log, &After::start(), 1 << 20).unwrap();
    replica.accept(path, &push).unwrap();
    (replica, step, dir)
}

/// Checks 4-6 of a call of `path` on its replica `r`.
pub(super) fn check_as(
    fx: &Fx,
    r: &mut Replica,
    path: &str,
    step: Seq,
    bytes: &[u8],
) -> Result<Checked, Stop> {
    check(fx.fleet.db(), r.store().db(), &super::of(path, step, bytes), None, bytes, fx.clock.now())
}

const CHILD: &str = "name = \"lead\"\nidentity = \"x\"\nmodel = \"m4\"\nmax_tokens = 1000\n\
                     provider.upstream = \"anthropic\"\n";

#[test]
fn a_path_sums_its_descendants_and_no_other_agent() {
    let mut fx = fx();
    fx.spend("pm", 1.0);
    fx.spend("pm/sub-3", 2.0);
    fx.spend("pm/lead", 0.5);
    fx.spend("pm/lead/sub-9", 0.25);
    fx.spend("pmx", 8.0);
    let now = fx.clock.now();
    let spent = |p| calls::spent(fx.fleet.db(), Some(p), now).unwrap();
    assert_eq!(spent("pm"), 3_750_000);
    assert_eq!(spent("pm/lead"), 750_000);
    assert_eq!(spent("pm/sub-3"), 2_000_000);
    assert_eq!(spent("pmx"), 8_000_000);
    let rows: Vec<String> = {
        let mut stmt = fx.fleet.db().prepare("SELECT agent FROM model_calls ORDER BY id").unwrap();
        stmt.query_map([], |r| r.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
    };
    assert_eq!(rows, ["pm", "pm/sub-3", "pm/lead", "pm/lead/sub-9", "pmx"]);
}

#[test]
fn a_childs_spend_counts_under_its_parent_and_the_parents_budget_stops_it() {
    let mut fx = fx();
    let name = AgentName::parse("pm").unwrap();
    definitions::add(&mut fx.fleet, &name, DEF, "operator", "").unwrap();
    let bytes = body("m4", 1000);
    let (mut lead, step, _dir) = child(&fx, "pm/lead", CHILD, &bytes);
    check_as(&fx, &mut lead, "pm/lead", step, &bytes).unwrap();
    fx.spend("pm/sub-3", 5.25);
    // The parent's own call: its sum holds the subsession's.
    let own = fx.started(&bytes);
    fx.sync();
    let r = refused(fx.check(own, &bytes));
    assert!(r.message.contains("agent pm spent $5.25"), "{r:?}");
    // The child's call: refused by the parent's budget, which it names.
    let r = refused(check_as(&fx, &mut lead, "pm/lead", step, &bytes));
    assert_eq!(r.code, Code::Budget);
    assert!(
        r.message.starts_with("budget: agent pm, an ancestor of pm/lead, spent $5.25 in the last 24 h. limits.daily_cost is $5.00."),
        "{r:?}"
    );
}

#[test]
fn a_childs_own_budget_refuses_it_and_not_its_parent() {
    let mut fx = fx();
    let bytes = body("m4", 1000);
    let capped = format!("{CHILD}[limits]\ndaily_cost = \"1\"\n");
    let (mut lead, step, _dir) = child(&fx, "pm/lead", &capped, &bytes);
    fx.spend("pm/lead/sub-1", 1.0);
    let r = refused(check_as(&fx, &mut lead, "pm/lead", step, &bytes));
    assert!(r.message.starts_with("budget: agent pm/lead spent $1.00"), "{r:?}");
    let own = fx.started(&bytes);
    fx.sync();
    fx.check(own, &bytes).unwrap();
}

#[test]
fn a_hold_of_an_ancestor_refuses_its_descendants_only() {
    let fx = fx();
    fx.fleet.db().execute("INSERT INTO holds VALUES ('pm', 1, 'too chatty')", []).unwrap();
    for path in ["pm/sub-3", "pm/lead", "pm/lead/sub-4"] {
        let Err(Stop::Refused(r)) = gate(fx.fleet.db(), path) else { panic!("{path}") };
        assert_eq!(r.code, Code::AgentStopped);
        assert!(
            r.message.contains(&format!("agent pm, an ancestor of {path} (too chatty)")),
            "{r:?}"
        );
    }
    assert_eq!(gate(fx.fleet.db(), "pmx"), Ok(()));
}

#[test]
fn a_fresh_subsession_on_another_upstream_passes_on_its_own_pin() {
    let fx = fx();
    let parent = format!(
        "{DEF}[children]\nmodels = [\"m4\", \"cheap\"]\nupstreams = {{ cheap = \"deepinfra/fp8\" }}\n"
    );
    let spawn = crate::children::Spawn {
        parent: "pm",
        step_id: Seq(3),
        task: "t",
        context: crate::children::ChildContext::Fresh,
        model: "cheap",
        reasoning: None,
    };
    let text = crate::children::subsession::definition(&parent, &spawn, &[], None).unwrap();
    let pinned = |upstream: &str| {
        let b = json!({"model": "cheap", "max_tokens": 1000, "stream": true,
                       "provider": {"order": [upstream], "allow_fallbacks": false}});
        serde_json::to_vec(&b).unwrap()
    };
    let bytes = pinned("deepinfra/fp8");
    let (mut sub, step, _dir) = child(&fx, "pm/sub-3", &text, &bytes);
    check_as(&fx, &mut sub, "pm/sub-3", step, &bytes).unwrap();
    // The parent's own upstream is not the child model's.
    let bytes = pinned("anthropic");
    let (mut sub, step, _dir) = child(&fx, "pm/sub-4", &text, &bytes);
    let r = refused(check_as(&fx, &mut sub, "pm/sub-4", step, &bytes));
    assert_eq!(r.code, Code::Upstream, "{r:?}");
}

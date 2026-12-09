//! A subtree is its descendants (daffy-215b1a): the range
//! `[p || '/', p || '0')` that `acks::open`, `children::list` and
//! `status::usage` read now holds the rows a `substr()` prefix match read,
//! so a name that only shares letters (`pm2`, `pm/child2`) stays out.

use super::*;
use crate::fleet::supervision::acks;
use crate::fleet::supervision::children::list;
use crate::fleet::supervision::status::usage;
use crate::log::payloads::SubagentStarted;

/// A replica of `log` at `p` under `f.dir`.
fn replicate_at(f: &Fx, log: &Store, p: &str) {
    let file = crate::replica::file(f.dir.path(), p);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let mut fresh = Replica::create(&file, 1, f.clock.clone()).unwrap();
    fresh.accept(p, &batch(log, &After::start(), 1 << 20).unwrap()).unwrap();
}

/// A call of `agent` costing `cost`, started now: `usage` reads the last day.
fn call(f: &Fx, agent: &str, cost: i64) {
    f.db.db()
        .execute(
            "INSERT INTO model_calls (agent, step_id, started_at, model, request_hash, bytes,
                                      cost_micros)
             VALUES (?1, 1, ?3, 'm', 'h', 1, ?2)",
            rusqlite::params![agent, cost, f.clock.now().as_millis()],
        )
        .unwrap();
}

/// `pm` with the subagent `pm/child` and calls of `pm/child`, of its own
/// child, and of the two paths that only share letters with it.
fn pm_with_a_child() -> Fx {
    let mut f = fx(&["pm"]);
    f.db.migrate(&[BASE, definitions::SCHEMA, SCHEMA, crate::proxy::SCHEMA]).unwrap();
    let clock: Arc<dyn Clock> = f.clock.clone();
    let file = f.dir.path().join("pm.agent.db");
    let mut pm = Store::create(&file, "pm", clock).unwrap();
    let lead = SubagentStarted { name: "child".into(), definition: "1".into() };
    pm.append(NewEvent::new(EventKind::SubagentStarted(lead))).unwrap();
    replicate_at(&f, &pm, "pm");
    let cases = [("pm/child", 1), ("pm/child/deep", 10), ("pm/child2", 100), ("pm2", 1_000)];
    for (agent, cost) in cases {
        call(&f, agent, cost);
    }
    f
}

#[test]
fn a_child_sums_its_descendants_and_no_path_that_shares_its_letters() {
    let f = pm_with_a_child();
    let rows = list(f.dir.path(), f.db.db(), &name("pm"), None).unwrap();
    let costs: Vec<_> = rows.iter().map(|c| (c.path.to_string(), c.cost_micros)).collect();
    assert_eq!(costs, [("pm/child".to_owned(), 11)], "pm/child and pm/child/deep, not pm/child2");
    let now = f.clock.now();
    assert_eq!(usage(f.db.db(), "pm", now).unwrap().cost_micros, 111, "every descendant, not pm2");
    assert_eq!(usage(f.db.db(), "pm/child", now).unwrap().cost_micros, 11, "not pm/child2");
    assert_eq!(usage(f.db.db(), "pm/child2", now).unwrap().cost_micros, 100, "the leaf alone");
}

#[test]
fn an_agents_alerts_are_its_own_and_its_childrens_not_a_lookalikes() {
    let mut f = fx(&["pm"]);
    let cases = [("pm", "budget"), ("pm/child", "paused"), ("pm/child2", "disk_low")];
    for (agent, code) in cases {
        alerts::raise(&mut f.db, Some(agent), code, "t").unwrap();
    }
    alerts::raise(&mut f.db, Some("pm2"), "agent_down", "t").unwrap();
    let open_for = |a: Option<&str>| -> Vec<Option<String>> {
        acks::open(f.db.db(), a).unwrap().into_iter().map(|o| o.agent).collect()
    };
    assert_eq!(
        open_for(Some("pm/child")),
        [Some("pm/child".to_owned())],
        "pm/child2 is not under pm/child"
    );
    assert_eq!(open_for(Some("pm")).len(), 3, "pm, pm/child and pm/child2: not pm2");
    assert_eq!(open_for(None).len(), 4, "NULL opens every agent's alert");
}

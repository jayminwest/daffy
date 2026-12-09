//! `daffy restore` and `daffy replica rebuild` against a real fleetd, with
//! a replica file as an agent's pushes leave it (`agentd/replication.md`).

use std::sync::Arc;

use daffy_core::log::payloads::{AgentResumed, DefinitionLoaded, PauseBy};
use daffy_core::log::{EventKind, NewEvent, Store};
use daffy_core::replica::{self, After, Replica, batch};
use daffy_core::{FakeClock, Seq};

use super::def::{Fleet, PM};
use super::{json, path};
use crate::output::exit;

/// `pm`'s replica: a `definition_loaded` of v1, then an event.
fn replicate(f: &Fleet) -> Seq {
    let clock = Arc::new(FakeClock::default());
    let mut log = Store::create(&f.dir.path().join("pm.db"), "pm", clock.clone()).unwrap();
    let text = format!("{PM}version = 1\n");
    let loaded = DefinitionLoaded { version: "v1".into(), text };
    log.append(NewEvent::new(EventKind::DefinitionLoaded(loaded))).unwrap();
    let resumed = EventKind::AgentResumed(AgentResumed { by: PauseBy::Operator });
    log.append(NewEvent::new(resumed)).unwrap();
    let file = replica::file(f.data(), "pm");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let mut replica = Replica::create(&file, 1, clock).unwrap();
    replica.accept("pm", &batch(&log, &After::start(), 1 << 20).unwrap()).unwrap();
    log.last_seq().unwrap()
}

#[test]
fn restore_bumps_the_epoch_and_rebuild_empties_the_replica() {
    let f = Fleet::start();
    f.daffy(&["def", "add", "pm", path(&f.file("pm.toml", PM))]);
    let r = f.daffy(&["restore", "pm"]);
    assert_eq!(r.code, exit::NOT_FOUND, "{}", r.err);
    assert!(r.err.contains("fleetd has no replica of pm"), "{}", r.err);

    let last = replicate(&f);
    let r = f.daffy(&["def", "log", "pm"]);
    assert_eq!(r.out, "v1  2026-01-01 00:00 +00:00  operator  (running)\n");
    let r = f.daffy(&["restore", "pm"]);
    assert_eq!(r.code, exit::OK, "{}", r.err);
    let held =
        format!("epoch 2: the replica holds seq 1 to {} (2026-01-01 00:00 +00:00)", last.get());
    assert!(r.out.starts_with(&held), "{}", r.out);
    assert!(r.out.contains("run sudo daffy-restore on pm's VM"), "{}", r.out);

    let r = f.daffy(&["replica", "rebuild", "pm"]);
    assert_eq!(r.out, "epoch 2: the replica is empty; pm sends its log again\n", "{}", r.err);
    let doc = json(&f.daffy(&["--json", "replica", "rebuild", "pm"]));
    assert_eq!(
        (doc["command"].as_str(), doc["epoch"].as_u64()),
        (Some("replica rebuild"), Some(2))
    );
    let doc = json(&f.daffy(&["--json", "def", "log", "pm"]));
    assert_eq!(doc["running"], serde_json::Value::Null);
}

use daffy_core::children::{End, Outcome, result_item};
use daffy_core::definition::{Definition, parse};
use daffy_core::log::{Event, EventKind, Source};
use daffy_core::{Seq, Timestamp};
use serde_json::{Value as Json, json};

use super::{Children, Ctx};
use crate::script::DEFINITION;
use crate::units::Units;

const UNIT: &str = "daffy-sub-1";

fn of<T: serde::de::DeserializeOwned>(j: Json) -> T {
    serde_json::from_value(j).unwrap()
}

/// Subsession 1's start, its spawn step `Poisoned` if `poisoned`, then its
/// `lost` item that names no step.
fn events(def: &Definition, poisoned: bool) -> Vec<Event> {
    let started = of(json!({
        "step_id": 1, "context": "fork", "model": "m", "tools": [], "unit": UNIT,
    }));
    let outcome = Outcome {
        end: End::Lost { last_step: None },
        started_at: Timestamp(0),
        ended_at: Timestamp(0),
        steps: 0,
        cost_micros: 0,
        worktree: None,
        model: String::new(),
    };
    let item = result_item(Seq(1), &outcome, def);
    let poison = EventKind::StepCompleted(of(json!({
        "outcome": "poisoned",
        "output": {"type": "tool", "text": "not run", "is_error": true},
        "duration_ms": 0,
        "verified": false,
    })));
    let mut kinds = vec![EventKind::SubsessionStarted(started)];
    kinds.extend(poisoned.then_some(poison));
    kinds.push(EventKind::InboxReceived(item));
    kinds
        .into_iter()
        .zip(1..)
        .map(|(kind, seq)| Event {
            seq: Seq(seq),
            ts: Timestamp(0),
            kind,
            source: Source::agentd(),
            step_id: Some(Seq(1)),
        })
        .collect()
}

/// The checks after a stop, with subsession 1's directory gone and no
/// fleetd, its unit started once and armed with `armed`, or never started
/// (`started` false).
fn errors_of(armed: Option<&str>, started: bool, poisoned: bool) -> Vec<String> {
    let root = tempfile::tempdir().unwrap();
    let units = Units { dir: root.path().join("units") };
    std::fs::create_dir_all(units.of(UNIT)).unwrap();
    if started {
        std::fs::write(units.of(UNIT).join(agentd::processes::STARTS), "start\n").unwrap();
    }
    if let Some(a) = armed {
        std::fs::write(units.of(UNIT).join(agentd::processes::ARMED), a).unwrap();
    }
    let def = parse(DEFINITION).unwrap();
    let cx = Ctx { root: root.path(), units: &units, def: &def, replicas: None, wrong: None };
    let mut errors = Vec::new();
    Children::default().check(&cx, &events(&def, poisoned), false, &mut errors);
    errors
}

fn errors(armed: Option<&str>) -> Vec<String> {
    errors_of(armed, true, false)
}

// Seed 99991 (daffy-16fd): a kill at the subsession's first commit leaves
// its directory with no log, which agentd removes at once.
#[test]
fn a_subsession_killed_at_its_first_commit_needs_no_replica() {
    for armed in ["before_commit:1", "after_commit:1"] {
        assert_eq!(errors(Some(armed)), Vec::<String>::new(), "{armed}");
    }
}

#[test]
fn a_gone_directory_with_no_replica_of_a_log_that_had_events_fails_invariant_6() {
    for armed in [Some("before_commit:2"), Some("after_commit:2"), Some("before_effect:1")] {
        let found = errors(armed).join("\n");
        assert!(
            found.contains("children invariant 6: its directory is gone"),
            "{armed:?}: {found}"
        );
    }
}

#[test]
fn a_lost_subsession_whose_process_was_never_killed_fails() {
    let found = errors(None).join("\n");
    assert!(found.contains("children invariant 6: its directory is gone"), "{found}");
}

// Seed 257985253075172 (daffy-16fd): three kills of agentd in a spawn step
// after its subsession_started poison it before the unit starts.
#[test]
fn a_subsession_whose_spawn_was_poisoned_before_its_unit_started_needs_no_replica() {
    assert_eq!(errors_of(None, false, true), Vec::<String>::new());
}

#[test]
fn a_lost_subsession_whose_unit_never_started_without_a_poison_fails() {
    for (started, poisoned) in [(false, false), (true, true)] {
        let found = errors_of(None, started, poisoned).join("\n");
        assert!(found.contains("children invariant 6"), "{started} {poisoned}: {found}");
    }
}

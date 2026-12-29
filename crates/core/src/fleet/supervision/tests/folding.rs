//! A descendant's budget alert folds into its ancestor's (`fleetd/
//! supervision.md`, "Alerts to the operator"; daffy-aaf7d5): one cap is one
//! alert, while a child's own cap with no ancestor alert open still
//! surfaces, and a path that is no ancestor (`pm-2` of `pm`) never folds.

use std::time::Duration;

use super::{Fx, fx};
use crate::Clock;
use crate::Seq;
use crate::fleet::Actor;
use crate::fleet::supervision::acks;
use crate::fleet::supervision::alerts::{self, State};
use crate::fleet::supervision::folding;

/// `supervision.alert_quiet`'s default.
const QUIET: Duration = Duration::from_mins(10);

fn folded(f: &Fx, agent: &str, code: &str) -> bool {
    folding::folded(f.db.db(), agent, code, QUIET, f.clock.now()).unwrap()
}

#[test]
fn a_descendants_budget_alert_folds_into_an_open_ancestors() {
    let mut f = fx(&[]);
    alerts::raise(&mut f.db, Some("pm"), "budget", "agent pm spent $5").unwrap();
    assert!(folded(&f, "pm/lead", "budget"), "a direct child folds");
    assert!(folded(&f, "pm/lead/sub-7", "budget"), "a grandchild folds");
    assert!(folded(&f, "pm/sub-3", "budget"), "a subsession folds");
    assert!(!folded(&f, "pm", "budget"), "the ancestor's own alert is the fold");
}

#[test]
fn an_acked_ancestor_alert_folds_nothing() {
    let mut f = fx(&[]);
    let seq = alerts::raise(&mut f.db, Some("pm"), "budget", "over").unwrap();
    acks::ack(&mut f.db, &[seq], &Actor::Operator, "handled").unwrap();
    assert!(!folded(&f, "pm/lead", "budget"), "the operator already has it");
}

#[test]
fn an_ancestors_push_folds_a_descendant_only_until_quiet_passes() {
    let mut f = fx(&[]);
    let seq = alerts::raise(&mut f.db, Some("pm"), "budget", "over").unwrap();
    let due = alerts::next(f.db.db(), QUIET, f.clock.now()).unwrap().unwrap();
    assert_eq!(due.seq, seq);
    alerts::done(&mut f.db, &due).unwrap();
    acks::ack(&mut f.db, &[seq], &Actor::Operator, "handled").unwrap();
    assert!(folded(&f, "pm/lead", "budget"), "pushed a moment ago");
    f.clock.advance(QUIET);
    assert!(!folded(&f, "pm/lead", "budget"), "that push is old");
}

#[test]
fn an_independent_childs_own_budget_alert_is_not_folded() {
    let mut f = fx(&[]);
    let seq = alerts::raise(&mut f.db, Some("pm/lead"), "budget", "own cap").unwrap();
    assert!(!folded(&f, "pm/lead/sub-7", "budget"), "no ancestor alert is open");
    let b = alerts::batch(f.db.db(), QUIET, f.clock.now()).unwrap().unwrap();
    assert_eq!(b.push.as_ref().map(|d| d.seq), Some(seq), "its own cap surfaces");
    alerts::done_batch(&mut f.db, &b).unwrap();
    let sent = alerts::deliveries(f.db.db(), Seq(0)).unwrap();
    assert_eq!(sent[&seq].state, State::Pushed);
}

#[test]
fn a_childs_budget_row_is_quiet_while_its_ancestors_is_open() {
    let mut f = fx(&[]);
    let pm = alerts::raise(&mut f.db, Some("pm"), "budget", "over").unwrap();
    let lead = alerts::raise(&mut f.db, Some("pm/lead"), "budget", "own cap").unwrap();
    let b = alerts::batch(f.db.db(), QUIET, f.clock.now()).unwrap().unwrap();
    assert_eq!(b.push.as_ref().map(|d| d.seq), Some(pm), "the ancestor's alert is the push");
    assert!(b.rows.iter().any(|d| d.seq == lead && !d.push), "the child's folds into it");
    alerts::done_batch(&mut f.db, &b).unwrap();
    let sent = alerts::deliveries(f.db.db(), Seq(0)).unwrap();
    assert_eq!((sent[&pm].state, sent[&lead].state), (State::Pushed, State::Quiet));
}

#[test]
fn a_descendants_other_alerts_do_not_fold() {
    let mut f = fx(&[]);
    alerts::raise(&mut f.db, Some("pm"), "budget", "over").unwrap();
    assert!(!folded(&f, "pm/lead", "channel_down"), "another code is its own alert");
    assert!(!folded(&f, "pm/lead", "provider_down"));
    assert!(!folded(&f, "pm/lead", "paused"));
    assert!(folded(&f, "pm/lead", "budget"), "sanity: the budget code does fold");
}

#[test]
fn an_unrelated_agents_budget_alert_does_not_fold() {
    let mut f = fx(&[]);
    alerts::raise(&mut f.db, Some("pm"), "budget", "over").unwrap();
    assert!(!folded(&f, "pm-2", "budget"), "`pm-2` is no child of `pm`");
    assert!(!folded(&f, "pmx", "budget"));
    assert!(!folded(&f, "other", "budget"));
}

#[test]
fn a_grandchild_folds_into_the_topmost_open_ancestors_fold() {
    let mut f = fx(&[]);
    alerts::raise(&mut f.db, Some("pm"), "budget", "the agent's cap").unwrap();
    alerts::raise(&mut f.db, Some("pm/lead"), "budget", "the subagent's cap").unwrap();
    let open = ["pm", "pm/lead"];
    let has = |a: &str| open.contains(&a);
    assert_eq!(folding::topmost("pm/lead/sub-7", &has), Some("pm"));
    assert_eq!(folding::topmost("pm/lead", &has), Some("pm"));
    assert_eq!(folding::topmost("pm", &has), None);
    assert_eq!(folding::topmost("pm-2", &has), None);
}

#[test]
fn the_path_whose_cap_refused_is_an_ancestors_when_it_is_one() {
    assert_eq!(folding::ancestor_cap("pm/lead", Some("pm")), Some("pm"));
    assert_eq!(folding::ancestor_cap("pm/lead/sub-7", Some("pm")), Some("pm"));
    assert_eq!(folding::ancestor_cap("pm/lead/sub-7", Some("pm/lead")), Some("pm/lead"));
    assert_eq!(folding::ancestor_cap("pm/lead", Some("pm/lead")), None, "its own cap");
    assert_eq!(folding::ancestor_cap("pm", Some("pm")), None, "an agent's own cap");
    assert_eq!(folding::ancestor_cap("pm-2", Some("pm")), None, "no ancestor");
    assert_eq!(folding::ancestor_cap("pm/lead", None), None, "the fleet budget");
}

#[test]
fn only_the_budget_codes_fold() {
    assert!(folding::folds("budget") && folding::folds("fleet_budget"));
    assert!(!folding::folds("channel_down") && !folding::folds("provider_down"));
    assert_eq!(folding::ancestors("pm/lead/sub-7").collect::<Vec<_>>(), ["pm/lead", "pm"]);
    assert_eq!(folding::ancestors("pm").count(), 0);
    assert_eq!(folding::ancestors("pm-2").count(), 0);
}

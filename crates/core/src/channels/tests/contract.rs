//! The contract suite against the fake medium: a good adapter passes, and
//! each broken adapter fails the check for its fault.

use super::super::contract::run;
use super::{Faults, Fx};

#[test]
fn a_fake_adapter_with_threads_passes_the_contract() {
    let failures = run(|| Fx::slack(Faults::default()));
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn a_fake_adapter_with_no_threads_passes_the_contract() {
    let failures =
        run(|| Fx::new("agent", false, Faults::default(), "channels.enabled = [\"agent\"]"));
    assert!(failures.is_empty(), "{failures:#?}");
}

/// The checks that `faults` fails, by their spec test names.
fn failed(faults: Faults) -> Vec<String> {
    run(|| Fx::slack(faults))
}

fn assert_fails(faults: Faults, check: &str) {
    let failures = failed(faults);
    assert!(failures.iter().any(|f| f.starts_with(check)), "{check} not in {failures:#?}");
}

#[test]
fn an_adapter_with_no_stable_dedupe_key_fails_the_dedupe_checks() {
    let faults = Faults::FreshKeys;
    assert_fails(faults, "same inbound message twice gives one item");
    assert_fails(faults, "kill before the receipt, restart and resend give one item");
}

#[test]
fn an_adapter_that_takes_the_sender_from_the_text_fails() {
    let faults = Faults::SenderFromText;
    assert_eq!(
        failed(faults),
        [
            "an item's sender is the medium's sender id: the item's sender is Some(\"someone-else\"), not \"S1\""
        ]
    );
}

#[test]
fn an_adapter_whose_verify_cannot_see_its_messages_fails_the_rerun_checks() {
    let faults = Faults::BlindVerify;
    assert_fails(faults, "a send that reruns with the same step_id gives one message");
    assert_fails(faults, "a kill after the medium accepts gives Ok verified");
}

#[test]
fn an_adapter_that_drops_the_thread_fails() {
    let faults = Faults::DropThread;
    assert_fails(faults, "a send to the source of an item in a thread replies in the thread");
}

#[test]
fn an_adapter_whose_meta_fails_its_meta_schema_fails() {
    let faults = Faults::BadMeta;
    let failures = failed(faults);
    assert_eq!(failures.len(), 8, "{failures:#?}");
    assert!(
        failures[0].ends_with("meta fails meta_schema: field ts is missing: expected string"),
        "{failures:#?}"
    );
}

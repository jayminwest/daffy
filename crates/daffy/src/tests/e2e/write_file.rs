//! A `cli` item asks for a file; the agent writes it, and each step is in the log in order.

use super::Scenario;

/// The seq order of the first event of each kind in `kinds`.
fn first_seqs(m: &Scenario, kinds: &[&str]) -> Vec<u64> {
    let events = m.events();
    kinds
        .iter()
        .map(|k| {
            events
                .iter()
                .find(|e| e.kind.name() == *k)
                .unwrap_or_else(|| panic!("no {k} in the log"))
                .seq
                .get()
        })
        .collect()
}

// spec/milestones.md M0 done-when 1.
#[test]
fn cli_write_hello_to_a_txt_writes_the_file_and_logs_each_step_in_order() {
    let mut m = Scenario::new("write_hello", "");
    m.send("write hello to a.txt");
    let did = m.settle();
    assert!(did.contains(&"run_tools"), "{did:?}");
    let text = std::fs::read_to_string(m.home().join("a.txt")).unwrap();
    assert!(text.contains("hello"), "{text:?}");
    let seqs =
        first_seqs(&m, &["inbox_received", "inbox_delivered", "step_started", "step_completed"]);
    assert!(seqs.is_sorted() && seqs.windows(2).all(|w| w[0] < w[1]), "{seqs:?}");
    m.finish();
}

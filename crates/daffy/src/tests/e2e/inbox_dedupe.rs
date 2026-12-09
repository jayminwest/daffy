//! An item sent twice with one dedupe key is received once (R15).

use daffy_core::control::Request;

use super::Scenario;
use crate::client::Client;
use crate::tests::opts;

// spec/milestones.md M0 done-when 4.
#[test]
fn one_item_sent_twice_with_one_dedupe_key_is_received_once() {
    let mut m = Scenario::new("inbox_dedupe", "");
    let client = Client::new(&m.root, opts());
    let req = Request::Send { id: "same-key".into(), text: "Reply with the word ok.".into() };
    let first = client.seq(&req).unwrap();
    let second = client.seq(&req).unwrap();
    assert_eq!(first, second, "the second send answers the first seq");
    let received = m.events().iter().filter(|e| e.kind.name() == "inbox_received").count();
    assert_eq!(received, 1);
    m.settle();
    assert_eq!(m.envelopes().len(), 1);
    m.finish();
}

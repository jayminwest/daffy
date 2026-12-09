//! Items that arrive during one step go together in the next envelope.

use std::sync::{Arc, Mutex};

use daffy_core::control::Request;
use daffy_core::log::EventKind;

use super::{During, Scenario};
use crate::client::Client;
use crate::tests::opts;

// spec/milestones.md M0 done-when 3.
#[test]
fn two_items_that_arrive_during_one_step_share_the_next_envelope() {
    let mut m = Scenario::wrapped("batched_delivery", "", |inner, data| {
        let client = Client::new(data, opts());
        Arc::new(During {
            inner,
            before: move |n| {
                if n == 1 {
                    for (id, text) in [("i1", "say one, in text"), ("i2", "say two, in text")] {
                        let req = Request::Send { id: id.into(), text: text.into() };
                        client.seq(&req).unwrap();
                    }
                }
            },
            calls: Mutex::default(),
        })
    });
    m.send("Reply with the word ok, in text. Do not call a tool.");
    m.settle();
    let delivered: Vec<_> = m
        .events()
        .into_iter()
        .filter_map(|e| match e.kind {
            EventKind::InboxDelivered(d) => Some(d),
            _ => None,
        })
        .collect();
    assert_eq!(delivered.len(), 2);
    assert_eq!(delivered[1].items.len(), 2);
    assert!(delivered[1].text.contains("say one") && delivered[1].text.contains("say two"));
    m.finish();
}

//! `system` items (`core/inbox.md`, "System items"): how a fact that the tail
//! does not render reaches the model. A module appends its event, then calls
//! [`Tx::receive_system`] in the same transaction, or
//! [`Tx::receive_system_wake`] when the item must wake the agent. This is the
//! one path for a `system` item; its texts are in [`crate::inbox::text`].

use serde_json::json;

use super::payloads::{InboxItem, WakeDecided, WakeVerdict};
use super::{EventKind, NewEvent, Result, Source, Tx, store};
use crate::Seq;
use crate::inbox::system_verdict;

/// The source of a `system` item.
const SYSTEM: &str = "system";

impl Tx<'_> {
    /// Receives a `system` item about the event `about`, with `body`, in this
    /// transaction: `meta` is `{event: <about>}`, the dedupe key is
    /// `system:<about>`, and `wake_decided` carries the verdict of the
    /// system items table for the kind of `about`
    /// ([`system_verdict`]). Returns the item's seq.
    ///
    /// # Errors
    ///
    /// As [`Tx::append`]; a second item about the same event violates the
    /// inbox's `(source, dedupe_key)` key.
    pub fn receive_system(&mut self, about: Seq, body: String) -> Result<Seq> {
        let at = i64::try_from(about.get()).unwrap_or(i64::MAX);
        let cause = store::read_on(self.db(), at, at)?.pop();
        let verdict = system_verdict(cause.as_ref().map(|e| &e.kind));
        self.push_system(about, body, verdict, "system item")
    }

    /// Receives a `system` item that wakes the agent, whatever the table
    /// says for the kind of `about`: a model step cut at `max_tokens` with
    /// no tool call, below the cap of cuts in a row (`core/inbox.md`,
    /// "System items"). The model then goes on at once.
    ///
    /// # Errors
    ///
    /// As [`Tx::receive_system`].
    pub fn receive_system_wake(&mut self, about: Seq, body: String) -> Result<Seq> {
        self.push_system(about, body, WakeVerdict::Wake, "a cut at max_tokens with no tool call")
    }

    /// The item and its `wake_decided`, in this transaction.
    fn push_system(
        &mut self,
        about: Seq,
        body: String,
        verdict: WakeVerdict,
        reason: &str,
    ) -> Result<Seq> {
        let item = InboxItem {
            source: Source::new(SYSTEM),
            sender: None,
            sent_at: self.now(),
            dedupe_key: format!("system:{about}"),
            body,
            meta: json!({ "event": about }),
            ambient: false,
        };
        let seq =
            self.append(NewEvent::new(EventKind::InboxReceived(item)).source(Source::new(SYSTEM)))?;
        let decided = WakeDecided { item: seq, verdict, reason: reason.into() };
        self.append(NewEvent::new(EventKind::WakeDecided(decided)))?;
        Ok(seq)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::log::payloads::{AlertRaised, HookPoint, HookVerdict, Verdict};
    use crate::log::tests::fixture;

    fn decided(store: &crate::log::Store, item: Seq) -> WakeVerdict {
        let next = store.read(item.next()..=item.next()).unwrap().pop().unwrap();
        let EventKind::WakeDecided(w) = next.kind else { unreachable!("wake_decided") };
        assert_eq!(w.item, item);
        w.verdict
    }

    #[test]
    fn a_system_item_names_its_event_and_commits_with_it() {
        let (_fx, mut store) = fixture();
        let item = store.transaction(|tx| tx.receive_system(Seq(9), "hello".into())).unwrap();
        let event = store.read(item..=item).unwrap().pop().unwrap();
        assert_eq!(event.source.as_str(), "system");
        let EventKind::InboxReceived(got) = event.kind else { unreachable!("an inbox item") };
        assert_eq!((got.body.as_str(), got.dedupe_key.as_str()), ("hello", "system:9"));
        assert_eq!(got.meta, json!({"event": 9}));
        assert_eq!(decided(&store, item), WakeVerdict::Defer);
    }

    #[test]
    fn a_waking_system_item_commits_with_wake_and_its_reason() {
        let (_fx, mut store) = fixture();
        let item = store.transaction(|tx| tx.receive_system_wake(Seq(9), "hello".into())).unwrap();
        let next = store.read(item.next()..=item.next()).unwrap().pop().unwrap();
        let EventKind::WakeDecided(w) = next.kind else { unreachable!("wake_decided") };
        assert_eq!(w.verdict, WakeVerdict::Wake);
        assert_eq!(w.reason, "a cut at max_tokens with no tool call");
    }

    #[test]
    fn an_alert_defers_and_a_hook_continue_wakes() {
        let (_fx, mut store) = fixture();
        let alert = store.raise(&AlertRaised::paused("x"), &mut Vec::new()).unwrap();
        assert_eq!(decided(&store, alert.next()), WakeVerdict::Defer);
        let item = store
            .transaction(|tx| {
                let v = tx.append(NewEvent::new(EventKind::HookVerdict(HookVerdict {
                    point: HookPoint::OnIdle,
                    hook: "nag".into(),
                    verdict: Verdict::Continue,
                    reason: "check CI".into(),
                    error: None,
                    duration_ms: 1,
                    replaced_hash: None,
                    js: None,
                })))?;
                tx.receive_system(v, "hook nag: check CI".into())
            })
            .unwrap();
        assert_eq!(decided(&store, item), WakeVerdict::Wake);
    }
}

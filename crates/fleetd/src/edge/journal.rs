//! The edge check's journal lines, coalesced (`fleetd/auth.md`, "Edge
//! secret", daffy-435929): the first line of a (VM, outcome) is written,
//! then at most one per [`WINDOW`], which ends with `repeats=<n>`, the
//! like lines not written since. So neither the agents' polls with enforce
//! off nor a flood of forged `X-Exedev-Source-Vm` fills the journal.
//!
//! Past [`KEYS_MAX`] keys a new VM shares the key of [`OVERFLOW_VM`], and
//! its line says `vm=*`. An attached agent (a VM in `fleet.db`'s `agents`,
//! as the caller says) never does: it always gets its own key, so a flood
//! of fresh forged names cannot hide its first refused line.

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// At most one line per key in this time.
pub(crate) const WINDOW: Duration = Duration::from_secs(60);

/// The keys kept for VMs that are no attached agent. A new one past them
/// shares the key [`OVERFLOW_VM`] of its outcome, so the map holds at most
/// this many keys, one per outcome, and those of the attached agents.
pub(crate) const KEYS_MAX: usize = 256;

/// The VM of the shared key once the map is full, and of its lines.
pub(crate) const OVERFLOW_VM: &str = "*";

/// One key's window: since when, and how many lines it did not write.
struct Slot {
    since: Instant,
    skipped: u64,
}

/// A line to write: the like events not written since the key's last line,
/// and whether the key is the shared one (the line's VM is then
/// [`OVERFLOW_VM`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Admitted {
    pub(crate) repeats: u64,
    pub(crate) shared: bool,
}

/// The windows of the keys seen.
#[derive(Default)]
pub(crate) struct Coalesce {
    slots: HashMap<(String, &'static str), Slot>,
}

impl Coalesce {
    /// Whether to write the line of an event of `vm` with `outcome` at
    /// `now`: `Some`, or `None`: counted, no line. `attached` says whether
    /// `vm` is an attached agent; it is asked only when the map is full.
    pub(crate) fn admit(
        &mut self,
        vm: &str,
        outcome: &'static str,
        now: Instant,
        attached: impl FnOnce(&str) -> bool,
    ) -> Option<Admitted> {
        let mut key = (vm.to_owned(), outcome);
        let mut shared = key.0 == OVERFLOW_VM;
        if !self.slots.contains_key(&key) && self.slots.len() >= KEYS_MAX {
            self.slots.retain(|_, s| now.saturating_duration_since(s.since) < WINDOW);
            if self.slots.len() >= KEYS_MAX && !attached(vm) {
                OVERFLOW_VM.clone_into(&mut key.0);
                shared = true;
            }
        }
        if let Some(s) = self.slots.get_mut(&key) {
            if now.saturating_duration_since(s.since) < WINDOW {
                s.skipped += 1;
                return None;
            }
            let repeats = s.skipped;
            *s = Slot { since: now, skipped: 0 };
            return Some(Admitted { repeats, shared });
        }
        self.slots.insert(key, Slot { since: now, skipped: 0 });
        Some(Admitted { repeats: 0, shared })
    }

    /// How many keys it holds.
    #[cfg(test)]
    pub(crate) fn keys(&self) -> usize {
        self.slots.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn line(repeats: u64) -> Admitted {
        Admitted { repeats, shared: false }
    }

    const SHARED: Option<Admitted> = Some(Admitted { repeats: 0, shared: true });

    fn stranger(_: &str) -> bool {
        false
    }

    /// The map of `c` full of fresh forged keys of `outcome` at `t`.
    fn flood(c: &mut Coalesce, outcome: &'static str, t: Instant) {
        for i in 0..KEYS_MAX {
            assert_eq!(
                c.admit(&format!("vm{i}"), outcome, t, stranger),
                Some(line(0)),
                "a new key"
            );
        }
    }

    #[test]
    fn the_first_line_then_one_per_minute_with_the_count() {
        let mut c = Coalesce::default();
        let t = Instant::now();
        assert_eq!(c.admit("pm", "current", t, stranger), Some(line(0)), "the first is written");
        for i in 1..=5 {
            let at = t + Duration::from_secs(i);
            assert_eq!(c.admit("pm", "current", at, stranger), None, "counted");
        }
        assert_eq!(
            c.admit("pm", "wrong", t, stranger),
            Some(line(0)),
            "another outcome: its own key"
        );
        assert_eq!(
            c.admit("other", "current", t, stranger),
            Some(line(0)),
            "another VM: its own key"
        );
        let later = t + WINDOW;
        assert_eq!(
            c.admit("pm", "current", later, stranger),
            Some(line(5)),
            "a minute on: the count"
        );
        assert_eq!(c.admit("pm", "current", later, stranger), None, "a new window");
    }

    #[test]
    fn the_map_is_bounded_and_its_shared_key_says_vm_star() {
        let mut c = Coalesce::default();
        let t = Instant::now();
        flood(&mut c, "missing", t);
        assert_eq!(c.admit("forged-1", "missing", t, stranger), SHARED, "the shared key: vm=*");
        assert_eq!(c.admit("forged-2", "missing", t, stranger), None, "the shared key: counted");
        assert_eq!(c.admit("forged-3", "wrong", t, stranger), SHARED, "one shared key per outcome");
        assert_eq!(c.keys(), KEYS_MAX + 2, "bounded");
        let later = t + WINDOW;
        assert_eq!(
            c.admit("fresh", "missing", later, stranger),
            Some(line(0)),
            "expired keys dropped"
        );
        assert_eq!(c.keys(), 1, "only the new one");
    }

    #[test]
    fn an_attached_agent_keeps_its_own_key_past_a_flood() {
        let mut c = Coalesce::default();
        let t = Instant::now();
        flood(&mut c, "wrong", t);
        assert_eq!(c.admit("forged", "wrong", t, stranger), SHARED, "a stranger: vm=*");
        let pm = |vm: &str| vm == "pm";
        assert_eq!(c.admit("pm", "wrong", t, pm), Some(line(0)), "the agent's first refused line");
        assert_eq!(c.admit("pm", "wrong", t, pm), None, "then coalesced as any key");
        assert_eq!(c.admit("pm", "missing", t, pm), Some(line(0)), "each outcome of the agent");
        assert_eq!(c.keys(), KEYS_MAX + 3, "the shared key and the agent's two");
        let mut asked = false;
        let _ = Coalesce::default().admit("pm", "wrong", t, |_| {
            asked = true;
            true
        });
        assert!(!asked, "not asked while the map has room");
    }
}

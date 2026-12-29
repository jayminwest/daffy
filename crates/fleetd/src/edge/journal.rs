//! The edge check's journal lines, coalesced (`fleetd/auth.md`, "Edge
//! secret", daffy-435929): the first line of a (VM, outcome) is written,
//! then at most one per [`WINDOW`], which ends with `repeats=<n>`, the
//! like lines not written since. So neither the agents' polls with enforce
//! off nor a flood of forged `X-Exedev-Source-Vm` fills the journal.
//!
//! Past [`KEYS_MAX`] keys a new VM shares the key of [`OVERFLOW_VM`], and
//! its line says `vm=*`. An attached agent (a VM in `fleet.db`'s `agents`,
//! as the caller says) never does: it always gets its own key, so a flood
//! of fresh forged names cannot hide its first refused line. That answer
//! may cost a read, so [`Coalesce::admit`] asks for it ([`Admit::Ask`])
//! rather than calling out from under its lock.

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

/// What [`Coalesce::admit`] did, or what it needs first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Admit {
    /// Write this line.
    Line(Admitted),
    /// Counted in its key's window: no line.
    Counted,
    /// The map is full and this VM's key is new: it needs the answer to
    /// whether the VM is an attached agent, which its caller may have to
    /// read. Nothing was added, so the call that gives the answer decides.
    Ask,
}

/// The windows of the keys seen.
#[derive(Default)]
pub(crate) struct Coalesce {
    slots: HashMap<(String, &'static str), Slot>,
}

impl Coalesce {
    /// Whether to write the line of an event of `vm` with `outcome` at
    /// `now`, or what it needs first. `attached` is the answer to an
    /// [`Admit::Ask`]: whether `vm` is an attached agent. It is asked only
    /// when the map is full and `vm`'s key is new, since the answer may
    /// cost a read, and that read must not run under this map's lock.
    pub(crate) fn admit(
        &mut self,
        vm: &str,
        outcome: &'static str,
        now: Instant,
        attached: Option<bool>,
    ) -> Admit {
        let mut key = (vm.to_owned(), outcome);
        let mut shared = key.0 == OVERFLOW_VM;
        if !self.slots.contains_key(&key) && self.slots.len() >= KEYS_MAX {
            self.slots.retain(|_, s| now.saturating_duration_since(s.since) < WINDOW);
            if self.slots.len() >= KEYS_MAX {
                let Some(attached) = attached else { return Admit::Ask };
                if !attached {
                    OVERFLOW_VM.clone_into(&mut key.0);
                    shared = true;
                }
            }
        }
        if let Some(s) = self.slots.get_mut(&key) {
            if now.saturating_duration_since(s.since) < WINDOW {
                s.skipped += 1;
                return Admit::Counted;
            }
            let repeats = s.skipped;
            *s = Slot { since: now, skipped: 0 };
            return Admit::Line(Admitted { repeats, shared });
        }
        self.slots.insert(key, Slot { since: now, skipped: 0 });
        Admit::Line(Admitted { repeats: 0, shared })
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

    const fn line(repeats: u64) -> Admit {
        Admit::Line(Admitted { repeats, shared: false })
    }

    const SHARED: Admit = Admit::Line(Admitted { repeats: 0, shared: true });

    /// `admit` for a VM that is no attached agent.
    fn stranger(c: &mut Coalesce, vm: &str, outcome: &'static str, t: Instant) -> Admit {
        c.admit(vm, outcome, t, Some(false))
    }

    /// The map of `c` full of fresh forged keys of `outcome` at `t`.
    fn flood(c: &mut Coalesce, outcome: &'static str, t: Instant) {
        for i in 0..KEYS_MAX {
            assert_eq!(stranger(c, &format!("vm{i}"), outcome, t), line(0), "a new key");
        }
    }

    #[test]
    fn the_first_line_then_one_per_minute_with_the_count() {
        let mut c = Coalesce::default();
        let t = Instant::now();
        assert_eq!(stranger(&mut c, "pm", "current", t), line(0), "the first is written");
        for i in 1..=5 {
            let at = t + Duration::from_secs(i);
            assert_eq!(stranger(&mut c, "pm", "current", at), Admit::Counted, "counted");
        }
        assert_eq!(stranger(&mut c, "pm", "wrong", t), line(0), "another outcome: its own key");
        assert_eq!(stranger(&mut c, "other", "current", t), line(0), "another VM: its own key");
        let later = t + WINDOW;
        assert_eq!(stranger(&mut c, "pm", "current", later), line(5), "a minute on: the count");
        assert_eq!(stranger(&mut c, "pm", "current", later), Admit::Counted, "a new window");
    }

    #[test]
    fn the_map_is_bounded_and_its_shared_key_says_vm_star() {
        let mut c = Coalesce::default();
        let t = Instant::now();
        flood(&mut c, "missing", t);
        assert_eq!(stranger(&mut c, "forged-1", "missing", t), SHARED, "the shared key: vm=*");
        assert_eq!(stranger(&mut c, "forged-2", "missing", t), Admit::Counted, "counted");
        assert_eq!(stranger(&mut c, "forged-3", "wrong", t), SHARED, "one shared key per outcome");
        assert_eq!(c.keys(), KEYS_MAX + 2, "bounded");
        let later = t + WINDOW;
        assert_eq!(stranger(&mut c, "fresh", "missing", later), line(0), "expired keys dropped");
        assert_eq!(c.keys(), 1, "only the new one");
    }

    #[test]
    fn an_attached_agent_keeps_its_own_key_past_a_flood() {
        let mut c = Coalesce::default();
        let t = Instant::now();
        flood(&mut c, "wrong", t);
        assert_eq!(stranger(&mut c, "forged", "wrong", t), SHARED, "a stranger: vm=*");
        assert_eq!(c.admit("pm", "wrong", t, Some(true)), line(0), "the agent's first line");
        assert_eq!(c.admit("pm", "wrong", t, Some(true)), Admit::Counted, "then coalesced");
        assert_eq!(c.admit("pm", "missing", t, Some(true)), line(0), "each outcome of the agent");
        assert_eq!(c.keys(), KEYS_MAX + 3, "the shared key and the agent's two");
    }

    #[test]
    fn the_answer_is_asked_only_when_the_map_is_full_and_the_key_is_new() {
        let mut c = Coalesce::default();
        let t = Instant::now();
        assert_eq!(c.admit("pm", "wrong", t, None), line(0), "room: no answer needed");
        for i in 0..KEYS_MAX - 1 {
            assert_eq!(stranger(&mut c, &format!("vm{i}"), "wrong", t), line(0), "a new key");
        }
        assert_eq!(c.keys(), KEYS_MAX, "full");
        assert_eq!(c.admit("forged", "wrong", t, None), Admit::Ask, "full: it asks");
        assert_eq!(c.keys(), KEYS_MAX, "and adds nothing");
        assert_eq!(c.admit("forged", "wrong", t, Some(true)), line(0), "told: its own key");
        assert_eq!(c.keys(), KEYS_MAX + 1, "the VM's key");
        assert_eq!(c.admit("vm0", "wrong", t, None), Admit::Counted, "a key it holds needs none");
    }
}

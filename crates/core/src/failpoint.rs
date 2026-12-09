//! Failpoints for the kill harness (`spec/milestones.md`, "Test setup").
//!
//! A build with the `failpoints` feature has a failpoint before and after
//! each commit ([`Store::transaction`](crate::log::Store::transaction)) and
//! each effect (a tool's `run`, a model call), around each gateway call
//! of a `codemode` script, around each JS plug-in run, and around each
//! report of a procedure runner to fleetd ([`RUNNER`]). `DAFFY_FAILPOINT=<name>:<n>`
//! makes the process kill itself with `SIGKILL` at the `n`th hit of `<name>`,
//! counted from process start. `DAFFY_EFFECTS_LOG=<path>` appends one
//! `<step_id>` line for each `Surface` effect when it starts, and for each
//! `Verify` effect when it ends `Ok`; the harness asserts no line repeats.
//!
//! Without the feature every function here is empty: release builds have no
//! failpoints.

use crate::Seq;
use crate::log::payloads::EffectPolicy;

/// Before `COMMIT` of a log transaction.
pub const BEFORE_COMMIT: &str = "before_commit";
/// After `COMMIT` of a log transaction returns.
pub const AFTER_COMMIT: &str = "after_commit";
/// Before an effect starts.
pub const BEFORE_EFFECT: &str = "before_effect";
/// After an effect returns.
pub const AFTER_EFFECT: &str = "after_effect";
/// Before a `codemode` gateway call is sent: its `gateway_call_started`
/// is committed.
pub const BEFORE_CALL: &str = "before_call";
/// After fleetd answered a gateway call, before its
/// `gateway_call_completed` commits.
pub const AFTER_CALL: &str = "after_call";
/// Before a JS plug-in runs (`core/harness.md`).
pub const BEFORE_PLUGIN: &str = "before_plugin";
/// After a JS plug-in returned, before the event that holds its output
/// commits.
pub const AFTER_PLUGIN: &str = "after_plugin";
/// A procedure runner (`agentd proc`): before a call is reported to
/// fleetd, so its journal entry may or may not be committed.
pub const BEFORE_REPORT: &str = "before_report";
/// A procedure runner: fleetd answered a report, its decision committed,
/// before the call's effect starts (or the child gets a journal answer).
pub const AFTER_REPORT: &str = "after_report";
/// A procedure runner: a call's effect ended, before its `done` is reported.
pub const BEFORE_DONE: &str = "before_done";
/// A procedure runner: the call is `Done` in fleetd, before the child gets
/// the answer.
pub const AFTER_DONE: &str = "after_done";
/// Every failpoint name.
pub const ALL: [&str; 12] = [
    BEFORE_COMMIT,
    AFTER_COMMIT,
    BEFORE_EFFECT,
    AFTER_EFFECT,
    BEFORE_CALL,
    AFTER_CALL,
    BEFORE_PLUGIN,
    AFTER_PLUGIN,
    BEFORE_REPORT,
    AFTER_REPORT,
    BEFORE_DONE,
    AFTER_DONE,
];
/// The failpoints of a procedure runner, between its reports to fleetd
/// and their effects.
pub const RUNNER: [&str; 4] = [BEFORE_REPORT, AFTER_REPORT, BEFORE_DONE, AFTER_DONE];

/// The environment variable that arms one failpoint.
pub const VAR: &str = "DAFFY_FAILPOINT";
/// The environment variable that names the effects log.
pub const EFFECTS_VAR: &str = "DAFFY_EFFECTS_LOG";

/// One hit of the failpoint `name`.
#[inline]
pub fn hit(name: &'static str) {
    #[cfg(feature = "failpoints")]
    armed::hit(name);
    #[cfg(not(feature = "failpoints"))]
    let _ = name;
}

/// The effect of step `step_id` (stored policy `policy`) starts: the
/// [`BEFORE_EFFECT`] failpoint, then a `Surface` effect's line.
#[inline]
pub fn effect_starts(step_id: Seq, policy: EffectPolicy) {
    hit(BEFORE_EFFECT);
    if policy == EffectPolicy::Surface {
        record(step_id);
    }
}

/// The effect of step `step_id` returned, `ok` or not: a `Verify` effect's
/// line when it is `ok`, then the [`AFTER_EFFECT`] failpoint.
#[inline]
pub fn effect_ends(step_id: Seq, policy: EffectPolicy, ok: bool) {
    if ok && policy == EffectPolicy::Verify {
        record(step_id);
    }
    hit(AFTER_EFFECT);
}

#[inline]
fn record(step_id: Seq) {
    #[cfg(feature = "failpoints")]
    armed::record(step_id);
    #[cfg(not(feature = "failpoints"))]
    let _ = step_id;
}

/// Parses `<name>:<n>`; `None` for an unknown name or a count below 1.
#[must_use]
pub fn parse(spec: &str) -> Option<(&'static str, u64)> {
    let (name, n) = spec.rsplit_once(':')?;
    let name = ALL.into_iter().find(|a| *a == name)?;
    let n: u64 = n.parse().ok().filter(|n| *n > 0)?;
    Some((name, n))
}

#[cfg(feature = "failpoints")]
mod armed {
    use std::io::Write as _;
    use std::path::PathBuf;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering};

    use crate::Seq;

    static ARMED: OnceLock<Option<(&'static str, u64)>> = OnceLock::new();
    static HITS: AtomicU64 = AtomicU64::new(0);
    static EFFECTS: OnceLock<Option<PathBuf>> = OnceLock::new();

    #[expect(clippy::panic, reason = "a malformed failpoint must fail the harness run loudly")]
    fn armed() -> Option<(&'static str, u64)> {
        *ARMED.get_or_init(|| {
            let spec = std::env::var(super::VAR).ok()?;
            Some(super::parse(&spec).unwrap_or_else(|| {
                panic!("{}={spec} is not <name>:<n> with a name in {:?}", super::VAR, super::ALL)
            }))
        })
    }

    pub(super) fn hit(name: &'static str) {
        let Some((armed, n)) = armed() else { return };
        if armed == name && HITS.fetch_add(1, Ordering::SeqCst) + 1 == n {
            let _ = nix::sys::signal::raise(nix::sys::signal::Signal::SIGKILL);
            std::process::abort();
        }
    }

    #[expect(clippy::panic, reason = "a lost effect line would hide a double effect")]
    pub(super) fn record(step_id: Seq) {
        let path = EFFECTS.get_or_init(|| std::env::var_os(super::EFFECTS_VAR).map(PathBuf::from));
        let Some(path) = path else { return };
        let line = format!("{step_id}\n");
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .and_then(|mut f| f.write_all(line.as_bytes()))
            .unwrap_or_else(|e| panic!("cannot append to {}: {e}", path.display()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failpoint_spec_is_a_known_name_and_a_count_from_1() {
        assert_eq!(parse("before_commit:3"), Some((BEFORE_COMMIT, 3)));
        assert_eq!(parse("after_effect:1"), Some((AFTER_EFFECT, 1)));
        assert_eq!(parse("after_call:2"), Some((AFTER_CALL, 2)));
        assert_eq!(parse("after_effect:0"), None);
        assert_eq!(parse("nowhere:2"), None);
        assert_eq!(parse("before_commit"), None);
    }

    #[test]
    fn an_unarmed_failpoint_does_nothing() {
        // No DAFFY_FAILPOINT in the test environment: every hit returns.
        for name in ALL {
            hit(name);
        }
        effect_starts(Seq(1), EffectPolicy::Surface);
        effect_ends(Seq(1), EffectPolicy::Verify, true);
    }
}

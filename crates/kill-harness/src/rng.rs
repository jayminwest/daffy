//! The seeded choice of failpoints. One seed gives one sequence of picks, so
//! a failed run repeats with `--seed`.

use daffy_core::failpoint;

/// `splitmix64`: small, fast, and the same on every platform. It also
/// holds the lives left in a crash loop.
pub struct Rng(u64, u32);

/// A crash loop kills at the first effect of each life: the step whose
/// effect it is crashes agentd `limits.poison` (3) times and is poisoned.
const CRASH_LOOP: (&str, u32) = (failpoint::BEFORE_EFFECT, 3);

/// The highest `n` each failpoint gets: about the hits of one agentd life
/// in the scripted run, so most picks kill and kills land everywhere. The
/// gateway calls come last: only a run with a fleetd makes them.
const MAX_HITS: [(&str, u64); 8] = [
    (failpoint::BEFORE_COMMIT, 40),
    (failpoint::AFTER_COMMIT, 40),
    (failpoint::BEFORE_EFFECT, 12),
    (failpoint::AFTER_EFFECT, 12),
    (failpoint::BEFORE_PLUGIN, 12),
    (failpoint::AFTER_PLUGIN, 12),
    (failpoint::BEFORE_CALL, 7),
    (failpoint::AFTER_CALL, 7),
];
/// The failpoints of a run with no fleetd: no gateway call is sent.
const LOCAL: usize = 6;

/// The highest `n` of each failpoint in a subsession (no gateway call):
/// about its hits from its start to its exit, so some picks let it end.
const SUB_HITS: [(&str, u64); 4] = [
    (failpoint::BEFORE_COMMIT, 16),
    (failpoint::AFTER_COMMIT, 16),
    (failpoint::BEFORE_EFFECT, 4),
    (failpoint::AFTER_EFFECT, 4),
];

/// The highest `n` of each failpoint that every subsession reaches: one
/// that runs to its end has 14 commits and 4 effects (2 model calls, 2
/// tools), so each pick kills it.
const SUB_SURE: [(&str, u64); 4] = [
    (failpoint::BEFORE_COMMIT, 12),
    (failpoint::AFTER_COMMIT, 12),
    (failpoint::BEFORE_EFFECT, 4),
    (failpoint::AFTER_EFFECT, 4),
];

/// The highest `n` of each failpoint in one life of the subagent: it
/// starts, takes its parent's item, runs its turn (4 effects) and stops,
/// about 18 commits; some picks let it end.
const CHILD_HITS: [(&str, u64); 4] = [
    (failpoint::BEFORE_COMMIT, 18),
    (failpoint::AFTER_COMMIT, 18),
    (failpoint::BEFORE_EFFECT, 4),
    (failpoint::AFTER_EFFECT, 4),
];

/// The highest `n` of each runner failpoint in one pass of the procedure
/// (`crate::proc::SCRIPT`): six calls, each reported and done once.
const RUNNER_HITS: [(&str, u64); 4] = [
    (failpoint::BEFORE_REPORT, 6),
    (failpoint::AFTER_REPORT, 6),
    (failpoint::BEFORE_DONE, 6),
    (failpoint::AFTER_DONE, 6),
];

/// The highest `n` of each runner failpoint that leaves a call in its
/// epoch: a kill there restarts a run with `on_lost = restart`. A kill at
/// `before_report:1` does not, since the epoch has no call yet and a run
/// with none keeps its epoch (`procedures::runner::settle`), so it is not
/// here. The script always reports and ends its six calls, so each pick
/// kills a pass of a run that restarts.
const RESTART_SURE: [(&str, u64); 3] =
    [(failpoint::AFTER_REPORT, 6), (failpoint::BEFORE_DONE, 6), (failpoint::AFTER_DONE, 6)];

/// The highest `n` of each failpoint in one agent call's process: its log
/// made, one model step, its end.
const CALL_HITS: [(&str, u64); 4] = [
    (failpoint::BEFORE_COMMIT, 8),
    (failpoint::AFTER_COMMIT, 8),
    (failpoint::BEFORE_EFFECT, 1),
    (failpoint::AFTER_EFFECT, 1),
];

/// The highest commit of the subagent's startup that every start reaches,
/// with no item from its parent.
const CHILD_SURE: u64 = 2;

impl Rng {
    #[must_use]
    pub fn new(seed: u64) -> Self {
        Self(seed, 0)
    }

    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A number in `1..=max`.
    pub fn upto(&mut self, max: u64) -> u64 {
        self.next() % max.max(1) + 1
    }

    /// One failpoint as `DAFFY_FAILPOINT` takes it: `<name>:<n>`. One pick
    /// in four has `n <= 3`: it kills during startup and recovery. One pick
    /// in sixteen starts a crash loop. `calls`: the run sends gateway calls,
    /// so their failpoints are picked too.
    pub fn failpoint(&mut self, calls: bool) -> String {
        if self.1 == 0 && self.next().is_multiple_of(16) {
            self.1 = CRASH_LOOP.1;
        }
        if self.1 > 0 {
            self.1 -= 1;
            return format!("{}:1", CRASH_LOOP.0);
        }
        let names = u64::try_from(if calls { MAX_HITS.len() } else { LOCAL }).unwrap_or(1);
        let i = usize::try_from(self.next() % names).unwrap_or(0);
        let (name, max) = MAX_HITS[i];
        let max = if self.next().is_multiple_of(4) { 3 } else { max };
        format!("{name}:{}", self.upto(max))
    }

    /// The failpoint of a life's first subsession: one life in two.
    pub fn sub_failpoint(&mut self) -> Option<String> {
        if self.next().is_multiple_of(2) {
            return None;
        }
        Some(self.pick(&SUB_HITS))
    }

    /// A failpoint that kills every subsession it arms: the run's first
    /// subsession is lost to it (`core/children.md`, "Lost").
    pub fn sub_loss(&mut self) -> String {
        self.pick(&SUB_SURE)
    }

    /// The failpoints of the subagent's first starts, as
    /// `DAFFY_CHILD_FAILPOINT` takes them: the first kills it at a commit
    /// of its startup, so every run kills it, and the second at any point
    /// of the life after it.
    pub fn child_kills(&mut self) -> String {
        let at = if self.next().is_multiple_of(2) {
            failpoint::BEFORE_COMMIT
        } else {
            failpoint::AFTER_COMMIT
        };
        format!("{at}:{},{}", self.upto(CHILD_SURE), self.pick(&CHILD_HITS))
    }

    /// The failpoint of a life's first start of the subagent, once the run
    /// killed it: one life in two.
    pub fn child_failpoint(&mut self) -> Option<String> {
        if self.next().is_multiple_of(2) {
            return None;
        }
        Some(self.pick(&CHILD_HITS))
    }

    /// The failpoint of one pass of a procedure run: `(true, f)` arms its
    /// first agent call (`DAFFY_CALL_FAILPOINT`), `(false, f)` the runner.
    pub fn proc_failpoint(&mut self) -> (bool, String) {
        if self.next().is_multiple_of(2) {
            (true, self.pick(&CALL_HITS))
        } else {
            (false, self.pick(&RUNNER_HITS))
        }
    }

    /// The failpoint of a pass that must restart its run: `(false, f)`, a
    /// kill of the runner once a call of the pass's epoch is in the journal
    /// ([`RESTART_SURE`]), so `on_lost = restart` starts a new epoch.
    pub fn proc_restart(&mut self) -> (bool, String) {
        (false, self.pick(&RESTART_SURE))
    }

    /// `<name>:<n>` of one row of `table`, `n` up to its highest.
    fn pick(&mut self, table: &[(&'static str, u64)]) -> String {
        let i = usize::try_from(self.next() % table.len() as u64).unwrap_or(0);
        let (name, max) = table[i];
        format!("{name}:{}", self.upto(max))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_seed_gives_one_sequence_of_valid_failpoints() {
        let picks = |seed, calls| {
            let mut r = Rng::new(seed);
            (0..200).map(|_| r.failpoint(calls)).collect::<Vec<_>>()
        };
        assert_eq!(picks(7, true), picks(7, true));
        assert_ne!(picks(7, true), picks(8, true));
        for p in picks(7, true) {
            assert!(failpoint::parse(&p).is_some(), "{p}");
        }
        let call = |p: &String| {
            p.starts_with(failpoint::BEFORE_CALL) || p.starts_with(failpoint::AFTER_CALL)
        };
        assert!(picks(7, true).iter().any(call));
        assert!(!picks(7, false).iter().any(call));
        let mut r = Rng::new(7);
        let subs: Vec<_> = (0..200).filter_map(|_| r.sub_failpoint()).collect();
        assert!(subs.len() > 50 && subs.len() < 150, "{}", subs.len());
        assert!(subs.iter().all(|p| failpoint::parse(p).is_some() && !call(p)));
        let kids: Vec<_> = (0..200).filter_map(|_| r.child_failpoint()).collect();
        assert!(kids.len() > 50 && kids.len() < 150, "{}", kids.len());
        assert!(kids.iter().all(|p| failpoint::parse(p).is_some() && !call(p)));
        let procs: Vec<_> = (0..200).map(|_| r.proc_failpoint()).collect();
        assert!(procs.iter().all(|(_, p)| failpoint::parse(p).is_some()));
        assert!(procs.iter().any(|(c, _)| *c) && procs.iter().any(|(c, _)| !*c));
        assert!(
            procs
                .iter()
                .filter(|(c, _)| !*c)
                .all(|(_, p)| failpoint::RUNNER.iter().any(|r| p.starts_with(r)))
        );
    }

    #[test]
    fn a_sure_pick_is_within_what_every_child_reaches() {
        let max = |table: &[(&str, u64)], name| table.iter().find(|s| s.0 == name).map(|s| s.1);
        let mut r = Rng::new(7);
        for _ in 0..200 {
            let loss = r.sub_loss();
            let (name, n) = failpoint::parse(&loss).unwrap();
            assert!(max(&SUB_SURE, name).is_some_and(|m| n <= m), "{loss}");
            let kills = r.child_kills();
            let picks: Vec<_> = kills.split(',').map(|p| failpoint::parse(p).unwrap()).collect();
            let [(first, n), (then, m)] = picks[..] else { panic!("{kills}") };
            assert!([failpoint::BEFORE_COMMIT, failpoint::AFTER_COMMIT].contains(&first));
            assert!((1..=CHILD_SURE).contains(&n), "{kills}");
            assert!(max(&CHILD_HITS, then).is_some_and(|h| m <= h), "{kills}");
        }
    }

    #[test]
    fn a_restart_pick_kills_the_runner_after_a_call() {
        // Every row is a runner failpoint the script reaches, and none is
        // before the first report: a kill there leaves a call in the epoch,
        // so a run with on_lost = restart starts a new one.
        for (name, _) in RESTART_SURE {
            assert!(failpoint::RUNNER.contains(&name), "{name}");
            assert_ne!(name, failpoint::BEFORE_REPORT, "{name}");
        }
        let mut r = Rng::new(1_796_836_917_034_474_526);
        for _ in 0..200 {
            let (call, p) = r.proc_restart();
            assert!(!call, "{p}");
            let (name, n) = failpoint::parse(&p).unwrap();
            assert!(failpoint::RUNNER.contains(&name), "{p}");
            assert_ne!(name, failpoint::BEFORE_REPORT, "{p}");
            assert!((1..=6).contains(&n), "{p}");
        }
    }
}

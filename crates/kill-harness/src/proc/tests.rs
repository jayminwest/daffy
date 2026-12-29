//! The picks of the procedure runs' passes: what each kills, and the
//! restart every harness run must see (daffy-42966c).

use daffy_core::failpoint;

use super::{Done, PER_RUN, pass_failpoint};
use crate::PROC_KILLS;
use crate::rng::Rng;

/// One run of [`crate::proc::one`]'s schedule with every pick landing: a
/// kill of the runner ends its pass, a kill of an agent call its run (the
/// pass goes on, with no failpoint left for it).
fn simulate_run(rng: &mut Rng, armed: bool, restart: bool, done: &mut Done) {
    let mut kills = 0;
    let mut epoch = 1;
    while let Some((call, p)) = pass_failpoint(rng, armed, restart, kills) {
        if call {
            done.calls += 1;
            done.kills += 1;
            break;
        }
        let (name, n) = failpoint::parse(&p).expect("a runner failpoint");
        done.runner += 1;
        done.kills += 1;
        kills += 1;
        // A kill leaves a call in the epoch unless it comes before the first
        // report: a run with no call keeps its epoch.
        if restart && (name != failpoint::BEFORE_REPORT || n > 1) {
            epoch += 1;
        }
    }
    done.restarts += epoch - 1;
}

/// The runs of a procedure phase as [`crate::proc::kills`] makes them: the
/// first with no kill, one run in two with `on_lost = restart`, and `skip`
/// draws taken by the agent's runs first, which share the RNG.
fn simulate(seed: u64, skip: usize) -> Done {
    let mut rng = Rng::new(seed);
    for _ in 0..skip {
        rng.next();
    }
    let mut done = Done::default();
    while done.kills < PROC_KILLS || done.runs == 0 {
        done.runs += 1;
        let armed = done.runs > 1;
        let restart = armed && done.runs.is_multiple_of(2);
        simulate_run(&mut rng, armed, restart, &mut done);
    }
    done
}

#[test]
fn every_seed_and_state_restarts_a_run() {
    // One seed is many schedules: the agent's runs draw from the same RNG,
    // so the procedure runs start mid-stream. Each state must give a kill of
    // the runner, one of an agent call and a restart; the state that gave 9
    // runner kills, 11 call kills and no restart is one of them.
    for seed in [0, 7, 8, 12_345, 1_796_836_917_034_474_526, u64::MAX] {
        for skip in [0, 3, 7, 11, 64, 99, 250, 338, 1000] {
            let done = simulate(seed, skip);
            let at = format!("seed {seed} after {skip} draws");
            assert!(done.runner > 0, "{at}: no kill of the runner");
            assert!(done.calls > 0, "{at}: no kill of an agent call");
            assert!(done.restarts > 0, "{at}: no restart");
        }
    }
}

#[test]
fn a_restart_run_dies_where_its_epoch_has_a_call() {
    // The first pass of a run with on_lost = restart dies after a call of its
    // epoch is in the journal, whatever the seed: a kill before the first
    // report leaves no call, and the run keeps its epoch.
    let mut rng = Rng::new(1_796_836_917_034_474_526);
    for _ in 0..64 {
        let (call, p) = pass_failpoint(&mut rng, true, true, 0).expect("a kill");
        assert!(!call, "{p}");
        let (name, n) = failpoint::parse(&p).expect("a runner failpoint");
        assert!(failpoint::RUNNER.contains(&name), "{p}");
        assert_ne!(name, failpoint::BEFORE_REPORT, "{p}");
        assert!((1..=6).contains(&n), "{p}");
    }
}

#[test]
fn the_other_passes_take_the_seeded_pick() {
    let mut rng = Rng::new(7);
    // A run with on_lost = resume, and a later pass of a restarting one.
    assert!(pass_failpoint(&mut rng, true, false, 0).is_some());
    assert!(pass_failpoint(&mut rng, true, true, 1).is_some());
    // The run with no kill, and one past its kills: no pick.
    assert!(pass_failpoint(&mut rng, false, true, 0).is_none());
    assert!(pass_failpoint(&mut rng, true, true, PER_RUN).is_none());
}

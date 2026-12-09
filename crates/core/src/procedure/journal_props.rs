//! Property tests: random scripts, kills and forks against [`decide`] and
//! [`fork`], with a seeded PRNG so a failure names its case.

use serde_json::json;

use super::super::*;

/// splitmix64: enough randomness for cases, no dependency.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A number in `0..n`.
    fn below(&mut self, n: u32) -> u32 {
        u32::try_from(self.next() % u64::from(n)).unwrap_or(0)
    }
}

const CASES: u64 = 300;

/// A script of 1 to 20 calls.
fn script(rng: &mut Rng) -> Vec<Call> {
    let len = 1 + rng.below(20);
    (1..=len)
        .map(|n| {
            let kind = CallKind::ALL[rng.below(3) as usize];
            let name = format!("c{}", rng.below(4));
            Call::new(n, kind, name, json!({"v": rng.below(5)}))
        })
        .collect()
}

/// The effect of a call: what a run of it gives. A counter records each run.
fn effect(call: &Call, runs: &mut Vec<u32>, now: i64) -> Done {
    runs.push(call.n);
    Done {
        outcome: Outcome::Ok,
        result: Some(json!(call.args_hash.as_str())),
        ended_at: Timestamp::from_millis(now),
    }
}

/// What fleetd's store does with a decision (`super::super::runs`).
fn apply(journal: &mut Vec<Entry>, call: &Call, d: &Decision, pass: u32) {
    match d {
        Decision::Run => journal.push(Entry::started(call, pass, Timestamp::from_millis(0))),
        Decision::RunAgain { tries } => {
            let e = &mut journal[call.n as usize - 1];
            e.tries = *tries;
            e.pass = pass;
        }
        Decision::Resend => journal[call.n as usize - 1].pass = pass,
        _ => {}
    }
}

/// One pass of `calls` over `journal`; it is killed after `kill` calls are
/// answered, with call `kill + 1` started if `half`. Returns the answers.
fn pass(
    journal: &mut Vec<Entry>,
    calls: &[Call],
    kill: Option<(usize, bool)>,
    runs: &mut Vec<u32>,
    p: u32,
) -> Vec<Done> {
    let mut answers = Vec::new();
    for (i, call) in calls.iter().enumerate() {
        let d = decide(journal.get(i), call, 200);
        if kill.is_some_and(|(k, half)| i == k && !half) || kill.is_some_and(|(k, _)| i > k) {
            break;
        }
        apply(journal, call, &d, p);
        if kill.is_some_and(|(k, half)| i == k && half) {
            break;
        }
        let done = match d {
            Decision::Answer(done) => done,
            Decision::Run | Decision::RunAgain { .. } | Decision::Resend => {
                let done = effect(call, runs, i64::from(call.n));
                journal[i].done = Some(done.clone());
                done
            }
            other => panic!("call {}: {other:?}", call.n),
        };
        answers.push(done);
    }
    answers
}

#[test]
fn a_killed_run_replays_to_the_result_of_an_unkilled_one() {
    for seed in 0..CASES {
        let mut rng = Rng(seed);
        let calls = script(&mut rng);
        let (mut clean, mut clean_runs) = (Vec::new(), Vec::new());
        let want = pass(&mut clean, &calls, None, &mut clean_runs, 1);

        let k = rng.below(u32::try_from(calls.len()).unwrap()) as usize;
        let half = rng.below(2) == 1;
        let (mut journal, mut runs) = (Vec::new(), Vec::new());
        pass(&mut journal, &calls, Some((k, half)), &mut runs, 1);
        let replayed: Vec<_> =
            calls.iter().enumerate().map(|(i, c)| decide(journal.get(i), c, 200)).collect();
        for (i, d) in replayed.iter().enumerate() {
            let expect = match (i.cmp(&k), half, calls[i].kind) {
                (std::cmp::Ordering::Less, _, _) => "answer",
                (std::cmp::Ordering::Equal, true, CallKind::Execute) => "resend",
                (std::cmp::Ordering::Equal, true, _) => "run_again",
                _ => "run",
            };
            assert_eq!(d.code(), expect, "seed {seed}, call {}", i + 1);
        }
        let got = pass(&mut journal, &calls, None, &mut runs, 2);
        assert_eq!(got, want, "seed {seed}");
        // A done call never runs again: each ran once, the half-run one twice.
        let twice = runs.iter().filter(|&&n| runs.iter().filter(|&&m| m == n).count() > 1).count();
        assert_eq!(twice, 0, "seed {seed}: {runs:?}");
        if half && calls[k].kind == CallKind::Agent {
            assert_eq!(journal[k].tries, 2, "seed {seed}");
        }
        assert!(journal.iter().all(|e| e.done.is_some()));
        assert_eq!(
            journal.iter().map(|e| e.n).collect::<Vec<_>>(),
            (1..=u32::try_from(calls.len()).unwrap()).collect::<Vec<_>>()
        );
    }
}

#[test]
fn a_replay_that_changes_one_call_diverges_at_that_call() {
    for seed in 0..CASES {
        let mut rng = Rng(seed);
        let calls = script(&mut rng);
        let mut journal = Vec::new();
        pass(&mut journal, &calls, None, &mut Vec::new(), 1);
        let j = rng.below(u32::try_from(calls.len()).unwrap()) as usize;
        let mut changed = calls.clone();
        let c = &calls[j];
        let what = rng.below(3);
        changed[j] = match what {
            0 => Call::new(
                c.n,
                CallKind::ALL[(c.kind as usize + 1) % 3],
                c.name.clone(),
                c.args.clone(),
            ),
            1 => Call::new(c.n, c.kind, format!("{}x", c.name), c.args.clone()),
            _ => Call::new(c.n, c.kind, c.name.clone(), json!({"v": "other"})),
        };
        let first = changed
            .iter()
            .enumerate()
            .map(|(i, c)| decide(journal.get(i), c, 200))
            .find(|d| !matches!(d, Decision::Answer(_)));
        let Some(Decision::Diverged(d)) = first else { panic!("seed {seed}: {first:?}") };
        assert_eq!((d.n as usize, d.other_args), (j + 1, what == 2), "seed {seed}");
    }
}

#[test]
fn a_fork_answers_its_copied_calls_and_runs_the_rest() {
    for seed in 0..CASES {
        let mut rng = Rng(seed);
        let calls = script(&mut rng);
        let mut journal = Vec::new();
        pass(&mut journal, &calls, None, &mut Vec::new(), 1);
        let len = u32::try_from(calls.len()).unwrap();
        let at = 1 + rng.below(len + 1);
        let copy = fork(&journal, at, RunId(seed)).unwrap();
        for (i, c) in calls.iter().enumerate() {
            let d = decide(copy.get(i), c, 200);
            let want = if c.n < at {
                Decision::Answer(journal[i].done.clone().unwrap())
            } else {
                Decision::Run
            };
            assert_eq!(d, want, "seed {seed}, at {at}, call {}", c.n);
        }
    }
}

#[test]
fn the_first_call_past_max_calls_is_too_many() {
    for seed in 0..CASES {
        let mut rng = Rng(seed);
        let calls = script(&mut rng);
        let max = 1 + rng.below(20);
        let mut journal = Vec::new();
        let first = calls.iter().enumerate().find_map(|(i, c)| {
            let d = decide(journal.get(i), c, max);
            apply(&mut journal, c, &d, 1);
            (d != Decision::Run).then_some((c.n, d))
        });
        match first {
            None => assert!(calls.len() <= max as usize, "seed {seed}"),
            Some((n, d)) => {
                assert_eq!((n, d), (max + 1, Decision::TooMany(TooMany { max })), "seed {seed}");
            }
        }
    }
}

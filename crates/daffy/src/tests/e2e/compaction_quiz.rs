//! Facts planted across a run with at least 3 compactions survive them: after
//! the last one the agent answers at least 18 of 20 questions, from its
//! context, `state.md` or `search`. Each fork reads the warm prefix from the
//! cache (R4).

use super::quiz::{BATCHES, Identity, Quiz};

// spec/milestones.md M2 done-when 1.
#[test]
fn facts_planted_across_three_compactions_are_answered_after_the_last() {
    let mut q = Quiz::new("compaction_quiz", Identity::Cached);
    for b in 0..BATCHES {
        q.send_batch(b);
        q.m.settle();
    }
    let compactions = q.compactions();
    assert!(compactions.len() >= 3, "at least 3 compactions: {compactions:?}");

    let (asked, right) = q.ask();
    assert!(compactions.iter().all(|c| c.0 < asked), "the quiz is after the last compaction");
    assert_eq!(q.compactions().len(), compactions.len(), "no compaction during the quiz");
    assert!(right.len() >= 18, "{} of 20 correct; missed {:?}", right.len(), Quiz::missed(&right));

    // R4: every fork step reads the prefix of the request before it from cache.
    let forks: Vec<_> = q.responses().into_iter().filter(|r| r.1).collect();
    assert!(!forks.is_empty(), "the compactions ran forks");
    for (seq, _, r) in &forks {
        assert!(r.usage.cache_read_tokens > 0, "fork step {seq}: {:?}", r.usage);
    }
    q.m.finish();
}

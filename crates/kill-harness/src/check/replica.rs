//! The replica after each stop of agentd (`agentd/replication.md`,
//! "Tests": the kill harness with replication on). The fake fleetd's
//! replica must be a prefix of the agent's log with no gap, its row hash
//! must be the agent's, it never shrinks, and its projections equal a
//! rebuild. No purge runs in the harness, so no payload may differ.

use daffy_core::Seq;
use daffy_core::log::Store;
use daffy_core::replica::Replica;

use super::{ROWS, query};

/// Replication invariants 1, 2 and 6 for `replica` against the agent's
/// `log`; `last` is `replicated_seq` at the previous stop.
pub fn check(log: &Store, replica: &mut Replica, last: &mut Seq, errors: &mut Vec<String>) {
    if let Err(e) = rows(log, replica, last, errors) {
        errors.push(format!("replication: {e}"));
    }
}

fn rows(
    log: &Store,
    replica: &mut Replica,
    last: &mut Seq,
    errors: &mut Vec<String>,
) -> Result<(), String> {
    let row = replica.row().map_err(|e| format!("cannot read the replica row: {e}"))?;
    let at = row.replicated_seq;
    if at < *last {
        errors.push(format!(
            "replication invariant 2: replicated_seq went from {} to {}",
            last.get(),
            at.get()
        ));
    }
    *last = at;
    let agent = query(log.db(), ROWS, |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(2)?)))?;
    let copy =
        query(replica.store().db(), ROWS, |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(2)?)))?;
    let n = i64::try_from(at.get()).map_err(|e| e.to_string())?;
    if !copy.iter().map(|(seq, _)| *seq).eq(1..=n) {
        errors.push(format!(
            "replication invariant 1: replicated_seq is {n}, and the replica's {} events are \
             not seqs 1..{n} without a gap",
            copy.len()
        ));
    }
    let head = agent.last().map_or(0, |(seq, _)| *seq);
    if n > head {
        errors.push(format!(
            "replication invariant 1: replicated_seq {n} is past the agent's last seq {head}"
        ));
    }
    if let Some(((seq, _), _)) = agent.iter().zip(&copy).find(|(a, c)| a != c) {
        errors.push(format!("replication invariant 1: replica event {seq} is not the agent's"));
    }
    let hash = log.row(at).map_err(|e| format!("cannot read the agent's row {}: {e}", at.get()))?;
    let hash = hash.map_or_else(daffy_core::log::Row::none_hash, |r| r.hash());
    if at > Seq(0) && hash != row.last_hash {
        errors.push(format!(
            "replication invariant 1: last_hash at seq {} is not the agent's row hash",
            at.get()
        ));
    }
    match replica.store().projections_match_rebuild() {
        Ok(true) => {}
        Ok(false) => errors
            .push("replication invariant 6: a replica projection differs from a rebuild".into()),
        Err(e) => errors.push(format!("replication invariant 6: cannot rebuild: {e}")),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use daffy_core::log::payloads::InboxItem;
    use daffy_core::log::{EventKind, NewEvent, Source};
    use daffy_core::replica::{After, batch};
    use daffy_core::{Clock, FakeClock};
    use serde_json::json;

    use super::*;

    fn item(body: &str) -> NewEvent {
        NewEvent::new(EventKind::InboxReceived(InboxItem {
            source: Source::new("cli"),
            sender: None,
            sent_at: FakeClock::START,
            dedupe_key: format!("k-{body}"),
            body: body.into(),
            meta: json!({}),
            ambient: false,
        }))
        .source(Source::new("cli"))
    }

    fn agent(dir: &std::path::Path, name: &str, bodies: &[&str]) -> Store {
        let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
        let mut store =
            Store::create(&dir.join(format!("{name}.agent.db")), "kill", clock).unwrap();
        for b in bodies {
            store.append(item(b)).unwrap();
        }
        store
    }

    fn replica_of(dir: &std::path::Path, log: &Store) -> Replica {
        let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
        let mut r = Replica::create(&dir.join("kill.db"), 1, clock).unwrap();
        r.accept("kill", &batch(log, &After::start(), u64::MAX).unwrap()).unwrap();
        r
    }

    fn errors(log: &Store, replica: &mut Replica, last: &mut Seq) -> Vec<String> {
        let mut errors = Vec::new();
        check(log, replica, last, &mut errors);
        errors
    }

    #[test]
    fn a_replica_that_is_a_prefix_of_the_log_passes() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = agent(dir.path(), "a", &["one", "two"]);
        let mut replica = replica_of(dir.path(), &log);
        let mut last = Seq(0);
        assert_eq!(errors(&log, &mut replica, &mut last), Vec::<String>::new());
        assert_eq!(last, Seq(2));
        log.append(item("three")).unwrap();
        assert_eq!(errors(&log, &mut replica, &mut last), Vec::<String>::new());
    }

    #[test]
    fn a_replica_of_other_rows_or_one_that_shrank_fails() {
        let dir = tempfile::tempdir().unwrap();
        let log = agent(dir.path(), "a", &["one", "two"]);
        let other = agent(dir.path(), "b", &["one", "another"]);
        let mut replica = replica_of(dir.path(), &other);
        let found = errors(&log, &mut replica, &mut Seq(3)).join("\n");
        assert!(found.contains("replication invariant 2"), "{found}");
        assert!(found.contains("replica event 2 is not the agent's"), "{found}");
        assert!(found.contains("last_hash"), "{found}");
        let short = agent(dir.path(), "c", &["one"]);
        let found = errors(&short, &mut replica, &mut Seq(0)).join("\n");
        assert!(found.contains("past the agent's last seq 1"), "{found}");
    }
}

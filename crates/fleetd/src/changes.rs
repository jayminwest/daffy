//! [`Changes`]: the watches of the dashboard's live updates
//! (`fleetd/dashboard.md`, "Live updates"). One `tokio::sync::watch` for
//! `fleet.db`, set after each [`crate::Fleet::write`] that changed a row,
//! one per replica, set after each commit that moves its `replicated_seq`,
//! and one per agent's tree (the agent's replica and its children's at
//! every depth). A dashboard stream waits on the ones its page reads
//! ([`Changes::wake`]).

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use daffy_core::Seq;
use daffy_core::children::ChildPath;
use tokio::sync::watch;

/// Every watch of this fleetd. [`crate::Fleet::changes`] holds the one.
pub struct Changes {
    /// How many writes `fleet.db` had.
    fleet: watch::Sender<u64>,
    /// Each replica's `replicated_seq`, by agent: made by its first commit
    /// or its first stream.
    replicas: Mutex<HashMap<String, watch::Sender<u64>>>,
    /// How many commits moved the replica of an agent or of one of its
    /// children, by agent: made by its first stream.
    trees: Mutex<HashMap<String, watch::Sender<u64>>>,
    /// How many commits moved any replica: the pages that read every agent.
    any: watch::Sender<u64>,
}

impl Default for Changes {
    fn default() -> Self {
        Self {
            fleet: watch::Sender::new(0),
            replicas: Mutex::default(),
            trees: Mutex::default(),
            any: watch::Sender::new(0),
        }
    }
}

/// The replicas a page reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reads<'a> {
    /// This agent's (or child's) replica.
    One(&'a str),
    /// This agent's replica and those of its children at every depth.
    Tree(&'a str),
    /// Every replica.
    All,
}

/// The watches of one page: `fleet.db`, and the replicas it reads.
pub struct Wake {
    fleet: watch::Receiver<u64>,
    replicas: watch::Receiver<u64>,
}

fn hold<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn bump(n: &mut u64) {
    *n = n.wrapping_add(1);
}

fn subscribe(map: &Mutex<HashMap<String, watch::Sender<u64>>>, key: &str) -> watch::Receiver<u64> {
    hold(map).entry(key.to_owned()).or_insert_with(|| watch::Sender::new(0)).subscribe()
}

impl Changes {
    /// After a write of `fleet.db`.
    pub(crate) fn wrote(&self) {
        self.fleet.send_modify(bump);
    }

    /// After a commit of `agent`'s replica up to `seq`: `agent` is a log's
    /// path, an agent or a child (`pm/lead/sub-7`), which also moves its
    /// agent's tree. A commit that adds no event (a heartbeat) wakes no one.
    pub fn committed(&self, agent: &str, seq: Seq) {
        let moved = {
            let mut all = hold(&self.replicas);
            let one = all.entry(agent.to_owned()).or_insert_with(|| watch::Sender::new(0));
            one.send_if_modified(|was| {
                let moved = *was != seq.get();
                *was = seq.get();
                moved
            })
        };
        if moved {
            let root = ChildPath::parse(agent).map(|p| p.root().to_string());
            if let Some(tree) = hold(&self.trees).get(root.as_deref().unwrap_or(agent)) {
                tree.send_modify(bump);
            }
            self.any.send_modify(bump);
        }
    }

    /// The watches of a page that reads `fleet.db` and the replicas of
    /// `reads`. Changes from now on wake it.
    pub fn wake(&self, reads: Reads<'_>) -> Wake {
        let replicas = match reads {
            Reads::One(a) => subscribe(&self.replicas, a),
            Reads::Tree(a) => subscribe(&self.trees, a),
            Reads::All => self.any.subscribe(),
        };
        Wake { fleet: self.fleet.subscribe(), replicas }
    }
}

impl Wake {
    /// Returns once a watch changed since the last return (or since
    /// [`Changes::wake`]). Changes in between are one wake.
    pub async fn changed(&mut self) {
        tokio::select! {
            Ok(()) = self.fleet.changed() => {}
            Ok(()) = self.replicas.changed() => {}
            // The senders live as long as the `Fleet`: never.
            else => std::future::pending().await,
        }
        self.fleet.mark_unchanged();
        self.replicas.mark_unchanged();
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    async fn woke(w: &mut Wake) -> bool {
        tokio::time::timeout(Duration::from_millis(50), w.changed()).await.is_ok()
    }

    #[tokio::test]
    async fn a_page_wakes_on_fleet_db_and_the_replicas_it_reads() {
        let c = Changes::default();
        let (mut pm, mut all) = (c.wake(Reads::One("pm")), c.wake(Reads::All));
        assert!(!woke(&mut pm).await && !woke(&mut all).await);
        c.wrote();
        c.wrote();
        assert!(woke(&mut pm).await && woke(&mut all).await);
        assert!(!woke(&mut pm).await, "two writes are one wake");
        c.committed("b", Seq(3));
        assert!(!woke(&mut pm).await && woke(&mut all).await);
        c.committed("pm", Seq(4));
        assert!(woke(&mut pm).await && woke(&mut all).await);
        c.committed("pm", Seq(4));
        assert!(!woke(&mut pm).await && !woke(&mut all).await, "a heartbeat wakes no one");
    }

    #[tokio::test]
    async fn a_tree_wakes_on_the_agents_and_its_childrens_commits_alone() {
        let c = Changes::default();
        let (mut tree, mut child) = (c.wake(Reads::Tree("pm")), c.wake(Reads::One("pm/lead")));
        c.committed("qa", Seq(3));
        c.committed("qa/sub-2", Seq(3));
        c.committed("pmx", Seq(3));
        assert!(!woke(&mut tree).await, "another agent's tree");
        c.committed("pm/lead/sub-7", Seq(2));
        assert!(woke(&mut tree).await && !woke(&mut child).await, "a grandchild");
        c.committed("pm/lead", Seq(5));
        assert!(woke(&mut tree).await && woke(&mut child).await);
        c.committed("pm", Seq(9));
        assert!(woke(&mut tree).await && !woke(&mut child).await, "the agent itself");
        c.committed("pm", Seq(9));
        assert!(!woke(&mut tree).await, "a heartbeat");
        c.wrote();
        assert!(woke(&mut tree).await);
    }
}

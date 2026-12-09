//! The removal of a child's data directory (`core/children.md`, "Log after
//! the end"; `agentd/replication.md`, "A child's data directory"): it goes
//! only once fleetd has every event of its log, which agentd pushes itself
//! when the child's own task is gone, or at once when it has no log, and
//! never when its log is there but does not open.

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use daffy_core::Seq;
use daffy_core::log::Row;
use daffy_core::proxy::AGENT;
use daffy_core::replica::{
    AcceptError, Accepted, After, Push, Replica, State as ReplicaState, batch,
};

use super::children::{items, parent, poll, run_child, spawn, spawned, started, subs, text, units};
use crate::children::watch::{self, Watch};
use crate::startup::DB;

// core/children.md, "Log after the end": a directory goes only once fleetd
// has every event, or at once when it holds no log. The subsession's own
// task is gone, so agentd pushes the tail fleetd lacks (daffy-a882).
#[tokio::test(flavor = "multi_thread")]
async fn agentd_pushes_a_dead_subsessions_tail_before_its_directory_goes() {
    let h = parent("children.worktree = false\n");
    let agent = spawned(&h, &[spawn("a"), spawn("b")], 0).await;
    let started = started(&agent);
    let (a, b) = (&started[0].0, &started[1].0);
    let dir_a = units(&h).subsession(&a.unit).unwrap().data;
    let dir_b = units(&h).subsession(&b.unit).unwrap().data;
    run_child(&h, &dir_a, vec![text("x")]).await;
    units(&h).vanish(&a.unit);
    units(&h).vanish(&b.unit); // Lost before its log was made.
    poll(&h, &agent);
    assert_eq!(items(&agent).len(), 2);
    let w = Watch::new(subs(&h));
    assert_eq!(w.clean(&agent.shared().store, None), Vec::<String>::new());
    assert!(dir_a.exists(), "no fleetd: the log stays");
    assert!(!dir_b.exists(), "no log: nothing to keep");
    let rows = {
        let log = crate::children::log_of(&dir_a).unwrap().unwrap();
        log.rows(Seq(0), u64::MAX).unwrap()
    };
    let path = format!("a/sub-{}", a.step_id);
    let fleetd = Fleetd::start(&h).await;
    fleetd.fill(&path, &dir_a, rows.len() - 1); // The child died one event short.
    fleetd.down.store(true, Ordering::SeqCst);
    let lines = clean_with(&h, &agent, &fleetd).await;
    assert_eq!(lines.len(), 1, "{lines:?}");
    let want = format!("agentd: cannot push the log of {path} to fleetd: fleetd answered 503");
    assert!(lines[0].starts_with(&want), "{}", lines[0]);
    assert!(dir_a.exists(), "fleetd is down: the log stays");
    fleetd.down.store(false, Ordering::SeqCst);
    assert_eq!(clean_with(&h, &agent, &fleetd).await, Vec::<String>::new());
    assert!(!dir_a.exists(), "fleetd has every event");
    assert_eq!(fleetd.rows(), rows, "the tail reached fleetd");
    let seen = fleetd.seen.lock().unwrap().clone();
    assert!(seen.iter().all(|s| *s == path), "{seen:?}");
}

/// A fleetd with one child's replica: a core [`Replica`], as fleetd's
/// replication feature. It takes the `x-daffy-agent` as the caller.
struct Fleetd {
    url: String,
    replica: Mutex<Option<Replica>>,
    path: std::path::PathBuf,
    clock: Arc<dyn daffy_core::Clock>,
    down: AtomicBool,
    /// The `x-daffy-agent` of each request.
    seen: Mutex<Vec<String>>,
}

impl Fleetd {
    async fn start(h: &super::Harness) -> Arc<Self> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let fleetd = Arc::new(Self {
            url: format!("http://{}", listener.local_addr().unwrap()),
            replica: Mutex::default(),
            path: h.data().join("replica.db"),
            clock: h.clock(),
            down: AtomicBool::new(false),
            seen: Mutex::default(),
        });
        let app = axum::Router::new()
            .route("/v1/replica", axum::routing::post(push))
            .route("/v1/replica/state", axum::routing::get(state))
            .with_state(fleetd.clone());
        tokio::spawn(async move { axum::serve(listener, app).await });
        fleetd
    }

    /// The replica, made at the first use with the epoch of `push`.
    fn accept(&self, caller: &str, push: &Push) -> Result<Accepted, AcceptError> {
        let mut replica = self.replica.lock().unwrap();
        let r = match replica.as_mut() {
            Some(r) => r,
            None => replica.insert(Replica::create(&self.path, push.epoch, self.clock.clone())?),
        };
        r.accept(caller, push)
    }

    /// Gives the replica the first `n` events of the log in `dir`.
    fn fill(&self, caller: &str, dir: &Path, n: usize) {
        let log = crate::children::log_of(dir).unwrap().unwrap();
        let mut push = batch(&log, &After::start(), u64::MAX).unwrap();
        push.events.truncate(n);
        self.accept(caller, &push).unwrap();
    }

    fn rows(&self) -> Vec<Row> {
        let mut replica = self.replica.lock().unwrap();
        replica.as_mut().map_or_else(Vec::new, |r| r.store().rows(Seq(0), u64::MAX).unwrap())
    }

    /// Whether it answers; keeps the request's `x-daffy-agent`.
    fn up(&self, headers: &HeaderMap) -> Option<String> {
        let agent = headers.get(AGENT)?.to_str().ok()?.to_owned();
        self.seen.lock().unwrap().push(agent.clone());
        (!self.down.load(Ordering::SeqCst)).then_some(agent)
    }
}

async fn push(State(f): State<Arc<Fleetd>>, headers: HeaderMap, Json(p): Json<Push>) -> Response {
    let Some(agent) = f.up(&headers) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    match f.accept(&agent, &p) {
        Ok(a) => Json(a).into_response(),
        Err(AcceptError::Refused(r)) => (StatusCode::CONFLICT, Json(r)).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
    }
}

async fn state(State(f): State<Arc<Fleetd>>, headers: HeaderMap) -> Response {
    if f.up(&headers).is_none() {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let replica = f.replica.lock().unwrap();
    let state = replica.as_ref().map_or_else(
        || ReplicaState { epoch: None, replicated_seq: Seq(0), last_hash: Row::none_hash() },
        |r| r.row().unwrap().state(),
    );
    Json(state).into_response()
}

/// A parent with one subsession that ran to its end and has its item;
/// the subsession's data directory.
async fn ended() -> (super::Harness, crate::agent::Agent, std::path::PathBuf) {
    let h = parent("children.worktree = false\n");
    let agent = spawned(&h, &[spawn("a")], 0).await;
    let s = started(&agent).remove(0).0;
    let dir = units(&h).subsession(&s.unit).unwrap().data;
    run_child(&h, &dir, vec![text("x")]).await;
    units(&h).vanish(&s.unit);
    poll(&h, &agent);
    assert_eq!(items(&agent).len(), 1);
    (h, agent, dir)
}

/// The lines of one clean with an empty fleetd that is up.
async fn clean(h: &super::Harness, agent: &crate::agent::Agent) -> Vec<String> {
    clean_with(h, agent, &*Fleetd::start(h).await).await
}

async fn clean_with(
    h: &super::Harness,
    agent: &crate::agent::Agent,
    fleetd: &Fleetd,
) -> Vec<String> {
    let link = crate::replication::Link::new(&fleetd.url);
    let rt = tokio::runtime::Handle::current();
    let (subs, store) = (subs(h), agent.shared().store.clone());
    tokio::task::spawn_blocking(move || Watch::new(subs).clean(&store, Some((&link, &rt))))
        .await
        .unwrap()
}

fn assert_kept(lines: &[String], dir: &Path, code: &str) {
    assert!(dir.join(DB).exists(), "the log is kept");
    assert_eq!(lines.len(), 1, "{lines:?}");
    let want = format!("agentd: cannot read the log in {}: ", dir.display());
    assert!(lines[0].starts_with(&want), "{}", lines[0]);
    assert!(lines[0].contains(&format!("({code}). The directory stays.\nhint: ")), "{}", lines[0]);
}

// agentd/replication.md, "A child's data directory": only no `agent.db` is
// no log. A corrupt one stays, with or without fleetd, clean after clean.
#[tokio::test(flavor = "multi_thread")]
async fn a_subsession_dir_whose_log_is_corrupt_stays() {
    let (h, agent, dir) = ended().await;
    std::fs::write(dir.join(DB), b"this is not an sqlite database, not at all").unwrap();
    for _ in 0..2 {
        assert_kept(&Watch::new(subs(&h)).clean(&agent.shared().store, None), &dir, "db_corrupt");
        assert_kept(&clean(&h, &agent).await, &dir, "db_corrupt");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_subsession_dir_whose_log_cannot_be_opened_stays() {
    let (h, agent, dir) = ended().await;
    let db = dir.join(DB);
    std::fs::set_permissions(&db, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::File::open(&db).is_ok() {
        return; // root reads any file: nothing to test
    }
    let lines = clean(&h, &agent).await;
    std::fs::set_permissions(&db, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_kept(&lines, &dir, "error");
    assert_eq!(clean(&h, &agent).await, Vec::<String>::new());
    assert!(!dir.exists(), "it opens again and fleetd has every event");
}

// A subagent's `sub/` that cannot be listed may hold a subsession's
// directory: the subagent's directory is not done.
#[test]
fn a_subagent_whose_sub_dir_cannot_be_read_is_not_done() {
    let h = parent("");
    let sub = h.data().join("children/lead/sub");
    std::fs::create_dir_all(sub.join("7")).unwrap();
    let subs = subs(&h);
    assert!(!subs.child_done("lead").unwrap(), "a subsession's directory is left");
    std::fs::remove_dir(sub.join("7")).unwrap();
    assert!(subs.child_done("lead").unwrap());
    std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o000)).unwrap();
    let done = subs.child_done("lead");
    let root = std::fs::read_dir(&sub).is_ok();
    std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o700)).unwrap();
    if !root {
        assert!(done.is_err(), "{done:?}");
    }
}

// Seeds 1793946822388057240 and 1794206448470640776 (daffy-68ccc9): a kill
// of agentd, or its exit after SIGTERM, in the removal of a child's
// directory left a part of it: no `agent.db`, and the rest there. The
// directory now goes in one rename; a kill after the rename leaves
// `.gone-<name>`, which the next clean removes, with or without fleetd.
#[tokio::test(flavor = "multi_thread")]
async fn a_kill_in_a_removal_leaves_the_directory_whole_or_renamed() {
    let (h, agent, dir) = ended().await;
    let sub = h.data().join("sub");
    let left = sub.join(format!("{}99", watch::GONE));
    std::fs::create_dir_all(&left).unwrap();
    std::fs::write(left.join("ended.json"), b"{}").unwrap();
    let lead = h.data().join("children").join(format!("{}lead", watch::GONE));
    std::fs::create_dir_all(lead.join("sub/7")).unwrap();
    std::fs::write(lead.join("definition.toml"), b"").unwrap();
    assert_eq!(subs(&h).with_dirs().unwrap(), vec![dir_id(&dir)], "a renamed part is no child");
    assert_eq!(subs(&h).on_vm().unwrap(), Vec::<String>::new());
    assert_eq!(Watch::new(subs(&h)).clean(&agent.shared().store, None), Vec::<String>::new());
    assert!(!left.exists(), "the part a kill left of a subsession's directory goes");
    assert!(!lead.exists(), "the part a kill left of a subagent's directory goes");
    assert!(dir.join(DB).exists(), "no fleetd: the log stays, whole");
    assert_eq!(clean(&h, &agent).await, Vec::<String>::new());
    assert!(!dir.exists(), "fleetd has every event");
    let rest: Vec<_> = std::fs::read_dir(&sub).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert!(rest.is_empty(), "the removal leaves nothing: {rest:?}");
}

// A removal first removes what a kill left of an earlier one of the name.
#[test]
fn a_removal_takes_the_renamed_part_of_an_earlier_one() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("lead");
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::write(dir.join(DB), b"").unwrap();
    std::fs::create_dir_all(root.path().join(format!("{}lead/sub", watch::GONE))).unwrap();
    watch::remove(&dir).unwrap();
    let rest: Vec<_> =
        std::fs::read_dir(root.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert!(rest.is_empty(), "nothing is left: {rest:?}");
}

// A directory another removal took first is removed, not an error: the
// agent's watcher thread and a test's own clean can race (daffy-4895f2).
#[test]
fn a_removal_of_a_directory_already_gone_is_no_error() {
    let root = tempfile::tempdir().unwrap();
    watch::remove(&root.path().join("lead")).unwrap();
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
}

/// The step id of a subsession's directory `dir`.
fn dir_id(dir: &Path) -> Seq {
    Seq(dir.file_name().unwrap().to_str().unwrap().parse().unwrap())
}

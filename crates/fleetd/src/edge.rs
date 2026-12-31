//! The edge secret in fleetd (`fleetd/auth.md`, "Edge secret",
//! daffy-435929): [`load`] reads the current and the previous secret at
//! start, [`check`] runs in the auth layer before any route.
//!
//! - The secrets come from `$CREDENTIALS_DIRECTORY/edge-secret` and
//!   `edge-secret.previous` (`LoadCredential=` of `/etc/daffy/edge-secret`
//!   and `/etc/daffy/edge-secret.previous`), or `--edge-secret` and
//!   `--edge-secret-previous`. A missing, empty or unreadable file is no
//!   secret and never stops fleetd: [`note`] gives the start a journal line.
//! - With no secret loaded and `--edge-secret-enforce`, every request with
//!   `X-Exedev-Source-Vm` gets 401 (fail closed); the dashboard still
//!   answers, so the operator can see and fix it.
//! - Journal lines: `edge_secret_refused` for a refusal, `edge_secret_ok`
//!   for a pass (with enforce on, only a pass of the previous secret), with
//!   the claimed VM, the peer and the count of `Authorization` values, so
//!   the rollout and a rotation see what the edge sends
//!   (`docs/runbooks/edge-secret.md`). They are coalesced per VM and
//!   outcome (`journal`): the first, then one per minute with the count.
//!   Past 256 keys a VM that is no attached agent shares one key per
//!   outcome, and its line says `vm=*`. Only fleetd writes that name: a
//!   claimed value that is no VM's name (`[a-z0-9-]+`) is logged as `vm=-`
//!   ([`vm`]), so a forged `X-Exedev-Source-Vm` forges neither a field nor
//!   the `vm=*` line the runbook reads (A3 step 2).
//!   With no secret loaded and no enforce there is nothing to check: no line.
//! - Each pass also updates fleetd's record of the last match of that
//!   secret ([`edge::MATCHED_CURRENT_FILE`], [`edge::MATCHED_PREVIOUS_FILE`]
//!   in the data directory, at most once a minute): `daffy fleet
//!   edge-secret retire` refuses while the previous one still matches.
//!   fleetd removes both at start ([`forget`]), so each is of the secrets
//!   this fleetd loaded.
//! - No line, note, record or error holds a byte of a secret.

mod journal;

use std::collections::HashSet;
use std::io::Write as _;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use daffy_core::Timestamp;
use daffy_core::control::ErrorBody;
use daffy_core::fleet::AgentName;
use daffy_core::fleet::auth::edge::{self, EdgeSecrets, Matched};
use daffy_core::fleet::auth::{self, Headers, Refusal};
use daffy_core::fleet::supervision;

use crate::fleet::error_body;
use crate::{Fleet, blocking};

/// The longest claimed VM name a journal line keeps, in chars.
const VM_MAX: usize = 64;

/// The two files fleetd reads: `--edge-secret` and
/// `--edge-secret-previous`, else those in `credentials`
/// (`$CREDENTIALS_DIRECTORY`); `None` when neither is given.
#[must_use]
pub fn paths(
    current: Option<PathBuf>,
    previous: Option<PathBuf>,
    credentials: Option<&Path>,
) -> [Option<PathBuf>; 2] {
    [
        current.or_else(|| credentials.map(|c| c.join(edge::CREDENTIAL))),
        previous.or_else(|| credentials.map(|c| c.join(edge::PREVIOUS_CREDENTIAL))),
    ]
}

/// The secrets of the two files: a missing, empty or unreadable one is no
/// secret.
#[must_use]
pub fn load(paths: &[Option<PathBuf>; 2]) -> EdgeSecrets {
    let [current, previous] = paths;
    let text = |p: Option<&Path>| p.and_then(|p| std::fs::read_to_string(p).ok());
    EdgeSecrets::new(text(current.as_deref()).as_deref(), text(previous.as_deref()).as_deref())
}

/// Removes fleetd's match records in `data` ([`edge::MATCHED_CURRENT_FILE`],
/// [`edge::MATCHED_PREVIOUS_FILE`]), at start: a record is then of the
/// secrets this fleetd loaded, never of an older fleetd's, whose current
/// secret may be the previous one now. A missing file is no error; another
/// failure stops the start, since a record left behind could open `retire`'s
/// gate for a secret this fleetd never loaded.
///
/// # Errors
///
/// Any failure of a removal other than [`std::io::ErrorKind::NotFound`].
pub(crate) fn forget(data: &Path) -> std::io::Result<()> {
    for m in [Matched::Current, Matched::Previous] {
        let path = data.join(edge::matched_file(m));
        if let Err(e) = std::fs::remove_file(&path)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return Err(e);
        }
    }
    Ok(())
}

/// The start's journal note on `secrets`: when fleetd has none, and when
/// a previous one is loaded. It holds no byte of a secret.
#[must_use]
pub fn note(secrets: &EdgeSecrets, enforce: bool) -> Option<String> {
    if secrets.is_empty() {
        let then = if enforce {
            "every request with X-Exedev-Source-Vm gets 401 (--edge-secret-enforce)"
        } else {
            "no request is checked (no --edge-secret-enforce)"
        };
        return Some(format!(
            "fleetd: no edge secret loaded ({CURRENT} missing, empty or unreadable): {then}. Run \
             sudo daffy fleet edge-secret init, then restart fleetd (docs/runbooks/edge-secret.md)",
            CURRENT = edge::CREDENTIAL
        ));
    }
    secrets.has_previous().then(|| {
        "fleetd: edge secret: the current and the previous one are accepted; run sudo daffy \
         fleet edge-secret retire once exe.dev has the new one"
            .to_owned()
    })
}

/// The claimed VM name for a journal line: the first value, lossy, trimmed,
/// at most [`VM_MAX`] chars, and only when it can be a VM's name
/// ([`AgentName::is_valid`]); else no name, which the line shows as `vm=-`.
/// A forged value with a space, an `=` or a `*` therefore forges no field,
/// and no `vm=*`: that name is fleetd's own shared key (`journal`).
fn vm(headers: &Headers<'_>) -> String {
    let first = headers.source_vm.first().copied().unwrap_or_default();
    let text = String::from_utf8_lossy(first);
    let name: String = text.trim().chars().take(VM_MAX).collect();
    if AgentName::is_valid(&name) { name } else { String::new() }
}

/// fleetd's memory of the edge check ([`Fleet::shared`]): the journal's
/// windows, when it last wrote each match record, and the attached agents
/// it last read.
#[derive(Default)]
struct EdgeLog {
    lines: Mutex<journal::Coalesce>,
    recorded: Mutex<[Option<Instant>; 2]>,
    /// The attached agents' names, and when they were read
    /// ([`EdgeLog::attached`]).
    agents: Mutex<Option<(Instant, Arc<HashSet<String>>)>>,
}

impl EdgeLog {
    /// Writes `at`, in unix seconds, to the record of a match of `m` in
    /// `data`, unless it did within [`journal::WINDOW`]. Atomic: a temp
    /// file, then a rename. A failure is no refusal: `retire` then refuses
    /// for want of a record.
    fn record(&self, data: &Path, m: Matched, at: Timestamp, now: Instant) {
        let i = usize::from(m == Matched::Previous);
        {
            let mut last = self.recorded.lock().unwrap_or_else(PoisonError::into_inner);
            if last[i].is_some_and(|t| now.saturating_duration_since(t) < journal::WINDOW) {
                return;
            }
            last[i] = Some(now);
        }
        let name = edge::matched_file(m);
        let tmp = data.join(format!(".{name}.tmp"));
        let secs = at.as_millis().div_euclid(1000);
        let _ = std::fs::write(&tmp, format!("{secs}\n"))
            .and_then(|()| std::fs::rename(&tmp, data.join(name)));
    }

    /// The names in the cache when they are fresh at `now`.
    fn fresh(&self, now: Instant) -> Option<Arc<HashSet<String>>> {
        let agents = self.agents.lock().unwrap_or_else(PoisonError::into_inner);
        let (at, names) = agents.as_ref()?;
        if now.saturating_duration_since(*at) < journal::WINDOW {
            Some(Arc::clone(names))
        } else {
            None
        }
    }

    /// The names in the cache, fresh or not.
    fn cached(&self) -> Option<Arc<HashSet<String>>> {
        let agents = self.agents.lock().unwrap_or_else(PoisonError::into_inner);
        agents.as_ref().map(|(_, names)| Arc::clone(names))
    }

    /// Remembers `names` as read at `now`.
    fn remember(&self, now: Instant, names: &Arc<HashSet<String>>) {
        let mut agents = self.agents.lock().unwrap_or_else(PoisonError::into_inner);
        *agents = Some((now, Arc::clone(names)));
    }

    /// Whether `vm` is an attached agent: a VM's agent in `fleet.db`
    /// (`supervision::agents`, as the dashboard lists them). The names are
    /// read at most once per [`journal::WINDOW`] ([`read_agents`]: off the
    /// async threads, under no lock), so a flood costs no read per request;
    /// an agent added since shows up within a minute. A failed read is not
    /// cached: the last good names stay (or none), and the next request asks
    /// again.
    async fn attached(&self, fleet: &Fleet, vm: &str, now: Instant) -> bool {
        self.attached_by(vm, now, read_agents(fleet)).await
    }

    /// [`EdgeLog::attached`] with the read given, so that a test can fail it.
    async fn attached_by(
        &self,
        vm: &str,
        now: Instant,
        read: impl Future<Output = Result<Arc<HashSet<String>>, ErrorBody>>,
    ) -> bool {
        if let Some(names) = self.fresh(now) {
            return names.contains(vm);
        }
        let stale = self.cached();
        match read.await {
            Ok(names) => {
                self.remember(now, &names);
                names.contains(vm)
            }
            Err(_) => stale.is_some_and(|names| names.contains(vm)),
        }
    }

    /// [`journal::Coalesce::admit`] for `vm`, with the attached-agent answer
    /// read off the async threads: the windows' lock is held for one call
    /// ([`EdgeLog::step`]) and never across an await.
    async fn admit(
        &self,
        fleet: &Fleet,
        vm: &str,
        outcome: &'static str,
        now: Instant,
    ) -> Option<journal::Admitted> {
        let first = self.step(vm, outcome, now, None);
        let step = if first == journal::Admit::Ask {
            let attached = self.attached(fleet, vm, now).await;
            self.step(vm, outcome, now, Some(attached))
        } else {
            first
        };
        match step {
            journal::Admit::Line(admitted) => Some(admitted),
            // `Ask` cannot come again: the second call is told the answer.
            journal::Admit::Counted | journal::Admit::Ask => None,
        }
    }

    /// One [`journal::Coalesce::admit`] under the windows' lock, which it
    /// drops before it returns.
    fn step(
        &self,
        vm: &str,
        outcome: &'static str,
        now: Instant,
        attached: Option<bool>,
    ) -> journal::Admit {
        let mut lines = self.lines.lock().unwrap_or_else(PoisonError::into_inner);
        lines.admit(vm, outcome, now, attached)
    }
}

/// The attached agents' names from `fleet.db` (`supervision::agents`), read
/// off the async threads ([`blocking`]) and under no lock.
async fn read_agents(fleet: &Fleet) -> Result<Arc<HashSet<String>>, ErrorBody> {
    let fleet = fleet.clone();
    blocking(move || fleet.write(|db| supervision::agents(db.db())).map_err(|e| error_body(&e)))
        .await
        .map(|names| Arc::new(names.into_iter().collect()))
}

/// The edge check of a request from `peer` (the auth layer's first step):
/// `Err` only under enforce, for a request with `X-Exedev-Source-Vm` and no
/// right secret. Writes its journal line (coalesced) and the match record.
///
/// # Errors
///
/// [`Refusal::EdgeSecret`]: fleetd answers 401.
pub(crate) async fn check(
    fleet: &Fleet,
    headers: &Headers<'_>,
    peer: Option<SocketAddr>,
) -> Result<(), Refusal> {
    let settings = fleet.settings();
    let Some(c) = auth::edge_check(headers, &settings.edge_secrets) else { return Ok(()) };
    let enforce = settings.edge_enforce;
    let log = fleet.shared(EdgeLog::default);
    let now = Instant::now();
    if let Ok(m) = c.verdict {
        log.record(fleet.data(), m, fleet.clock().now(), now);
    }
    if (enforce || !settings.edge_secrets.is_empty()) && c.logged(enforce) {
        let vm = vm(headers);
        let peer = peer.map_or_else(|| "unknown".to_owned(), |p| p.to_string());
        let line = log.admit(fleet, &vm, c.outcome(), now).await.and_then(|a| {
            let shown = if a.shared { journal::OVERFLOW_VM } else { vm.as_str() };
            c.line(shown, &peer, enforce, a.repeats)
        });
        if let Some(line) = line {
            let _ = std::io::stderr().write_all(line.as_bytes());
        }
    }
    match c.verdict {
        Err(reason) if enforce => Err(Refusal::EdgeSecret(reason)),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use daffy_core::fleet::SOURCE_VM;
    use daffy_core::fleet::{DB, FleetDb, definitions};
    use daffy_core::{Clock, FakeClock};

    use crate::Settings;

    const SECRET: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn a_missing_file_is_no_secret_and_a_note() {
        let dir = tempfile::tempdir().unwrap();
        let p = paths(None, None, Some(dir.path()));
        let s = load(&p);
        assert!(s.is_empty(), "no file: no secret");
        let on = note(&s, true).unwrap();
        assert!(on.contains("gets 401") && on.contains("edge-secret init"), "{on}");
        let off = note(&s, false).unwrap();
        assert!(off.contains("no request is checked"), "{off}");
        assert!(load(&[None, None]).is_empty(), "no credentials directory");
    }

    #[test]
    fn the_files_give_the_current_and_the_previous_secret() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(edge::CREDENTIAL), format!("{SECRET}\n")).unwrap();
        std::fs::write(dir.path().join(edge::PREVIOUS_CREDENTIAL), "").unwrap();
        let p = paths(None, None, Some(dir.path()));
        let s = load(&p);
        assert_eq!(s, EdgeSecrets::new(Some(SECRET), None));
        assert_eq!(note(&s, true), None, "one secret: nothing to note");
        std::fs::write(dir.path().join(edge::PREVIOUS_CREDENTIAL), "old\n").unwrap();
        let s = load(&p);
        assert!(s.has_previous(), "a rotation");
        let n = note(&s, true).unwrap();
        assert!(n.contains("retire") && !n.contains(SECRET), "{n}");
        let flag = dir.path().join("other");
        assert_eq!(paths(Some(flag.clone()), None, Some(dir.path()))[0], Some(flag));
    }

    #[test]
    fn forget_removes_the_records_and_stops_on_another_error() {
        let dir = tempfile::tempdir().unwrap();
        let current = dir.path().join(edge::MATCHED_CURRENT_FILE);
        std::fs::write(&current, "1764600000\n").unwrap();
        forget(dir.path()).unwrap();
        assert!(!current.exists(), "removed at start");
        forget(dir.path()).unwrap();
        let previous = dir.path().join(edge::MATCHED_PREVIOUS_FILE);
        std::fs::create_dir(&previous).unwrap();
        assert!(forget(dir.path()).is_err(), "a record that is not a file stops the start");
    }

    /// The journal name of the one claimed VM `value`.
    fn claimed(value: &[u8]) -> String {
        vm(&Headers::new([(SOURCE_VM, value)]))
    }

    #[test]
    fn a_forged_source_vm_is_no_name_and_no_shared_key() {
        assert_eq!(claimed(b"pm"), "pm");
        assert_eq!(claimed(b"daffy-agent-1"), "daffy-agent-1");
        assert_eq!(claimed(b" pm "), "pm", "trimmed");
        assert_eq!(claimed(b""), "", "no value: no name");
        assert_eq!(claimed(b"*"), "", "a wildcard is no VM's name");
        assert_eq!(claimed(b"PM"), "", "a VM's name is a-z, 0-9 and -");
        assert_eq!(claimed(b"pm peer=127.0.0.1:1"), "", "no field can be forged");
        assert_eq!(claimed(&[b'a'; VM_MAX + 10]).len(), VM_MAX, "cut to VM_MAX");
        // The line says `vm=-`, never the shared `vm=*` the runbook reads.
        let check = EdgeSecrets::default().check(&[&b"guess"[..]]);
        let line = check.line(&claimed(b"*"), "127.0.0.1:1", false, 0).unwrap();
        assert!(line.starts_with("edge_secret_refused vm=- peer=127.0.0.1:1 "), "{line}");
    }

    /// A fleet on `dir` whose `fleet.db` has the definitions schema and the
    /// agents `names`.
    fn fleet(dir: &Path, names: &[&str]) -> Fleet {
        let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
        let mut db = FleetDb::open(&dir.join(DB), Arc::clone(&clock)).unwrap();
        db.migrate(&[definitions::SCHEMA]).unwrap();
        for name in names {
            let sql = "INSERT INTO agents (name, created_at) VALUES (?1, 0)";
            db.db().execute(sql, [*name]).unwrap();
        }
        Fleet::new(db, clock, dir.to_owned(), Arc::new(Settings::new("https://fleet.exe.xyz")))
            .unwrap()
    }

    /// A fleet on `dir` whose `fleet.db` has no schema: every read fails.
    fn broken_fleet(dir: &Path) -> Fleet {
        let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
        let db = FleetDb::open(&dir.join(DB), Arc::clone(&clock)).unwrap();
        Fleet::new(db, clock, dir.to_owned(), Arc::new(Settings::new("https://fleet.exe.xyz")))
            .unwrap()
    }

    /// `log`'s windows full of forged names at `now`, which asks for nothing.
    async fn flood(log: &EdgeLog, fleet: &Fleet, now: Instant) {
        for i in 0..journal::KEYS_MAX {
            let line = log.admit(fleet, &format!("vm{i}"), "missing", now).await;
            assert!(line.is_some_and(|a| !a.shared), "vm{i}: a key of its own");
        }
    }

    #[tokio::test]
    async fn a_full_map_reads_the_attached_agents_off_the_async_threads() {
        let dir = tempfile::tempdir().unwrap();
        let fleet = fleet(dir.path(), &["pm"]);
        let log = EdgeLog::default();
        let now = Instant::now();
        flood(&log, &fleet, now).await;
        let forged = log.admit(&fleet, "forged", "missing", now).await.unwrap();
        assert!(forged.shared, "a stranger past the full map: vm=*");
        let names = log.fresh(now).unwrap();
        assert!(names.contains("pm"), "the read filled the cache: {names:?}");
        let pm = log.admit(&fleet, "pm", "missing", now).await.unwrap();
        assert!(!pm.shared, "an attached agent keeps its own key past a flood");
    }

    #[tokio::test]
    async fn a_failed_agents_read_is_not_cached_as_no_agent() {
        let dir = tempfile::tempdir().unwrap();
        let fleet = broken_fleet(dir.path());
        let log = EdgeLog::default();
        let now = Instant::now();
        flood(&log, &fleet, now).await;
        let forged = log.admit(&fleet, "forged", "missing", now).await.unwrap();
        assert!(forged.shared, "a failed read is no agent");
        assert!(log.fresh(now).is_none(), "and is not cached: the next request asks again");
    }

    #[tokio::test]
    async fn a_failed_read_keeps_the_last_good_names_and_asks_again() {
        let log = EdgeLog::default();
        let now = Instant::now();
        let pm = Arc::new(HashSet::from(["pm".to_owned()]));
        assert!(log.attached_by("pm", now, async { Ok(Arc::clone(&pm)) }).await);
        assert!(log.fresh(now).is_some(), "a good read is cached");
        let failed = Err(ErrorBody::new("internal", "no agents table", None));
        let later = now + journal::WINDOW;
        assert!(log.attached_by("pm", later, async { failed }).await, "the last good names");
        assert!(log.fresh(later).is_none(), "a failed read renews no window: the next asks again");
        assert!(log.fresh(now).is_some(), "the cache keeps the good read's time");
    }
}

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
//!   outcome, and its line says `vm=*`.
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
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use daffy_core::Timestamp;
use daffy_core::fleet::auth::edge::{self, EdgeSecrets, Matched};
use daffy_core::fleet::auth::{self, Headers, Refusal};
use daffy_core::fleet::supervision;

use crate::Fleet;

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
/// failure is none either (`retire` checks fleetd's start time too).
pub(crate) fn forget(data: &Path) {
    for m in [Matched::Current, Matched::Previous] {
        let _ = std::fs::remove_file(data.join(edge::matched_file(m)));
    }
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

/// The claimed VM name for a journal line: the first value, lossy, at most
/// [`VM_MAX`] chars.
fn vm(headers: &Headers<'_>) -> String {
    let first = headers.source_vm.first().copied().unwrap_or_default();
    String::from_utf8_lossy(first).trim().chars().take(VM_MAX).collect()
}

/// fleetd's memory of the edge check ([`Fleet::shared`]): the journal's
/// windows, when it last wrote each match record, and the attached agents
/// it last read.
#[derive(Default)]
struct EdgeLog {
    lines: Mutex<journal::Coalesce>,
    recorded: Mutex<[Option<Instant>; 2]>,
    agents: Mutex<Option<(Instant, HashSet<String>)>>,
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

    /// Whether `vm` is an attached agent: a VM's agent in `fleet.db`
    /// (`supervision::agents`, as the dashboard lists them). The names are
    /// read at most once per [`journal::WINDOW`], so a flood costs no read
    /// per request; an agent added since shows up within a minute. A failed
    /// read is no agent.
    fn attached(&self, fleet: &Fleet, vm: &str, now: Instant) -> bool {
        let mut agents = self.agents.lock().unwrap_or_else(PoisonError::into_inner);
        let fresh = agents
            .as_ref()
            .is_some_and(|(at, _)| now.saturating_duration_since(*at) < journal::WINDOW);
        if !fresh {
            let names = fleet.write(|db| supervision::agents(db.db())).unwrap_or_default();
            *agents = Some((now, names.into_iter().collect()));
        }
        agents.as_ref().is_some_and(|(_, names)| names.contains(vm))
    }

    /// [`journal::Coalesce::admit`] under the lock; an attached agent of
    /// `fleet` keeps its own key.
    fn admit(
        &self,
        fleet: &Fleet,
        vm: &str,
        outcome: &'static str,
        now: Instant,
    ) -> Option<journal::Admitted> {
        let mut lines = self.lines.lock().unwrap_or_else(PoisonError::into_inner);
        lines.admit(vm, outcome, now, |vm| self.attached(fleet, vm, now))
    }
}

/// The edge check of a request from `peer` (the auth layer's first step):
/// `Err` only under enforce, for a request with `X-Exedev-Source-Vm` and no
/// right secret. Writes its journal line (coalesced) and the match record.
///
/// # Errors
///
/// [`Refusal::EdgeSecret`]: fleetd answers 401.
pub(crate) fn check(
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
        let line = log.admit(fleet, &vm, c.outcome(), now).and_then(|a| {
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
}

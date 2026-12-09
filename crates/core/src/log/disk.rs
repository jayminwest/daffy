//! `check_disk` (`core/log.md`, "Functions"): at each step boundary, at most
//! once a minute, compare the free space of the `<data>` filesystem with
//! `limits.disk_alert`, and raise `disk_low` at most once an hour.
//!
//! The hour counts from the last `disk_low` in the log, so a restart does not
//! raise it again early.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::payloads::AlertRaised;
use super::{LogError, Result, Store};
use crate::units::Percent;
use crate::{Seq, Timestamp};

/// The least time between two measures.
pub const CHECK_EVERY: Duration = Duration::from_secs(60);

/// The least time between two `disk_low` alerts.
pub const ALERT_EVERY: Duration = Duration::from_secs(3_600);

/// The space of one filesystem, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiskSpace {
    /// Bytes an unprivileged process can still write.
    pub free: u64,
    pub total: u64,
}

impl DiskSpace {
    /// Measures the filesystem that holds `path` (`statvfs`).
    ///
    /// # Errors
    ///
    /// [`LogError::Storage`] when `statvfs` fails, for example for a missing path.
    pub fn of(path: &Path) -> Result<Self> {
        let st = nix::sys::statvfs::statvfs(path).map_err(|e| LogError::Storage {
            detail: format!("free space of {}: {e}", path.display()),
        })?;
        let unit = widen(st.fragment_size());
        Ok(Self {
            free: widen(st.blocks_available()).saturating_mul(unit),
            total: widen(st.blocks()).saturating_mul(unit),
        })
    }

    /// Free space as a whole percent of the total, rounded down. An empty
    /// filesystem (total 0) has 0% free.
    #[must_use]
    pub fn free_percent(self) -> Percent {
        if self.total == 0 {
            return Percent(0);
        }
        let pct = u128::from(self.free) * 100 / u128::from(self.total);
        Percent(u8::try_from(pct.min(100)).unwrap_or(100))
    }

    /// Whether the free space is under `limit`, exactly (not rounded).
    #[must_use]
    pub fn is_under(self, limit: Percent) -> bool {
        u128::from(self.free) * 100 < u128::from(limit.0) * u128::from(self.total)
    }
}

/// `statvfs` field types differ by platform; each one fits in a `u64`.
fn widen<T: Into<u64>>(n: T) -> u64 {
    n.into()
}

/// How [`DiskCheck::run`] measures a filesystem: [`DiskSpace::of`] in
/// agentd, a fixed value in tests, so the host's real disk cannot change
/// their result.
pub type Measure = fn(&Path) -> Result<DiskSpace>;

/// The state of `check_disk` for one `<data>` directory. agentd keeps one
/// and calls [`DiskCheck::run`] at each step boundary.
#[derive(Debug, Clone)]
pub struct DiskCheck {
    path: PathBuf,
    limit: Percent,
    measure: Measure,
    last_measure: Option<Timestamp>,
}

impl DiskCheck {
    /// A check of the filesystem of `data` against `limit`
    /// (`limits.disk_alert`), measured by `measure`.
    #[must_use]
    pub fn new(data: impl Into<PathBuf>, limit: Percent, measure: Measure) -> Self {
        Self { path: data.into(), limit, measure, last_measure: None }
    }

    /// `check_disk()`: measures and raises `disk_low` if due. Returns the
    /// seq of the alert, if it raised one.
    ///
    /// # Errors
    ///
    /// As [`DiskCheck::run_with`].
    pub fn run(&mut self, store: &mut Store, stderr: &mut dyn Write) -> Result<Option<Seq>> {
        self.run_with(store, self.measure, stderr)
    }

    /// [`DiskCheck::run`] with the measure given, for agentd's tests and ours.
    /// Calls `measure` at most once a minute. Raises `disk_low` when the free
    /// space is under the limit and the last `disk_low` in the log is an hour
    /// old or more (or absent).
    ///
    /// # Errors
    ///
    /// The error of `measure`; the errors of [`Store::raise`].
    pub fn run_with(
        &mut self,
        store: &mut Store,
        measure: impl FnOnce(&Path) -> Result<DiskSpace>,
        stderr: &mut dyn Write,
    ) -> Result<Option<Seq>> {
        let now = store.clock.now();
        if self.last_measure.is_some_and(|t| now.saturating_since(t) < CHECK_EVERY && now >= t) {
            return Ok(None);
        }
        self.last_measure = Some(now);
        let space = measure(&self.path)?;
        if !space.is_under(self.limit) {
            return Ok(None);
        }
        if last_disk_low(store)?.is_some_and(|t| now.saturating_since(t) < ALERT_EVERY && now >= t)
        {
            return Ok(None);
        }
        let alert = AlertRaised::disk_low(&self.path, space.free_percent(), self.limit);
        store.raise(&alert, stderr).map(Some)
    }
}

/// The `ts` of the last `alert_raised{disk_low}` in the log, by seq.
fn last_disk_low(store: &Store) -> Result<Option<Timestamp>> {
    use rusqlite::OptionalExtension;
    let ts = store
        .conn
        .query_row(
            "SELECT ts FROM events WHERE kind = 'alert_raised'
               AND json_extract(payload, '$.code') = 'disk_low'
             ORDER BY seq DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    Ok(ts.map(Timestamp))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::log::tests::fixture;
    use crate::log::{EventKind, payloads::AlertCode};

    const LOW: DiskSpace = DiskSpace { free: 5, total: 100 };
    const OK: DiskSpace = DiskSpace { free: 50, total: 100 };

    fn disk_lows(store: &Store) -> usize {
        let all = store.read(..).unwrap();
        all.iter()
            .filter(
                |e| matches!(&e.kind, EventKind::AlertRaised(a) if a.code == AlertCode::DiskLow),
            )
            .count()
    }

    /// core/log.md: given free space under `limits.disk_alert`, then the log
    /// has one `alert_raised{disk_low}` per hour.
    #[test]
    fn low_free_space_raises_disk_low_once_per_hour() {
        let (fx, mut store) = fixture();
        let mut check = DiskCheck::new("/data", Percent(10), DiskSpace::of);
        let mut err = Vec::new();
        let mut measures = 0;
        // Two hours of step boundaries, every 10 s.
        for _ in 0..720 {
            check
                .run_with(
                    &mut store,
                    |_| {
                        measures += 1;
                        Ok(LOW)
                    },
                    &mut err,
                )
                .unwrap();
            fx.clock.advance(Duration::from_secs(10));
        }
        assert_eq!(disk_lows(&store), 2);
        assert_eq!(measures, 120, "at most once a minute");
        let err = String::from_utf8(err).unwrap();
        assert_eq!(err, "alert disk_low: /data has 5% free. The limit is 10%.\n".repeat(2));
    }

    #[test]
    fn enough_free_space_raises_nothing() {
        let (_fx, mut store) = fixture();
        let mut check = DiskCheck::new("/data", Percent(10), DiskSpace::of);
        let mut err = Vec::new();
        assert_eq!(check.run_with(&mut store, |_| Ok(OK), &mut err).unwrap(), None);
        assert_eq!(store.read(..).unwrap(), vec![]);
        assert_eq!(err, b"");
    }

    #[test]
    fn the_hour_counts_from_the_log_across_restarts() {
        let (fx, mut store) = fixture();
        let mut err = Vec::new();
        DiskCheck::new("/data", Percent(10), DiskSpace::of)
            .run_with(&mut store, |_| Ok(LOW), &mut err)
            .unwrap();
        fx.clock.advance(Duration::from_mins(30));
        // A new DiskCheck, as after a restart: the log says it is too soon.
        let mut check = DiskCheck::new("/data", Percent(10), DiskSpace::of);
        assert_eq!(check.run_with(&mut store, |_| Ok(LOW), &mut err).unwrap(), None);
        fx.clock.advance(Duration::from_mins(30));
        assert!(check.run_with(&mut store, |_| Ok(LOW), &mut err).unwrap().is_some());
        assert_eq!(disk_lows(&store), 2);
    }

    #[test]
    fn a_failed_measure_is_an_error_naming_the_path() {
        let (_fx, mut store) = fixture();
        let mut check = DiskCheck::new("/no/such/dir/for/daffy", Percent(10), DiskSpace::of);
        let err = check.run(&mut store, &mut Vec::new()).unwrap_err();
        assert!(err.to_string().contains("/no/such/dir/for/daffy"), "{err}");
    }

    #[test]
    fn measures_a_real_filesystem() {
        let dir = tempfile::tempdir().unwrap();
        let space = DiskSpace::of(dir.path()).unwrap();
        assert!(space.total > 0 && space.free <= space.total);
        assert!(space.free_percent().0 <= 100);
    }

    #[test]
    fn under_is_exact_and_percent_rounds_down() {
        let s = DiskSpace { free: 999, total: 10_000 };
        assert!(s.is_under(Percent(10)));
        assert_eq!(s.free_percent(), Percent(9));
        assert!(!DiskSpace { free: 1_000, total: 10_000 }.is_under(Percent(10)));
        assert_eq!(DiskSpace { free: 0, total: 0 }.free_percent(), Percent(0));
        assert!(!DiskSpace { free: 0, total: 0 }.is_under(Percent(10)));
    }
}

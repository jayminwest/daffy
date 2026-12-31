//! [`Fleet`]: what every feature gets at mount. The one writer of
//! `fleet.db`, the clock, the data directory, the settings and the stop
//! signal.

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use daffy_core::Clock;
use daffy_core::control::ErrorBody;
use daffy_core::fleet::{DB, FleetDb, FleetError};
use tokio::sync::watch;
use tokio::time::Instant;

use crate::Settings;
use crate::changes::Changes;
use crate::vm_driver::Driver;

/// A cheap handle; clone it into routers, ops and tasks.
#[derive(Clone)]
pub struct Fleet {
    db: Arc<Mutex<FleetDb>>,
    clock: Arc<dyn Clock>,
    data: PathBuf,
    settings: Arc<Settings>,
    changes: Arc<Changes>,
    /// True once the stop starts ([`Fleet::stopping`]).
    stop: Arc<watch::Sender<bool>>,
    /// [`Fleet::shared`]: one value per type.
    shared: Arc<Mutex<HashMap<TypeId, Arc<dyn Any + Send + Sync>>>>,
    /// The configured VM driver (`--vm-driver`).
    driver: Arc<Driver>,
}

impl Fleet {
    /// A fleet with the VM driver of `settings`.
    ///
    /// # Errors
    ///
    /// The configured driver cannot be built: a missing `--aws-*` flag, an
    /// invalid AWS configuration or missing AWS credentials. The message
    /// names the flag or variable and never a value.
    pub(crate) fn new(
        db: FleetDb,
        clock: Arc<dyn Clock>,
        data: PathBuf,
        settings: Arc<Settings>,
    ) -> Result<Self, String> {
        let driver = settings.driver(clock.clone())?;
        Ok(Self::new_with_driver(db, clock, data, settings, driver))
    }

    /// A fleet with `driver`, for tests and callers that build it themselves.
    pub(crate) fn new_with_driver(
        db: FleetDb,
        clock: Arc<dyn Clock>,
        data: PathBuf,
        settings: Arc<Settings>,
        driver: Driver,
    ) -> Self {
        Self {
            db: Arc::new(Mutex::new(db)),
            clock,
            data,
            settings,
            changes: Arc::default(),
            stop: Arc::new(watch::channel(false).0),
            shared: Arc::default(),
            driver: Arc::new(driver),
        }
    }

    /// The configured VM driver (`--vm-driver`).
    #[must_use]
    pub fn driver(&self) -> &Arc<Driver> {
        &self.driver
    }

    /// Runs `f` on the one writer. It holds the lock for `f` only: never
    /// call it across an await (use [`blocking`] from async code), and keep
    /// `f` to one read or one transaction. Then, if `f` changed a row, it
    /// sets the `fleet.db` watch of [`Fleet::changes`]: a write that
    /// changes nothing (the watch's copy of no new alert, a push's delete
    /// of no rejection) wakes no stream.
    ///
    /// # Errors
    ///
    /// The error of `f`.
    pub fn write<T>(
        &self,
        f: impl FnOnce(&mut FleetDb) -> Result<T, FleetError>,
    ) -> Result<T, FleetError> {
        let (done, changed) = {
            let mut db = self.lock();
            let before = db.db().total_changes();
            let done = f(&mut db);
            (done, db.db().total_changes() != before)
        };
        if changed {
            self.changes.wrote();
        }
        done
    }

    /// A connection of its own, for reads that must not wait for the writer
    /// (long-polls, logs).
    ///
    /// # Errors
    ///
    /// IO and SQLite failures.
    pub fn reader(&self) -> Result<FleetDb, FleetError> {
        FleetDb::open(&self.data.join(DB), self.clock.clone())
    }

    #[must_use]
    pub fn clock(&self) -> &Arc<dyn Clock> {
        &self.clock
    }

    #[must_use]
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// The watches of `fleet.db` and of each replica: the dashboard's
    /// streams wait on them (`fleetd/dashboard.md`, "Live updates").
    #[must_use]
    pub fn changes(&self) -> &Changes {
        &self.changes
    }

    /// Starts the stop (`fleetd/supervision.md`, "Stop"): every
    /// [`Fleet::stopping`] resolves.
    pub(crate) fn stop(&self) {
        self.stop.send_replace(true);
    }

    /// Resolves once the stop starts, at once if it has. The ports' drain
    /// and every wait that would outlast it (a long-poll, a live stream)
    /// end on it, so a stop waits for none of them.
    pub fn stopping(&self) -> impl Future<Output = ()> + Send + 'static {
        let mut rx = self.stop.subscribe();
        async move {
            let _ = rx.wait_for(|stopped| *stopped).await;
        }
    }

    /// Whether the stop has started.
    #[must_use]
    pub fn stopped(&self) -> bool {
        *self.stop.borrow()
    }

    /// A long-poll's wait: for `wake` until `until`, unless the stop
    /// starts first. True when `wake` came; false at `until` or the stop,
    /// where a long-poll answers 204.
    pub async fn wait(&self, until: Instant, wake: impl Future<Output = ()>) -> bool {
        tokio::select! {
            woken = tokio::time::timeout_at(until, wake) => woken.is_ok(),
            () = self.stopping() => false,
        }
    }

    /// fleetd's data directory (`/var/lib/fleetd`).
    #[must_use]
    pub fn data(&self) -> &Path {
        &self.data
    }

    /// This fleetd's one `T`, made by `init` on the first call: a
    /// feature's memory that another feature reads (supervision's VM
    /// states and contacts, for the dashboard's status column).
    #[must_use]
    pub fn shared<T: Any + Send + Sync>(&self, init: impl FnOnce() -> T) -> Arc<T> {
        let mut all = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
        let one = all.entry(TypeId::of::<T>()).or_insert_with(|| Arc::new(init())).clone();
        drop(all);
        one.downcast().unwrap_or_else(|_| unreachable!("the slot of T holds a T"))
    }

    fn lock(&self) -> MutexGuard<'_, FleetDb> {
        match self.db.lock() {
            Ok(db) => db,
            Err(poisoned) => poisoned.into_inner(),
        }
    }
}

/// The answer body of a [`FleetError`], for HTTP and the socket.
#[must_use]
pub fn error_body(e: &FleetError) -> ErrorBody {
    ErrorBody::new(e.code(), e.to_string(), e.hint().map(str::to_owned))
}

/// Runs blocking work (the DB) off the async threads.
///
/// # Errors
///
/// The error of `f`, or `internal` when the task panicked.
pub async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, ErrorBody> + Send + 'static,
) -> Result<T, ErrorBody> {
    tokio::task::spawn_blocking(f).await.unwrap_or_else(|e| {
        Err(ErrorBody::new("internal", format!("the request failed: {e}"), None))
    })
}

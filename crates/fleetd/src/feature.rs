//! [`Feature`]: one fleetd capability (definitions, replication, model
//! proxy, supervision), and [`Parts`], what it mounts.
//!
//! A feature is one module under `features/`. It owns its tables (a
//! [`Schema`]), its start-step-3 recovery, its agent routes, its public
//! routes, its control socket ops and its background tasks. `start` mounts
//! every feature of `features::FEATURES` the same way, so a feature never
//! edits another's files.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use axum::Router;
use daffy_core::control::ErrorBody;
use daffy_core::fleet::{FleetDb, FleetError, Schema};
use serde_json::Value;

use crate::Fleet;

/// A boxed future that can move to another thread.
pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// A control socket op: the request line (with its `op`) in, the answer out.
pub type Handler = Arc<dyn Fn(Value) -> BoxFuture<Result<Value, ErrorBody>> + Send + Sync>;

/// One fleetd feature. Each feature module exports one `pub const FEATURE`.
pub struct Feature {
    /// Its tables. `schema.feature` is also the feature's name.
    pub schema: Schema,
    /// Start step 3, after the migrations and before `fleetd_started`: repair
    /// what a crash left (`model_calls` rows with no `duration_ms`). Most
    /// features use [`no_recover`].
    pub recover: fn(&mut FleetDb) -> Result<(), FleetError>,
    /// Start step 5: build its [`Parts`]. No IO: tasks start at step 6.
    pub mount: fn(&Fleet) -> Parts,
}

impl Feature {
    #[must_use]
    pub fn name(&self) -> &'static str {
        self.schema.feature
    }
}

/// The `recover` of a feature with nothing to repair.
///
/// # Errors
///
/// Never.
pub fn no_recover(_: &mut FleetDb) -> Result<(), FleetError> {
    Ok(())
}

/// What a feature serves.
#[derive(Default)]
pub struct Parts {
    pub(crate) agent: Router,
    pub(crate) dashboard: Router,
    pub(crate) public: Router,
    pub(crate) ops: Vec<(&'static str, Handler)>,
    pub(crate) tasks: Vec<BoxFuture<()>>,
}

impl Parts {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Routes for agents on the private port (8000), nested under `/v1`:
    /// `.route("/definition", ..)` serves `/v1/definition`. Every request
    /// has passed the caller check; a handler takes [`crate::http::Caller`].
    #[must_use]
    pub fn agent(mut self, routes: Router) -> Self {
        self.agent = self.agent.merge(routes);
        self
    }

    /// Routes for the operator on the private port (8000), not nested and
    /// never under `/v1`. Every request has passed auth (`fleetd/auth.md`):
    /// a handler takes [`crate::features::auth::Operator`], and a write
    /// came from the dashboard's own origin.
    #[must_use]
    pub fn dashboard(mut self, routes: Router) -> Self {
        self.dashboard = self.dashboard.merge(routes);
        self
    }

    /// Routes on the public port (8001), not nested and with no caller
    /// check: only public routes belong here, such as `POST /proc/<name>`.
    #[must_use]
    pub fn public(mut self, routes: Router) -> Self {
        self.public = self.public.merge(routes);
        self
    }

    /// A control socket op named `name` (the request's `op`). Names are
    /// unique across features; `start` refuses a duplicate.
    #[must_use]
    pub fn op<F, Fut>(mut self, name: &'static str, f: F) -> Self
    where
        F: Fn(Value) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Value, ErrorBody>> + Send + 'static,
    {
        self.ops.push((name, Arc::new(move |v| Box::pin(f(v)))));
        self
    }

    /// A task that runs from start step 6 until fleetd stops (the
    /// supervision loop). It must not end on an error: log it and go on.
    #[must_use]
    pub fn task(mut self, task: impl Future<Output = ()> + Send + 'static) -> Self {
        self.tasks.push(Box::pin(task));
        self
    }
}

/// Every feature's parts, joined.
pub(crate) struct Mounted {
    pub agent: Router,
    pub dashboard: Router,
    pub public: Router,
    pub ops: BTreeMap<&'static str, Handler>,
    pub tasks: Vec<BoxFuture<()>>,
}

/// Mounts `features` in order.
///
/// # Errors
///
/// The names of a duplicate feature or op. Overlapping routes panic in
/// axum; the test that mounts `FEATURES` finds them.
pub(crate) fn mount(features: &[Feature], fleet: &Fleet) -> Result<Mounted, String> {
    let mut all = Mounted {
        agent: Router::new(),
        dashboard: Router::new(),
        public: Router::new(),
        ops: BTreeMap::new(),
        tasks: Vec::new(),
    };
    let mut names = Vec::new();
    for feature in features {
        if names.contains(&feature.name()) {
            return Err(format!("two features are named {}", feature.name()));
        }
        names.push(feature.name());
        let parts = (feature.mount)(fleet);
        all.agent = all.agent.merge(parts.agent);
        all.dashboard = all.dashboard.merge(parts.dashboard);
        all.public = all.public.merge(parts.public);
        for (name, handler) in parts.ops {
            if all.ops.insert(name, handler).is_some() {
                return Err(format!("two features serve the op {name}"));
            }
        }
        all.tasks.extend(parts.tasks);
    }
    Ok(all)
}

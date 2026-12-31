//! fleetd through its real ports and socket, with test features.

mod auth;
mod chat;
mod children;
mod context_trigger;
mod dash_procs;
mod dash_shots;
mod dash_stress;
mod dash_stress_charts;
mod dash_stress_chat;
mod dash_stress_log;
mod dash_stress_procs;
mod dashboard;
mod dashboard_charts;
mod dashboard_child_pages;
mod dashboard_children;
mod dashboard_primitives;
mod dashboard_reads;
mod dashboard_settings;
mod dashboard_waiting;
mod definitions;
mod edge;
mod editor;
mod files;
mod http;
mod inbound;
mod inbox;
mod live;
mod proc_runner;
mod proc_schedule;
mod proc_shots;
mod proc_triggers;
mod procedure_vms;
mod procedure_vms_down;
mod procedures;
pub(crate) mod run_fixture;
mod self_hosted_auth;
pub(crate) mod socket;
mod start;
mod supervision;
mod vm_driver;

use std::path::Path;
use std::sync::Arc;

use axum::Router;
use axum::routing::{get, post};
use daffy_core::FakeClock;
use daffy_core::fleet::Schema;
use serde_json::json;

use crate::features::auth::Operator;
use crate::http::Caller;
use crate::{Feature, Fleetd, Options, Parts, features};

/// The start of an error box (`ui::notice::error`): a page that has one
/// failed a read or refused.
pub(crate) const ERROR_BOX: &str = "<div class=\"box alert\" role=\"alert\"><b class=\"red\">";

/// A feature that uses every extension point.
const PROBE: Feature = Feature {
    schema: Schema {
        feature: "probe",
        migrations: &["CREATE TABLE probe (n INTEGER NOT NULL, at TEXT NOT NULL)"],
    },
    recover: |db| {
        // Step 3: before `fleetd_started`, so no fleet_events row yet this start.
        let events: i64 =
            db.db().query_row("SELECT COUNT(*) FROM fleet_events", [], |r| r.get(0))?;
        db.db().execute("INSERT INTO probe (n, at) VALUES (?1, 'recover')", [events])?;
        Ok(())
    },
    mount: |fleet| {
        let task_fleet = fleet.clone();
        Parts::new()
            .agent(
                Router::new()
                    .route("/whoami", get(|Caller(name): Caller| async move { name.to_string() })),
            )
            .dashboard(dashboard(fleet))
            .public(
                Router::new()
                    .route("/public/events", get(|| async { "public" }))
                    .route("/sleep/{ms}", get(sleep).with_state(fleet.clone()))
                    .route("/inbound/{agent}", post(inbound::enqueue).with_state(fleet.clone())),
            )
            .op("echo", |v| async move { Ok(json!({ "echo": v })) })
            .task(async move {
                let _ = task_fleet.write(|db| {
                    db.db().execute("INSERT INTO probe (n, at) VALUES (0, 'task')", [])?;
                    Ok(())
                });
            })
    },
};

/// The probe's public `GET /sleep/<ms>`: writes a `probe` row `sleep`,
/// then answers after `ms`: a request in flight for as long as a test
/// wants.
async fn sleep(
    axum::extract::State(fleet): axum::extract::State<crate::Fleet>,
    axum::extract::Path(ms): axum::extract::Path<u64>,
) -> &'static str {
    let _ = fleet.write(|db| {
        db.db().execute("INSERT INTO probe (n, at) VALUES (2, 'sleep')", [])?;
        Ok(())
    });
    tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
    "slept"
}

/// The probe's dashboard route: `POST /probe` writes a `probe` row as its
/// actor. The real dashboard serves `/` and the 404 page.
fn dashboard(fleet: &crate::Fleet) -> Router {
    let fleet = fleet.clone();
    let write = move |Operator(user): Operator| async move {
        let actor = user.actor().to_string();
        let _ = fleet.write(|db| {
            db.db().execute("INSERT INTO probe (n, at) VALUES (1, ?1)", [actor])?;
            Ok(())
        });
        "written"
    };
    Router::new().route("/probe", post(write))
}

/// Supervision's tables (the dashboard counts open alerts from
/// `alert_acks`) without its tasks, which poll exe.dev and push alerts.
const SUPERVISION_TABLES: Feature = Feature {
    schema: daffy_core::fleet::supervision::SCHEMA,
    recover: crate::no_recover,
    mount: |_| Parts::new(),
};

const TEST_FEATURES: &[Feature] = &[
    features::base::FEATURE,
    features::definitions::FEATURE,
    SUPERVISION_TABLES,
    dashboard_reads::PROXY_TABLES,
    dashboard_reads::GATEWAY_TABLES,
    features::dashboard::FEATURE,
    PROBE,
];

pub(crate) fn options(
    data: &Path,
    clock: &Arc<FakeClock>,
    features: &'static [Feature],
) -> Options {
    Options {
        data: data.to_owned(),
        listen: "127.0.0.1:0".parse().unwrap(),
        public_listen: "127.0.0.1:0".parse().unwrap(),
        agent_listen: None,
        operator_uid: nix::unistd::getuid().as_raw(),
        clock: clock.clone(),
        features,
        settings: offline(),
    }
}

/// fleetd's settings with exe.dev, notify and the model upstream on a
/// closed local port, so a test world reaches no network unless it points a
/// setting at its fake.
fn offline() -> crate::Settings {
    let closed = format!("http://127.0.0.1:{}", unused_port());
    let mut s = crate::Settings::new("https://fleet.exe.xyz");
    s.exe_api_url.clone_from(&closed);
    s.notify_url = format!("{closed}/");
    s.upstream = format!("{closed}/v1/messages");
    s
}

/// A local port outside the ephemeral ranges that no other test gets: for a
/// URL fleetd must keep across a restart, or one where nothing listens.
pub(crate) use daffy_core::testing::unused_port;

/// The operator of [`probe`]'s fleetd.
pub(crate) const OPERATOR: &str = "usr-op";

/// fleetd on a fresh data directory with the probe feature, and
/// [`OPERATOR`] in its operator list.
async fn probe(dir: &Path) -> Fleetd {
    let mut o = options(dir, &Arc::default(), TEST_FEATURES);
    o.settings.operators = daffy_core::fleet::auth::Operators::full([OPERATOR]);
    crate::start(o).await.unwrap()
}

/// Adds agent `name` with a minimal definition, through `daffy def add`'s op.
async fn add_agent(fleetd: &Fleetd, name: &str) {
    let text =
        format!("name = \"{name}\"\nidentity = \"i\"\nmodel = \"m\"\nprovider.upstream = \"x\"\n");
    let line = json!({"op": "def_add", "agent": name, "text": text}).to_string();
    let answer = socket::ask(fleetd.socket(), &[&line]).await.remove(0);
    assert_eq!(answer["added"], true, "{answer}");
}

#[test]
fn the_shipped_features_have_unique_names_and_additive_schemas() {
    let mut names: Vec<_> = features::FEATURES.iter().map(Feature::name).collect();
    for f in features::FEATURES {
        assert_eq!(f.schema.non_additive(), None, "{}", f.name());
    }
    let n = names.len();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), n);
}

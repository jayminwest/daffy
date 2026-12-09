//! The fleet's GitHub App (`fleetd/github-app.md`): with
//! `daffy.fleet.githubApp.appId` set, fleetd loads the App's key from
//! `$CREDENTIALS_DIRECTORY` at start and keeps one [`App`] for the
//! features that need a token ([`app`]). With no key fleetd still starts,
//! and raises `github_app_no_key`. No table: tokens live in memory only.

use std::sync::{Arc, OnceLock};

use daffy_core::fleet::Schema;
use daffy_core::fleet::supervision::alerts;

use crate::fleet::error_body;
use crate::github_app::{App, Config, Key, NO_KEY};
use crate::{Feature, Fleet, Parts, blocking, no_recover};

pub const FEATURE: Feature =
    Feature { schema: Schema { feature: "github", migrations: &[] }, recover: no_recover, mount };

/// fleetd's one [`App`], once its key is loaded.
#[derive(Default)]
pub struct AppSlot(OnceLock<Arc<App>>);

/// The App of `fleet`: `None` when no App id is set or its key did not
/// load.
#[must_use]
pub fn app(fleet: &Fleet) -> Option<Arc<App>> {
    fleet.shared(AppSlot::default).0.get().cloned()
}

fn mount(fleet: &Fleet) -> Parts {
    let Some(config) = fleet.settings().github.clone() else {
        return Parts::new();
    };
    let fleet = fleet.clone();
    Parts::new().task(async move { load(&fleet, &config).await })
}

/// Start step 6: the key, else the alert.
async fn load(fleet: &Fleet, config: &Config) {
    match Key::credential(config.credentials.as_deref()) {
        Ok(key) => {
            let one = Arc::new(App::new(fleet, config, key));
            let _ = fleet.shared(AppSlot::default).0.set(one);
        }
        Err(e) => {
            let text = format!("{NO_KEY} ({e})");
            let fleet = fleet.clone();
            let _ = blocking(move || {
                fleet
                    .write(|db| alerts::raise(db, None, "github_app_no_key", &text))
                    .map_err(|e| error_body(&e))
            })
            .await;
        }
    }
}

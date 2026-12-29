//! The fleet's GitHub App (`fleetd/github-app.md`): with
//! `daffy.fleet.githubApp.appId` set, fleetd loads the App's key from
//! `$CREDENTIALS_DIRECTORY` at start and keeps one [`App`] for the
//! features that need a token ([`app`]). With no key fleetd still starts,
//! and raises `github_app_no_key`. No table: tokens live in memory only.

use std::sync::{Arc, OnceLock};

use daffy_core::fleet::Schema;
use daffy_core::fleet::supervision::alerts;
use serde_json::{Value, json};

use crate::fleet::error_body;
use crate::github_app::{App, Config, Key, NO_KEY, Scope};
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
    let for_status = fleet.clone();
    let parts = Parts::new().op("github_status", move |_| {
        let fleet = for_status.clone();
        async move { Ok(status(&fleet)) }
    });
    let Some(config) = fleet.settings().github.clone() else {
        return parts;
    };
    let fleet = fleet.clone();
    parts.task(async move { load(&fleet, &config).await })
}

/// `github_status`: the App's id, whether its key loaded, the installation
/// ids known so far, the cached tokens and the last mint's error. No byte
/// of the key or a token is in it.
fn status(fleet: &Fleet) -> Value {
    let configured = fleet.settings().github.as_ref().map(|c| c.app_id);
    let Some(app) = app(fleet) else {
        return json!({
            "app_id": configured,
            "key_loaded": false,
            "installations": [],
            "tokens": [],
            "last_error": Value::Null,
        });
    };
    let installations: Vec<Value> = app
        .tokens()
        .source()
        .inner()
        .installations()
        .into_iter()
        .map(|(owner, id)| json!({ "owner": owner, "id": id }))
        .collect();
    let tokens: Vec<Value> = app
        .tokens()
        .cached()
        .into_iter()
        .map(|(scope, expires_at)| {
            let what = use_of(&scope);
            let owner = scope.owner.clone();
            let repositories = scope.full_names();
            let permissions = scope.permissions;
            json!({
                "use": what,
                "owner": owner,
                "repositories": repositories,
                "permissions": permissions,
                "expires_at": expires_at,
            })
        })
        .collect();
    json!({
        "app_id": app.config().app_id,
        "key_loaded": true,
        "installations": installations,
        "tokens": tokens,
        "last_error": app.last_error(),
    })
}

/// `git` for a token the git proxy minted (`contents` read or write, one
/// repo), `gateway` for the installation-wide one.
fn use_of(scope: &Scope) -> &'static str {
    let contents = scope.permissions.get("contents").map(String::as_str);
    let git = scope.repositories.len() == 1
        && scope.permissions.len() == 2
        && scope.permissions.get("metadata").map(String::as_str) == Some("read")
        && matches!(contents, Some("read" | "write"));
    if git { "git" } else { "gateway" }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github_app::perms;

    #[test]
    fn a_token_s_use_follows_its_permissions() {
        let git = Scope::git("o/r", false).unwrap();
        assert_eq!(use_of(&git), "git");
        let gateway = Scope::gateway("o", &perms(&[("metadata", "read")]));
        assert_eq!(use_of(&gateway), "gateway");
    }
}

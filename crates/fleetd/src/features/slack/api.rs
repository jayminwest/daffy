//! The Slack Web API methods fleetd calls (`fleetd/slack.md`,
//! "Adding an agent"). fleetd never posts a message (invariant 6).

use std::time::Duration;

use serde_json::Value;

const TIMEOUT: Duration = Duration::from_secs(30);

/// A failed call. `Slack` holds Slack's `error` (`invalid_refresh_token`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ApiError {
    Slack(String),
    Transport(String),
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Slack(e) => write!(f, "Slack answered {e}"),
            Self::Transport(e) => write!(f, "cannot reach Slack: {e}"),
        }
    }
}

/// `tooling.tokens.rotate`: a 12 h access token and the next refresh token.
pub(super) struct Rotated {
    pub token: String,
    pub refresh_token: String,
}

/// `apps.manifest.create`.
pub(super) struct Created {
    pub app_id: String,
    pub client_id: String,
    pub client_secret: String,
    pub signing_secret: String,
}

/// `oauth.v2.access`. `token` is the bot token: keep it in memory only.
pub(super) struct Access {
    pub token: String,
    pub bot_user_id: String,
    pub team_id: String,
    pub user_id: String,
}

#[derive(Clone)]
pub(super) struct Api {
    http: reqwest::Client,
    url: String,
}

fn field(v: &Value, path: &[&str]) -> Result<String, ApiError> {
    let mut at = v;
    for p in path {
        at = &at[*p];
    }
    at.as_str()
        .map(str::to_owned)
        .ok_or_else(|| ApiError::Slack(format!("a reply with no {}", path.join("."))))
}

impl Api {
    /// Slack at `url` (`https://slack.com`).
    pub fn new(url: &str) -> Self {
        let http = reqwest::Client::builder()
            .timeout(TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_default();
        Self { http, url: url.trim_end_matches('/').to_owned() }
    }

    async fn call(
        &self,
        method: &str,
        bearer: Option<&str>,
        form: &[(&str, &str)],
    ) -> Result<Value, ApiError> {
        let mut req = self.http.post(format!("{}/api/{method}", self.url)).form(form);
        if let Some(token) = bearer {
            req = req.bearer_auth(token);
        }
        let transport = |e: reqwest::Error| ApiError::Transport(e.without_url().to_string());
        let res = req.send().await.map_err(transport)?;
        let status = res.status();
        let body = res.bytes().await.map_err(transport)?;
        let v: Value = serde_json::from_slice(&body)
            .map_err(|_| ApiError::Transport(format!("{method}: HTTP {}", status.as_u16())))?;
        if v["ok"] == true {
            Ok(v)
        } else {
            Err(ApiError::Slack(v["error"].as_str().unwrap_or("an error").to_owned()))
        }
    }

    pub async fn rotate(&self, refresh_token: &str) -> Result<Rotated, ApiError> {
        let v =
            self.call("tooling.tokens.rotate", None, &[("refresh_token", refresh_token)]).await?;
        Ok(Rotated { token: field(&v, &["token"])?, refresh_token: field(&v, &["refresh_token"])? })
    }

    pub async fn create_app(&self, token: &str, manifest: &Value) -> Result<Created, ApiError> {
        let manifest = manifest.to_string();
        let v = self.call("apps.manifest.create", Some(token), &[("manifest", &manifest)]).await?;
        Ok(Created {
            app_id: field(&v, &["app_id"])?,
            client_id: field(&v, &["credentials", "client_id"])?,
            client_secret: field(&v, &["credentials", "client_secret"])?,
            signing_secret: field(&v, &["credentials", "signing_secret"])?,
        })
    }

    /// `apps.manifest.export`: the app's manifest as Slack has it.
    pub async fn export_manifest(&self, token: &str, app_id: &str) -> Result<Value, ApiError> {
        let v = self.call("apps.manifest.export", Some(token), &[("app_id", app_id)]).await?;
        Ok(v["manifest"].clone())
    }

    /// `apps.manifest.update`: true if the scopes changed, so that Slack
    /// wants the app installed again.
    pub async fn update_app(
        &self,
        token: &str,
        app_id: &str,
        manifest: &Value,
    ) -> Result<bool, ApiError> {
        let manifest = manifest.to_string();
        let form = [("app_id", app_id), ("manifest", manifest.as_str())];
        let v = self.call("apps.manifest.update", Some(token), &form).await?;
        Ok(v["permissions_updated"] == true)
    }

    pub async fn access(
        &self,
        client_id: &str,
        client_secret: &str,
        code: &str,
        redirect: &str,
    ) -> Result<Access, ApiError> {
        let form = [
            ("client_id", client_id),
            ("client_secret", client_secret),
            ("code", code),
            ("redirect_uri", redirect),
        ];
        let v = self.call("oauth.v2.access", None, &form).await?;
        Ok(Access {
            token: field(&v, &["access_token"])?,
            bot_user_id: field(&v, &["bot_user_id"])?,
            team_id: field(&v, &["team", "id"])?,
            user_id: field(&v, &["authed_user", "id"])?,
        })
    }
}

//! "Adding an agent" (`fleetd/slack.md`): the configuration token, the
//! app, the install link, the OAuth redirect and the registration in
//! exe.dev; and `daffy slack status`.
//!
//! `daffy slack add` is two ops: `slack_add` (steps 1-3: it answers the
//! link at once) and `slack_wait` (until step 5 ends, at most
//! `install_wait`). A second `slack_add` continues from the stored state;
//! on a registered app it updates the manifest.

use std::sync::Arc;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use daffy_core::control::ErrorBody;
use daffy_core::fleet::AgentName;
use daffy_core::fleet::definitions as defs;
use daffy_core::slack::tables::{self, App, AppState, Link, Outcome};
use daffy_core::slack::{authorize_url, manifest, redirect_url};
use serde::Deserialize;
use serde_json::{Value, json};

use super::api::ApiError;
use super::{Slack, lock};
use crate::blocking;
use crate::fleet::error_body;

const TOKEN_GONE: &str = "the Slack configuration token is no longer valid. Make a new one at api.slack.com/apps (Your App Configuration Tokens) and run daffy slack config-token.";

fn invalid(error: impl Into<String>, hint: &str) -> ErrorBody {
    ErrorBody::new("invalid", error, Some(hint.to_owned()))
}

/// A failed rotation: a used or revoked token is the operator's to fix.
fn rotation(e: &ApiError) -> ErrorBody {
    match e {
        ApiError::Slack(_) => ErrorBody::new("config", TOKEN_GONE, None),
        ApiError::Transport(_) => {
            ErrorBody::new("unavailable", e.to_string(), Some("retry".into()))
        }
    }
}

fn slack(e: &ApiError, hint: &str) -> ErrorBody {
    ErrorBody::new("error", e.to_string(), Some(hint.to_owned()))
}

fn agent_of(req: &Value) -> Result<String, ErrorBody> {
    AgentName::parse(req["agent"].as_str().unwrap_or_default())
        .map(|a| a.as_str().to_owned())
        .map_err(|e| invalid(e.to_string(), "give the agent's name, as in daffy def add"))
}

fn registered(agent: &str, name: &str) -> String {
    format!("slack-{agent} registered. Invite @{name} to a conversation with /invite.")
}

/// `slack_config_token {token}`: checks the refresh token with one
/// rotation and stores the next one (each is single use).
pub(super) async fn config_token(s: Arc<Slack>, req: Value) -> Result<Value, ErrorBody> {
    let token = req["token"].as_str().unwrap_or_default().trim().to_owned();
    if token.is_empty() {
        return Err(invalid(
            "no configuration token",
            "pipe the refresh token from api.slack.com/apps (Your App Configuration Tokens) to daffy slack config-token",
        ));
    }
    let rotated = s.api.rotate(&token).await.map_err(|e| rotation(&e))?;
    s.write(move |tx| tables::set_refresh_token(tx.db(), &rotated.refresh_token)).await?;
    Ok(json!({}))
}

/// `slack_add {agent, name?}`: steps 1-3. Answers `{agent, state, url}`,
/// or `{agent, state: registered, message}` when there is nothing to do.
pub(super) async fn add(s: Arc<Slack>, req: Value) -> Result<Value, ErrorBody> {
    let agent = agent_of(&req)?;
    let given = req["name"].as_str().map(str::trim).filter(|n| !n.is_empty()).map(str::to_owned);
    let name = given.clone().unwrap_or_else(|| agent.clone());
    if !known(&s, &agent).await? {
        return Err(ErrorBody::new(
            "not_found",
            format!("no agent {agent} in fleetd"),
            Some(format!("add it first: daffy def add {agent} <file>")),
        ));
    }
    let a = agent.clone();
    let app = match s.read(move |db| tables::app(db.db(), &a)).await? {
        Some(app) => app,
        None => create(&s, &agent, &name).await?,
    };
    if app.state == AppState::Registered {
        let message = update(&s, &app, given).await?;
        return Ok(json!({"agent": agent, "state": "registered", "message": message}));
    }
    let state = uuid::Uuid::new_v4().simple().to_string();
    let settings = s.fleet.settings();
    let url = authorize_url(
        &settings.slack_url,
        &app.client_id,
        &state,
        &redirect_url(&settings.public_url),
    );
    let now = s.now();
    let link = Link {
        state,
        agent: agent.clone(),
        name,
        expires: now.saturating_add(settings.install_wait),
    };
    s.write(move |tx| tables::add_link(tx.db(), &link, now)).await?;
    Ok(json!({"agent": agent, "state": app.state, "url": url}))
}

/// Whether `agent` is in `agents` (`fleetd/definitions.md`).
async fn known(s: &Slack, agent: &str) -> Result<bool, ErrorBody> {
    let (fleet, name) =
        (s.fleet.clone(), AgentName::parse(agent).map_err(|e| invalid(e.to_string(), ""))?);
    blocking(move || {
        let db = fleet.reader().map_err(|e| error_body(&e))?;
        defs::is_agent(db.db(), &name)
            .map_err(|e| ErrorBody::new(e.code(), e.to_string(), e.hint()))
    })
    .await
}

/// A registered app gets the current manifest. Its name stays as Slack
/// has it unless `name` is given: fleet.db does not keep it.
async fn update(s: &Slack, app: &App, name: Option<String>) -> Result<String, ErrorBody> {
    let agent = &app.agent;
    let token = config(s).await?;
    let hint = format!("check the error, then run daffy slack add {agent} again");
    let name = if let Some(n) = name {
        n
    } else {
        let current =
            s.api.export_manifest(&token, &app.app_id).await.map_err(|e| slack(&e, &hint))?;
        current["display_information"]["name"].as_str().unwrap_or(agent).to_owned()
    };
    let m = manifest(agent, &name, &s.fleet.settings().public_url);
    let rescoped = s.api.update_app(&token, &app.app_id, &m).await.map_err(|e| slack(&e, &hint))?;
    let mut message = format!("slack-{agent} manifest updated.");
    if rescoped {
        message.push_str(
            " Its scopes changed: reinstall it at api.slack.com/apps (Install App). The bot token stays.",
        );
    }
    Ok(message)
}

/// Step 1: rotate the configuration token. Answers the access token.
async fn config(s: &Slack) -> Result<String, ErrorBody> {
    let Some(refresh) = s.read(|db| tables::refresh_token(db.db())).await? else {
        return Err(ErrorBody::new(
            "config",
            "fleetd has no Slack configuration token",
            Some("make one at api.slack.com/apps (Your App Configuration Tokens) and run daffy slack config-token".into()),
        ));
    };
    let rotated = s.api.rotate(&refresh).await.map_err(|e| rotation(&e))?;
    let next = rotated.refresh_token;
    s.write(move |tx| tables::set_refresh_token(tx.db(), &next)).await?;
    Ok(rotated.token)
}

/// Steps 1-2: rotate the configuration token, make the app.
async fn create(s: &Slack, agent: &str, name: &str) -> Result<App, ErrorBody> {
    lock(&s.creating).insert(agent.to_owned());
    let made = make(s, agent, name).await;
    lock(&s.creating).remove(agent);
    made
}

async fn make(s: &Slack, agent: &str, name: &str) -> Result<App, ErrorBody> {
    let token = config(s).await?;
    let m = manifest(agent, name, &s.fleet.settings().public_url);
    let created = s.api.create_app(&token, &m).await.map_err(|e| {
        slack(&e, &format!("check the manifest error, then run daffy slack add {agent} again"))
    })?;
    let app = App {
        agent: agent.to_owned(),
        app_id: created.app_id,
        client_id: created.client_id,
        client_secret: created.client_secret,
        signing_secret: created.signing_secret,
        bot_user_id: None,
        installed_by: None,
        state: AppState::Created,
    };
    let row = app.clone();
    s.write(move |tx| tables::insert_app(tx.db(), &row)).await?;
    Ok(app)
}

/// `slack_wait {agent}`: until the install of the last link ends.
pub(super) async fn wait(s: Arc<Slack>, req: Value) -> Result<Value, ErrorBody> {
    let agent = agent_of(&req)?;
    let a = agent.clone();
    if let Some(app) = s.read(move |db| tables::app(db.db(), &a)).await?
        && app.state == AppState::Registered
    {
        return Ok(json!({"agent": agent, "message": registered(&agent, &agent)}));
    }
    let limit = s.fleet.settings().install_wait;
    match tokio::time::timeout(limit, ended(&s, &agent)).await {
        Ok(Ok(message)) => Ok(json!({"agent": agent, "message": message})),
        Ok(Err(e)) => Err(e),
        Err(_) => Err(ErrorBody::new(
            "timeout",
            format!("nobody installed the Slack app of {agent} in {} min", limit.as_secs() / 60),
            Some(format!("the app exists; run daffy slack add {agent} again for the link")),
        )),
    }
}

/// The stored outcome of `agent`'s install, once there is one.
async fn ended(s: &Slack, agent: &str) -> Outcome {
    let mut rx = s.ended.subscribe();
    loop {
        let a = agent.to_owned();
        if let Some(outcome) = s.read(move |db| tables::outcome(db.db(), &a)).await? {
            return outcome;
        }
        if rx.changed().await.is_err() {
            return Err(ErrorBody::new("unavailable", "fleetd is stopping", Some("retry".into())));
        }
    }
}

#[derive(Deserialize)]
pub(super) struct Redirect {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

fn page(status: StatusCode, text: String) -> Response {
    (status, [("content-type", "text/plain; charset=utf-8")], text + "\n").into_response()
}

/// `GET /slack/oauth?code&state`: steps 4-6, in the operator's browser.
pub(super) async fn oauth(State(s): State<Arc<Slack>>, Query(q): Query<Redirect>) -> Response {
    let now = s.now();
    let state = q.state.unwrap_or_default();
    let link = match s.write(move |tx| tables::take_link(tx.db(), &state, now)).await {
        Ok(link) => link,
        Err(e) => return page(StatusCode::SERVICE_UNAVAILABLE, e.error),
    };
    let Some(link) = link else {
        let text = "This install link is not valid: it was used, or it is older than 30 min. \
                    On the fleet VM, run daffy slack add <agent> again.";
        return page(StatusCode::BAD_REQUEST, text.to_owned());
    };
    let outcome = install(&s, &link, q.code, q.error).await;
    let (agent, stored) = (link.agent.clone(), outcome.clone());
    if let Err(e) = s.write(move |tx| tables::set_outcome(tx.db(), &agent, &stored)).await {
        return page(StatusCode::SERVICE_UNAVAILABLE, e.error);
    }
    s.ended.send_replace(());
    match outcome {
        Ok(message) => page(StatusCode::OK, message),
        Err(e) => {
            page(StatusCode::BAD_GATEWAY, format!("{}\n{}", e.error, e.hint.unwrap_or_default()))
        }
    }
}

async fn install(s: &Slack, link: &Link, code: Option<String>, error: Option<String>) -> Outcome {
    let agent = link.agent.clone();
    let again = format!("run daffy slack add {agent} again and click Allow");
    if let Some(e) = error {
        return Err(invalid(format!("Slack did not install the app: {e}"), &again));
    }
    let Some(code) = code.filter(|c| !c.is_empty()) else {
        return Err(invalid("Slack sent no code", &again));
    };
    let a = agent.clone();
    let Some(app) = s.read(move |db| tables::app(db.db(), &a)).await? else {
        return Err(ErrorBody::new("not_found", format!("no Slack app for {agent}"), Some(again)));
    };
    let redirect = redirect_url(&s.fleet.settings().public_url);
    let access = s
        .api
        .access(&app.client_id, &app.client_secret, &code, &redirect)
        .await
        .map_err(|e| slack(&e, &again))?;
    let (a, bot, by, team) =
        (agent.clone(), access.bot_user_id.clone(), access.user_id.clone(), access.team_id.clone());
    s.write(move |tx| {
        tables::set_installed(tx.db(), &a, &bot, &by)?;
        tables::set_team(tx.db(), &team)
    })
    .await?;
    register(s, &agent, &access.token).await?;
    let a = agent.clone();
    s.write(move |tx| tables::set_registered(tx.db(), &a)).await?;
    Ok(registered(&agent, &link.name))
}

/// Step 5: the bot token goes to exe.dev as `slack-<agent>`, attached to
/// the agent's VM, and nowhere else. It is dropped when this returns.
async fn register(s: &Slack, agent: &str, token: &str) -> Result<(), ErrorBody> {
    let hint = format!(
        "run daffy slack add {agent} again after the daffy-exe-api token allows integrations add."
    );
    // The command line is the only channel to /exec; a token is never
    // anything but these bytes, so nothing else can reach the command.
    if token.is_empty() || !token.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err(ErrorBody::new(
            "error",
            "Slack sent a bot token of an unknown form",
            Some(hint),
        ));
    }
    let command = format!(
        "integrations add slack --name slack-{agent} --bot-token={token} --attach vm:{agent}"
    );
    s.exe
        .exec(&command)
        .await
        .map(drop)
        .map_err(|e| ErrorBody::new("unavailable", e.to_string(), Some(hint)))
}

/// `slack_status`: per agent: app id, bot user id, state, last event time,
/// queue depth and bad signatures in the last 10 min.
pub(super) async fn status(s: Arc<Slack>) -> Result<Value, ErrorBody> {
    let rows = s.read(|db| tables::status(db.db())).await?;
    let now = s.now();
    let apps: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            let bad = s.bad_signatures(&r.agent, now);
            let mut v = serde_json::to_value(&r).unwrap_or_default();
            v["bad_signatures"] = bad.into();
            v
        })
        .collect();
    Ok(json!({"apps": apps}))
}

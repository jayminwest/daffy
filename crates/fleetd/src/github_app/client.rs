//! GitHub's App API (`fleetd/github-app.md`, "Tokens"): the installation id
//! of an owner (`GET /app/installations`, kept in memory and asked again at
//! most once a minute while it is not exactly one), a token for a [`Scope`]
//! (`POST /app/installations/<id>/access_tokens`) and its revoke
//! (`DELETE /installation/token`). The JWT and the token go in headers
//! only; no error text holds either.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use daffy_core::timefmt::Zone;
use daffy_core::{Clock, Timestamp};
use serde_json::{Value, json};

use super::{Key, Mint, Scope, Token, Use, jwt};
use crate::feature::BoxFuture;

/// GitHub answers within this or the mint fails.
const TIMEOUT: Duration = Duration::from_secs(30);

/// How much of GitHub's message an error keeps.
const MESSAGE_MAX: usize = 300;

/// How long the installation list stands before GitHub is asked again: the
/// extra installation removed, or the App installed, is noticed within this,
/// and a GitHub that refuses the list is asked at most once a minute.
pub const REFETCH_AFTER: Duration = Duration::from_secs(60);

/// GitHub's REST API version.
const API_VERSION: &str = "2022-11-28";

/// GitHub refuses a request with no `User-Agent`.
pub const USER_AGENT: &str = concat!("daffy-fleetd/", env!("CARGO_PKG_VERSION"));

/// Why there is no token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MintError {
    /// GitHub's HTTP status; `None` when no answer came.
    pub status: Option<u16>,
    /// GitHub's `message`, or why no answer came.
    pub message: String,
}

impl MintError {
    fn new(status: Option<u16>, message: impl Into<String>) -> Self {
        Self { status, message: message.into() }
    }

    /// Whether GitHub refused the JWT for its times: the fleet VM's clock.
    #[must_use]
    pub fn clock_skew(&self) -> bool {
        self.status == Some(401)
            && (self.message.contains("'exp'") || self.message.contains("'iat'"))
    }
}

impl fmt::Display for MintError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.status {
            Some(status) => write!(f, "GitHub answered {status}: {}", self.message),
            None => f.write_str(&self.message),
        }
    }
}

/// A client of the App API. Cheap to clone.
#[derive(Clone)]
pub struct GitHub {
    inner: Arc<Inner>,
}

struct Inner {
    http: reqwest::Client,
    api: String,
    app_id: u64,
    key: Key,
    clock: Arc<dyn Clock>,
    installs: Mutex<Installs>,
}

/// The App's installations as `GET /app/installations` last answered: the
/// memory of [`GitHub`], and the bound on asking again.
#[derive(Default)]
struct Installs {
    /// Owner to installation id.
    by_owner: HashMap<String, u64>,
    /// When the last fetch ran; `None` before the first.
    at: Option<Timestamp>,
    /// Why it failed, while it did.
    error: Option<MintError>,
}

impl fmt::Debug for GitHub {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GitHub").field("api", &self.inner.api).finish_non_exhaustive()
    }
}

/// The HTTP client of every GitHub call: a timeout, no redirect.
#[must_use]
pub fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(TIMEOUT)
        .user_agent(USER_AGENT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap_or_default()
}

impl GitHub {
    /// A client of the API at `api` (`https://api.github.com`) as App
    /// `app_id`, signing with `key`.
    #[must_use]
    pub fn new(api: &str, app_id: u64, key: Key, clock: Arc<dyn Clock>) -> Self {
        let inner = Inner {
            http: http(),
            api: api.trim_end_matches('/').to_owned(),
            app_id,
            key,
            clock,
            installs: Mutex::default(),
        };
        Self { inner: Arc::new(inner) }
    }

    /// The installation id of `owner`'s account: from memory, else from
    /// `GET /app/installations`, which replaces the memory.
    ///
    /// # Errors
    ///
    /// GitHub's refusal, or 404 when the App is not installed on `owner`.
    pub async fn installation(&self, owner: &str) -> Result<u64, MintError> {
        let owner = owner.to_ascii_lowercase();
        if let Some(id) = self.known(&owner) {
            return Ok(id);
        }
        let found = self.fetch().await?;
        found.get(&owner).copied().ok_or_else(|| {
            MintError::new(
                Some(404),
                format!("the App is not installed on {owner}: install it in the App's settings"),
            )
        })
    }

    /// The owner of the App's one installation (`fleetd/github-app.md`,
    /// "Tokens": the gateway's token reaches the installation's repos):
    /// from memory, else from `GET /app/installations`.
    ///
    /// A list that is not one owner is fetched again, at most once per
    /// [`REFETCH_AFTER`]: removing the extra installation, or installing the App,
    /// needs no restart, and a GitHub that keeps refusing is not asked on every
    /// call. The error names the installations, for the operator: it goes in the
    /// `github_mint_failed` row and the alert, never to an agent.
    ///
    /// # Errors
    ///
    /// GitHub's refusal; no installation, or more than one.
    pub async fn sole_owner(&self) -> Result<String, MintError> {
        if let Ok(owner) = sole(&self.owners()) {
            return Ok(owner);
        }
        self.refresh().await?;
        sole(&self.owners())
    }

    /// Asks `GET /app/installations` unless the last fetch is younger than
    /// [`REFETCH_AFTER`]: then the list in memory is what it said.
    ///
    /// # Errors
    ///
    /// The last fetch's error, while it stands, or this fetch's.
    async fn refresh(&self) -> Result<(), MintError> {
        if let Some(answer) = self.recent() {
            return answer;
        }
        self.fetch().await?;
        Ok(())
    }

    /// What the last fetch left, while it is younger than [`REFETCH_AFTER`]:
    /// `Some(Ok(()))` for a list, `Some(Err)` for its error. `None` when
    /// GitHub must be asked again.
    fn recent(&self) -> Option<Result<(), MintError>> {
        let installs = self.inner.installs.lock().unwrap_or_else(PoisonError::into_inner);
        let age = self.inner.clock.now().saturating_since(installs.at?);
        if age >= REFETCH_AFTER {
            return None;
        }
        Some(match &installs.error {
            Some(e) => Err(e.clone()),
            None => Ok(()),
        })
    }

    /// Every installation by owner, from `GET /app/installations`, which
    /// replaces the memory, and when and why it failed.
    async fn fetch(&self) -> Result<HashMap<String, u64>, MintError> {
        let found = self.request().await;
        let mut installs = self.inner.installs.lock().unwrap_or_else(PoisonError::into_inner);
        installs.at = Some(self.inner.clock.now());
        installs.error = found.as_ref().err().cloned();
        if let Ok(by_owner) = &found {
            installs.by_owner.clone_from(by_owner);
        }
        drop(installs);
        found
    }

    /// The JSON of `GET /app/installations`: every installation by owner.
    async fn request(&self) -> Result<HashMap<String, u64>, MintError> {
        let url = format!("{}/app/installations?per_page=100", self.inner.api);
        let req = self.inner.http.get(url).bearer_auth(self.jwt()?);
        let body = answer(headers(req), 200).await?;
        Ok(body
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|i| {
                let login = i["account"]["login"].as_str()?.to_ascii_lowercase();
                Some((login, i["id"].as_u64()?))
            })
            .collect())
    }

    /// A new token for `scope`.
    ///
    /// # Errors
    ///
    /// As [`GitHub::installation`], or GitHub's refusal of the mint.
    pub async fn access_token(&self, scope: &Scope) -> Result<Token, MintError> {
        let id = self.installation(&scope.owner).await?;
        let mut body = json!({ "permissions": scope.permissions });
        if !scope.repositories.is_empty() {
            body["repositories"] = json!(scope.repositories);
        }
        let url = format!("{}/app/installations/{id}/access_tokens", self.inner.api);
        let req = self.inner.http.post(url).bearer_auth(self.jwt()?).json_body(&body);
        let got = answer(headers(req), 201).await?;
        let secret = got["token"].as_str().unwrap_or_default().to_owned();
        let expires = got["expires_at"].as_str().and_then(|t| Zone::utc().parse_iso(t));
        match expires {
            Some(expires_at) if !secret.is_empty() => Ok(Token::new(secret, expires_at)),
            _ => Err(MintError::new(Some(201), "GitHub's answer has no token or expires_at")),
        }
    }

    /// Revokes `token` (`DELETE /installation/token`); GitHub's status.
    ///
    /// # Errors
    ///
    /// No answer.
    pub async fn revoke(&self, token: &Token) -> Result<u16, MintError> {
        let url = format!("{}/installation/token", self.inner.api);
        let req = self.inner.http.delete(url).bearer_auth(token.secret());
        let answered = headers(req).send().await.map_err(no_answer)?;
        Ok(answered.status().as_u16())
    }

    /// The App id.
    #[must_use]
    pub fn app_id(&self) -> u64 {
        self.inner.app_id
    }

    /// The installation ids found so far, by owner.
    #[must_use]
    pub fn installations(&self) -> Vec<(String, u64)> {
        let installs = self.inner.installs.lock().unwrap_or_else(PoisonError::into_inner);
        let mut all: Vec<(String, u64)> =
            installs.by_owner.iter().map(|(k, v)| (k.clone(), *v)).collect();
        drop(installs);
        all.sort();
        all
    }

    /// Every owner found so far, sorted.
    fn owners(&self) -> Vec<String> {
        let installs = self.inner.installs.lock().unwrap_or_else(PoisonError::into_inner);
        let mut all: Vec<String> = installs.by_owner.keys().cloned().collect();
        drop(installs);
        all.sort();
        all
    }

    fn known(&self, owner: &str) -> Option<u64> {
        let installs = self.inner.installs.lock().unwrap_or_else(PoisonError::into_inner);
        installs.by_owner.get(owner).copied()
    }

    fn jwt(&self) -> Result<String, MintError> {
        let now = u64::try_from(self.inner.clock.now().as_millis() / 1000).unwrap_or(0);
        jwt(self.inner.app_id, &self.inner.key, now)
            .map_err(|e| MintError::new(None, e.to_string()))
    }
}

impl Mint for GitHub {
    fn mint(&self, _: Use, scope: &Scope) -> BoxFuture<Result<Token, MintError>> {
        let (github, scope) = (self.clone(), scope.clone());
        Box::pin(async move { github.access_token(&scope).await })
    }
}

/// A JSON body, without reqwest's `json` feature.
trait JsonBody {
    #[must_use]
    fn json_body(self, body: &Value) -> Self;
}

impl JsonBody for reqwest::RequestBuilder {
    fn json_body(self, body: &Value) -> Self {
        self.header("content-type", "application/json").body(body.to_string())
    }
}

/// The JSON of `req`'s answer when its status is `want`.
async fn answer(req: reqwest::RequestBuilder, want: u16) -> Result<Value, MintError> {
    let got = req.send().await.map_err(no_answer)?;
    let status = got.status().as_u16();
    let text = got.text().await.map_err(no_answer)?;
    let body: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    if status == want {
        return Ok(body);
    }
    let message = body["message"].as_str().map_or_else(|| clip(text.trim()), clip);
    Err(MintError::new(Some(status), message))
}

/// The error of a request with no answer, without its URL.
fn no_answer(e: reqwest::Error) -> MintError {
    MintError::new(None, format!("cannot reach GitHub: {}", e.without_url()))
}

/// The one owner of `owners`: the gateway's token is for one installation
/// (`fleetd/github-app.md`, Q-B). The text names the logins, for the
/// operator: it goes in a `github_mint_failed` row and an alert, and an
/// agent gets the generic text instead.
///
/// # Errors
///
/// No owner (404, the App is not installed), or more than one.
pub fn sole(owners: &[String]) -> Result<String, MintError> {
    match owners {
        [one] => Ok(one.clone()),
        [] => Err(MintError::new(
            Some(404),
            "the App has no installation: install it in the App's settings",
        )),
        more => Err(MintError::new(
            None,
            format!(
                "the App has {} installations ({}); the gateway's token needs exactly one: \
                 uninstall the others in the App's settings",
                more.len(),
                more.join(", ")
            ),
        )),
    }
}

/// `text` cut to [`MESSAGE_MAX`] bytes, at a char boundary.
fn clip(text: &str) -> String {
    let mut end = text.len().min(MESSAGE_MAX);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

/// Seconds from `now` to `t`, for the check's output.
#[must_use]
pub fn seconds_until(t: Timestamp, now: Timestamp) -> i64 {
    (t.as_millis() - now.as_millis()) / 1000
}

/// `req` with GitHub's API headers.
pub fn headers(req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    req.header("accept", "application/vnd.github+json").header("x-github-api-version", API_VERSION)
}

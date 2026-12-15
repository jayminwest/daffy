//! The dashboard over HTTP: a page for a request, and a page's stream.
//! Every request carries the headers the reader gave, and a VM token from
//! the token command if there is one (`fleetd/auth.md`).

use std::io::{BufRead, BufReader};
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use reqwest::blocking::{Client as Http, RequestBuilder};
use reqwest::redirect::Policy;
use reqwest::{Url, header};

use crate::app::Fetched;
use crate::page::{Request, query};

/// How long a token of the token command is used: exe.dev's VM tokens
/// live 300 s.
const TOKEN_LIFE: Duration = Duration::from_secs(240);
const TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Usage(String),
    #[error("no answer from {url}: {why}")]
    Unreachable { url: String, why: String },
    #[error("{url} sends the request on to {to}")]
    Login { url: String, to: String },
    #[error("the token command failed: {0}")]
    Token(String),
    #[error("{url} answered HTTP {status}")]
    Status { url: String, status: u16 },
    #[error("{0}")]
    Terminal(String),
}

impl Error {
    /// The stable code of the error.
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Usage(_) => "usage",
            Self::Unreachable { .. } => "fleetd_down",
            Self::Login { .. } => "dashboard_login",
            Self::Token(_) => "token_command_failed",
            Self::Status { status: 404, .. } => "not_found",
            Self::Status { .. } => "dashboard_status",
            Self::Terminal(_) => "not_a_terminal",
        }
    }

    pub const fn hint(&self) -> &'static str {
        match self {
            Self::Usage(_) => "daffy-tui --help",
            Self::Unreachable { .. } => {
                "check --url and that fleetd runs; the dashboard listens on port 8000"
            }
            Self::Login { .. } => {
                "the dashboard is behind a login: give a token with --token-cmd or a header with --header"
            }
            Self::Token(_) => "run the --token-cmd command by hand: it must print one token",
            Self::Status { .. } => "open / for the pages there are",
            Self::Terminal(_) => "run it in a terminal, or use --print for the page as text",
        }
    }

    /// The exit code, as the `daffy` CLI numbers them (`docs/cli.md`).
    pub const fn exit(&self) -> u8 {
        match self {
            Self::Usage(_) | Self::Terminal(_) => 2,
            Self::Status { status: 404, .. } => 3,
            Self::Unreachable { .. } => 9,
            _ => 1,
        }
    }
}

/// How to reach the dashboard.
#[derive(Debug, Default, Clone)]
pub struct Config {
    /// The dashboard's address, as `https://fleet.example:8000`.
    pub url: String,
    /// `Name: value`, sent with every request.
    pub headers: Vec<String>,
    /// A shell command that prints a VM token.
    pub token_cmd: Option<String>,
}

#[derive(Debug)]
pub struct Client {
    http: Http,
    base: Url,
    headers: Vec<(String, String)>,
    token_cmd: Option<String>,
    token: Mutex<Option<(String, Instant)>>,
}

/// What a page's stream sends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stream {
    Open,
    Ping,
    /// A patch, as JSON.
    Patch(String),
}

/// The lines of a `text/event-stream` as events.
#[derive(Debug, Default)]
pub struct Sse {
    event: String,
    data: String,
}

impl Sse {
    /// Takes one line; an empty line ends an event: its name and data.
    pub fn line(&mut self, line: &str) -> Option<(String, String)> {
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            let (event, data) = (std::mem::take(&mut self.event), std::mem::take(&mut self.data));
            return (!event.is_empty() || !data.is_empty()).then_some((event, data));
        }
        if let Some(name) = line.strip_prefix("event:") {
            name.trim().clone_into(&mut self.event);
        } else if let Some(data) = line.strip_prefix("data:") {
            if !self.data.is_empty() {
                self.data.push('\n');
            }
            self.data.push_str(data.strip_prefix(' ').unwrap_or(data));
        }
        None
    }
}

impl Client {
    /// # Errors
    ///
    /// `Usage`: the address is no http URL, or a header is not `Name: value`.
    pub fn new(config: &Config) -> Result<Self, Error> {
        let bad = || {
            Error::Usage(format!(
                "{:?} is not the address of a dashboard (http://host:8000)",
                config.url
            ))
        };
        let base = Url::parse(&config.url).map_err(|_| bad())?;
        if !matches!(base.scheme(), "http" | "https") || base.host_str().is_none() {
            return Err(bad());
        }
        let mut headers = Vec::new();
        for h in &config.headers {
            let pair = h.split_once(':').map(|(n, v)| (n.trim().to_owned(), v.trim().to_owned()));
            let ok = pair.filter(|(n, v)| {
                header::HeaderName::try_from(n).is_ok() && header::HeaderValue::try_from(v).is_ok()
            });
            headers.push(
                ok.ok_or_else(|| Error::Usage(format!("{h:?} is not a header (Name: value)")))?,
            );
        }
        let origin = base.origin();
        // A redirect to another site is a login page: the headers are not
        // sent there, and the answer is the redirect itself.
        let policy = Policy::custom(move |attempt| {
            if attempt.url().origin() != origin {
                attempt.stop()
            } else if attempt.previous().len() > 10 {
                attempt.error("more than 10 redirects")
            } else {
                attempt.follow()
            }
        });
        let http =
            Http::builder().redirect(policy).timeout(None).connect_timeout(Duration::from_secs(10));
        let http = http.build().map_err(|e| Error::Usage(format!("no HTTP client: {e}")))?;
        Ok(Self {
            http,
            base,
            headers,
            token_cmd: config.token_cmd.clone(),
            token: Mutex::new(None),
        })
    }

    fn url(&self, path: &str) -> Result<Url, Error> {
        self.base.join(path).map_err(|_| Error::Usage(format!("{path:?} is not a path")))
    }

    /// The token of the token command, asked again when it is old.
    fn token(&self) -> Result<Option<String>, Error> {
        let Some(cmd) = &self.token_cmd else { return Ok(None) };
        let mut held = self.token.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((token, at)) = held.as_ref().filter(|(_, at)| at.elapsed() < TOKEN_LIFE) {
            let _ = at;
            return Ok(Some(token.clone()));
        }
        let out = Command::new("sh")
            .args(["-c", cmd])
            .output()
            .map_err(|e| Error::Token(e.to_string()))?;
        let token = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if !out.status.success() || token.is_empty() || token.contains(char::is_whitespace) {
            let said = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            return Err(Error::Token(if said.is_empty() {
                format!("{}, no token on stdout", out.status)
            } else {
                said
            }));
        }
        *held = Some((token.clone(), Instant::now()));
        Ok(Some(token))
    }

    fn dressed(&self, mut request: RequestBuilder) -> Result<RequestBuilder, Error> {
        for (name, value) in &self.headers {
            request = request.header(name, value);
        }
        if let Some(token) = self.token()? {
            request = request.header("X-Exedev-Authorization", format!("Bearer {token}"));
        }
        Ok(request)
    }

    fn send(
        &self,
        request: RequestBuilder,
        url: &Url,
    ) -> Result<reqwest::blocking::Response, Error> {
        let answer = self.dressed(request)?.send();
        let answer =
            answer.map_err(|e| Error::Unreachable { url: url.to_string(), why: root(&e) })?;
        if answer.status().is_redirection() {
            let to = answer
                .headers()
                .get(header::LOCATION)
                .and_then(|l| l.to_str().ok())
                .unwrap_or("another site");
            let to = to.split('?').next().unwrap_or(to).to_owned();
            return Err(Error::Login { url: self.base.to_string(), to });
        }
        Ok(answer)
    }

    /// The page `request` gives, after the dashboard's own redirects. A
    /// page with an error status is a page too.
    ///
    /// # Errors
    ///
    /// No answer, a redirect to a login, or the token command failed.
    pub fn request(&self, request: &Request) -> Result<Fetched, Error> {
        let url = self.url(request.url())?;
        let builder = match request {
            Request::Get(_) => self.http.get(url.clone()),
            // fleetd takes a POST only from its own pages (`auth::allow`).
            Request::Post { form, .. } => self
                .http
                .post(url.clone())
                .header(header::ORIGIN, self.base.origin().ascii_serialization())
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(query(form)),
        };
        let answer = self.send(builder.timeout(TIMEOUT), &url)?;
        let at = answer.url();
        let place =
            at.query().map_or_else(|| at.path().to_owned(), |q| format!("{}?{q}", at.path()));
        let status = answer.status().as_u16();
        let body = answer
            .text()
            .map_err(|e| Error::Unreachable { url: url.to_string(), why: root(&e) })?;
        Ok(Fetched { url: place, status, body })
    }

    /// Reads the stream at `path` until it ends or `on` says false.
    ///
    /// # Errors
    ///
    /// As [`Client::request`]; `Status` when the page has no stream.
    pub fn follow(&self, path: &str, on: &mut dyn FnMut(Stream) -> bool) -> Result<(), Error> {
        let url = self.url(path)?;
        let answer = self
            .send(self.http.get(url.clone()).header(header::ACCEPT, "text/event-stream"), &url)?;
        if !answer.status().is_success() {
            return Err(Error::Status { url: url.to_string(), status: answer.status().as_u16() });
        }
        if !on(Stream::Open) {
            return Ok(());
        }
        let mut lines = BufReader::new(answer);
        let mut sse = Sse::default();
        let mut line = String::new();
        while lines.read_line(&mut line).is_ok_and(|n| n > 0) {
            let event = sse.line(&line);
            line.clear();
            let more = match event {
                Some((name, data)) if name == "patch" => on(Stream::Patch(data)),
                Some(_) => on(Stream::Ping),
                None => true,
            };
            if !more {
                break;
            }
        }
        Ok(())
    }
}

/// The first cause of `e`: what reqwest's own message leaves out.
fn root(e: &dyn std::error::Error) -> String {
    let mut at = e;
    while let Some(next) = at.source() {
        at = next;
    }
    at.to_string()
}

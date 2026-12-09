//! `fleetd github-app check` (`fleetd/github-app.md`, "Open questions" Q-A
//! and Q-D): the live checks of the App, run as root on the fleet VM
//! (`sudo fleetd github-app check`). It mints with the real key and prints
//! only statuses, seconds and counts: never a JWT, a token or a byte of
//! the key. It pushes nothing, and revokes every token it minted.
//!
//! Steps: the installation id; mint 1 (`ghs_` prefix, seconds left); Q-A,
//! MCP `initialize` with the token; Q-D1, four more mints back to back
//! and the rate limit; Q-D2, a revoke in the middle of a fetch, then the
//! revoked token on git and the API; last, the revoke of the other tokens.

use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use clap::{Parser, Subcommand};
use daffy_core::{Clock, SystemClock};

use super::client::{headers, http, seconds_until};
use super::{CREDENTIAL, GitHub, KEY_PATH, Key, MintError, Scope, Token};
use crate::exit;

/// A fetch of the whole repo may take this long.
const FETCH_TIMEOUT: Duration = Duration::from_mins(10);

/// How many mints Q-D1 makes after the first.
const MORE_MINTS: usize = 4;

#[derive(Parser)]
#[command(name = "fleetd github-app", about = "Check the fleet's GitHub App live.")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Mint, call MCP, revoke mid-fetch: prints statuses, seconds and counts only
    Check(Args),
}

/// The check's settings.
#[derive(clap::Args, Debug, Clone)]
pub struct Args {
    /// The repo to mint for and fetch (read only)
    #[arg(long, value_name = "OWNER/REPO", default_value = "jayminwest/daffy")]
    pub repo: String,
    /// The App id
    #[arg(long, value_name = "ID", default_value_t = 6_003_610)]
    pub app_id: u64,
    /// The key; default: `$CREDENTIALS_DIRECTORY/github-app.pem`, else `/etc/daffy/github-app.pem`
    #[arg(long, value_name = "PATH")]
    pub key: Option<PathBuf>,
    /// GitHub's REST API
    #[arg(long, value_name = "URL", default_value = "https://api.github.com")]
    pub api_url: String,
    /// GitHub's git host
    #[arg(long, value_name = "URL", default_value = "https://github.com")]
    pub git_url: String,
    /// The MCP server of Q-A
    #[arg(long, value_name = "URL", default_value = "https://api.githubcopilot.com/mcp/")]
    pub mcp_url: String,
}

/// `fleetd github-app ...`: `args` from `github-app` on. The exit code.
pub fn main(args: &[OsString], out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(e) => {
            if e.use_stderr() {
                let _ = write!(err, "{}", e.render());
                return exit::USAGE;
            }
            let _ = write!(out, "{}", e.render());
            return exit::OK;
        }
    };
    let Command::Check(args) = cli.command;
    let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(r) => r,
        Err(e) => {
            let _ = writeln!(err, "fleetd: cannot start the tokio runtime: {e}");
            return exit::ERROR;
        }
    };
    let key = args.key.clone().unwrap_or_else(default_key);
    match runtime.block_on(check(&args, &key, out)) {
        Ok(()) => exit::OK,
        Err(e) => {
            let _ = writeln!(err, "fleetd github-app check: {e}");
            exit::ERROR
        }
    }
}

/// `$CREDENTIALS_DIRECTORY/github-app.pem` under systemd, else the key at rest.
fn default_key() -> PathBuf {
    std::env::var_os("CREDENTIALS_DIRECTORY")
        .map_or_else(|| PathBuf::from(KEY_PATH), |d| PathBuf::from(d).join(CREDENTIAL))
}

/// Runs every step, writing one line each to `out`.
///
/// # Errors
///
/// Why a step that the rest needs could not run: no key, no installation,
/// no first token. The text holds no secret.
pub async fn check(args: &Args, key: &std::path::Path, out: &mut dyn Write) -> Result<(), String> {
    let key = Key::load(key).map_err(|e| e.to_string())?;
    say(out, "key: loaded");
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let github = GitHub::new(&args.api_url, args.app_id, key, clock.clone());
    let scope = Scope::git(&args.repo, false)
        .ok_or_else(|| format!("--repo {}: give <owner>/<repo>", args.repo))?;
    let id = github
        .installation(&scope.owner)
        .await
        .map_err(|e| format!("installation: {}", code(&e)))?;
    say(out, &format!("installation: {id}"));
    let first = github.access_token(&scope).await;
    say(out, &mint_line(&first, clock.now()));
    let first = first.map_err(|e| format!("mint 1: {}", code(&e)))?;
    let probe = Probe::new(args);
    say(out, &format!("Q-A mcp initialize: {}", probe.mcp(&first).await));
    let mut more = Vec::new();
    let mut codes = Vec::new();
    for _ in 0..MORE_MINTS {
        match github.access_token(&scope).await {
            Ok(token) => {
                codes.push("http 201".to_owned());
                more.push(token);
            }
            Err(e) => codes.push(code(&e)),
        }
    }
    say(out, &format!("Q-D1 mints 2-{}: {}", MORE_MINTS + 1, codes.join(", ")));
    say(out, &probe.rate_limit(&first).await);
    for line in probe.revoke_mid_fetch(&github, &first).await {
        say(out, &line);
    }
    let mut revoked = Vec::new();
    for token in &more {
        revoked.push(revoke(&github, token).await);
    }
    say(out, &format!("revoke of mints 2-{}: {}", MORE_MINTS + 1, revoked.join(", ")));
    Ok(())
}

fn say(out: &mut dyn Write, line: &str) {
    let _ = writeln!(out, "{line}");
}

/// `http <status>`, or `no answer`.
fn code(e: &MintError) -> String {
    e.status.map_or_else(|| "no answer".to_owned(), |s| format!("http {s}"))
}

fn yes(b: bool) -> &'static str {
    if b { "yes" } else { "no" }
}

/// The line of mint 1: its status, whether the token is `ghs_`, its seconds.
fn mint_line(first: &Result<Token, MintError>, now: daffy_core::Timestamp) -> String {
    match first {
        Ok(t) => format!(
            "mint 1: http 201, prefix ghs_: {}, expires in {} s",
            yes(t.secret().starts_with("ghs_")),
            seconds_until(t.expires_at, now)
        ),
        Err(e) => format!("mint 1: {}", code(e)),
    }
}

/// The requests of Q-A and Q-D with one token.
struct Probe {
    http: reqwest::Client,
    api: String,
    mcp: String,
    refs: String,
    pack: String,
}

impl Probe {
    fn new(args: &Args) -> Self {
        let repo = format!("{}/{}.git", args.git_url.trim_end_matches('/'), args.repo);
        Self {
            http: http(),
            api: args.api_url.trim_end_matches('/').to_owned(),
            mcp: args.mcp_url.clone(),
            refs: format!("{repo}/info/refs?service=git-upload-pack"),
            pack: format!("{repo}/git-upload-pack"),
        }
    }

    /// Q-A: MCP `initialize` with the installation token.
    async fn mcp(&self, token: &Token) -> String {
        let body = serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "daffy-fleetd", "version": env!("CARGO_PKG_VERSION")},
            },
        });
        let req = self
            .http
            .post(&self.mcp)
            .bearer_auth(token.secret())
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .body(body.to_string());
        status_of(req).await
    }

    /// Q-D1: the token's rate limit headers.
    async fn rate_limit(&self, token: &Token) -> String {
        let req =
            headers(self.http.get(format!("{}/rate_limit", self.api))).bearer_auth(token.secret());
        let Ok(got) = req.send().await else {
            return "Q-D1 rate_limit: no answer".to_owned();
        };
        let header = |name: &str| {
            got.headers().get(name).and_then(|v| v.to_str().ok()).unwrap_or("-").to_owned()
        };
        format!(
            "Q-D1 rate_limit: http {}, x-ratelimit-limit {}, x-ratelimit-remaining {}",
            got.status().as_u16(),
            header("x-ratelimit-limit"),
            header("x-ratelimit-remaining")
        )
    }

    /// Q-D2: a fetch of the first ref's whole history, `token` revoked
    /// after its first bytes; then the revoked token on git and the API.
    async fn revoke_mid_fetch(&self, github: &GitHub, token: &Token) -> Vec<String> {
        let mut lines = Vec::new();
        let refs = git(self.http.get(&self.refs), token).send().await;
        let body = match refs {
            Ok(got) => {
                let status = got.status().as_u16();
                let body = got.bytes().await.map(Vec::from).unwrap_or_default();
                lines.push(format!("Q-D2 info/refs: http {status}, {} bytes", body.len()));
                body
            }
            Err(_) => Vec::new(),
        };
        if let Some(head) = first_ref(&body) {
            lines.extend(self.fetch(github, token, &head).await);
        } else {
            lines.push("Q-D2 fetch: no ref to fetch; revoking now".to_owned());
            let revoked = revoke(github, token).await;
            lines.push(format!("Q-D2 revoke: {revoked}"));
        }
        let via_git = status_of(git(self.http.get(&self.refs), token)).await;
        let api_url = format!("{}/installation/repositories", self.api);
        let via_api = status_of(headers(self.http.get(api_url)).bearer_auth(token.secret())).await;
        lines.push(format!(
            "Q-D2 revoked token: git info/refs {via_git}, api {via_api} (401 expected)"
        ));
        lines
    }

    /// The upload-pack of `head`, revoking `token` after the first chunk.
    async fn fetch(&self, github: &GitHub, token: &Token, head: &str) -> Vec<String> {
        let req = git(self.http.post(&self.pack), token)
            .timeout(FETCH_TIMEOUT)
            .header("content-type", "application/x-git-upload-pack-request")
            .header("accept", "application/x-git-upload-pack-result")
            .body(format!("0032want {head}\n00000009done\n"));
        let Ok(mut got) = req.send().await else {
            let revoked = revoke(github, token).await;
            return vec![format!("Q-D2 fetch: no answer; revoke: {revoked}")];
        };
        let status = got.status().as_u16();
        let before = got.chunk().await.ok().flatten().map_or(0, |c| c.len());
        let revoked = revoke(github, token).await;
        let (after, done) = drain(&mut got).await;
        vec![
            format!("Q-D2 fetch: http {status}, {before} bytes, then revoke: {revoked}"),
            format!(
                "Q-D2 in-flight fetch completed: {} ({after} bytes after the revoke)",
                yes(done)
            ),
        ]
    }
}

/// `req` as git sends it to GitHub: Basic `x-access-token`.
fn git(req: reqwest::RequestBuilder, token: &Token) -> reqwest::RequestBuilder {
    req.basic_auth("x-access-token", Some(token.secret()))
}

/// `http <status>` of a revoke of `token`, or `no answer`.
async fn revoke(github: &GitHub, token: &Token) -> String {
    github.revoke(token).await.map_or_else(|e| code(&e), |s| format!("http {s}"))
}

/// The bytes left of `got`, and whether it ended without an error.
async fn drain(got: &mut reqwest::Response) -> (usize, bool) {
    let mut n = 0;
    loop {
        match got.chunk().await {
            Ok(Some(chunk)) => n += chunk.len(),
            Ok(None) => return (n, true),
            Err(_) => return (n, false),
        }
    }
}

/// `http <status>` of `req`, or `no answer`.
async fn status_of(req: reqwest::RequestBuilder) -> String {
    match req.send().await {
        Ok(got) => format!("http {}", got.status().as_u16()),
        Err(_) => "no answer".to_owned(),
    }
}

/// The object id of the first ref in an `info/refs` answer (pkt-lines).
#[must_use]
pub fn first_ref(body: &[u8]) -> Option<String> {
    let mut rest = body;
    while rest.len() >= 4 {
        let len = usize::from_str_radix(std::str::from_utf8(&rest[..4]).ok()?, 16).ok()?;
        if len == 0 {
            rest = &rest[4..];
            continue;
        }
        if len < 4 || len > rest.len() {
            return None;
        }
        let line = &rest[4..len];
        rest = &rest[len..];
        if line.starts_with(b"#") {
            continue;
        }
        let id = std::str::from_utf8(line.get(..40)?).ok()?;
        return id.bytes().all(|b| b.is_ascii_hexdigit()).then(|| id.to_owned());
    }
    None
}

//! The rules around a backend that are not the catalog upsert
//! (`fleetd/gateway.md`, "Refresh", "Commands", invariant 6): its [`Auth`],
//! the `gateway.backend_hosts` and `github.mcp_hosts` checks of its URL
//! (`fleetd/github-app.md`, invariant 7), which backends are due a
//! refresh, and whether a failed refresh starts an outage.

use std::fmt;

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::catalog;
use crate::Timestamp;
use crate::fleet::Result;

/// `gateway.backend_hosts`' default: exe.dev integrations only.
pub const HOSTS: &str = "*.int.exe.xyz";

/// The hint of a URL that fails the hosts check.
pub const NOT_INTEGRATION_HINT: &str = "fleetd holds no tool credential: make an http-proxy integration with the credential and attach it to tag:daffy-fleet";

/// The hint of a URL that fails a custom `gateway.backend_hosts` (one
/// without [`HOSTS`]): the host list is the fleet's own, so the hint names
/// the flag that sets it.
pub const NOT_ALLOWED_HINT: &str = "fleetd holds no tool credential for this host: add its host to gateway.backend_hosts (--gateway-backend-hosts) and attach an integration that holds the credential, or use --auth github-app with a matching github.mcpHosts";

/// The hint of a `github-app` URL that fails `github.mcp_hosts`.
pub const NOT_MCP_HOST_HINT: &str = "a github-app backend gets fleetd's GitHub App token, so its URL must match daffy.fleet.githubApp.mcpHosts (https://api.githubcopilot.com/mcp/); any other MCP server is an exe.dev http-proxy integration with --auth integration";

/// The hint of a `github-app` URL that is not `https`.
pub const NOT_HTTPS_HINT: &str = "a github-app backend gets fleetd's GitHub App token, so its URL must be https and match daffy.fleet.githubApp.mcpHosts (https://api.githubcopilot.com/mcp/)";

/// The hint of a `github-app` backend on a fleetd with no App.
pub const NO_APP_HINT: &str = "set daffy.fleet.githubApp.appId and install the key (fleetd/github-app.md), or use --auth integration with an exe.dev integration";

/// How fleetd reaches a backend (`fleetd/github-app.md`, invariant 7): the
/// `auth` column of `tool_backends`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Auth {
    /// Through an exe.dev integration that holds the credential: fleetd
    /// sends none. The URL matches `gateway.backend_hosts`.
    #[default]
    Integration,
    /// Straight to the MCP server with `Authorization: Bearer <the GitHub
    /// App's gateway token>`. The URL matches `github.mcp_hosts`.
    GithubApp,
}

impl Auth {
    /// Every value, as the column and `--auth` spell it.
    pub const ALL: [&'static str; 2] = ["integration", "github-app"];

    /// The column's text.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Integration => "integration",
            Self::GithubApp => "github-app",
        }
    }

    /// The value of `text`, as [`Auth::as_str`] spells it.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "integration" => Some(Self::Integration),
            "github-app" => Some(Self::GithubApp),
            _ => None,
        }
    }

    /// Column `idx` of `row` as an [`Auth`].
    ///
    /// # Errors
    ///
    /// A conversion failure for a value this binary does not know.
    pub fn column(row: &rusqlite::Row<'_>, idx: usize) -> rusqlite::Result<Self> {
        let text: String = row.get(idx)?;
        Self::parse(&text).ok_or_else(|| {
            let why =
                format!("unknown tool backend auth {text:?}; known: {}", Self::ALL.join(", "));
            rusqlite::Error::FromSqlConversionFailure(idx, rusqlite::types::Type::Text, why.into())
        })
    }
}

impl fmt::Display for Auth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The host of an `http` or `https` `url` as WHATWG URL parsing (the
/// parser `reqwest` connects with) reads it: lowercased, an IPv6 literal
/// in brackets (`[::1]`). `None` for another scheme, no host, or user info
/// (a credential in the URL).
#[must_use]
pub fn host(url: &str) -> Option<String> {
    let url = reqwest::Url::parse(url).ok()?;
    let credential = !url.username().is_empty() || url.password().is_some();
    if credential || !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    url.host_str().map(str::to_ascii_lowercase)
}

/// True when `url`'s host matches one of `hosts`: `*.<suffix>` matches
/// any host under `<suffix>`, anything else the host itself.
#[must_use]
pub fn allowed(url: &str, hosts: &[String]) -> bool {
    let Some(host) = host(url) else { return false };
    hosts.iter().any(|pattern| {
        let pattern = pattern.trim().to_ascii_lowercase();
        match pattern.strip_prefix("*.") {
            Some(suffix) => {
                host.strip_suffix(suffix).is_some_and(|h| h.len() > 1 && h.ends_with('.'))
            }
            None => host == pattern,
        }
    })
}

/// The refusal text of a URL that fails [`allowed`]; its hint is
/// [`NOT_INTEGRATION_HINT`].
#[must_use]
pub fn not_integration(url: &str) -> String {
    format!("{url} is not an exe.dev integration (https://<name>.int.exe.xyz/...)")
}

/// True when `hosts` includes the exe.dev integrations default ([`HOSTS`]):
/// the refusal texts then speak of exe.dev integrations.
#[must_use]
pub fn default_hosts(hosts: &[String]) -> bool {
    hosts.iter().any(|h| h.trim().eq_ignore_ascii_case(HOSTS))
}

/// The refusal text of a URL that fails [`allowed`] for `hosts`:
/// [`not_integration`] when `hosts` includes [`HOSTS`], else a
/// host-agnostic one naming `gateway.backend_hosts`.
#[must_use]
pub fn not_allowed(url: &str, hosts: &[String]) -> String {
    if default_hosts(hosts) {
        return not_integration(url);
    }
    let hosts = if hosts.is_empty() { "none".to_owned() } else { hosts.join(", ") };
    format!("{url} is not an allowed backend host (gateway.backend_hosts: {hosts})")
}

/// The hint of [`not_allowed`]: [`NOT_INTEGRATION_HINT`] when `hosts`
/// includes [`HOSTS`], else [`NOT_ALLOWED_HINT`].
#[must_use]
pub fn not_allowed_hint(hosts: &[String]) -> &'static str {
    if default_hosts(hosts) { NOT_INTEGRATION_HINT } else { NOT_ALLOWED_HINT }
}

/// The refusal text of a `github-app` URL that fails [`allowed`] for
/// `hosts` (`github.mcp_hosts`); its hint is [`NOT_MCP_HOST_HINT`].
#[must_use]
pub fn not_mcp_host(url: &str, hosts: &[String]) -> String {
    let hosts = if hosts.is_empty() { "none".to_owned() } else { hosts.join(", ") };
    format!("{url} is not a GitHub App MCP host (github.mcp_hosts: {hosts})")
}

/// True when `url` is `https` with a host, as [`host`] reads it (an
/// uppercase `HTTPS://` too): a `github-app` URL must be.
#[must_use]
pub fn is_https(url: &str) -> bool {
    host(url).is_some() && reqwest::Url::parse(url).is_ok_and(|u| u.scheme() == "https")
}

/// The refusal text of a `github-app` URL that fails [`is_https`]; its
/// hint is [`NOT_HTTPS_HINT`].
#[must_use]
pub fn not_https(url: &str) -> String {
    format!("{url} is not https: fleetd sends the GitHub App token over https only")
}

/// The backends with no good refresh since `before`, in name order.
///
/// # Errors
///
/// SQLite failures.
pub fn due(db: &Connection, before: Timestamp) -> Result<Vec<String>> {
    let mut stmt = db.prepare_cached(
        "SELECT name FROM tool_backends
         WHERE removed_at IS NULL AND (refreshed_at IS NULL OR refreshed_at <= ?1)
         ORDER BY name",
    )?;
    let names = stmt.query_map([before.as_millis()], |r| r.get(0))?;
    Ok(names.collect::<rusqlite::Result<_>>()?)
}

/// [`catalog::refresh_failed`], and whether this failure starts an
/// outage: the backend had no error before (its last refresh was good, or
/// it has had none). A backend that does not exist, or that has been
/// removed (`removed_at`; `fleetd/gateway.md`, "Tables"), starts none: it
/// keeps the `error` its row had.
///
/// # Errors
///
/// SQLite failures.
pub fn failed(db: &Connection, backend: &str, error: &str) -> Result<bool> {
    let before: Option<Option<String>> = db
        .query_row(
            "SELECT error FROM tool_backends WHERE name = ?1 AND removed_at IS NULL",
            params![backend],
            |r| r.get(0),
        )
        .optional()?;
    let Some(before) = before else { return Ok(false) };
    catalog::refresh_failed(db, backend, error)?;
    Ok(before.is_none())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use super::*;
    use crate::fleet::gateway::{SCHEMA, ToolBackendSet, admin};
    use crate::fleet::{Actor, BASE, FleetDb};
    use crate::{Clock, FakeClock, Seq};

    #[test]
    fn hosts_are_integrations_unless_listed() {
        let hosts = vec![HOSTS.to_owned(), "127.0.0.1".to_owned()];
        for ok in [
            "https://github-mcp.int.exe.xyz/mcp/",
            "http://GitHub-MCP.int.exe.xyz",
            "https://a.b.int.exe.xyz:443/x?y#z",
            "http://127.0.0.1:4000/mcp",
        ] {
            assert!(allowed(ok, &hosts), "{ok}");
        }
        for no in [
            "https://example.com/mcp",
            "https://int.exe.xyz/",
            "https://evilint.exe.xyz/",
            "https://u:p@github-mcp.int.exe.xyz/",
            "ftp://github-mcp.int.exe.xyz/",
            "github-mcp.int.exe.xyz",
            "https:///mcp",
            "http://127.0.0.2/",
        ] {
            assert!(!allowed(no, &hosts), "{no}");
        }
        assert!(!allowed("https://github-mcp.int.exe.xyz/", &[]));
        assert_eq!(host("https://h.int.exe.xyz:8443/p").as_deref(), Some("h.int.exe.xyz"));
        assert_eq!(
            not_integration("https://example.com/mcp"),
            "https://example.com/mcp is not an exe.dev integration (https://<name>.int.exe.xyz/...)"
        );
    }

    #[test]
    fn a_custom_host_list_refuses_with_host_agnostic_wording() {
        let default = [HOSTS.to_owned()];
        let url = "https://example.com/mcp";
        assert_eq!(not_allowed(url, &default), not_integration(url));
        assert_eq!(not_allowed_hint(&default), NOT_INTEGRATION_HINT);
        let with_local = [HOSTS.to_owned(), "127.0.0.1".to_owned()];
        assert_eq!(not_allowed(url, &with_local), not_integration(url));
        assert_eq!(not_allowed_hint(&with_local), NOT_INTEGRATION_HINT);
        let custom = ["mcp.example.com".to_owned(), "127.0.0.1".to_owned()];
        let text = not_allowed("https://github-mcp.int.exe.xyz/mcp/", &custom);
        assert_eq!(
            text,
            "https://github-mcp.int.exe.xyz/mcp/ is not an allowed backend host \
             (gateway.backend_hosts: mcp.example.com, 127.0.0.1)"
        );
        assert!(!text.contains("exe.dev"), "{text}");
        let hint = not_allowed_hint(&custom);
        assert_eq!(hint, NOT_ALLOWED_HINT);
        assert!(hint.contains("--gateway-backend-hosts"), "{hint}");
        assert!(!hint.contains("exe.dev"), "{hint}");
        assert!(not_allowed("https://x/", &[]).ends_with("(gateway.backend_hosts: none)"));
        assert_eq!(not_allowed_hint(&[]), NOT_ALLOWED_HINT);
    }

    #[test]
    fn hosts_are_read_as_the_http_client_reads_them() {
        let hosts = vec![HOSTS.to_owned(), "[::1]".to_owned()];
        // `reqwest` reads `\` as `/`: this URL's host is evil.com (daffy-c64647).
        assert_eq!(host(r"https://evil.com\a.int.exe.xyz/mcp").as_deref(), Some("evil.com"));
        for no in [
            r"https://evil.com\a.int.exe.xyz/mcp",
            r"https://evil.com\@a.int.exe.xyz/",
            "https://evil.com#@a.int.exe.xyz/",
            "https://evil.com?.a.int.exe.xyz/",
            "https://a.int.exe.xyz@evil.com/",
            "http://[::2]/",
            "http://[::1/",
        ] {
            assert!(!allowed(no, &hosts), "{no}");
        }
        for ok in
            ["HTTPS://GitHub-MCP.int.exe.xyz/mcp", "Http://a.int.exe.xyz", "http://[::1]:4000/"]
        {
            assert!(allowed(ok, &hosts), "{ok}");
        }
        assert_eq!(host("http://[::1]:4000/mcp").as_deref(), Some("[::1]"));
        assert_eq!(host("HTTPS://A.Int.Exe.Xyz").as_deref(), Some("a.int.exe.xyz"));
    }

    #[test]
    fn due_and_failed_follow_the_backend_rows() {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(FakeClock::default());
        let mut db = FleetDb::open(&dir.path().join("fleet.db"), clock.clone()).unwrap();
        db.migrate(&[BASE, SCHEMA]).unwrap();
        for name in ["b", "a"] {
            let url = format!("https://{name}.int.exe.xyz/");
            db.transaction(|tx| catalog::add_backend(tx, name, &url, &Actor::Operator)).unwrap();
        }
        assert_eq!(due(db.db(), clock.now()).unwrap(), ["a", "b"]);
        db.transaction(|tx| catalog::refreshed(tx, "a", &[], &Actor::Fleetd)).unwrap();
        let at = clock.now();
        clock.advance(Duration::from_secs(1));
        assert_eq!(due(db.db(), Timestamp(at.as_millis() - 1)).unwrap(), ["b"]);
        assert_eq!(due(db.db(), at).unwrap(), ["a", "b"]);
        assert!(failed(db.db(), "a", "down").unwrap(), "the first failure starts an outage");
        assert!(!failed(db.db(), "a", "still down").unwrap());
        db.transaction(|tx| catalog::refreshed(tx, "a", &[], &Actor::Fleetd)).unwrap();
        assert!(failed(db.db(), "a", "down again").unwrap());
        assert!(!failed(db.db(), "nope", "x").unwrap());
    }

    #[test]
    fn failed_leaves_a_removed_backends_row_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(FakeClock::default());
        let mut db = FleetDb::open(&dir.path().join("fleet.db"), clock).unwrap();
        db.migrate(&[BASE, SCHEMA]).unwrap();
        let add = |db: &mut FleetDb, name: &str| {
            let url = format!("https://{name}.int.exe.xyz/");
            db.transaction(|tx| catalog::add_backend(tx, name, &url, &Actor::Operator))
        };
        add(&mut db, "gone").unwrap();
        db.transaction(|tx| catalog::refreshed(tx, "gone", &[], &Actor::Fleetd)).unwrap();
        assert!(failed(db.db(), "gone", "down").unwrap(), "the first failure starts an outage");
        assert!(!failed(db.db(), "gone", "still down").unwrap(), "a second failure does not");
        add(&mut db, "never").unwrap();
        for name in ["gone", "never"] {
            admin::remove(&mut db, name, &Actor::Operator).unwrap();
        }
        assert!(!failed(db.db(), "gone", "down after removal").unwrap(), "a removed backend");
        assert!(!failed(db.db(), "never", "down").unwrap(), "a removed backend with no error");
        let error = |name: &str| -> Option<String> {
            db.db()
                .query_row("SELECT error FROM tool_backends WHERE name = ?1", [name], |r| r.get(0))
                .unwrap()
        };
        assert_eq!(error("gone").as_deref(), Some("still down"), "the row keeps its error");
        assert_eq!(error("never"), None, "no error is written to a removed row");
    }

    #[test]
    fn auth_reads_as_it_is_written_and_a_github_app_host_has_its_text() {
        for auth in [Auth::Integration, Auth::GithubApp] {
            assert_eq!(Auth::parse(auth.as_str()), Some(auth));
            assert_eq!(serde_json::to_value(auth).unwrap(), auth.as_str());
            assert!(Auth::ALL.contains(&auth.as_str()), "{auth}");
        }
        assert_eq!(Auth::parse("pat"), None);
        assert_eq!(Auth::default(), Auth::Integration);
        let hosts = vec!["api.githubcopilot.com".to_owned()];
        assert!(allowed("https://api.githubcopilot.com/mcp/", &hosts));
        assert!(!allowed("https://github-mcp.int.exe.xyz/mcp/", &hosts));
        assert_eq!(
            not_mcp_host("https://example.com/mcp", &hosts),
            "https://example.com/mcp is not a GitHub App MCP host (github.mcp_hosts: api.githubcopilot.com)"
        );
        assert!(not_mcp_host("https://x/", &[]).ends_with("(github.mcp_hosts: none)"));
        assert!(is_https("HTTPS://api.githubcopilot.com/mcp/"), "the scheme is lowercased");
        for no in ["http://api.githubcopilot.com/mcp/", "https://u:p@x/", "ftp://x/", "x"] {
            assert!(!is_https(no), "{no}");
        }
        assert_eq!(
            not_https("http://x/"),
            "http://x/ is not https: fleetd sends the GitHub App token over https only"
        );
    }

    #[test]
    fn a_backend_is_an_integration_until_set_and_keeps_its_catalog() {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(FakeClock::default());
        let mut db = FleetDb::open(&dir.path().join("fleet.db"), clock).unwrap();
        db.migrate(&[BASE, SCHEMA]).unwrap();
        let (url, app) =
            ("https://github-mcp.int.exe.xyz/mcp/", "https://api.githubcopilot.com/mcp/");
        db.transaction(|tx| catalog::add_backend(tx, "github", url, &Actor::Operator)).unwrap();
        let tool = catalog::Tool {
            name: "get_me".into(),
            description: "Get me.".into(),
            input_schema: serde_json::json!({"type": "object"}),
            read_only: true,
        };
        db.transaction(|tx| catalog::refreshed(tx, "github", &[tool], &Actor::Operator)).unwrap();
        let at = catalog::endpoint(db.db(), "github").unwrap();
        assert_eq!(at, Some((url.to_owned(), Auth::Integration)));
        let set = |db: &mut FleetDb, name: &str| {
            db.transaction(|tx| {
                catalog::set_backend(tx, name, app, Auth::GithubApp, &Actor::Operator)
            })
        };
        set(&mut db, "github").unwrap();
        assert!(set(&mut db, "nope").is_err(), "no backend nope");
        let at = catalog::endpoint(db.db(), "github").unwrap();
        assert_eq!(at, Some((app.to_owned(), Auth::GithubApp)));
        let e = catalog::entry(db.db(), "github.get_me").unwrap().unwrap();
        assert_eq!((e.url.as_str(), e.auth, e.gone_at), (app, Auth::GithubApp, None));
        let last = db.events(Seq(0), 100).unwrap().pop().unwrap();
        let want = ToolBackendSet { name: "github".into(), url: app.into(), auth: Auth::GithubApp };
        assert_eq!(last.payload::<ToolBackendSet>().unwrap(), Some(want));
        assert!(last.payload.contains(r#""auth":"github-app""#), "{}", last.payload);
        assert_eq!(catalog::endpoint(db.db(), "nope").unwrap(), None);
        db.db()
            .execute("UPDATE tool_backends SET auth = 'later' WHERE name = 'github'", [])
            .unwrap();
        assert!(catalog::endpoint(db.db(), "github").is_err(), "an auth of a later binary");
    }
}

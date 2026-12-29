//! A backend's credential (`fleetd/github-app.md`, invariant 7): an
//! `integration` backend gets none from fleetd, its exe.dev integration
//! holds it; a `github-app` backend gets the GitHub App's gateway token as
//! the [`Bearer`] of its [`Endpoint`], from the App's cache (a token with
//! at least `github.refresh_before` left, minted once for many requests).
//!
//! [`Credential`] is the seam to the token: the App of this fleetd
//! ([`crate::features::github::app`]) unless a test plugs in another with
//! [`use_credential`]. No text here holds a token or an installation's owner
//! login: a failed mint's cause is in the `github_mint_failed` row and the
//! `github_app_down` alert, and an agent gets [`MINT_FAILED`].

use std::sync::{Arc, PoisonError, RwLock};

use daffy_core::fleet::gateway::backends::{
    self, Auth, NOT_HTTPS_HINT, NOT_MCP_HOST_HINT, not_https, not_mcp_host,
};

use super::backend::{Bearer, Endpoint};
use crate::Fleet;
use crate::feature::BoxFuture;
use crate::features::github;
use crate::github_app::{App, MINT_FAILED};

/// Why a `github-app` backend has no token on a fleetd with no App.
pub const NO_APP: &str = "fleetd has no GitHub App: daffy.fleet.githubApp.appId is not set, \
                          or its key did not load (daffy fleet alerts shows github_app_no_key)";

/// The source of the gateway's token.
pub trait Credential: Send + Sync {
    /// A token with at least `github.refresh_before` left. The error text
    /// holds no secret and no owner login.
    fn token(&self) -> BoxFuture<Result<Bearer, String>>;
}

impl Credential for Arc<App> {
    fn token(&self) -> BoxFuture<Result<Bearer, String>> {
        let app = self.clone();
        Box::pin(async move {
            let token = app.gateway_token().await.map_err(|_| MINT_FAILED.to_owned())?;
            Ok(Bearer::new(token.secret().to_owned()))
        })
    }
}

/// The fleet's credential slot ([`Fleet::shared`]): `None` is the App.
#[derive(Default)]
struct Slot(RwLock<Option<Arc<dyn Credential>>>);

/// Makes `credential` the source of every later `github-app` request's
/// token, in place of the App.
pub fn use_credential(fleet: &Fleet, credential: Arc<dyn Credential>) {
    let slot = fleet.shared(Slot::default);
    *slot.0.write().unwrap_or_else(PoisonError::into_inner) = Some(credential);
}

/// The credential of `fleet`: the plugged one, else the App's.
fn credential(fleet: &Fleet) -> Option<Arc<dyn Credential>> {
    let slot = fleet.shared(Slot::default);
    let plugged = slot.0.read().unwrap_or_else(PoisonError::into_inner).clone();
    plugged.or_else(|| github::app(fleet).map(|app| Arc::new(app) as Arc<dyn Credential>))
}

/// Why `url` may not get the App's token, as `(text, hint)`: its host
/// must match `hosts` (`github.mcp_hosts`) and it must be `https`
/// (`fleetd/github-app.md`, invariant 7). `backend set` asks it, and so
/// does every request of a `github-app` backend, so a stored row that
/// no longer fits (a narrowed `mcpHosts`, a rollback) gets no token.
#[must_use]
pub fn refusal(url: &str, hosts: &[String]) -> Option<(String, &'static str)> {
    if !backends::allowed(url, hosts) {
        return Some((not_mcp_host(url, hosts), NOT_MCP_HOST_HINT));
    }
    if !(backends::is_https(url) || fake_server(url)) {
        return Some((not_https(url), NOT_HTTPS_HINT));
    }
    None
}

/// The tests' fake MCP server, plain `http` on `127.0.0.1`: a test build
/// lets only it through without `https`.
fn fake_server(url: &str) -> bool {
    cfg!(test) && backends::host(url).as_deref() == Some("127.0.0.1")
}

/// Where a request to the backend at `url` with `auth` goes: for
/// `github-app`, with the gateway's token, once `url` passes [`refusal`].
///
/// # Errors
///
/// [`NO_APP`], the [`refusal`] with its hint, or why the App has no
/// token (a failed mint): nothing is sent then, so a call is
/// `backend_failed` and a refresh fails.
pub async fn endpoint(fleet: &Fleet, url: &str, auth: Auth) -> Result<Endpoint, String> {
    match auth {
        Auth::Integration => Ok(url.into()),
        Auth::GithubApp => {
            let app = fleet.settings().github.as_ref().ok_or_else(|| NO_APP.to_owned())?;
            if let Some((text, hint)) = refusal(url, &app.mcp_hosts) {
                return Err(format!("{text}: fleetd sent nothing. {hint}"));
            }
            let source = credential(fleet).ok_or_else(|| NO_APP.to_owned())?;
            let bearer = source.token().await?;
            Ok(Endpoint { url: url.to_owned(), bearer: Some(bearer) })
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU32, Ordering};

    use daffy_core::FakeClock;

    use super::*;
    use crate::features;

    /// What [`Fixed`] answers once it fails: a mint's error text.
    pub(crate) const MINT_FAILED_TEXT: &str =
        "the GitHub App cannot mint a token: GitHub answered 500: boom.";

    /// A credential that answers one token, or [`MINT_FAILED_TEXT`] once it
    /// fails, and counts its asks.
    pub(crate) struct Fixed {
        token: Mutex<Option<String>>,
        asked: AtomicU32,
    }

    impl Fixed {
        pub(crate) fn new(token: &str) -> Arc<Self> {
            Arc::new(Self { token: Mutex::new(Some(token.into())), asked: AtomicU32::new(0) })
        }

        pub(crate) fn fail(&self) {
            *self.token.lock().unwrap() = None;
        }

        pub(crate) fn asked(&self) -> u32 {
            self.asked.load(Ordering::SeqCst)
        }
    }

    impl Credential for Fixed {
        fn token(&self) -> BoxFuture<Result<Bearer, String>> {
            self.asked.fetch_add(1, Ordering::SeqCst);
            let token = self.token.lock().unwrap().clone();
            let res = token.map(Bearer::new).ok_or_else(|| MINT_FAILED_TEXT.to_owned());
            Box::pin(async move { res })
        }
    }

    /// A GitHub App config whose `github.mcp_hosts` is `hosts`; its key
    /// never loads (no `$CREDENTIALS_DIRECTORY`), so a test plugs in the
    /// credential.
    pub(crate) fn app(hosts: &[&str]) -> crate::github_app::Config {
        crate::github_app::Config {
            app_id: 6_003_610,
            api_url: "http://127.0.0.1:9".into(),
            git_url: "http://127.0.0.1:9".into(),
            refresh_before: std::time::Duration::from_mins(10),
            gateway_permissions: crate::github_app::perms(&[("metadata", "read")]),
            mcp_hosts: hosts.iter().map(ToString::to_string).collect(),
            credentials: None,
        }
    }

    /// Given an `integration` backend, then its endpoint has no bearer;
    /// given a `github-app` backend, then it needs the App, and has the
    /// App's token, or the mint's error; a `github-app` URL outside
    /// `github.mcp_hosts` or not `https` gets no token and mints none.
    #[tokio::test(flavor = "multi_thread")]
    async fn only_a_github_app_backend_gets_the_token() {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(FakeClock::default());
        let url = "https://api.githubcopilot.com/mcp/";
        let mut o = crate::tests::options(dir.path(), &clock, features::FEATURES);
        o.settings.github = Some(app(&["api.githubcopilot.com"]));
        let fleetd = crate::start(o).await.unwrap();
        let f = fleetd.fleet();
        assert_eq!(endpoint(f, url, Auth::Integration).await.unwrap(), Endpoint::from(url));
        assert_eq!(endpoint(f, url, Auth::GithubApp).await.unwrap_err(), NO_APP);
        let fixed = Fixed::new("ghs_test");
        use_credential(f, fixed.clone());
        let at = endpoint(f, url, Auth::GithubApp).await.unwrap();
        assert_eq!(
            (at.url.as_str(), at.bearer.as_ref().map(Bearer::secret)),
            (url, Some("ghs_test"))
        );
        assert!(!format!("{at:?}").contains("ghs_test"), "{at:?}");
        endpoint(f, url, Auth::Integration).await.unwrap();
        assert_eq!(fixed.asked(), 1, "an integration asks for no token");
        let other = "https://github-mcp.int.exe.xyz/mcp/";
        let e = endpoint(f, other, Auth::GithubApp).await.unwrap_err();
        assert!(e.starts_with(&not_mcp_host(other, &["api.githubcopilot.com".into()])), "{e}");
        assert!(e.contains("fleetd sent nothing") && e.ends_with(NOT_MCP_HOST_HINT), "{e}");
        let plain = "http://api.githubcopilot.com/mcp/";
        let e = endpoint(f, plain, Auth::GithubApp).await.unwrap_err();
        assert_eq!(e, format!("{}: fleetd sent nothing. {NOT_HTTPS_HINT}", not_https(plain)));
        assert!(e.contains("daffy.fleet.githubApp.mcpHosts"), "{e}");
        assert_eq!(fixed.asked(), 1, "a refused URL mints no token");
        fixed.fail();
        assert_eq!(endpoint(f, url, Auth::GithubApp).await.unwrap_err(), MINT_FAILED_TEXT);
        fleetd.stop().await;
    }
}

//! The git relay's request filter (`agentd/git.md`, "Relay"): which
//! requests `agentd git-relay` forwards to its upstream, and fleetd's
//! `/v1/git` to GitHub (`fleetd/github-app.md`, "Path (option B)"). Only
//! git's four smart HTTP requests pass (invariant 3); every other one gets
//! `403` and goes nowhere. Both share the header rules and the bounds
//! below; each owns its IO: the listener, the upstream request and the
//! headers.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::time::{Instant, Sleep, sleep};

/// Request headers that go upstream, lowercase. The rest are dropped,
/// `Host`, `Authorization`, `Cookie` and `Proxy-*` with them.
pub const REQUEST_HEADERS: [&str; 5] =
    ["content-type", "content-encoding", "accept", "git-protocol", "user-agent"];

/// Response headers that pass back to git, lowercase. The rest are
/// dropped, `WWW-Authenticate` with them, so git never prompts for a
/// password.
pub const RESPONSE_HEADERS: [&str; 3] = ["content-type", "content-encoding", "cache-control"];

/// The largest request body that goes upstream, 2 GiB: GitHub's own limit
/// on a push. A larger one, declared or sent, gets `413`.
pub const UPLOAD: u64 = 2 << 30;

/// How long a connection may wait with no byte either way before it is
/// closed. Generous: the upstream may think a while over a large push.
pub const IDLE: Duration = Duration::from_secs(600);

/// A streamed body's progress, for [`silent`]: each frame the body passes
/// marks it, and the waiter starts its clock again on a new mark.
#[derive(Clone, Debug, Default)]
pub struct Progress(Arc<AtomicU64>);

impl Progress {
    /// A frame passed.
    pub fn frame(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }

    /// How many frames have passed.
    #[must_use]
    pub fn count(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}

/// `fut`'s output, or the [`IDLE`] error once `idle` passed with no new
/// frame of `progress` and no output: the bound on a request whose body
/// streams, over the body and the wait for the answer alike
/// (daffy-e0659f).
///
/// reqwest's `read_timeout` cannot serve: it is one deadline for the whole
/// request body and the wait for the response headers together, so it cuts
/// a slow push while its bytes still move. [`IDLE`] is a bound on silence,
/// never on a total.
///
/// # Errors
///
/// The [`IDLE`] line, once `idle` passed with no new frame of `progress` and
/// no output.
pub async fn silent<F: Future>(
    fut: F,
    progress: &Progress,
    idle: Duration,
) -> Result<F::Output, String> {
    let mut fut = std::pin::pin!(fut);
    let mut timer = Box::pin(sleep(idle));
    let mut seen = progress.count();
    std::future::poll_fn(|cx| {
        if let Poll::Ready(out) = fut.as_mut().poll(cx) {
            return Poll::Ready(Ok(out));
        }
        let count = progress.count();
        if count != seen {
            seen = count;
            timer.as_mut().reset(Instant::now() + idle);
        }
        if timer.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Err(format!("no byte either way for {idle:?}")));
        }
        Poll::Pending
    })
    .await
}

/// The [`IDLE`] bound of one streamed body: the timer a body resets each
/// time a frame passes, and the poll that ends the body once none has
/// (daffy-e0659f).
pub struct Silence {
    limit: Duration,
    timer: Option<Pin<Box<Sleep>>>,
}

impl Silence {
    /// A bound of `limit` with no byte either way.
    #[must_use]
    pub const fn new(limit: Duration) -> Self {
        Self { limit, timer: None }
    }

    /// `Some(error)` once `limit` passed with no frame; a frame resets it
    /// ([`Silence::moved`]).
    pub fn expired(&mut self, cx: &mut Context<'_>) -> Option<String> {
        let limit = self.limit;
        let timer = self.timer.get_or_insert_with(|| Box::pin(sleep(limit)));
        if timer.as_mut().poll(cx).is_ready() {
            return Some(format!("no byte either way for {limit:?}"));
        }
        None
    }

    /// A frame passed: the next `limit` starts now.
    pub fn moved(&mut self) {
        if let Some(timer) = self.timer.as_mut() {
            timer.as_mut().reset(Instant::now() + self.limit);
        }
    }
}

/// How long a TCP and TLS connection to the upstream may take.
pub const CONNECT: Duration = Duration::from_secs(10);

/// The most git connections (the relay) or requests (fleetd, per agent)
/// at once. git opens one or two per clone, fetch or push.
pub const CONNECTIONS: usize = 32;

/// The git service a forwarded request belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Service {
    /// `git-upload-pack`: clone and fetch.
    UploadPack,
    /// `git-receive-pack`: push.
    ReceivePack,
}

impl Service {
    /// Every service, in the order of the spec's table.
    pub const ALL: [Self; 2] = [Self::UploadPack, Self::ReceivePack];

    /// The service's name, as git writes it in the path and the query.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::UploadPack => "git-upload-pack",
            Self::ReceivePack => "git-receive-pack",
        }
    }

    fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.name() == name)
    }
}

/// A request the relay forwards: its service and repo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Forward<'a> {
    /// The git service the request belongs to.
    pub service: Service,
    /// `<owner>/<repo>`, without the `.git`: what the journal line and the
    /// hint of an upstream `403` or `404` name.
    pub repo: &'a str,
}

/// The request the relay forwards, or `None` for one it refuses. `path` is
/// the request path as sent, with no decoding; `query` is the text after
/// `?`, if the request had one.
///
/// The four requests are `GET /<owner>/<repo>.git/info/refs?service=<s>`
/// and `POST /<owner>/<repo>.git/<s>`, `<s>` one of the [`Service`]s.
/// `<owner>` and `<repo>` are `[A-Za-z0-9._-]+` and start with no `.`, so
/// no segment is `.` or `..`, and an encoded byte (`%2e`) never matches.
#[must_use]
pub fn allowed<'a>(method: &str, path: &'a str, query: Option<&str>) -> Option<Forward<'a>> {
    let rest = path.strip_prefix('/')?;
    let mut segments = rest.split('/');
    let (owner, repo) = (segments.next()?, segments.next()?.strip_suffix(".git")?);
    if !name(owner) || !name(repo) {
        return None;
    }
    let tail: Vec<&str> = segments.collect();
    let service = match (method, tail.as_slice()) {
        ("GET", ["info", "refs"]) => Service::named(query?.strip_prefix("service=")?),
        ("POST", [service]) if query.is_none() => Service::named(service),
        _ => None,
    }?;
    Some(Forward { service, repo: &rest[..owner.len() + 1 + repo.len()] })
}

/// Whether `repo` is `<owner>/<repo>` with no `.git`: each part
/// `[A-Za-z0-9._-]+`, not starting with `.`. Every repo [`allowed`] gives
/// passes, and so must a `daffy git grant` argument.
#[must_use]
pub fn is_repo(repo: &str) -> bool {
    repo.split_once('/').is_some_and(|(owner, rest)| name(owner) && name(rest))
}

/// An `<owner>` or `<repo>`: `[A-Za-z0-9._-]+`, not starting with `.`.
fn name(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('.')
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

#[cfg(test)]
mod tests {
    use super::*;

    const UP: Option<Service> = Some(Service::UploadPack);
    const RECEIVE: Option<Service> = Some(Service::ReceivePack);

    /// The service only: most tests check what passes, not the repo.
    fn allowed(method: &str, path: &str, query: Option<&str>) -> Option<Service> {
        super::allowed(method, path, query).map(|f| f.service)
    }

    #[test]
    fn each_row_of_the_table_is_forwarded() {
        let refs = "/o/r.git/info/refs";
        assert_eq!(allowed("GET", refs, Some("service=git-upload-pack")), UP);
        assert_eq!(allowed("GET", refs, Some("service=git-receive-pack")), RECEIVE);
        assert_eq!(allowed("POST", "/o/r.git/git-upload-pack", None), UP);
        assert_eq!(allowed("POST", "/o/r.git/git-receive-pack", None), RECEIVE);
    }

    #[test]
    fn the_repo_is_owner_and_repo_without_the_git_suffix() {
        let repo = |method, path, query| super::allowed(method, path, query).map(|f| f.repo);
        let refs = "/My-Org/re.po.git/info/refs";
        assert_eq!(repo("GET", refs, Some("service=git-upload-pack")), Some("My-Org/re.po"));
        assert_eq!(repo("POST", "/o/r.git.git/git-receive-pack", None), Some("o/r.git"));
        assert_eq!(repo("POST", "/o/r/git-receive-pack", None), None);
    }

    #[test]
    fn owner_and_repo_take_the_whole_charset() {
        let path = "/My-Org_1/re.po-2_x.git/git-upload-pack";
        assert_eq!(allowed("POST", path, None), UP);
        assert_eq!(allowed("POST", "/o/r.git.git/git-upload-pack", None), UP);
    }

    #[test]
    fn the_service_name_is_what_git_sends() {
        assert_eq!(Service::UploadPack.name(), "git-upload-pack");
        assert_eq!(Service::ReceivePack.name(), "git-receive-pack");
    }

    #[test]
    fn dot_segments_are_refused() {
        for path in [
            "/o/r.git/git-upload-pack/../x",
            "/../r.git/git-upload-pack",
            "/./r.git/git-upload-pack",
            "/o/..git/git-upload-pack",
            "/o/.r.git/git-upload-pack",
            "/.o/r.git/git-upload-pack",
            "/o/r.git/info/../refs",
            "/o/r.git/./git-upload-pack",
        ] {
            assert_eq!(allowed("POST", path, None), None, "{path}");
            assert_eq!(allowed("GET", path, Some("service=git-upload-pack")), None, "{path}");
        }
    }

    #[test]
    fn encoded_bytes_are_refused() {
        for path in [
            "/o/%2e%2e/r.git/git-upload-pack",
            "/o/r%2egit/git-upload-pack",
            "/o/r.git/git-upload-pack%2f..",
            "/o%2fx/r.git/git-upload-pack",
            "/o/r.git/info%2frefs",
        ] {
            assert_eq!(allowed("POST", path, None), None, "{path}");
            assert_eq!(allowed("GET", path, Some("service=git-upload-pack")), None, "{path}");
        }
    }

    #[test]
    fn a_missing_git_suffix_is_refused() {
        assert_eq!(allowed("GET", "/o/r/info/refs", Some("service=git-upload-pack")), None);
        assert_eq!(allowed("POST", "/o/r/git-upload-pack", None), None);
        assert_eq!(allowed("POST", "/o/r.GIT/git-upload-pack", None), None);
        assert_eq!(allowed("POST", "/o/.git/git-upload-pack", None), None);
    }

    #[test]
    fn the_api_paths_are_refused() {
        for path in ["/api/v3/user", "/repos/o/r/issues", "/user", "/", ""] {
            assert_eq!(allowed("GET", path, None), None, "{path}");
            assert_eq!(allowed("POST", path, None), None, "{path}");
        }
    }

    #[test]
    fn an_extra_or_missing_segment_is_refused() {
        for path in [
            "/x/o/r.git/git-upload-pack",
            "/o/r.git/git-upload-pack/x",
            "/o/r.git/git-upload-pack/",
            "/o/r.git//git-upload-pack",
            "//o/r.git/git-upload-pack",
            "/o/r.git",
            "/o/r.git/",
            "o/r.git/git-upload-pack",
        ] {
            assert_eq!(allowed("POST", path, None), None, "{path}");
        }
        for path in
            ["/o/r.git/info/refs/x", "/o/r.git/info", "/o/r.git/refs", "/o/r.git/info/refs/"]
        {
            assert_eq!(allowed("GET", path, Some("service=git-upload-pack")), None, "{path}");
        }
    }

    #[test]
    fn an_unknown_service_is_refused() {
        let refs = "/o/r.git/info/refs";
        for query in [
            None,
            Some(""),
            Some("service="),
            Some("service=git-upload-archive"),
            Some("service=git-upload-pack&x=1"),
            Some("x=1&service=git-upload-pack"),
            Some("service=GIT-UPLOAD-PACK"),
            Some("service=git-upload-pack%00"),
        ] {
            assert_eq!(allowed("GET", refs, query), None, "{query:?}");
        }
        assert_eq!(allowed("POST", "/o/r.git/git-upload-archive", None), None);
    }

    #[test]
    fn a_wrong_method_or_a_query_on_a_post_is_refused() {
        let refs = "/o/r.git/info/refs";
        let query = Some("service=git-upload-pack");
        for method in ["POST", "PUT", "DELETE", "HEAD", "get"] {
            assert_eq!(allowed(method, refs, query), None, "{method}");
        }
        for method in ["GET", "PUT", "post"] {
            assert_eq!(allowed(method, "/o/r.git/git-upload-pack", None), None, "{method}");
        }
        assert_eq!(allowed("POST", "/o/r.git/git-upload-pack", Some("")), None);
        assert_eq!(allowed("POST", "/o/r.git/git-upload-pack", query), None);
    }
}

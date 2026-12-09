//! The relay in front of a fake upstream that runs `git http-backend` (the
//! CGI program git ships) on a bare repo: a real `git clone`, `git push`
//! and `git fetch` go through it.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{HeaderName, StatusCode};
use axum::response::{IntoResponse, Response};
use tokio::net::TcpListener;

use super::{line, relay};

/// Runs git with no system or user config, so the host's `insteadOf` or
/// credential helper plays no part.
fn git(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
        ]);
    cmd
}

/// Runs `git <args>` in `dir` off the runtime's threads; its stdout.
async fn run(dir: &Path, args: &[&str]) -> String {
    let mut cmd = git(dir);
    cmd.args(args);
    let what = format!("git {args:?}");
    let out = tokio::task::spawn_blocking(move || cmd.output()).await.unwrap().unwrap();
    assert!(out.status.success(), "{what}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// Serves `git http-backend` on the repos under `root`.
async fn backend(root: PathBuf) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new().fallback(cgi).with_state(root);
    tokio::spawn(async move { axum::serve(listener, app).await });
    format!("http://{addr}")
}

/// One request through `git http-backend`. The fake holds the bodies whole:
/// it is the relay that must not.
async fn cgi(State(root): State<PathBuf>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    let header = |name: &str| {
        let value = parts.headers.get(name).and_then(|v| v.to_str().ok());
        value.unwrap_or_default().to_owned()
    };
    let mut cmd = git(&root);
    cmd.arg("http-backend")
        .env("GIT_PROJECT_ROOT", &root)
        .env("GIT_HTTP_EXPORT_ALL", "1")
        .env("REQUEST_METHOD", parts.method.as_str())
        .env("PATH_INFO", parts.uri.path())
        .env("QUERY_STRING", parts.uri.query().unwrap_or_default())
        .env("CONTENT_TYPE", header("content-type"))
        .env("CONTENT_LENGTH", body.len().to_string())
        .env("HTTP_CONTENT_ENCODING", header("content-encoding"))
        .env("GIT_PROTOCOL", header("git-protocol"))
        .env("REMOTE_ADDR", "127.0.0.1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let out = tokio::task::spawn_blocking(move || {
        let mut child = cmd.spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let feed = std::thread::spawn(move || stdin.write_all(&body));
        let out = child.wait_with_output().unwrap();
        feed.join().unwrap().unwrap();
        out.stdout
    });
    let out = out.await.unwrap();
    let end = out.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let mut resp = out[end + 4..].to_vec().into_response();
    for line in String::from_utf8_lossy(&out[..end]).lines() {
        let (name, value) = line.split_once(": ").unwrap();
        if name.eq_ignore_ascii_case("status") {
            *resp.status_mut() = StatusCode::from_u16(value[..3].parse().unwrap()).unwrap();
        } else {
            let name: HeaderName = name.parse().unwrap();
            resp.headers_mut().insert(name, value.parse().unwrap());
        }
    }
    resp
}

#[tokio::test(flavor = "multi_thread")]
async fn git_clones_pushes_and_fetches_through_the_relay() {
    let dir = tempfile::tempdir().unwrap();
    let (root, work) = (dir.path().join("root"), dir.path().join("work"));
    let bare = root.join("o/r.git");
    std::fs::create_dir_all(&bare).unwrap();
    std::fs::create_dir_all(&work).unwrap();
    run(&bare, &["init", "--bare", "-q", "-b", "main"]).await;
    run(&bare, &["config", "http.receivepack", "true"]).await;
    run(&work, &["init", "-q", "-b", "main"]).await;
    std::fs::write(work.join("README"), "hello\n").unwrap();
    run(&work, &["add", "README"]).await;
    run(&work, &["commit", "-q", "-m", "first"]).await;
    run(&work, &["push", "-q", bare.to_str().unwrap(), "main"]).await;

    let (relay, lines) = relay(&backend(root).await).await;
    let url = format!("{relay}/o/r.git");
    run(dir.path(), &["clone", "-q", &url, "clone"]).await;
    let clone = dir.path().join("clone");
    assert_eq!(std::fs::read_to_string(clone.join("README")).unwrap(), "hello\n");

    std::fs::write(clone.join("NOTES"), "from the agent\n").unwrap();
    run(&clone, &["add", "NOTES"]).await;
    run(&clone, &["commit", "-q", "-m", "second"]).await;
    run(&clone, &["push", "-q", "origin", "HEAD:refs/heads/agent/test"]).await;
    let head = run(&clone, &["rev-parse", "HEAD"]).await;
    assert_eq!(run(&bare, &["rev-parse", "refs/heads/agent/test"]).await, head);

    run(&work, &["commit", "-q", "--allow-empty", "-m", "third"]).await;
    run(&work, &["push", "-q", bare.to_str().unwrap(), "main"]).await;
    run(&clone, &["fetch", "-q", "origin"]).await;
    let main = run(&work, &["rev-parse", "HEAD"]).await;
    assert_eq!(run(&clone, &["rev-parse", "origin/main"]).await, main);

    for head in ["GET o/r git-upload-pack 200", "POST o/r git-upload-pack 200"] {
        line(&lines, head).await;
    }
    let push = line(&lines, "POST o/r git-receive-pack").await;
    assert!(push.starts_with("git-relay POST o/r git-receive-pack 200 "), "{push}");
    let up: u64 = push.split(' ').nth(5).unwrap().parse().unwrap();
    assert!(up > 0, "{push}");
}

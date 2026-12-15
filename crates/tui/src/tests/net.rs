//! The command and the HTTP client against the stand-in dashboard.

use std::ffi::OsString;

use super::Server;
use crate::net::{Client, Config, Error, Sse, Stream};
use crate::page::Request;
use crate::{Io, run};

/// Runs `daffy-tui` with `args`: the exit code, stdout, stderr.
fn tui(args: &[&str]) -> (u8, String, String) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let io = Io { out: &mut out, err: &mut err, color: false, terminal: false };
    let args = std::iter::once("daffy-tui").chain(args.iter().copied()).map(OsString::from);
    let code = run(args.collect::<Vec<_>>(), io);
    (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

fn client(base: &str) -> Client {
    Client::new(&Config { url: base.to_owned(), ..Config::default() }).unwrap()
}

#[test]
fn print_writes_the_page_as_text() {
    let server = Server::start();
    let (code, out, err) = tui(&["--url", &server.base, "--print", "--width", "60"]);
    assert_eq!((code, err.as_str()), (0, ""));
    assert!(
        out.starts_with("Fleet  Alerts (2)\nlive: off\n\nFleet\n\nTwo agents.\n▸ show more\n"),
        "{out}"
    );
    assert!(!out.contains('\x1b') && !out.contains("Hidden text."), "{out}");
    assert!(out.lines().all(|l| l.chars().count() <= 60), "{out}");
    let (code, out, _) = tui(&["--url", &server.base, "--print", "--open", "alerts"]);
    assert_eq!((code, out.as_str()), (0, "Alerts page\n"));
    let (_, out, _) = tui(&["--url", &server.base, "--print", "--open", "/"]);
    assert!(out.contains("▾ show more\n  Hidden text."), "{out}");
}

#[test]
fn print_in_color_keeps_the_styles() {
    let server = Server::start();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let io = Io { out: &mut out, err: &mut err, color: true, terminal: false };
    let args = ["daffy-tui", "--url", &server.base, "--print", "--width", "60"].map(OsString::from);
    assert_eq!(run(args, io), 0);
    assert!(String::from_utf8(out).unwrap().contains("\x1b[0;1mFleet\x1b[0m"));
}

#[test]
fn a_page_with_an_error_status_is_printed_and_the_exit_code_says_so() {
    let server = Server::start();
    let (code, out, err) = tui(&["--url", &server.base, "--print", "/nope"]);
    assert_eq!((code, out.as_str()), (3, "No such page\n"));
    assert!(err.starts_with("✗ not_found: /nope answered HTTP 404\n  "), "{err}");
    let (code, out, err) = tui(&["--url", &server.base, "--print", "/boom"]);
    assert_eq!((code, out.as_str()), (1, "Broken\n"));
    assert!(err.starts_with("✗ dashboard_status: /boom answered HTTP 500\n"), "{err}");
}

#[test]
fn the_headers_and_a_token_go_with_every_request() {
    let server = Server::start();
    let dir = tempfile::tempdir().unwrap();
    let ran = dir.path().join("ran");
    let cmd = format!("echo x >> {}; echo tok-1", ran.display());
    let args =
        ["--url", &server.base, "--header", "X-Test: one two", "--token-cmd", &cmd, "--print"];
    assert_eq!(tui(&args).0, 0);
    let seen = server.request("GET", "/").unwrap();
    assert_eq!(seen.header("x-test"), Some("one two"));
    assert_eq!(seen.header("x-exedev-authorization"), Some("Bearer tok-1"));
    assert_eq!(seen.header("origin"), None);
    // One client asks the command once for many requests.
    let config = Config { url: server.base.clone(), headers: Vec::new(), token_cmd: Some(cmd) };
    let client = Client::new(&config).unwrap();
    for path in ["/", "/alerts"] {
        assert_eq!(client.request(&Request::Get(path.into())).unwrap().status, 200);
    }
    assert_eq!(std::fs::read_to_string(&ran).unwrap(), "x\nx\n");
}

#[test]
fn a_post_is_a_form_from_the_dashboards_own_origin_and_its_redirect_is_followed() {
    let server = Server::start();
    let form = vec![("toml".to_owned(), "name = \"pm\"\n".to_owned())];
    let got = client(&server.base)
        .request(&Request::Post { url: "/definitions/pm".into(), form })
        .unwrap();
    assert_eq!(
        (got.url.as_str(), got.status, got.body.as_str()),
        ("/saved", 200, "<h1>Saved page</h1>")
    );
    let seen = server.request("POST", "/definitions/pm").unwrap();
    assert_eq!(seen.header("origin"), Some(server.base.as_str()));
    assert_eq!(seen.header("content-type"), Some("application/x-www-form-urlencoded"));
    assert_eq!(seen.body, "toml=name+%3D+%22pm%22%0A");
    // The address after a redirect is the page's, query and all.
    let got = client(&server.base).request(&Request::Get("/old".into())).unwrap();
    assert_eq!(got.url, "/alerts?from=old");
}

#[test]
fn a_redirect_to_another_site_is_a_login_and_no_header_follows_it() {
    let server = Server::start();
    let (code, out, err) =
        tui(&["--url", &server.base, "--header", "X-Secret: s", "--print", "/wall"]);
    assert_eq!((code, out.as_str()), (1, ""));
    assert!(err.starts_with("✗ dashboard_login: "), "{err}");
    assert!(err.contains("sends the request on to https://login.example/auth\n"), "{err}");
    assert!(err.contains("--token-cmd"), "{err}");
    assert_eq!(server.seen().len(), 1);
}

#[test]
fn what_cannot_run_says_why_with_its_code() {
    let (code, out, _) = tui(&["--help"]);
    assert!(
        code == 0 && out.contains("Usage: daffy-tui") && out.contains("DAFFY_DASHBOARD_URL"),
        "{out}"
    );
    let (code, _, err) = tui(&["--url", "http://127.0.0.1:1", "--width", "80"]);
    assert!(code == 2 && err.contains("--print"), "{err}");
    let (code, _, err) = tui(&["--url", "ftp://fleet.example", "--print"]);
    assert!(
        code == 2 && err.starts_with("✗ usage: \"ftp://fleet.example\" is not the address"),
        "{err}"
    );
    let (code, _, err) = tui(&["--url", "fleet", "--print"]);
    assert!(code == 2 && err.starts_with("✗ usage: "), "{err}");
    let (code, _, err) = tui(&["--url", "http://127.0.0.1:1", "--header", "no colon", "--print"]);
    assert!(code == 2 && err.contains("\"no colon\" is not a header (Name: value)"), "{err}");
    let (code, _, err) =
        tui(&["--url", "http://127.0.0.1:1", "--header", "bad name: x", "--print"]);
    assert!(code == 2 && err.contains("is not a header"), "{err}");
    // No terminal: the browser does not start.
    let (code, _, err) = tui(&["--url", "http://127.0.0.1:1"]);
    assert!(code == 2 && err.starts_with("✗ not_a_terminal: ") && err.contains("--print"), "{err}");
}

#[test]
fn no_dashboard_and_a_failed_token_command() {
    // A port nothing listens on: one that was bound a moment ago.
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let base = format!("http://127.0.0.1:{port}");
    let (code, _, err) = tui(&["--url", &base, "--print"]);
    assert!(code == 9 && err.starts_with("✗ fleetd_down: no answer from "), "{err}");
    let server = Server::start();
    for (cmd, said) in [
        ("echo no >&2; exit 3", "no"),
        ("true", "no token on stdout"),
        ("echo a b", "no token on stdout"),
    ] {
        let (code, _, err) = tui(&["--url", &server.base, "--token-cmd", cmd, "--print"]);
        assert!(
            code == 1 && err.starts_with("✗ token_command_failed: ") && err.contains(said),
            "{cmd}: {err}"
        );
    }
    assert!(server.seen().is_empty());
}

#[test]
fn the_stream_gives_its_patches_until_told_to_stop() {
    let server = Server::start();
    let client = client(&server.base);
    let mut got = Vec::new();
    let done = client.follow("/stream?after=7", &mut |event| {
        got.push(event);
        got.len() < 4
    });
    assert!(done.is_ok());
    let patch = r#"{"id":"events","op":"prepend","html":"<li id=\"ev-8\">eight</li>"}"#;
    assert_eq!(got, [Stream::Open, Stream::Patch(patch.into()), Stream::Ping, Stream::Ping]);
    assert_eq!(
        server.request("GET", "/stream?after=7").unwrap().header("accept"),
        Some("text/event-stream")
    );
    // Told to stop at once, it reads nothing.
    assert!(client.follow("/stream?after=7", &mut |_| false).is_ok());
    // A page with no stream.
    let none = client.follow("/alerts/stream", &mut |_| true);
    assert!(matches!(none, Err(Error::Status { status: 404, .. })), "{none:?}");
    let wall = client.follow("/wall", &mut |_| true);
    assert!(matches!(wall, Err(Error::Login { .. })), "{wall:?}");
}

#[test]
fn an_event_stream_is_read_a_line_at_a_time() {
    let mut sse = Sse::default();
    let mut events = Vec::new();
    let text = ": comment\r\nevent: patch\r\ndata: {\"a\":\ndata:1}\r\n\r\n\r\ndata: bare\n\nevent: ping\n\nretry: 5\n";
    for line in text.split_inclusive('\n') {
        events.extend(sse.line(line));
    }
    let pair = |e: &str, d: &str| (e.to_owned(), d.to_owned());
    assert_eq!(events, [pair("patch", "{\"a\":\n1}"), pair("", "bare"), pair("ping", "")]);
}

#[test]
fn each_error_has_a_code_a_hint_and_an_exit_code() {
    let at = || "http://fleet.example:8000/".to_owned();
    let all = [
        (Error::Usage("x".into()), "usage", 2),
        (Error::Unreachable { url: at(), why: "refused".into() }, "fleetd_down", 9),
        (Error::Login { url: at(), to: "https://login.example".into() }, "dashboard_login", 1),
        (Error::Token("x".into()), "token_command_failed", 1),
        (Error::Status { url: at(), status: 404 }, "not_found", 3),
        (Error::Status { url: at(), status: 500 }, "dashboard_status", 1),
        (Error::Terminal("x".into()), "not_a_terminal", 2),
    ];
    for (error, code, exit) in all {
        assert_eq!((error.code(), error.exit()), (code, exit));
        assert!(!error.hint().is_empty() && !error.to_string().is_empty());
    }
}

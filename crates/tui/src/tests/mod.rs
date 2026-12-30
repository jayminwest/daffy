//! Tests of the browser over a dashboard that stands in for fleetd: a
//! small HTTP server with pages in the `ui` module's markup.

mod app;
mod chat;
mod net;
mod term;
mod workspace;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

pub const HOME: &str = r#"<!doctype html><html><head><title>Fleet - daffy</title></head><body>
<header class="hd"><nav class="menu"><span><b>Fleet</b></span><span><a href="/alerts">Alerts</a><span class="count">2</span></span></nav>
<span class="meta"><span id="live" class="gray">live: off</span></span></header>
<main><h1>Fleet</h1><p class="note">Two agents.</p>
<details id="more"><summary>show more</summary><p>Hidden text.</p></details>
<form method="get" action="/search" class="filters"><label>Kind <input name="kind" size="10"></label> <label><input type="checkbox" name="open" value="1"> open</label> <button>Filter</button></form>
<form method="post" action="/agents/pm/pause"><input type="hidden" name="back" value="/"><label>Reason <input name="reason" required></label> <button name="op" value="pause">Pause</button> <button formaction="/agents/pm/kill" class="danger">Kill</button></form>
<ul id="events" data-follow><li id="ev-7">seven</li><li id="ev-6">six</li></ul>
<p><a href="https://example.com/x">elsewhere</a></p>
</main></body></html>"#;

pub const ALERTS: &str =
    "<html><head><title>Alerts - daffy</title></head><body><h1>Alerts page</h1></body></html>";

pub const EDITOR: &str = r#"<html><head><title>pm - daffy</title></head><body><h1>Definition</h1>
<form method="post" action="/definitions/pm"><textarea name="toml">name = "pm"
</textarea><div class="bar"><button>Save</button></div></form></body></html>"#;

/// A request the server got.
#[derive(Debug, Clone, Default)]
pub struct Seen {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl Seen {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

pub enum Answer {
    Page(u16, &'static str),
    Redirect(&'static str),
    /// An event stream: these events, then pings until the server stops.
    Stream(Vec<&'static str>),
}

/// The pages of the stand-in dashboard.
pub fn route(seen: &Seen) -> Answer {
    match (seen.method.as_str(), seen.path.as_str()) {
        ("GET", "/") => Answer::Page(200, HOME),
        ("GET", "/stream?after=7") => Answer::Stream(vec![
            "event: patch\ndata: {\"id\":\"events\",\"op\":\"prepend\",\"html\":\"<li id=\\\"ev-8\\\">eight</li>\"}\n\n",
        ]),
        ("GET", "/alerts" | "/alerts?from=old") => Answer::Page(200, ALERTS),
        ("GET", "/definitions/pm") => Answer::Page(200, EDITOR),
        ("POST", "/definitions/pm") => Answer::Redirect("/saved"),
        ("GET", "/saved") => Answer::Page(200, "<h1>Saved page</h1>"),
        ("GET", "/old") => Answer::Redirect("/alerts?from=old"),
        ("GET", "/wall") => Answer::Redirect("https://login.example/auth?next=x"),
        ("GET", "/boom") => Answer::Page(500, "<h1>Broken</h1>"),
        _ => Answer::Page(404, "<h1>No such page</h1>"),
    }
}

pub struct Server {
    /// `http://127.0.0.1:<port>`
    pub base: String,
    seen: Arc<Mutex<Vec<Seen>>>,
    stop: Arc<AtomicBool>,
}

impl Server {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (log, halt) = (Arc::clone(&seen), Arc::clone(&stop));
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (log, halt) = (Arc::clone(&log), Arc::clone(&halt));
                thread::spawn(move || serve(stream, &log, &halt));
            }
        });
        Self { base, seen, stop }
    }

    /// The requests so far, oldest first.
    pub fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    /// The first request for `path` with `method`.
    pub fn request(&self, method: &str, path: &str) -> Option<Seen> {
        self.seen().into_iter().find(|s| s.method == method && s.path == path)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn read(stream: &TcpStream) -> Option<Seen> {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let mut words = line.split_whitespace();
    let mut seen = Seen {
        method: words.next()?.to_owned(),
        path: words.next()?.to_owned(),
        ..Seen::default()
    };
    loop {
        line.clear();
        reader.read_line(&mut line).ok()?;
        let Some((name, value)) = line.trim_end().split_once(':') else { break };
        seen.headers.push((name.to_owned(), value.trim().to_owned()));
    }
    let len = seen.header("content-length").and_then(|n| n.parse().ok()).unwrap_or(0);
    let mut body = vec![0; len];
    reader.read_exact(&mut body).ok()?;
    seen.body = String::from_utf8(body).ok()?;
    Some(seen)
}

fn serve(mut stream: TcpStream, log: &Mutex<Vec<Seen>>, stop: &AtomicBool) {
    let Some(seen) = read(&stream) else { return };
    log.lock().unwrap().push(seen.clone());
    let head = "Connection: close\r\n";
    let _ = match route(&seen) {
        Answer::Page(status, body) => write!(
            stream,
            "HTTP/1.1 {status} X\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n{head}\r\n{body}",
            body.len()
        ),
        Answer::Redirect(to) => {
            write!(
                stream,
                "HTTP/1.1 303 See Other\r\nLocation: {to}\r\nContent-Length: 0\r\n{head}\r\n"
            )
        }
        Answer::Stream(events) => {
            let _ =
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n{head}\r\n");
            for event in events {
                let _ = stream.write_all(event.as_bytes());
            }
            while !stop.load(Ordering::Relaxed)
                && stream.write_all(b"event: ping\ndata: \n\n").is_ok()
            {
                let _ = stream.flush();
                thread::sleep(Duration::from_millis(20));
            }
            Ok(())
        }
    };
}

//! One headless Chrome driven over its remote debugging protocol: a page at a
//! viewport width, measured by a script. Not `--dump-dom` / `--screenshot`:
//! that one-shot mode hung on the live pages, whose `EventSource` keeps the
//! page busy; here scripts are off and the load event is the signal.
//!
//! The protocol runs over a WebSocket; the minimal client of RFC 6455 below
//! (text frames, masked, fragments, ping) is all it needs, and keeps xtask
//! free of a WebSocket dependency. `CHROME` may be a wrapper (Docker): it gets
//! `--remote-debugging-port=<n>` and must serve that port on 127.0.0.1. Its
//! screenshots come back over the protocol too (`dash-shots`), so a wrapper
//! need map no output path: only the pages it loads, at their own paths.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde_json::{Value, json};

/// How long Chrome (or its wrapper) may take to listen.
const START: Duration = Duration::from_secs(60);
/// How long one page may take to load, and one call to answer.
const LOAD: Duration = Duration::from_secs(60);
/// The viewport height; the width is the audit's.
const HEIGHT: u32 = 900;

pub struct Browser {
    ws: Ws,
    _chrome: Proc,
    next: u64,
    events: VecDeque<Value>,
}

impl Browser {
    /// Chrome at `chrome` with its profile in `profile`, on its blank page,
    /// scripts off.
    pub fn launch(chrome: &Path, profile: &Path) -> Result<Self, String> {
        let mut b = Self::start(chrome, profile)?;
        b.call("Emulation.setScriptExecutionDisabled", &json!({"value": true}))?;
        Ok(b)
    }

    /// As [`Browser::launch`], scripts on: the artboards render with
    /// `support.js`.
    pub fn launch_scripted(chrome: &Path, profile: &Path) -> Result<Self, String> {
        Self::start(chrome, profile)
    }

    fn start(chrome: &Path, profile: &Path) -> Result<Self, String> {
        let port = free_port()?;
        let chrome = Command::new(chrome)
            .args(args(port, profile))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(Proc)
            .map_err(|e| format!("cannot run {}: {e}", chrome.display()))?;
        let mut b = Self {
            ws: Ws::connect(port, &page_path(port)?)?,
            _chrome: chrome,
            next: 0,
            events: VecDeque::new(),
        };
        b.call("Page.enable", &json!({}))?;
        Ok(b)
    }

    /// Sends `method` and waits for its answer; events on the way are kept.
    pub fn call(&mut self, method: &str, params: &Value) -> Result<Value, String> {
        self.next += 1;
        let id = self.next;
        self.ws.send(&json!({"id": id, "method": method, "params": params}).to_string())?;
        let deadline = Instant::now() + LOAD;
        loop {
            let msg = self.recv(deadline)?;
            if msg["id"].as_u64() == Some(id) {
                if let Some(e) = msg.get("error") {
                    return Err(format!("{method}: {e}"));
                }
                return Ok(msg["result"].clone());
            }
            if msg.get("method").is_some() {
                self.events.push_back(msg);
            }
        }
    }

    fn recv(&mut self, deadline: Instant) -> Result<Value, String> {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(format!("Chrome did not answer in {}s", LOAD.as_secs()));
        }
        let text = self.ws.recv(left)?;
        serde_json::from_str(&text).map_err(|e| format!("Chrome sent no JSON: {e}"))
    }

    /// Opens `url` and waits for its load event.
    pub fn navigate(&mut self, url: &str) -> Result<(), String> {
        self.events.clear();
        let r = self.call("Page.navigate", &json!({"url": url}))?;
        if let Some(e) = r["errorText"].as_str() {
            return Err(format!("{url}: {e}"));
        }
        let deadline = Instant::now() + LOAD;
        while !self.events.iter().any(|e| e["method"] == "Page.loadEventFired") {
            let msg = self.recv(deadline).map_err(|e| format!("{url}: {e}"))?;
            if msg.get("method").is_some() {
                self.events.push_back(msg);
            }
        }
        Ok(())
    }

    /// A viewport `width` wide; below 700 px a phone's (its `<meta viewport>`).
    pub fn viewport(&mut self, width: u32) -> Result<(), String> {
        self.metrics(width, HEIGHT, width < 700)
    }

    /// A desktop window `width` x `height`, as `--window-size` makes one.
    pub fn window(&mut self, width: u32, height: u32) -> Result<(), String> {
        self.metrics(width, height, false)
    }

    fn metrics(&mut self, width: u32, height: u32, mobile: bool) -> Result<(), String> {
        let params =
            json!({"width": width, "height": height, "deviceScaleFactor": 1, "mobile": mobile});
        self.call("Emulation.setDeviceMetricsOverride", &params).map(|_| ())
    }

    /// The viewport as a PNG, once its fonts are in and two frames are drawn.
    pub fn screenshot(&mut self) -> Result<Vec<u8>, String> {
        let settled = "document.fonts.ready.then(() => new Promise(r => \
                       requestAnimationFrame(() => requestAnimationFrame(r))))";
        let r = self.call(
            "Runtime.evaluate",
            &json!({"expression": settled, "awaitPromise": true, "returnByValue": true}),
        )?;
        if let Some(e) = r.get("exceptionDetails") {
            return Err(format!("the page did not settle: {e}"));
        }
        png(&self.call("Page.captureScreenshot", &json!({"format": "png"}))?)
    }

    /// The value of the expression `js` on the page.
    pub fn eval(&mut self, js: &str) -> Result<Value, String> {
        let r = self.call("Runtime.evaluate", &json!({"expression": js, "returnByValue": true}))?;
        if let Some(e) = r.get("exceptionDetails") {
            return Err(format!("the measurement failed: {e}"));
        }
        Ok(r["result"]["value"].clone())
    }
}

impl Drop for Browser {
    /// Closes Chrome through the protocol; [`Proc`] then waits for it.
    fn drop(&mut self) {
        let _ = self.ws.send(&json!({"id": 0, "method": "Browser.close"}).to_string());
    }
}

/// Chrome's process: on drop it gets 10 s to end, then SIGTERM (a Docker
/// wrapper's `docker run` passes it to the container), then SIGKILL.
struct Proc(Child);

impl Drop for Proc {
    fn drop(&mut self) {
        let ended = |c: &mut Child, secs| {
            let end = Instant::now() + Duration::from_secs(secs);
            while Instant::now() < end {
                if !matches!(c.try_wait(), Ok(None)) {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            false
        };
        if ended(&mut self.0, 10) {
            return;
        }
        let pid = self.0.id().to_string();
        let _ = Command::new("kill").args(["-TERM", &pid]).status();
        if !ended(&mut self.0, 10) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn args(port: u16, profile: &Path) -> Vec<String> {
    vec![
        "--headless".into(),
        "--disable-gpu".into(),
        "--hide-scrollbars".into(),
        "--no-first-run".into(),
        "--no-default-browser-check".into(),
        "--allow-file-access-from-files".into(),
        // A container's /dev/shm (64 MB in Docker) is too small for a
        // screenshot thousands of pixels wide: Chrome's renderer dies.
        "--disable-dev-shm-usage".into(),
        format!("--remote-debugging-port={port}"),
        format!("--user-data-dir={}", profile.display()),
        "about:blank".into(),
    ]
}

/// The PNG of a `Page.captureScreenshot` answer.
fn png(answer: &Value) -> Result<Vec<u8>, String> {
    let data = answer["data"].as_str().ok_or("Chrome sent no screenshot")?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_err(|e| format!("Chrome sent a screenshot that is not base64: {e}"))?;
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Ok(bytes)
    } else {
        Err("Chrome sent a screenshot that is not a PNG".into())
    }
}

fn free_port() -> Result<u16, String> {
    let l = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("no free port: {e}"))?;
    l.local_addr().map(|a| a.port()).map_err(|e| format!("no free port: {e}"))
}

/// The WebSocket path of Chrome's first page, once it listens.
fn page_path(port: u16) -> Result<String, String> {
    let start = Instant::now();
    loop {
        if let Some(path) = http_get(port, "/json/list").ok().and_then(|b| first_page(&b)) {
            return Ok(path);
        }
        if start.elapsed() > START {
            return Err(format!("Chrome did not listen on port {port} in {}s", START.as_secs()));
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// The path of the `webSocketDebuggerUrl` of the first page in `/json/list`.
fn first_page(body: &str) -> Option<String> {
    let list: Value = serde_json::from_str(body).ok()?;
    let page = list.as_array()?.iter().find(|t| t["type"] == "page")?;
    let url = page["webSocketDebuggerUrl"].as_str()?;
    let rest = url.strip_prefix("ws://")?;
    Some(rest[rest.find('/')?..].to_owned())
}

fn http_get(port: u16, path: &str) -> std::io::Result<String> {
    let mut s = TcpStream::connect(("127.0.0.1", port))?;
    s.set_read_timeout(Some(Duration::from_secs(5)))?;
    write!(s, "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n")?;
    let head = String::from_utf8_lossy(&read_head(&mut s)?).to_ascii_lowercase();
    let len = head
        .lines()
        .find_map(|l| l.strip_prefix("content-length:"))
        .and_then(|n| n.trim().parse::<usize>().ok())
        .ok_or_else(|| std::io::Error::other("no content-length"))?;
    let mut body = vec![0u8; len];
    s.read_exact(&mut body)?;
    Ok(String::from_utf8_lossy(&body).into_owned())
}

/// An HTTP answer's head, through the blank line.
fn read_head(r: &mut impl Read) -> std::io::Result<Vec<u8>> {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        r.read_exact(&mut byte)?;
        head.push(byte[0]);
    }
    Ok(head)
}

/// A WebSocket client: text messages out (masked, as a client must), whole
/// messages in.
struct Ws {
    s: TcpStream,
    mask: u32,
}

impl Ws {
    fn connect(port: u16, path: &str) -> Result<Self, String> {
        let fail = |e: std::io::Error| format!("cannot open the DevTools socket: {e}");
        let mut s = TcpStream::connect(("127.0.0.1", port)).map_err(fail)?;
        s.set_read_timeout(Some(START)).map_err(fail)?;
        write!(
            s,
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\n\
             Connection: Upgrade\r\nSec-WebSocket-Key: ZGFmZnktZGFzaC1hdWRpdA==\r\n\
             Sec-WebSocket-Version: 13\r\n\r\n"
        )
        .map_err(fail)?;
        let head = read_head(&mut s).map_err(fail)?;
        let head = String::from_utf8_lossy(&head);
        if !head.starts_with("HTTP/1.1 101") {
            return Err(format!(
                "Chrome refused the DevTools socket: {}",
                head.lines().next().unwrap_or("")
            ));
        }
        Ok(Self { s, mask: 0x5eed_1234 })
    }

    fn send(&mut self, text: &str) -> Result<(), String> {
        self.mask = self.mask.rotate_left(7) ^ 0x9e37_79b9;
        let frame = frame(0x1, text.as_bytes(), self.mask.to_be_bytes());
        self.s.write_all(&frame).map_err(|e| format!("cannot write to Chrome: {e}"))
    }

    /// The next whole text message, within `wait`.
    fn recv(&mut self, wait: Duration) -> Result<String, String> {
        let fail = |e: std::io::Error| format!("cannot read from Chrome: {e}");
        self.s.set_read_timeout(Some(wait)).map_err(fail)?;
        let mut msg = Vec::new();
        loop {
            let (fin, op, payload) = read_frame(&mut self.s).map_err(fail)?;
            match op {
                0x8 => return Err("Chrome closed the DevTools socket".into()),
                0x9 => {
                    let pong = frame(0xA, &payload, self.mask.to_be_bytes());
                    self.s.write_all(&pong).map_err(fail)?;
                }
                0x0..=0x2 => {
                    msg.extend(payload);
                    if fin {
                        return String::from_utf8(msg)
                            .map_err(|e| format!("Chrome sent no text: {e}"));
                    }
                }
                _ => {}
            }
        }
    }
}

/// One final frame of opcode `op` carrying `payload`, masked with `mask`.
fn frame(op: u8, payload: &[u8], mask: [u8; 4]) -> Vec<u8> {
    let mut out = vec![0x80 | op];
    let n = payload.len();
    match u16::try_from(n) {
        Ok(short) if short < 126 => out.push(0x80 | u8::try_from(short).unwrap_or(0)),
        Ok(mid) => {
            out.push(0x80 | 0x7e);
            out.extend(mid.to_be_bytes());
        }
        Err(_) => {
            out.push(0x80 | 0x7f);
            out.extend((n as u64).to_be_bytes());
        }
    }
    out.extend(mask);
    out.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    out
}

/// One frame: whether it is the last of its message, its opcode, its
/// payload unmasked.
fn read_frame(r: &mut impl Read) -> std::io::Result<(bool, u8, Vec<u8>)> {
    let mut head = [0u8; 2];
    r.read_exact(&mut head)?;
    let (fin, op, masked) = (head[0] & 0x80 != 0, head[0] & 0x0f, head[1] & 0x80 != 0);
    let len = match head[1] & 0x7f {
        126 => {
            let mut b = [0u8; 2];
            r.read_exact(&mut b)?;
            u64::from(u16::from_be_bytes(b))
        }
        127 => {
            let mut b = [0u8; 8];
            r.read_exact(&mut b)?;
            u64::from_be_bytes(b)
        }
        n => u64::from(n),
    };
    let mut mask = [0u8; 4];
    if masked {
        r.read_exact(&mut mask)?;
    }
    let len = usize::try_from(len).map_err(|_| std::io::Error::other("frame too large"))?;
    let mut payload = vec![0u8; len];
    r.read_exact(&mut payload)?;
    if masked {
        payload.iter_mut().enumerate().for_each(|(i, b)| *b ^= mask[i % 4]);
    }
    Ok((fin, op, payload))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A frame as a server sends it: unmasked.
    fn server(fin: bool, op: u8, payload: &[u8]) -> Vec<u8> {
        let mut f = frame(op, payload, [0; 4]);
        f[1] &= 0x7f;
        f.drain(f.len() - payload.len() - 4..f.len() - payload.len());
        if !fin {
            f[0] &= 0x7f;
        }
        f
    }

    #[test]
    fn a_frame_round_trips_at_each_length_encoding() {
        for n in [0, 125, 126, 65_535, 65_536, 300_000] {
            let payload: Vec<u8> = (0..n).map(|i| u8::try_from(i % 251).unwrap()).collect();
            let f = frame(0x1, &payload, [1, 2, 3, 4]);
            assert_eq!(f[1] & 0x80, 0x80, "a client masks");
            let (fin, op, got) = read_frame(&mut f.as_slice()).unwrap();
            assert!(fin);
            assert_eq!((op, got.len()), (0x1, n));
            assert_eq!(got, payload);
        }
    }

    #[test]
    fn a_server_frame_is_read_unmasked_and_fragments_say_so() {
        let mut bytes = server(false, 0x1, b"{\"id\":");
        bytes.extend(server(true, 0x0, b"1}"));
        let mut r = bytes.as_slice();
        assert_eq!(read_frame(&mut r).unwrap(), (false, 0x1, b"{\"id\":".to_vec()));
        assert_eq!(read_frame(&mut r).unwrap(), (true, 0x0, b"1}".to_vec()));
    }

    #[test]
    fn the_first_page_target_gives_the_socket_path() {
        let body = r#"[{"type":"service_worker","webSocketDebuggerUrl":"ws://127.0.0.1:9/x"},
            {"type":"page","webSocketDebuggerUrl":"ws://0.0.0.0:9333/devtools/page/AB12"}]"#;
        assert_eq!(first_page(body).as_deref(), Some("/devtools/page/AB12"));
        assert_eq!(first_page("[]"), None);
        assert_eq!(first_page("not json"), None);
    }

    #[test]
    fn a_screenshot_is_the_png_in_the_answer() {
        let b64 = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
        let image = b"\x89PNG\r\n\x1a\nrest".to_vec();
        assert_eq!(png(&json!({"data": b64(&image)})).unwrap(), image);
        assert!(png(&json!({})).unwrap_err().contains("no screenshot"));
        assert!(png(&json!({"data": "not base64!"})).unwrap_err().contains("not base64"));
        assert!(png(&json!({"data": b64(b"GIF89a")})).unwrap_err().contains("not a PNG"));
    }

    #[test]
    fn chrome_gets_the_port_and_its_profile_headless() {
        let a = args(9333, Path::new("/t/profile"));
        for want in [
            "--headless",
            "--disable-dev-shm-usage",
            "--remote-debugging-port=9333",
            "--user-data-dir=/t/profile",
        ] {
            assert!(a.iter().any(|x| x == want), "{want}: {a:?}");
        }
    }
}

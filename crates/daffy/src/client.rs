//! The control socket client (`agentd/channels/cli.md`): one request line,
//! one answer line; `follow` streams. A `send` that gets no answer in 5 s,
//! or loses its connection, goes again with the same `id`, up to 3 times.
//! A peer that is not the operator gets one `not_operator` line (exit 1)
//! and a close, maybe before its request: the client reads that line
//! either way. Any other failure to reach agentd is `agentd_down` (exit 8).

use std::fmt;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use daffy_core::Seq;
use daffy_core::control::{ANSWER_TIMEOUT_MS, ErrorBody, RETRIES, Request, Status, WireEvent};
use serde_json::Value;

/// An error answer from agentd, or `agentd_down`. Carries a stable code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remote(pub ErrorBody);

impl fmt::Display for Remote {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0.error)
    }
}

impl std::error::Error for Remote {}

/// How the client waits.
#[derive(Debug, Clone, Copy)]
pub struct Options {
    /// How long to wait for an answer.
    pub timeout: Duration,
}

impl Default for Options {
    fn default() -> Self {
        Self { timeout: Duration::from_millis(ANSWER_TIMEOUT_MS) }
    }
}

/// The client of one data directory.
#[derive(Debug, Clone)]
pub struct Client {
    data: PathBuf,
    socket: PathBuf,
    opts: Options,
}

impl Client {
    pub fn new(data: &Path, opts: Options) -> Self {
        let socket = data.join(daffy_core::control::SOCKET);
        Self { data: data.to_owned(), socket, opts }
    }

    /// `agentd_down`: the hint names the socket and the start command.
    fn down(&self, why: &str) -> Remote {
        Remote(ErrorBody::new(
            "agentd_down",
            format!("agentd is not running: {why}"),
            Some(format!(
                "no answer on {}. Start it with 'agentd --data {}'",
                self.socket.display(),
                self.data.display()
            )),
        ))
    }

    fn connect(&self, timeout: Option<Duration>) -> Result<UnixStream, Remote> {
        let s = UnixStream::connect(&self.socket).map_err(|e| self.down(&reason(&e)))?;
        s.set_read_timeout(timeout).map_err(|e| self.down(&reason(&e)))?;
        Ok(s)
    }

    /// One answer line from `s`. An error answer is `Ok` here: `call` maps
    /// its code, so a `not_operator` is not sent again.
    fn answer(&self, s: UnixStream) -> Result<Value, Remote> {
        let mut answer = String::new();
        match BufReader::new(s).read_line(&mut answer) {
            Ok(0) => Err(self.down("it closed the connection")),
            Ok(_) => serde_json::from_str(&answer)
                .map_err(|e| self.down(&format!("it gave a line that is not JSON: {e}"))),
            Err(e) => Err(self.down(&reason(&e))),
        }
    }

    /// One try: connect, write `req`, read one line. A peer that is not the
    /// operator gets agentd's `not_operator` line and a close, maybe before
    /// this write: the line counts either way.
    fn once(&self, req: &Request) -> Result<Value, Remote> {
        let mut s = self.connect(Some(self.opts.timeout))?;
        let line = serde_json::to_string(req).map_err(|e| self.down(&e.to_string()))?;
        let sent = writeln!(s, "{line}");
        match (self.answer(s), sent) {
            (Ok(v), _) => Ok(v),
            (Err(_), Err(e)) => Err(self.down(&reason(&e))),
            (Err(e), Ok(())) => Err(e),
        }
    }

    /// Sends `req` and returns its answer. A `send` goes again on no
    /// answer, with the same `id`; agentd's dedupe gives the first seq.
    pub fn call(&self, req: &Request) -> Result<Value, Remote> {
        let tries = if matches!(req, Request::Send { .. }) { 1 + RETRIES } else { 1 };
        let mut last = self.down("no try");
        for _ in 0..tries {
            match self.once(req) {
                Ok(v) => return ErrorBody::of(&v).map_or(Ok(v), |e| Err(Remote(e))),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    /// The `{seq}` of a `send`, `pause`, `resume` or `compact`.
    pub fn seq(&self, req: &Request) -> Result<Seq, Remote> {
        let v = self.call(req)?;
        serde_json::from_value::<daffy_core::control::Answer>(v)
            .map(|a| a.seq)
            .map_err(|e| self.down(&format!("it gave an answer with no seq: {e}")))
    }

    pub fn status(&self) -> Result<Status, Remote> {
        let v = self.call(&Request::Status {})?;
        serde_json::from_value(v).map_err(|e| self.down(&format!("it gave a bad status: {e}")))
    }

    /// The events after `since`. With `wait`, the stream follows new
    /// commits and reconnects when agentd drops it.
    pub fn follow(&self, since: Seq, kinds: Option<Vec<String>>, wait: bool) -> Follow {
        Follow { client: self.clone(), last: since, kinds, wait, reader: None }
    }
}

pub(crate) fn reason(e: &io::Error) -> String {
    match e.kind() {
        io::ErrorKind::NotFound => "there is no socket".into(),
        io::ErrorKind::ConnectionRefused => "nothing listens on the socket".into(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => "it did not answer in time".into(),
        _ => e.to_string(),
    }
}

/// A `follow` stream.
pub struct Follow {
    client: Client,
    last: Seq,
    kinds: Option<Vec<String>>,
    wait: bool,
    reader: Option<BufReader<UnixStream>>,
}

impl Follow {
    fn open(&self) -> Result<BufReader<UnixStream>, Remote> {
        let req = Request::Follow { since: self.last, kinds: self.kinds.clone(), wait: self.wait };
        let mut s = self.client.connect(None)?;
        let line = serde_json::to_string(&req).map_err(|e| self.client.down(&e.to_string()))?;
        // A peer that is not the operator gets agentd's `not_operator` line
        // and a close, maybe before this write: read the line either way.
        if let Err(e) = writeln!(s, "{line}") {
            let _ = s.set_read_timeout(Some(self.client.opts.timeout));
            let v = self.client.answer(s)?;
            return Err(ErrorBody::of(&v).map_or_else(|| self.client.down(&reason(&e)), Remote));
        }
        Ok(BufReader::new(s))
    }

    /// The next event; `None` when a stream with no `wait` ends.
    pub fn next_event(&mut self) -> Result<Option<WireEvent>, Remote> {
        loop {
            let reader = match &mut self.reader {
                Some(r) => r,
                None => self.reader.insert(self.open()?),
            };
            let mut line = String::new();
            let read = reader.read_line(&mut line).map_err(|e| self.client.down(&reason(&e)))?;
            // A line with no newline was cut by a drop: read it again.
            if read == 0 || !line.ends_with('\n') {
                self.reader = None;
                if !self.wait && read == 0 {
                    return Ok(None);
                }
                continue;
            }
            let v: Value = serde_json::from_str(&line)
                .map_err(|e| self.client.down(&format!("it gave a line that is not JSON: {e}")))?;
            if let Some(e) = ErrorBody::of(&v) {
                return Err(Remote(e));
            }
            let event: WireEvent = serde_json::from_value(v)
                .map_err(|e| self.client.down(&format!("it gave a bad event: {e}")))?;
            self.last = event.seq;
            return Ok(Some(event));
        }
    }
}

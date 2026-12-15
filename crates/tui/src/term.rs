//! The loop of the terminal browser: keys, pages and patches come in as
//! messages, the [`App`] turns each into effects, and the screen is drawn
//! again when it changed. The loop reads keys from any reader and draws to
//! any writer; [`Tty`] is the real terminal.

use std::io::{self, Read, Write};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use rustix::termios::{self, OptionalActions, SpecialCodeIndex, Termios};

use crate::app::{App, Document, Effect, Event};
use crate::keys::Keys;
use crate::net::{Client, Error, Stream};
use crate::screen;

/// What the loop needs of the terminal besides its bytes.
pub trait Host {
    /// Rows and columns now.
    fn size(&self) -> Option<(usize, usize)>;
    /// A changed draft, or none for a snapshot or an unchanged draft.
    ///
    /// # Errors
    ///
    /// Why the editor did not run, for the status line.
    fn edit(&mut self, doc: &Document) -> Result<Option<String>, String>;
}

enum Msg {
    Event(Event),
    /// The reader of keys ended.
    Closed,
}

/// How long a stream that ended waits before it connects again.
const RETRY: Duration = Duration::from_secs(3);
const TICK: Duration = Duration::from_millis(250);

/// Sends the keys of `input`. A read of no bytes means no key for a
/// moment (the terminal's read times out), not the end.
fn keys(mut input: Box<dyn Read + Send>, tx: &Sender<Msg>) {
    let mut keys = Keys::default();
    let mut buf = [0u8; 64];
    loop {
        let n = match input.read(&mut buf) {
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        for key in keys.feed(&buf[..n]) {
            if tx.send(Msg::Event(Event::Key(key))).is_err() {
                return;
            }
        }
    }
    let _ = tx.send(Msg::Closed);
}

/// Follows the stream of page `id` while `live` names that page, and
/// connects again when it ends. A page with no stream is left alone.
fn follow(client: &Client, url: &str, id: u64, live: &AtomicU64, tx: &Sender<Msg>) {
    let current = || live.load(Ordering::Relaxed) == id;
    let send = |event| tx.send(Msg::Event(event)).is_ok();
    while current() {
        let ended = client.follow(url, &mut |got| {
            current()
                && match got {
                    Stream::Open => send(Event::Live { id, on: true }),
                    Stream::Ping => true,
                    Stream::Patch(json) => send(Event::Patch { id, json }),
                }
        });
        if !current()
            || !send(Event::Live { id, on: false })
            || matches!(ended, Err(Error::Status { .. }))
        {
            return;
        }
        let mut waited = Duration::ZERO;
        while current() && waited < RETRY {
            thread::sleep(TICK);
            waited += TICK;
        }
    }
}

/// Shows the dashboard from `path` until the reader quits or `input` ends.
///
/// # Errors
///
/// `out` cannot be written.
pub fn run(
    client: &Arc<Client>,
    path: &str,
    input: Box<dyn Read + Send>,
    out: &mut dyn Write,
    host: &mut dyn Host,
) -> io::Result<()> {
    let mut size = host.size().unwrap_or((24, 80));
    let mut app = App::new(size.0, size.1);
    let (tx, rx) = mpsc::channel();
    let live = Arc::new(AtomicU64::new(0));
    let reader = tx.clone();
    thread::spawn(move || keys(input, &reader));
    let mut effects = app.open(path);
    let mut shown = Vec::new();
    let mut idle = false;
    loop {
        for effect in std::mem::take(&mut effects) {
            let (client, tx, live) = (Arc::clone(client), tx.clone(), Arc::clone(&live));
            match effect {
                Effect::Quit => return Ok(()),
                Effect::Fetch { id, request } => {
                    thread::spawn(move || {
                        let result = client.request(&request).map_err(|e| e.to_string());
                        let _ = tx.send(Msg::Event(Event::Loaded { id, result }));
                    });
                }
                Effect::Stream { id, url } => {
                    live.store(id, Ordering::Relaxed);
                    thread::spawn(move || follow(&client, &url, id, &live, &tx));
                }
                Effect::Edit(doc) => {
                    let text = host.edit(&doc);
                    app.handle(Event::Edited { key: doc.key, text });
                    shown.clear();
                }
            }
        }
        if let Some(now) = host.size().filter(|now| *now != size) {
            size = now;
            shown.clear();
            app.handle(Event::Resize(now.0, now.1));
        }
        // A tick checks for a resize; it need not scan a whole search
        // buffer to rebuild an identical frame when nothing happened.
        if !idle || shown.is_empty() {
            let frame = screen::paint(&mut shown, app.frame());
            if !frame.is_empty() {
                out.write_all(frame.as_bytes())?;
                out.flush()?;
            }
        }
        idle = match rx.recv_timeout(TICK) {
            Ok(Msg::Event(event)) => {
                effects = app.handle(event);
                false
            }
            Ok(Msg::Closed) | Err(RecvTimeoutError::Disconnected) => return Ok(()),
            Err(RecvTimeoutError::Timeout) => true,
        };
    }
}

/// Open a private scratch file with a language-aware suffix. Neovim runs
/// with the user's configuration but no modelines, swap, persistent undo or `ShaDa`
/// files. Only form-backed buffers can produce a draft.
///
/// # Errors
///
/// The editor did not start or failed.
pub fn edit_with(editor: &str, doc: &Document) -> Result<Option<String>, String> {
    let io = |e: io::Error| format!("the editor's file: {e}");
    let mut file = tempfile::Builder::new()
        .prefix("daffy-")
        .suffix(&format!("-{}", doc.name))
        .tempfile()
        .map_err(io)?;
    file.write_all(doc.text.as_bytes()).map_err(io)?;
    file.flush().map_err(io)?;
    let editor = if doc.nvim { "nvim" } else { editor };
    let mut cmd = if editor == "nvim" {
        let mut cmd = Command::new("nvim");
        cmd.args([
            "-n",
            "-i",
            "NONE",
            "--cmd",
            "set nomodeline",
            "-c",
            "setlocal noundofile nobackup nowritebackup nomodeline",
        ]);
        if doc.key.is_none() {
            cmd.args(["-R", "-M"]);
        }
        cmd.arg(format!("+{}", doc.line)).arg("--");
        cmd
    } else {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", &format!("{editor} \"$1\""), "sh"]);
        cmd
    };
    let status = cmd.arg(file.path()).status();
    match status {
        Ok(s) if s.success() => {}
        Ok(s) => return Err(format!("{editor}: {s}; nothing changed")),
        Err(e) => return Err(format!("{editor}: {e}")),
    }
    if doc.key.is_none() {
        return Ok(None);
    }
    let new = std::fs::read_to_string(file.path()).map_err(io)?;
    Ok((new != doc.text).then_some(new))
}

/// The terminal in raw mode on its alternate screen; it is put back when
/// this is dropped.
#[derive(Debug)]
pub struct Tty {
    saved: Termios,
    /// Held by whoever reads the terminal's keys: the loop's reader, or
    /// the reader's editor.
    gate: Arc<Mutex<()>>,
}

struct TtyIn(Arc<Mutex<()>>);

impl Read for TtyIn {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let _held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        io::stdin().read(buf)
    }
}

impl Tty {
    /// # Errors
    ///
    /// `Terminal`: stdin is no terminal.
    pub fn open() -> Result<Self, Error> {
        let saved = termios::tcgetattr(io::stdin())
            .map_err(|e| Error::Terminal(format!("stdin is no terminal: {e}")))?;
        let tty = Self { saved, gate: Arc::new(Mutex::new(())) };
        tty.raw(true)
            .map_err(|e| Error::Terminal(format!("the terminal refused raw mode: {e}")))?;
        Ok(tty)
    }

    /// The columns of the terminal on stdout, if it is one.
    pub fn columns() -> Option<usize> {
        let size = termios::tcgetwinsize(io::stdout()).ok()?;
        (size.ws_col > 0).then(|| usize::from(size.ws_col))
    }

    /// The terminal's keys: a read gives up after a tenth of a second.
    pub fn input(&self) -> Box<dyn Read + Send> {
        Box::new(TtyIn(Arc::clone(&self.gate)))
    }

    fn raw(&self, on: bool) -> io::Result<()> {
        let mut mode = self.saved.clone();
        if on {
            mode.make_raw();
            mode.special_codes[SpecialCodeIndex::VMIN] = 0;
            mode.special_codes[SpecialCodeIndex::VTIME] = 1;
        }
        let mut out = io::stdout();
        if !on {
            out.write_all(screen::LEAVE.as_bytes())?;
            out.flush()?;
        }
        termios::tcsetattr(io::stdin(), OptionalActions::Flush, &mode)?;
        if on {
            out.write_all(screen::ENTER.as_bytes())?;
            out.flush()?;
        }
        Ok(())
    }
}

impl Drop for Tty {
    fn drop(&mut self) {
        let _ = self.raw(false);
    }
}

impl Host for Tty {
    fn size(&self) -> Option<(usize, usize)> {
        let size = termios::tcgetwinsize(io::stdout()).ok()?;
        (size.ws_row > 0 && size.ws_col > 0)
            .then(|| (usize::from(size.ws_row), usize::from(size.ws_col)))
    }

    fn edit(&mut self, doc: &Document) -> Result<Option<String>, String> {
        let gate = Arc::clone(&self.gate);
        let _held = gate.lock().unwrap_or_else(PoisonError::into_inner);
        let editor = ["VISUAL", "EDITOR"]
            .iter()
            .find_map(|v| std::env::var(v).ok().filter(|e| !e.is_empty()));
        self.raw(false).map_err(|e| e.to_string())?;
        let edited = edit_with(editor.as_deref().unwrap_or("vi"), doc);
        self.raw(true).map_err(|e| e.to_string())?;
        edited
    }
}

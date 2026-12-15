//! The loop of the browser with a script for a keyboard, a buffer for a
//! screen and the stand-in dashboard: a session from the first page to quit.

use std::io::{self, Read, Write};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use super::Server;
use crate::app::Document;
use crate::net::{Client, Config};
use crate::term::{self, Host};

/// The keyboard: bytes the test sends. Dropped, the terminal is gone.
struct Keyboard(Receiver<Vec<u8>>);

impl Read for Keyboard {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.0.recv_timeout(Duration::from_millis(10)) {
            Ok(bytes) => {
                buf[..bytes.len()].copy_from_slice(&bytes);
                Ok(bytes.len())
            }
            Err(RecvTimeoutError::Timeout) => Ok(0),
            Err(RecvTimeoutError::Disconnected) => Err(io::ErrorKind::BrokenPipe.into()),
        }
    }
}

#[derive(Clone, Default)]
struct Screen(Arc<Mutex<Vec<u8>>>);

impl Write for Screen {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Screen {
    /// The text of the last frame drawn, without its escape sequences.
    fn text(&self) -> String {
        let all = String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned();
        let frame = all.rsplit("\x1b[2J").next().unwrap_or_default();
        let mut lines = Vec::<String>::new();
        let mut row = 0;
        for seq in frame.split("\x1b[").skip(1) {
            let end = seq.find(char::is_alphabetic).unwrap();
            let (arg, rest) = seq.split_at(end);
            let (cmd, text) = rest.split_at(1);
            match cmd {
                "H" => {
                    row = arg.strip_suffix(";1").unwrap().parse::<usize>().unwrap() - 1;
                    if row >= lines.len() {
                        lines.resize(row + 1, String::new());
                    }
                }
                "K" => lines[row].clear(),
                "m" => {}
                _ => panic!("unexpected sequence {seq:?}"),
            }
            lines[row].push_str(text);
        }
        lines.join("\n")
    }

    /// Waits until the screen shows `text`.
    fn shows(&self, text: &str) {
        for _ in 0..500 {
            if self.text().contains(text) {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        panic!("the screen never showed {text:?}:\n{}", self.text());
    }
}

struct Desk {
    size: Arc<Mutex<(usize, usize)>>,
    /// What the editor gives back, and what it was given.
    edit: Result<Option<String>, String>,
    given: Arc<Mutex<Vec<String>>>,
}

impl Host for Desk {
    fn size(&self) -> Option<(usize, usize)> {
        Some(*self.size.lock().unwrap())
    }

    fn edit(&mut self, doc: &Document) -> Result<Option<String>, String> {
        self.given.lock().unwrap().push(doc.text.clone());
        self.edit.clone()
    }
}

struct Session {
    keys: Sender<Vec<u8>>,
    screen: Screen,
    size: Arc<Mutex<(usize, usize)>>,
    given: Arc<Mutex<Vec<String>>>,
    done: JoinHandle<io::Result<()>>,
}

fn session(base: &str, path: &'static str) -> Session {
    let client =
        Arc::new(Client::new(&Config { url: base.to_owned(), ..Config::default() }).unwrap());
    let (keys, rx) = mpsc::channel();
    let screen = Screen::default();
    let size = Arc::new(Mutex::new((24, 80)));
    let given = Arc::new(Mutex::new(Vec::new()));
    let mut desk = Desk {
        size: Arc::clone(&size),
        edit: Ok(Some("name = \"qa\"\n".into())),
        given: Arc::clone(&given),
    };
    let mut out = screen.clone();
    let done = thread::spawn(move || {
        term::run(&client, path, Box::new(Keyboard(rx)), &mut out, &mut desk)
    });
    Session { keys, screen, size, given, done }
}

impl Session {
    fn press(&self, keys: &str) {
        self.keys.send(keys.as_bytes().to_vec()).unwrap();
    }
}

#[test]
fn a_session_from_the_first_page_to_quit() {
    let server = Server::start();
    let s = session(&server.base, "/");
    s.screen.shows("Two agents.");
    // The stream connects, says so, and its patch puts a new event on top.
    s.screen.shows("• eight");
    let frame = s.screen.text();
    assert!(frame.find("• eight") < frame.find("• seven"), "{frame}");
    assert!(frame.lines().next().unwrap().contains(" live "), "{frame}");
    // Open a route through the destination picker, then return.
    s.press(" falert");
    s.screen.shows("› Alerts (2)");
    s.press("\r");
    s.screen.shows("Alerts page");
    s.press("\x7f");
    s.screen.shows("Two agents.");
    // The terminal changes its size.
    *s.size.lock().unwrap() = (8, 50);
    s.screen.shows(&format!("{:<39} • live  / ", " DAFFY   Fleet"));
    assert_eq!(s.screen.text().lines().count(), 8);
    // The editor, then the form: fleetd answers a POST with a redirect.
    s.press(":definitions/pm\r");
    s.screen.shows("│ name = \"pm\"");
    s.press("\t\r");
    s.screen.shows("│ name = \"qa\"");
    assert_eq!(*s.given.lock().unwrap(), ["name = \"pm\"\n"]);
    s.press("\t\r");
    s.screen.shows("Saved page");
    assert_eq!(
        server.request("POST", "/definitions/pm").unwrap().body,
        "toml=name+%3D+%22qa%22%0A"
    );
    // A page that fails is shown with its status.
    s.press(":boom\r");
    s.screen.shows("HTTP 500");
    assert!(s.screen.text().contains("Broken"));
    s.press("q");
    assert!(s.done.join().unwrap().is_ok());
}

#[test]
fn the_loop_ends_when_the_terminal_goes_away() {
    let server = Server::start();
    let s = session(&server.base, "/alerts");
    s.screen.shows("Alerts page");
    drop(s.keys);
    assert!(s.done.join().unwrap().is_ok());
}

#[test]
fn a_dashboard_that_does_not_answer_is_said_on_the_status_line() {
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let s = session(&format!("http://127.0.0.1:{port}"), "/");
    s.screen.shows("no answer from http://127.0.0.1:");
    s.press("\x03");
    assert!(s.done.join().unwrap().is_ok());
}

#[test]
fn the_editor_is_a_command_on_a_file_with_the_text() {
    let doc = Document {
        key: Some("#toml".into()),
        name: "agent.toml".into(),
        text: "old".into(),
        line: 1,
        nvim: false,
    };
    assert_eq!(term::edit_with("true", &doc), Ok(None));
    assert_eq!(term::edit_with("printf new >", &doc), Ok(Some("new".into())));
    assert_eq!(term::edit_with("cat >/dev/null", &doc), Ok(None));
    let failed = term::edit_with("false", &doc).unwrap_err();
    assert!(failed.starts_with("false: ") && failed.ends_with("nothing changed"), "{failed}");
}

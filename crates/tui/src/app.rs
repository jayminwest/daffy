//! The terminal workspace. Events in, effects out; no IO. Server updates
//! invalidate the projection, not the operator's cursor or form state.

use std::collections::HashMap;

use crate::keys::Key;
use crate::layout::workspace::{self, Workspace};
use crate::layout::{Kind, Pin, View};
use crate::page::{Page, Request, resolve};

mod draw;
mod feedback;
mod hints;
mod motion;
mod picker;
mod signals;
mod source;
use feedback::Feedback;
use picker::Picker;
pub use source::Document;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fetched {
    pub url: String,
    pub status: u16,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Key(Key),
    Resize(usize, usize),
    Loaded { id: u64, result: Result<Fetched, String> },
    Patch { id: u64, json: String },
    Live { id: u64, on: bool },
    Edited { key: Option<String>, text: Result<Option<String>, String> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    Fetch { id: u64, request: Request },
    Stream { id: u64, url: String },
    Edit(Document),
    Quit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Nav {
    To,
    Source(bool),
    Back,
    Forward,
    Stay,
}

#[derive(Debug)]
enum Ask {
    Input(String),
    Search(Box<Place>, String),
    Feedback(Feedback),
    Goto,
}

#[derive(Debug, Default)]
enum Mode {
    #[default]
    Normal,
    Leader,
    Hints(String),
    Rail(usize),
    Picker(Picker),
    Help(usize),
    Prompt(Ask, String),
}

/// A position survives a reflow or a stream prepend by identity. The row
/// number is a fallback when the record itself goes away.
#[derive(Debug, Default, Clone)]
struct Place {
    sheet: Option<String>,
    record: Option<String>,
    cursor: usize,
    scroll: usize,
    focus: Option<String>,
    zoom: bool,
    offset: usize,
    pin: Option<Pin>,
}

#[derive(Debug)]
struct Visit {
    url: String,
    place: Place,
}

#[derive(Debug)]
pub struct App {
    rows: usize,
    cols: usize,
    page: Option<Page>,
    page_id: u64,
    view: View,
    space: Workspace,
    dirty: bool,
    place: Place,
    places: HashMap<String, Place>,
    chart_return: String,
    back: Vec<Visit>,
    forward: Vec<Visit>,
    pending: Option<(u64, Nav)>,
    next: u64,
    mode: Mode,
    message: String,
    found: String,
    count: usize,
}

impl App {
    pub fn new(rows: usize, cols: usize) -> Self {
        Self {
            rows: rows.max(3),
            cols: cols.max(20),
            page: None,
            page_id: 0,
            view: View { hints: true, ..View::default() },
            space: Workspace::default(),
            dirty: true,
            place: Place::default(),
            places: HashMap::new(),
            chart_return: String::new(),
            back: Vec::new(),
            forward: Vec::new(),
            pending: None,
            next: 1,
            mode: Mode::Normal,
            message: String::new(),
            found: String::new(),
            count: 0,
        }
    }

    pub fn open(&mut self, path: &str) -> Vec<Effect> {
        self.fetch(Request::Get(path.to_owned()), Nav::To)
    }

    fn fetch(&mut self, request: Request, nav: Nav) -> Vec<Effect> {
        let id = self.next;
        self.next += 1;
        self.pending = Some((id, nav));
        self.message = format!("loading {}", request.url());
        vec![Effect::Fetch { id, request }]
    }

    fn lay(&mut self) {
        if !self.dirty {
            return;
        }
        let dom = self.page.as_ref().map_or(&[][..], |p| &p.dom);
        self.space = workspace::build(
            dom,
            &self.view,
            self.place.sheet.as_deref(),
            (self.content_width(), self.panel_height()),
            self.place.zoom,
            self.place.pin.as_ref(),
        );
        if self.place.pin.as_ref().is_some_and(|pin| pin.headers != self.space.layout.headers) {
            self.place.pin = None;
        }
        self.dirty = false;
        if self.page.is_some() {
            self.place.sheet = self.space.key().map(str::to_owned);
        }
        self.restore();
    }

    fn sheet(&mut self, key: String) {
        if self.place.sheet.as_ref() == Some(&key) {
            return;
        }
        if key == workspace::CHARTS {
            self.chart_return = self.place.sheet.clone().unwrap_or_default();
        }
        let old = std::mem::take(&mut self.place);
        if let Some(name) = old.sheet.clone() {
            self.places.insert(name, old);
        }
        self.place = self
            .places
            .remove(&key)
            .unwrap_or_else(|| Place { sheet: Some(key), ..Place::default() });
        self.dirty = true;
    }

    pub fn handle(&mut self, event: Event) -> Vec<Effect> {
        match event {
            Event::Key(key) => {
                self.lay();
                self.message.clear();
                return match std::mem::take(&mut self.mode) {
                    Mode::Normal => self.normal(key),
                    Mode::Leader => self.leader(key),
                    Mode::Hints(prefix) => self.hinted(prefix, key),
                    Mode::Rail(at) => self.rail(at, key),
                    Mode::Picker(picker) => self.pick(picker, key),
                    Mode::Help(top) => self.help(top, key),
                    Mode::Prompt(ask, buf) => self.prompt(ask, buf, key),
                };
            }
            Event::Resize(rows, cols) => {
                self.rows = rows.max(3);
                self.cols = cols.max(20);
                self.dirty = true;
            }
            Event::Loaded { id, result } if matches!(self.mode, Mode::Prompt(Ask::Feedback(Feedback::Waiting(want)), _) if want == id) =>
            {
                self.feedback_loaded(result);
            }
            Event::Loaded { id, result } => return self.loaded(id, result),
            Event::Patch { id, json } => {
                if id == self.page_id && self.page.as_mut().is_some_and(|p| p.apply(&json)) {
                    self.dirty = true;
                    if matches!(self.mode, Mode::Hints(_)) {
                        self.mode = Mode::Normal;
                        self.message = "updated · hints reset".into();
                    }
                }
            }
            Event::Live { id, on } => {
                if let Some(page) = self.page.as_mut().filter(|_| id == self.page_id) {
                    page.live(on);
                    self.dirty = true;
                }
            }
            Event::Edited { key, text } => self.edited(key, text),
        }
        Vec::new()
    }

    fn loaded(&mut self, id: u64, result: Result<Fetched, String>) -> Vec<Effect> {
        let Some((_, nav)) = self.pending.take_if(|(want, _)| *want == id) else {
            return Vec::new();
        };
        let got = match result {
            Ok(got) => got,
            Err(why) => return self.say(&why),
        };
        let page = Page::new(&got.url, got.status, &got.body);
        if let Some(old) = self.page.take() {
            if old.url != page.url {
                let was = Visit { url: old.url, place: std::mem::take(&mut self.place) };
                self.change_page(nav, was);
                self.places.clear();
                self.chart_return.clear();
                self.view = View { hints: true, ..View::default() };
                self.found.clear();
            } else if nav != Nav::Stay {
                self.view.values.clear();
                self.view.draft_bases.clear();
                self.view.checks.clear();
            }
        }
        if got.status >= 400 {
            self.place = Place { sheet: Some(String::new()), ..Place::default() };
        }
        self.message =
            if got.status >= 400 { format!("HTTP {}", got.status) } else { String::new() };
        self.mode = Mode::Normal;
        self.count = 0;
        let stream = page.stream();
        self.page = Some(page);
        self.page_id = id;
        self.dirty = true;
        let mut effects = vec![Effect::Stream { id, url: stream }];
        if let Nav::Source(readonly) = nav
            && got.status < 400
        {
            self.lay();
            effects.extend(self.source(readonly, false));
        }
        effects
    }

    /// Commit a history move only when the request succeeds.
    fn change_page(&mut self, nav: Nav, was: Visit) {
        match nav {
            Nav::To | Nav::Source(_) | Nav::Stay => {
                self.back.push(was);
                self.forward.clear();
            }
            Nav::Back => {
                self.forward.push(was);
                if let Some(to) = self.back.pop() {
                    self.place = to.place;
                }
            }
            Nav::Forward => {
                self.back.push(was);
                if let Some(to) = self.forward.pop() {
                    self.place = to.place;
                }
            }
        }
    }

    fn travel(&mut self, key: Key) -> Vec<Effect> {
        let Some(page) = &self.page else { return Vec::new() };
        match key {
            Key::Backspace | Key::Left | Key::Char('[' | 'H') | Key::Ctrl('o') => {
                match self.back.last() {
                    Some(to) => self.fetch(Request::Get(to.url.clone()), Nav::Back),
                    None => self.say("no page before this one"),
                }
            }
            Key::Right | Key::Char(']' | 'L') => match self.forward.last() {
                Some(to) => self.fetch(Request::Get(to.url.clone()), Nav::Forward),
                None => self.say("no page after this one"),
            },
            Key::Char('r') => self.fetch(Request::Get(page.url.clone()), Nav::Stay),
            _ => Vec::new(),
        }
    }

    fn say(&mut self, what: &str) -> Vec<Effect> {
        what.clone_into(&mut self.message);
        Vec::new()
    }

    fn follow(&mut self, href: &str) -> Vec<Effect> {
        match self.page.as_ref().and_then(|p| resolve(&p.url, href)) {
            Some(url) => self.open(&url),
            None => self.say(&format!("{href} is not a page of the dashboard")),
        }
    }

    fn activate(&mut self) -> Vec<Effect> {
        let (Some(at), Some(page)) = (self.current(), self.page.as_ref()) else {
            return self.inspect();
        };
        let target = self.space.layout.focus[at].clone();
        let key = target.key;
        let el = page.element(&key);
        match target.kind {
            Kind::Link => return self.follow(&target.hint),
            Kind::Details => {
                if !self.view.toggled.remove(&key) {
                    self.view.toggled.insert(key);
                }
            }
            Kind::Check => {
                let on = self
                    .view
                    .checks
                    .get(&key)
                    .copied()
                    .unwrap_or(el.is_some_and(|e| e.has("checked")));
                self.view.checks.insert(key, !on);
            }
            Kind::Text => {
                let value = el.and_then(|e| e.attr("value")).unwrap_or_default();
                let now = self.view.values.get(&key).map_or(value, String::as_str).to_owned();
                self.mode = Mode::Prompt(Ask::Input(key), now);
            }
            Kind::Area => {
                if let Some(el) = el {
                    return self.edit_area(&key, el);
                }
                return self.say("The editor is no longer present · reload");
            }
            Kind::Button => match page.submit(&key, &self.view) {
                Ok(request) => return self.fetch(request, Nav::To),
                Err(why) => self.message = why,
            },
        }
        self.dirty = true;
        Vec::new()
    }

    fn search(&self) -> Mode {
        Mode::Prompt(Ask::Search(Box::new(self.place.clone()), self.found.clone()), String::new())
    }

    fn prompt(&mut self, ask: Ask, mut buf: String, key: Key) -> Vec<Effect> {
        // Each preview starts from the original spot. Esc restores both
        // the position and the previous query, even after a stream prepend.
        if let Ask::Search(place, previous) = &ask {
            self.place.clone_from(place);
            self.found.clone_from(previous);
            self.restore();
        }
        match key {
            Key::Esc | Key::Ctrl('c') => return Vec::new(),
            Key::Enter => return self.answer(ask, buf),
            Key::Char(c) => buf.push(c),
            Key::Backspace => {
                buf.pop();
            }
            Key::Ctrl('u') => buf.clear(),
            Key::Ctrl('w') => {
                let end = buf.trim_end().rfind(char::is_whitespace).map_or(0, |i| i + 1);
                buf.truncate(end);
            }
            _ => {}
        }
        if matches!(ask, Ask::Search(..)) && !buf.is_empty() {
            self.found.clone_from(&buf);
            self.find(true);
        }
        self.mode = Mode::Prompt(ask, buf);
        Vec::new()
    }

    fn answer(&mut self, ask: Ask, buf: String) -> Vec<Effect> {
        match ask {
            Ask::Input(key) => {
                self.view.values.insert(key, buf);
                self.dirty = true;
                self.lay();
                self.step(true);
            }
            Ask::Search(..) => {
                if !buf.is_empty() {
                    self.found = buf;
                }
                if !self.found.is_empty() {
                    self.find(true);
                }
            }
            Ask::Feedback(feedback) => return self.send_feedback(feedback, buf),
            Ask::Goto => {
                let path = if buf.starts_with('/') { buf } else { format!("/{buf}") };
                return self.open(&path);
            }
        }
        Vec::new()
    }
}

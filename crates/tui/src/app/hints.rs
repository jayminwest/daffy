//! Vimium-style direct addressing. Never submit a form on a hint alone.

use super::{App, Effect, Mode};
use crate::keys::Key;
use crate::layout::{Kind, hint};

impl App {
    pub(super) fn hinted(&mut self, mut prefix: String, key: Key) -> Vec<Effect> {
        match key {
            Key::Char(c) if hint::KEYS.contains(c) => prefix.push(c),
            Key::Backspace if !prefix.is_empty() => {
                prefix.pop();
            }
            Key::Esc => return Vec::new(),
            _ => return self.normal(key),
        }
        if prefix.len() < self.space.layout.hint {
            self.mode = Mode::Hints(prefix);
            return Vec::new();
        }
        let at = hint::index(&prefix).filter(|i| *i < self.space.layout.focus.len());
        let Some(at) = at else {
            return self.say(&format!("no [{prefix}] in this buffer"));
        };
        self.select(at);
        if self.space.layout.focus[at].kind == Kind::Button {
            return self.say("Enter presses this button");
        }
        self.activate()
    }
}

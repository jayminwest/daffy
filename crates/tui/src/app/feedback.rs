//! Single-line feedback uses the existing dashboard inbox form. Resolving
//! a recipient in the background must not navigate, eat the first keys, or
//! turn an early Enter into a send to a recipient not yet shown.

use super::{App, Ask, Effect, Fetched, Mode, Nav};
use crate::layout::{Kind, View, workspace::Destination};
use crate::page::{Page, Request, resolve};

#[derive(Debug)]
pub(super) enum Feedback {
    Waiting(u64),
    Ready { label: String, request: Request },
}

impl Feedback {
    pub(super) fn label(&self) -> &str {
        match self {
            Self::Waiting(_) => "Feedback · loading: ",
            Self::Ready { label, .. } => label,
        }
    }

    fn form(page: &Page) -> Result<Self, String> {
        let form = page.element("#send").ok_or("No feedback form here · open an agent")?;
        let field = form
            .find(&|e| e.tag == "textarea" && e.attr("id") == Some("msg"))
            .ok_or("No feedback input here")?;
        if field.has("disabled") || field.has("readonly") || page.read_only() {
            return Err("Feedback unavailable · messaging disabled or read-only".into());
        }
        let legend = form.find(&|e| e.tag == "legend").ok_or("Missing feedback recipient")?.text();
        let who = legend
            .strip_prefix("Send a message to ")
            .or_else(|| legend.strip_prefix("Message "))
            .filter(|s| !s.trim().is_empty())
            .ok_or("Unknown feedback recipient")?;
        let button = page.button_in(form).ok_or("Feedback disabled · no Send button")?;
        let request = page.submit(&button, &View::default())?;
        let Request::Post { form, .. } = &request else {
            return Err("Invalid feedback form".into());
        };
        if !form.iter().any(|(name, value)| name == "msg_id" && !value.is_empty())
            || !form.iter().any(|(name, _)| name == "text")
        {
            return Err("Incomplete feedback form".into());
        }
        Ok(Self::Ready { label: format!("Feedback → {who}: "), request })
    }
}

impl App {
    pub(super) fn feedback(&mut self) -> Vec<Effect> {
        if self.pending.is_some() {
            return self.say("Wait for the current request to finish");
        }
        if !self.view.draft_bases.is_empty() || self.view.values.contains_key("#msg") {
            return self.say("Finish the current draft before sending feedback");
        }
        let Some(page) = &self.page else { return Vec::new() };
        if page.element("#send").is_some() {
            self.feedback_prompt(Feedback::form(page), String::new());
            return Vec::new();
        }
        let tab =
            self.space.routes.iter().skip(self.space.menu_len).find_map(|entry| match &entry.to {
                Destination::Route(href)
                    if entry.label.split_whitespace().next() == Some("Trigger") =>
                {
                    Some(href)
                }
                _ => None,
            });
        let link = self
            .current()
            .map(|i| &self.space.layout.focus[i])
            .filter(|f| self.place.record.is_some() && f.kind == Kind::Link)
            .map(|f| &f.hint);
        let Some(url) = tab.or(link).and_then(|href| resolve(&page.url, href)) else {
            return self.say("Feedback · open an agent or select one in Fleet");
        };
        let id = self.next;
        self.next += 1;
        self.mode = Mode::Prompt(Ask::Feedback(Feedback::Waiting(id)), String::new());
        vec![Effect::Fetch { id, request: Request::Get(url) }]
    }

    fn feedback_prompt(&mut self, form: Result<Feedback, String>, buf: String) {
        match form {
            Ok(f) => self.mode = Mode::Prompt(Ask::Feedback(f), buf),
            Err(why) => {
                self.message = why;
                self.mode = Mode::Normal;
            }
        }
    }

    pub(super) fn feedback_loaded(&mut self, result: Result<Fetched, String>) {
        let Mode::Prompt(_, buf) = std::mem::take(&mut self.mode) else { return };
        let form = result.and_then(|got| {
            if got.status >= 400 {
                return Err(format!("Feedback · HTTP {}", got.status));
            }
            Feedback::form(&Page::new(&got.url, got.status, &got.body))
        });
        self.feedback_prompt(form, buf);
    }

    pub(super) fn send_feedback(&mut self, feedback: Feedback, buf: String) -> Vec<Effect> {
        if !buf.trim().is_empty()
            && let Feedback::Ready { mut request, .. } = feedback
        {
            if let Request::Post { form, .. } = &mut request
                && let Some((_, text)) = form.iter_mut().find(|(k, _)| k == "text")
            {
                *text = buf;
                return self.fetch(request, Nav::To);
            }
            return self.say("Invalid feedback form");
        }
        self.mode = Mode::Prompt(Ask::Feedback(feedback), buf);
        Vec::new()
    }
}

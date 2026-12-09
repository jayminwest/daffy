//! A fake MCP backend behind the [`Backend`] seam: it lists the tools it
//! is given, records every call, and answers each with the next reply,
//! holding each answer while a test keeps its gate closed.

use std::sync::{Arc, Mutex};

use daffy_core::fleet::gateway::Reply;
use daffy_core::fleet::gateway::catalog::Tool;
use serde_json::{Value, json};
use tokio::sync::watch;

use super::super::{Backend, Endpoint, Origin};
use crate::feature::BoxFuture;

#[derive(Default)]
struct State {
    tools: Vec<Tool>,
    /// `Some`: `tools/list` fails with this text.
    list_error: Option<String>,
    calls: Vec<(String, String, Value)>,
    /// The [`Origin`] of each call, in order.
    origins: Vec<Origin>,
    reply: Option<Reply>,
    /// The bearer of each list and call, in order.
    bearers: Vec<Option<String>>,
}

/// Clone it into the fleetd under test and keep one to look at.
#[derive(Clone)]
pub(super) struct Fake {
    state: Arc<Mutex<State>>,
    /// Calls wait while it is `false`.
    gate: Arc<watch::Sender<bool>>,
}

pub(super) fn tool(name: &str, description: &str) -> Tool {
    Tool {
        name: name.into(),
        description: description.into(),
        input_schema: json!({"type": "object", "properties": {"owner": {"type": "string"}}}),
        read_only: false,
    }
}

impl Fake {
    /// A backend with GitHub's names (`get_me` read-only) that answers
    /// `ok` at once.
    pub(super) fn github() -> Self {
        let fake = Self { state: Arc::default(), gate: Arc::new(watch::Sender::new(true)) };
        fake.lists(vec![
            tool("create_issue", "Create a new issue in a GitHub repository."),
            Tool { read_only: true, ..tool("get_me", "Get the authenticated user.") },
            tool("delete_repository", "Delete a repository."),
        ]);
        fake
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    pub(super) fn lists(&self, tools: Vec<Tool>) {
        self.state().tools = tools;
    }

    pub(super) fn fails_list(&self, why: &str) {
        self.state().list_error = Some(why.into());
    }

    /// Every later call answers `reply`; `None`: `ok` with the args.
    pub(super) fn replies(&self, reply: Option<Reply>) {
        self.state().reply = reply;
    }

    /// Calls wait until [`Fake::open`].
    pub(super) fn close(&self) {
        self.gate.send_replace(false);
    }

    pub(super) fn open(&self) {
        self.gate.send_replace(true);
    }

    /// `(url, name, args)` of each call, in order.
    pub(super) fn calls(&self) -> Vec<(String, String, Value)> {
        self.state().calls.clone()
    }

    /// The [`Origin`] of each call, in order: what the backend's headers
    /// would carry.
    pub(super) fn origins(&self) -> Vec<Origin> {
        self.state().origins.clone()
    }

    /// The bearer of each list and call, in order: what fleetd sent as
    /// `Authorization`.
    pub(super) fn bearers(&self) -> Vec<Option<String>> {
        self.state().bearers.clone()
    }
}

impl Backend for Fake {
    fn list(&self, to: Endpoint) -> BoxFuture<Result<Vec<Tool>, String>> {
        let mut state = self.state();
        state.bearers.push(to.bearer.as_ref().map(|b| b.secret().to_owned()));
        let out = state.list_error.clone().map_or_else(|| Ok(state.tools.clone()), Err);
        Box::pin(async move { out })
    }

    fn call(&self, to: Endpoint, name: String, args: Value, origin: Origin) -> BoxFuture<Reply> {
        let reply = {
            let mut state = self.state();
            state.bearers.push(to.bearer.as_ref().map(|b| b.secret().to_owned()));
            state.calls.push((to.url, name.clone(), args.clone()));
            state.origins.push(origin);
            state.reply.clone().unwrap_or_else(|| Reply::Ok(json!({ "tool": name, "args": args })))
        };
        let mut gate = self.gate.subscribe();
        Box::pin(async move {
            let _ = gate.wait_for(|open| *open).await;
            reply
        })
    }
}

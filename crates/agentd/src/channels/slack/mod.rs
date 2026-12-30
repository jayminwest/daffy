//! The `slack` channel (`agentd/channels/slack.md`). Each agent is its own
//! Slack bot.
//!
//! - Inbound ([`inbound`]): a task long-polls fleetd's inbound queue through
//!   the `fleetd` peer integration, receives each item, then acks it (R15).
//!   The queue also carries the `dashboard` family and `procedure`
//!   notices, so the task runs for every agent with `--fleetd` whatever
//!   `channels.enabled` says (startup step 15, [`SlackChannel::inbound`];
//!   [`super::dashboard::DashboardChannel`] starts it too). A subagent or
//!   a subsession never polls: fleetd would hand it its parent's items.
//! - Outbound ([`Channel::send`]): resolve the address, check that the
//!   operator is a member (P12), upload any files (not shared yet),
//!   `chat.postMessage` with the step's key in the message metadata, then
//!   share the files with `files.completeUploadExternal`. `verify` finds
//!   the key in the history.
//!
//! Every Slack call goes through `slack-<agent>.int.exe.xyz` ([`web`]): the
//! VM holds no Slack credential. The one exception is the bytes of a file:
//! they go to the signed `upload_url` that Slack gives, on Slack's upload
//! host, which the VM must reach directly. The rules of items and meta are
//! `daffy_core::slack`'s.

mod inbound;
mod web;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use daffy_core::channels::{
    AdapterError, Address, Attachment, Channel, IdemKey, InboxHandle, Outgoing, SentId,
    VerifyResult,
};
use daffy_core::definition::Definition;
use daffy_core::log::payloads::AlertRaised;
use daffy_core::slack::{FAMILY, MAX_TEXT, meta_schema};
use daffy_core::{Clock, Timestamp};
use serde_json::{Value, json};
use tokio::runtime::Handle;
use tokio::task::JoinHandle;

use self::web::{Web, WebError};
use super::inbound::Dispatcher;

/// `#name` → conversation id, from `conversations.list`.
const NAMES_FOR: Duration = Duration::from_mins(10);
/// A conversation's members, for the visibility check.
const MEMBERS_FOR: Duration = Duration::from_mins(1);
/// A user's display name, from `users.info`.
const USERS_FOR: Duration = Duration::from_hours(1);
/// Messages before the step's start that `verify` reads too.
const VERIFY_BEFORE: Duration = Duration::from_mins(1);

/// Why the adapter cannot start without fleetd: Slack messages come in only
/// through fleetd's inbound queue.
pub const NO_FLEETD: &str = "slack is in channels.enabled, but agentd has no --fleetd: Slack messages come in only through fleetd";

/// Raises an alert in the agent's log (`channel_down`).
pub type Alert = Arc<dyn Fn(&AlertRaised) + Send + Sync>;

/// Where the adapter reaches Slack and fleetd.
#[derive(Clone)]
pub struct Config {
    /// The agent's name: `slack-<agent>` is its integration.
    pub agent: String,
    /// `https://slack-<agent>.int.exe.xyz`.
    pub slack_url: String,
    /// `https://fleetd.int.exe.xyz`, the peer integration (`--fleetd`).
    /// `None`: no inbound, and [`Channel::start`] fails.
    pub fleetd_url: Option<String>,
    pub alert: Alert,
}

impl Config {
    /// The `slack-<agent>` integration of `agent`, and fleetd at
    /// `fleetd` (`--fleetd`, without a trailing `/`).
    #[must_use]
    pub fn of(agent: &str, fleetd: Option<&str>, alert: Alert) -> Self {
        Self {
            agent: agent.to_owned(),
            slack_url: format!("https://slack-{agent}.int.exe.xyz"),
            fleetd_url: fleetd.map(|u| u.trim_end_matches('/').to_owned()),
            alert,
        }
    }
}

/// The definition fields the adapter reads, from the last boundary.
#[derive(Debug, Clone)]
struct Settings {
    operator: Option<String>,
    /// Whether `channels.enabled` has `slack`: the inbound task learns the
    /// bot user id only then.
    slack: bool,
}

impl Settings {
    fn of(def: &Definition) -> Self {
        Self {
            operator: def.operator.slack.clone(),
            slack: def.channels.enabled.iter().any(|f| f == FAMILY),
        }
    }

    fn slack(&self) -> bool {
        self.slack
    }
}

/// Values that expire, by key.
struct Cache<V> {
    keep: Duration,
    map: Mutex<BTreeMap<String, (Timestamp, V)>>,
}

impl<V: Clone> Cache<V> {
    fn new(keep: Duration) -> Self {
        Self { keep, map: Mutex::default() }
    }

    fn get(&self, key: &str, now: Timestamp) -> Option<V> {
        let map = lock(&self.map);
        let (at, v) = map.get(key)?;
        (now.saturating_since(*at) < self.keep).then(|| v.clone())
    }

    fn put(&self, key: &str, v: V, now: Timestamp) {
        lock(&self.map).insert(key.to_owned(), (now, v));
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The adapter's state, shared with its inbound task.
struct Inner {
    config: Config,
    web: Web,
    http: reqwest::Client,
    clock: Arc<dyn Clock>,
    runtime: Handle,
    settings: RwLock<Settings>,
    names: Cache<String>,
    members: Cache<BTreeSet<String>>,
    users: Cache<String>,
    /// The agent's own bot user id, from `auth.test`.
    bot: RwLock<Option<String>>,
}

/// The `slack` adapter.
pub struct SlackChannel {
    inner: Arc<Inner>,
    /// The inbound task shared with the other channels of fleetd's queue
    /// (`crate::channels::inbound`).
    dispatcher: Arc<Dispatcher>,
    /// Learns the bot user id.
    task: Mutex<Option<JoinHandle<()>>>,
}

impl SlackChannel {
    /// The adapter; [`Channel::start`] starts the inbound task on `runtime`.
    #[must_use]
    pub fn new(config: Config, def: &Definition, clock: Arc<dyn Clock>, runtime: Handle) -> Self {
        let dispatcher = Arc::new(Dispatcher::new(
            config.fleetd_url.clone(),
            config.alert.clone(),
            clock.clone(),
            runtime.clone(),
            def,
        ));
        let inner = Arc::new(Inner {
            web: Web::new(&config.slack_url),
            http: reqwest::Client::new(),
            config,
            clock,
            runtime,
            settings: RwLock::new(Settings::of(def)),
            names: Cache::new(NAMES_FOR),
            members: Cache::new(MEMBERS_FOR),
            users: Cache::new(USERS_FOR),
            bot: RwLock::default(),
        });
        dispatcher.add(inner.clone());
        Self { inner, dispatcher, task: Mutex::default() }
    }

    /// The inbound task this adapter hosts for every channel of fleetd's
    /// queue: the `web` adapter registers its handler here.
    pub(crate) fn dispatcher(&self) -> Arc<Dispatcher> {
        self.dispatcher.clone()
    }

    /// Takes the `slack` fields of the definition loaded at a step boundary.
    /// The inbound task runs on with a definition that enables neither
    /// `slack` nor `dashboard`: the queue still carries its `procedure`
    /// notices (daffy-fe3145).
    pub fn load(&self, def: &Definition) {
        let new = Settings::of(def);
        match self.inner.settings.write() {
            Ok(mut s) => *s = new,
            Err(poisoned) => *poisoned.into_inner() = new,
        }
        self.dispatcher.load(def);
    }

    /// Starts the inbound task unless it runs. `false`: agentd has no
    /// `--fleetd`, so nothing comes in.
    pub(crate) fn inbound(&self, inbox: Arc<dyn InboxHandle>) -> bool {
        if !self.dispatcher.start(inbox) {
            return false;
        }
        let mut task = lock(&self.task);
        if task.is_none() {
            let inner = self.inner.clone();
            *task = Some(self.inner.runtime.spawn(inbound::learn_bot(inner)));
        }
        true
    }

    /// The agent's own bot user id, once `auth.test` gave it
    /// (`agentd/channels/slack.md`, "Inbound"): the identity text names it.
    #[must_use]
    pub fn bot(&self) -> Option<String> {
        self.inner.bot.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    /// Runs `fut` to its end on the runtime, from a sync caller: a tool
    /// thread or recovery, which may itself be inside the runtime.
    fn block<T: Send>(&self, fut: impl Future<Output = T> + Send) -> T {
        let rt = &self.inner.runtime;
        std::thread::scope(|s| match s.spawn(|| rt.block_on(fut)).join() {
            Ok(v) => v,
            Err(panic) => std::panic::resume_unwind(panic),
        })
    }
}

impl Drop for SlackChannel {
    fn drop(&mut self) {
        if let Some(task) = lock(&self.task).take() {
            task.abort();
        }
    }
}

impl Inner {
    fn now(&self) -> Timestamp {
        self.clock.now()
    }

    fn settings(&self) -> Settings {
        match self.settings.read() {
            Ok(s) => s.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    /// `e` of a call about `conversation`, with the fix.
    fn fail(&self, e: WebError, conversation: &str) -> AdapterError {
        let agent = &self.config.agent;
        AdapterError(match e {
            WebError::NoIntegration => format!(
                "no Slack integration for this VM. On the fleet VM, run daffy slack add {agent}."
            ),
            WebError::Slack(s) if s == "not_in_channel" => {
                format!("the bot is not in {conversation}. Ask the operator to invite @{agent}.")
            }
            WebError::Slack(s) if s == "channel_not_found" => format!(
                "Slack has no conversation {conversation} that the bot can see. Send to a conversation id (slack:C0123) or ask the operator to invite @{agent}."
            ),
            WebError::Slack(s) => format!("Slack answered {s} for {conversation}."),
            WebError::Transport(s) => format!("cannot reach Slack: {s}. Try again later."),
        })
    }

    /// The conversation id of `to` ("Addresses").
    async fn resolve(&self, to: &Address) -> Result<String, AdapterError> {
        let Some(detail) = to.detail() else {
            return Err(AdapterError(format!(
                "{to} names no conversation. Send to slack:C0123, slack:#name or slack:@U0123."
            )));
        };
        if let Some(user) = detail.strip_prefix('@') {
            let v = self.web.call("conversations.open", &[("users", user)]).await;
            let v = v.map_err(|e| self.fail(e, detail))?;
            return Ok(v["channel"]["id"].as_str().unwrap_or_default().to_owned());
        }
        let Some(name) = detail.strip_prefix('#') else { return Ok(detail.to_owned()) };
        if let Some(id) = self.names.get(name, self.now()) {
            return Ok(id);
        }
        let form = [
            ("types", "public_channel,private_channel"),
            ("exclude_archived", "true"),
            ("limit", "1000"),
        ];
        let all = self.web.list("conversations.list", &form, "channels").await;
        let now = self.now();
        for c in all.map_err(|e| self.fail(e, detail))? {
            if let (Some(n), Some(id)) = (c["name"].as_str(), c["id"].as_str()) {
                self.names.put(n, id.to_owned(), now);
            }
        }
        self.names.get(name, now).ok_or_else(|| {
            AdapterError(format!(
                "Slack has no conversation {detail} that the bot can see. Ask the operator to invite @{} to it.",
                self.config.agent
            ))
        })
    }

    /// Whether `operator` is a member of `conv` (P12, cached 60 s).
    async fn visible(&self, conv: &str, operator: &str) -> Result<bool, AdapterError> {
        if let Some(m) = self.members.get(conv, self.now()) {
            return Ok(m.contains(operator));
        }
        let form = [("channel", conv), ("limit", "1000")];
        let all = self.web.list("conversations.members", &form, "members").await;
        let members: BTreeSet<String> = all
            .map_err(|e| self.fail(e, conv))?
            .iter()
            .filter_map(|m| m.as_str().map(str::to_owned))
            .collect();
        let ok = members.contains(operator);
        self.members.put(conv, members, self.now());
        Ok(ok)
    }

    /// `chat.postMessage` of the text with the key, then the files of `msg`
    /// ("Outbound", "Files"): each is uploaded before the post, so that a
    /// bad file or a missing scope posts nothing, and shared right after
    /// it.
    async fn send(
        &self,
        to: &Address,
        msg: &Outgoing,
        key: &IdemKey,
    ) -> Result<SentId, AdapterError> {
        let Some(operator) = self.settings().operator else {
            return Err(AdapterError(
                "operator.slack is not set. The operator adds it to the definition.".into(),
            ));
        };
        let conv = self.resolve(to).await?;
        if !self.visible(&conv, &operator).await? {
            let named = to.detail().filter(|d| d.starts_with('#')).unwrap_or(&conv);
            return Err(AdapterError(format!(
                "{to} does not have the operator ({operator}) as a member. Agents post only where the operator can read. Ask the operator to join {named}."
            )));
        }
        let mut uploaded = Vec::new();
        for file in &msg.files {
            uploaded.push(self.upload(file, &conv).await?);
        }
        let metadata =
            json!({"event_type": "daffy_send", "event_payload": {"key": key.to_string()}});
        let metadata = metadata.to_string();
        let mut form =
            vec![("channel", conv.as_str()), ("text", msg.text.as_str()), ("metadata", &metadata)];
        if let Some(thread) = to.thread() {
            form.push(("thread_ts", thread));
        }
        let v = self.web.call("chat.postMessage", &form).await.map_err(|e| self.fail(e, &conv))?;
        let channel = v["channel"].as_str().unwrap_or(&conv);
        let id = SentId(format!("{channel}/{}", v["ts"].as_str().unwrap_or_default()));
        if !uploaded.is_empty() {
            self.share(&uploaded, channel, to.thread()).await.map_err(|e| {
                AdapterError(format!(
                    "posted the text as {}, but Slack did not share the files: {} Send the files again with a short text; do not resend the text.",
                    id.0,
                    self.fail_files(e, channel).0
                ))
            })?;
        }
        Ok(id)
    }

    /// The first two steps of Slack's external upload of `file`:
    /// `files.getUploadURLExternal`, then the bytes to its `upload_url`.
    /// Gives the file's `{id, title}`. The file is not shared yet: Slack
    /// shows no file that `files.completeUploadExternal` did not complete.
    async fn upload(&self, file: &Attachment, conv: &str) -> Result<Value, AdapterError> {
        let shown = file.path.display();
        let bytes = std::fs::read(&file.path)
            .map_err(|e| AdapterError(format!("cannot read {shown}: {e}. Nothing was posted.")))?;
        let length = bytes.len().to_string();
        let form = [("filename", file.name.as_str()), ("length", length.as_str())];
        let v = self.web.call("files.getUploadURLExternal", &form).await;
        let v = v.map_err(|e| self.fail_files(e, conv))?;
        let (Some(url), Some(id)) = (v["upload_url"].as_str(), v["file_id"].as_str()) else {
            return Err(AdapterError(
                "Slack gave no upload_url for the file. Try again later.".into(),
            ));
        };
        self.web.upload(url, &bytes).await.map_err(|e| {
            AdapterError(format!(
                "cannot upload {shown}: {} Nothing was posted.",
                self.fail(e, conv).0
            ))
        })?;
        Ok(json!({"id": id, "title": file.name}))
    }

    /// `files.completeUploadExternal`: shares the uploaded `files` in
    /// `channel`, in `thread` if the address has one, with no
    /// `initial_comment`: the text is the keyed post before it.
    async fn share(
        &self,
        files: &[Value],
        channel: &str,
        thread: Option<&str>,
    ) -> Result<(), WebError> {
        let files = Value::Array(files.to_vec()).to_string();
        let mut form = vec![("files", files.as_str()), ("channel_id", channel)];
        if let Some(thread) = thread {
            form.push(("thread_ts", thread));
        }
        self.web.call("files.completeUploadExternal", &form).await.map(drop)
    }

    /// `e` of a file call about `conversation`: a missing scope names
    /// `files:write`.
    fn fail_files(&self, e: WebError, conversation: &str) -> AdapterError {
        match e {
            WebError::Slack(s) if s == "missing_scope" => AdapterError(format!(
                "the Slack app lacks files:write; reinstall it at api.slack.com/apps (Install App). On the fleet VM, daffy slack add {} first updates its manifest.",
                self.config.agent
            )),
            e => self.fail(e, conversation),
        }
    }

    async fn verify(
        &self,
        to: &Address,
        key: &IdemKey,
        started: Option<Timestamp>,
    ) -> VerifyResult {
        let Ok(conv) = self.resolve(to).await else { return VerifyResult::CannotTell };
        let oldest = started.map(|t| {
            let ms = t.0.saturating_sub(i64::try_from(VERIFY_BEFORE.as_millis()).unwrap_or(0));
            format!("{}.{:03}000", ms.div_euclid(1000), ms.rem_euclid(1000))
        });
        let mut form = vec![("channel", conv.as_str()), ("include_all_metadata", "true")];
        form.push(("limit", "200"));
        if let Some(o) = &oldest {
            form.push(("oldest", o));
        }
        let method = match to.thread() {
            Some(thread) => {
                form.push(("ts", thread));
                "conversations.replies"
            }
            None => "conversations.history",
        };
        let Ok(messages) = self.web.list(method, &form, "messages").await else {
            return VerifyResult::CannotTell;
        };
        let key = key.to_string();
        let found = messages.iter().find(|m| m["metadata"]["event_payload"]["key"] == key.as_str());
        match found {
            Some(m) => VerifyResult::Happened(SentId(format!(
                "{conv}/{}",
                m["ts"].as_str().unwrap_or_default()
            ))),
            None => VerifyResult::NotHappened,
        }
    }

    /// The display name of `user`, or `None` when Slack cannot tell.
    async fn name(&self, user: &str) -> Option<String> {
        if let Some(n) = self.users.get(user, self.now()) {
            return Some(n);
        }
        let v = self.web.call("users.info", &[("user", user)]).await.ok()?;
        let u = &v["user"];
        let pick = |v: &Value| v.as_str().filter(|s| !s.is_empty()).map(str::to_owned);
        let n = pick(&u["profile"]["display_name"])
            .or_else(|| pick(&u["real_name"]))
            .or_else(|| pick(&u["name"]))?;
        self.users.put(user, n.clone(), self.now());
        Some(n)
    }
}

impl Channel for SlackChannel {
    fn family(&self) -> &'static str {
        FAMILY
    }

    fn start(&self, inbox: Arc<dyn InboxHandle>) -> Result<(), AdapterError> {
        if self.inbound(inbox) { Ok(()) } else { Err(AdapterError(NO_FLEETD.into())) }
    }

    fn send(&self, to: &Address, msg: &Outgoing, key: &IdemKey) -> Result<SentId, AdapterError> {
        self.block(self.inner.send(to, msg, key))
    }

    fn verify(&self, to: &Address, key: &IdemKey, started: Option<Timestamp>) -> VerifyResult {
        self.block(self.inner.verify(to, key, started))
    }

    fn meta_schema(&self) -> Value {
        meta_schema()
    }

    fn max_text(&self) -> usize {
        MAX_TEXT
    }

    /// Slack takes files: the external upload ("Outbound", "Files").
    fn files(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests;

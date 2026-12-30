//! The agent loop (`agentd/loop.md`): at each step boundary, the
//! pre-checks, then [`next`], then the action. [`Agent::tick`] is one
//! boundary; [`Agent::run`] ticks until a stop, and sleeps while idle or
//! paused.

mod act;
mod commands;
mod compact;
pub(crate) mod defined;
mod end;
mod facts;
mod idle;
pub(crate) mod jobs;
mod next;
pub(crate) mod quiet;
mod shared;
mod signal;
pub(crate) mod sync;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use daffy_core::channels::Router;
use daffy_core::compaction;
use daffy_core::inbox::{Inbox, InboxError};
use daffy_core::log::{DiskCheck, LogError, Outputs, Store};
use daffy_core::step::Sleep;
use daffy_core::{Clock, Seq};

use crate::channels::cli::CliChannel;
use crate::channels::slack::SlackChannel;
use crate::channels::web::WebChatChannel;
use crate::definition::{self, Env, Source};
use crate::files::Tracker;

pub use defined::{Defined, Effects, Model};
pub(crate) use end::Sub;
pub use facts::{Facts, LastStep};
pub use next::{Action, Now, next};
pub use shared::Shared;
pub(crate) use shared::{Current, lock};

/// The longest idle sleep: the loop looks at the definition file and the
/// clock at least this often (`agentd/startup.md`, "Definition source").
pub const POLL: Duration = Duration::from_secs(1);

/// A failure that stops the loop. agentd exits 1; the service manager
/// restarts it, and every start is a recovery.
#[derive(Debug, thiserror::Error)]
pub enum LoopError {
    #[error(transparent)]
    Log(#[from] LogError),
    #[error(transparent)]
    Inbox(#[from] InboxError),
    #[error(transparent)]
    Context(#[from] daffy_core::context::ContextError),
    /// The definition could not be put in effect (provider, zone).
    #[error("{0}")]
    Define(String),
    /// A subsession's result file could not be written.
    #[error("the result: {0}")]
    End(String),
}

/// What one tick did.
#[derive(Debug, Clone, PartialEq)]
pub enum Tick {
    /// Ran `next()`'s action.
    Did(Action),
    /// An `on_idle` hook gave `continue`: its `system` item wakes the agent.
    Continued,
    /// Idle or paused: wait for a wake.
    Wait,
    /// The stop is written.
    Stopped,
    /// A subsession wrote its result: the process exits.
    Ended,
}

/// One running agent: the loop's own half.
pub struct Agent {
    pub(crate) data: PathBuf,
    pub(crate) shared: Arc<Shared>,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) env: Env,
    pub(crate) now: Defined,
    pub(crate) model: Model,
    pub(crate) inbox: Inbox,
    pub(crate) outputs: Outputs,
    pub(crate) tracker: Arc<Tracker>,
    pub(crate) router: Arc<Router>,
    pub(crate) cli: Arc<CliChannel>,
    pub(crate) slack: Arc<SlackChannel>,
    pub(crate) web: Arc<WebChatChannel>,
    pub(crate) sleep: Arc<dyn Sleep>,
    pub(crate) disk: DiskCheck,
    /// Who runs tool effects and the units they start, for each new
    /// definition.
    pub(crate) effects: defined::Effects,
    /// What `codemode` and `search_tools` reach, for each new definition.
    pub(crate) codemode: crate::codemode::Reach,
    /// The last step before which the `on_idle` hooks ran: they run once
    /// per idle, not at each wake.
    #[expect(clippy::option_option, reason = "not idled yet, or idled after no step / a step")]
    pub(crate) idled_after: Option<Option<Seq>>,
    /// The version of a definition file that is not valid and was alerted.
    pub(crate) rejected: Option<String>,
    /// What an idle tick with nothing new skips.
    pub(crate) quiet: quiet::Quiet,
    /// A subsession's end; `None` for an agent.
    pub(crate) subsession: Option<Sub>,
    /// Held for the life of the process (`agentd/startup.md` step 1).
    pub(crate) _lock: daffy_core::log::Lock,
}

impl Agent {
    /// The writer, shared with the channels and the control socket.
    #[must_use]
    pub fn shared(&self) -> &Arc<Shared> {
        &self.shared
    }

    /// The writer's store. Hold it only briefly.
    pub fn store(&self) -> std::sync::MutexGuard<'_, Store> {
        lock(&self.shared.store)
    }

    /// The shared writer.
    #[must_use]
    pub fn writer(&self) -> Arc<Mutex<Store>> {
        self.shared.store.clone()
    }

    /// The version of the definition in effect.
    #[must_use]
    pub fn version(&self) -> &str {
        &self.now.loaded.version
    }

    /// Runs until a stop. Each wait ends at a wake (item, control op, stop),
    /// the next timer, or [`POLL`].
    ///
    /// # Errors
    ///
    /// A failure of the log, the inbox or the context: agentd exits 1.
    pub async fn run(&mut self) -> Result<(), LoopError> {
        loop {
            match self.tick().await? {
                Tick::Stopped | Tick::Ended => return Ok(()),
                Tick::Wait => self.wait().await?,
                Tick::Did(_) | Tick::Continued => {}
            }
        }
    }

    /// One step boundary: a stop, the pre-checks, `next()` and its action.
    ///
    /// # Errors
    ///
    /// As [`Agent::run`].
    pub async fn tick(&mut self) -> Result<Tick, LoopError> {
        if self.shared.stopping() {
            self.shared.finish_stop();
            return Ok(Tick::Stopped);
        }
        let file = self.boundary()?;
        self.identity();
        let seq = self.store().last_seq()?;
        if self.still_idle(seq, file.as_deref())? {
            return Ok(Tick::Wait);
        }
        let action = {
            let store = self.store();
            next(&store, &self.next_now(file.as_deref()))?
        };
        let idle = action == Action::GoIdle;
        if let Some(end) = self.end(&action).await? {
            return Ok(end);
        }
        let tick = self.act(action).await?;
        self.cli.committed();
        self.keep_idle(idle && tick == Tick::Wait, seq, file.as_deref())?;
        Ok(tick)
    }

    /// Whether this tick reads what the last tick read that went idle and
    /// wrote nothing, and no item or ambient wake is due: `next()` would
    /// give `GoIdle` again and `go_idle` would wait, so the tick waits
    /// without them (daffy-4f8a23).
    fn still_idle(&self, seq: Seq, file: Option<&str>) -> Result<bool, LoopError> {
        let now = self.next_now(file);
        if !self.quiet.idle(seq, &now) {
            return Ok(false);
        }
        let ambient = now.def.channels.ambient_wake;
        Ok(!daffy_core::inbox::should_wake(&self.store(), ambient, now.at)?)
    }

    /// Keeps what this tick read when it went idle (`idle`: `GoIdle`
    /// waited) and wrote nothing after the log was at `seq`.
    fn keep_idle(&mut self, idle: bool, seq: Seq, file: Option<&str>) -> Result<(), LoopError> {
        let still = idle && self.store().last_seq()? == seq;
        let kept = if still { quiet::Idle::of(seq, &self.next_now(file)) } else { None };
        self.quiet.set_idle(kept);
        Ok(())
    }

    /// Before `next()`: `files::check()`, `inbox::fire_due(now)`,
    /// `log::check_disk()`, and a read of the definition file. Returns the
    /// file's version when it is valid. A file that is not valid raises
    /// `definition_invalid` once per version. A subsession has no file: it
    /// runs on its job's definition to its end. The file is read again only
    /// when its stamp changed or it holds another version than the one in
    /// effect ([`quiet`]).
    fn boundary(&mut self) -> Result<Option<String>, LoopError> {
        let now = self.clock.now();
        let (tracker, inbox) = (&self.tracker, &self.inbox);
        let (def, hooks) = (&self.now.loaded.def, &self.now.hooks);
        let mut store = lock(&self.shared.store);
        tracker.check_store(&mut store)?;
        inbox.fire_due(&mut store, def, hooks, now)?;
        let mut lines = Vec::new();
        let disk = self.disk.run(&mut store, &mut lines);
        drop(store);
        self.lines(&lines);
        if let Err(e) = disk {
            (self.shared.stderr)(&format!("agentd: check_disk failed: {e}"));
        }
        if self.subsession.is_some() {
            return Ok(None);
        }
        let stamp = quiet::Stamp::of(&self.data.join(definition::FILE));
        if let Some(kept) = self.quiet.kept(stamp, &self.now.loaded.version) {
            return Ok(kept.file.clone());
        }
        let (read, file) = self.read_file()?;
        self.quiet.keep(stamp, &read, &self.now.loaded.version, file.clone());
        Ok(file)
    }

    /// A read of the definition file: its version, and that version when
    /// the file is valid.
    fn read_file(&mut self) -> Result<(String, Option<String>), LoopError> {
        let name = self.now.loaded.def.name.clone();
        match definition::read(&self.data, Some(&name), &self.env) {
            Source::Valid(l) => Ok((l.version.clone(), Some(l.version))),
            Source::Invalid { version, .. } if version == self.now.loaded.version => {
                Ok((version, None))
            }
            Source::Invalid { version, errors } => {
                if self.rejected.as_deref() != Some(&version) {
                    let alert = daffy_core::log::payloads::AlertRaised::definition_invalid(
                        &self.now.loaded.version,
                        &errors,
                    );
                    self.shared.write(|s| s.transaction(|tx| tx.raise(&alert)))?;
                    (self.shared.stderr)(&alert.line());
                    self.rejected = Some(version.clone());
                }
                Ok((version, None))
            }
        }
    }

    /// Renders the identity text again when the Slack adapter has learned
    /// its bot user id since: the next compaction stores it
    /// (`core/context.md`, "Prefix source").
    fn identity(&mut self) {
        let text = compaction::identity(&self.now.loaded.def, self.slack.bot().as_deref());
        if text != self.now.prefix.identity {
            self.now.prefix.identity = text;
            self.shared.set_current(self.now.current());
        }
    }

    /// What `next()` reads besides the log; `file` is the version of a
    /// valid definition file.
    pub(crate) fn next_now<'a>(&'a self, file: Option<&'a str>) -> Now<'a> {
        Now {
            def: &self.now.loaded.def,
            loaded: &self.now.loaded.version,
            file,
            prefix: &self.now.prefix,
            operator: self.shared.compact_requested(),
            at: self.clock.now(),
            procedure: self.subsession.as_ref().is_some_and(|s| s.ending.procedure),
        }
    }

    /// Writes captured stderr lines to the sink.
    fn lines(&self, bytes: &[u8]) {
        for line in String::from_utf8_lossy(bytes).lines() {
            (self.shared.stderr)(line);
        }
    }
}

#[cfg(test)]
mod tests;

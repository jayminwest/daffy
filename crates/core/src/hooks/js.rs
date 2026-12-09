//! JS hooks (`core/hooks.md`, "JS hooks"): a hook table with `js` runs
//! its source in the plug-in sandbox (`core/harness.md`) on the input a
//! `cmd` hook reads on stdin, and returns the object a `cmd` hook writes
//! on stdout. Every `PluginError` is a hook error: the hook's `on_error`.

use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use super::run::{Reply, parse};
use super::{HookPoint, Hooks, Subject};
use crate::definition::Hook;
use crate::failpoint;
use crate::plugin::{self, ErrorKind, PluginError, PluginRun, Ran};

/// The sandbox of a [`Hooks`]' JS hooks and `plugins.memory_max`.
#[derive(Clone)]
pub(super) struct Plugins {
    pub runtime: Arc<dyn plugin::Runtime>,
    pub memory_max: u64,
}

impl Default for Plugins {
    fn default() -> Self {
        Self { runtime: Arc::new(NoRuntime), memory_max: 64 << 20 }
    }
}

/// The runtime of a `Hooks` built without one: every JS hook fails
/// `runtime`, so its `on_error` applies.
struct NoRuntime;

impl plugin::Runtime for NoRuntime {
    fn run(&self, source: &str, _: &Value, _: Duration, _: u64) -> Ran {
        Ran {
            output: Err(PluginError::new(ErrorKind::Runtime, "this binary runs no JS plug-ins")),
            run: PluginRun {
                source: plugin::source_hash(source),
                runtime: "none".into(),
                logs: String::new(),
                duration_ms: 0,
            },
        }
    }
}

impl Hooks {
    /// Runs JS hooks in `runtime` with `memory_max` bytes each
    /// (`plugins.memory_max`). Without it a JS hook fails `runtime`.
    #[must_use]
    pub fn with_plugins(mut self, runtime: Arc<dyn plugin::Runtime>, memory_max: u64) -> Self {
        self.plugins = Plugins { runtime, memory_max };
        self
    }

    /// Asks `hook` at `point`: its reply or the error text, and the
    /// plug-in's run for a JS hook.
    pub(super) fn ask(
        &self,
        point: HookPoint,
        hook: &Hook,
        subject: &Subject,
    ) -> (Result<Reply, String>, Option<PluginRun>) {
        let input = self.input(point, subject);
        let Some(source) = &hook.js else {
            let stdin = input.to_string().into_bytes();
            let reply = self.call(point, hook, &stdin).and_then(|out| parse(point, subject, &out));
            return (reply, None);
        };
        failpoint::hit(failpoint::BEFORE_PLUGIN);
        let ran = self.plugins.runtime.run(source, &input, hook.timeout, self.plugins.memory_max);
        failpoint::hit(failpoint::AFTER_PLUGIN);
        let reply = ran.output.and_then(|value| {
            let out = serde_json::to_vec(&value).unwrap_or_default();
            parse(point, subject, &out).map_err(|e| {
                let e = e.strip_prefix("bad JSON: ").unwrap_or(&e);
                PluginError::new(ErrorKind::BadOutput, e)
            })
        });
        (reply.map_err(|e| e.to_string()), Some(ran.run))
    }
}

//! The timer tools `set_timer`, `cancel_timer` and `list_timers`
//! (`core/tools.md`). A tool reaches the log only through a [`TimerBook`].

use std::sync::{Arc, Mutex};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::log::payloads::TimerSet;
use crate::log::{LogError, Store};
use crate::timefmt::{Zone, both};
use crate::tools::{EffectPolicy, Output, Registry, StepCtx, Tool, ToolDef, ToolError};
use crate::units::parse_duration;
use crate::{Seq, Timestamp};

use super::envelope::timers_block;
use super::tables::{Timer, pending_timers, timer};
use super::{Cancel, Result, cancel_timer, set_timer};

/// What the timer tools need from agentd: the log's timers and the
/// definition's `timezone`.
pub trait TimerBook: Send + Sync {
    /// [`set_timer`]; returns the timer as stored (a rerun gets the first).
    ///
    /// # Errors
    ///
    /// Log failures.
    fn set(&self, step_id: Seq, timer: TimerSet) -> Result<Timer>;

    /// [`cancel_timer`].
    ///
    /// # Errors
    ///
    /// As [`cancel_timer`].
    fn cancel(&self, timer: Seq, reason: &str) -> Result<Cancel>;

    /// Every pending timer, earliest first.
    ///
    /// # Errors
    ///
    /// Log failures.
    fn pending(&self) -> Result<Vec<Timer>>;

    /// The zone of the loaded definition.
    fn zone(&self) -> Zone;
}

/// A [`TimerBook`] over a shared [`Store`].
pub struct Book {
    store: Arc<Mutex<Store>>,
    zone: Zone,
}

impl Book {
    /// The timers of `store`, shown in `zone`.
    #[must_use]
    pub fn new(store: Arc<Mutex<Store>>, zone: Zone) -> Self {
        Self { store, zone }
    }

    fn with<T>(&self, f: impl FnOnce(&mut Store) -> Result<T>) -> Result<T> {
        let mut store = self
            .store
            .lock()
            .map_err(|_| LogError::Storage { detail: "the store lock is poisoned".into() })?;
        f(&mut store)
    }
}

impl TimerBook for Book {
    fn set(&self, step_id: Seq, t: TimerSet) -> Result<Timer> {
        self.with(|store| {
            let seq = set_timer(store, step_id, t)?;
            timer(store.db(), seq)?.ok_or_else(|| {
                LogError::Storage { detail: format!("timer {seq} has no row") }.into()
            })
        })
    }

    fn cancel(&self, t: Seq, reason: &str) -> Result<Cancel> {
        self.with(|store| cancel_timer(store, t, reason))
    }

    fn pending(&self) -> Result<Vec<Timer>> {
        self.with(|store| Ok(pending_timers(store.db())?))
    }

    fn zone(&self) -> Zone {
        self.zone.clone()
    }
}

/// Adds `set_timer`, `cancel_timer` and `list_timers` over `book`.
///
/// # Errors
///
/// As [`Registry::add`]: a tool of the same name is already there.
pub fn add_tools(registry: &mut Registry, book: &Arc<dyn TimerBook>) -> crate::Result<()> {
    registry.add(Box::new(SetTimer(book.clone())))?;
    registry.add(Box::new(CancelTimer(book.clone())))?;
    registry.add(Box::new(ListTimers(book.clone())))
}

fn fail(e: &impl ToString) -> ToolError {
    ToolError(e.to_string())
}

fn input<T: serde::de::DeserializeOwned>(v: &Value) -> std::result::Result<T, ToolError> {
    T::deserialize(v).map_err(|e| ToolError(format!("input: {e}")))
}

/// `set_timer`. Policy: Rerun (one timer per step).
pub struct SetTimer(pub Arc<dyn TimerBook>);

#[derive(Deserialize)]
struct SetInput {
    at: Option<String>,
    #[serde(rename = "in")]
    after: Option<String>,
    reason: String,
    repeat: Option<String>,
}

/// `at` as RFC 3339, or `YYYY-MM-DD HH:MM` in `zone`.
fn parse_at(at: &str, zone: &Zone) -> Option<Timestamp> {
    if let Ok(ts) = at.parse::<jiff::Timestamp>() {
        return Some(Timestamp(ts.as_millisecond()));
    }
    zone.parse_local(at)
}

impl Tool for SetTimer {
    fn def(&self) -> ToolDef {
        ToolDef {
            name: "set_timer".into(),
            description: "Set a timer. When it fires, its reason arrives in your inbox. Give \
                          either at (RFC 3339, or YYYY-MM-DD HH:MM in your time zone) or in (a \
                          duration: 90m, 2h, 1d). repeat (a duration) makes it fire again; whole \
                          days keep the same local time."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "at": {"type": "string", "description": "When it fires: RFC 3339, or YYYY-MM-DD HH:MM in your time zone."},
                    "in": {"type": "string", "description": "When it fires, from now: 90m, 2h, 1d."},
                    "reason": {"type": "string", "description": "Why: shown to you when it fires."},
                    "repeat": {"type": "string", "description": "Fire again every this long: 1d, 12h."}
                },
                "required": ["reason"],
                "additionalProperties": false
            }),
            policy: EffectPolicy::Rerun,
            background: false,
        }
    }

    fn run(&self, v: &Value, ctx: &StepCtx<'_>) -> std::result::Result<Output, ToolError> {
        let i: SetInput = input(v)?;
        let (now, zone) = (ctx.clock.now(), self.0.zone());
        let fire_at = match (i.at.as_deref(), i.after.as_deref()) {
            (Some(at), None) => parse_at(at, &zone).ok_or_else(|| {
                fail(&format!(
                    "at {at:?} is not RFC 3339 or YYYY-MM-DD HH:MM. Example: 2026-10-26 09:00"
                ))
            })?,
            (None, Some(d)) => now.saturating_add(parse_duration(d).map_err(|e| fail(&e))?),
            _ => return Err(fail(&"give exactly one of at or in")),
        };
        if fire_at < now {
            return Err(fail(&format!(
                "{} is in the past. Now is {}.",
                both(fire_at, now, &zone),
                both(now, now, &zone)
            )));
        }
        if let Some(r) = i.repeat.as_deref()
            && parse_duration(r).map_err(|e| fail(&e))?.is_zero()
        {
            return Err(fail(&"repeat must be longer than 0s. Example: 1d"));
        }
        let t = self
            .0
            .set(ctx.step_id, TimerSet { fire_at, repeat: i.repeat, reason: i.reason })
            .map_err(|e| fail(&e))?;
        Ok(Output::text(format!("timer {} fires {}", t.seq, both(t.fire_at, now, &zone))))
    }
}

/// `cancel_timer`. Policy: Rerun (a second cancel changes nothing).
pub struct CancelTimer(pub Arc<dyn TimerBook>);

#[derive(Deserialize)]
struct CancelInput {
    timer: u64,
    reason: String,
}

impl Tool for CancelTimer {
    fn def(&self) -> ToolDef {
        ToolDef {
            name: "cancel_timer".into(),
            description: "Cancel a pending timer by its id.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "timer": {"type": "integer", "minimum": 1, "description": "The timer's id."},
                    "reason": {"type": "string", "description": "Why you cancel it."}
                },
                "required": ["timer", "reason"],
                "additionalProperties": false
            }),
            policy: EffectPolicy::Rerun,
            background: false,
        }
    }

    fn run(&self, v: &Value, _ctx: &StepCtx<'_>) -> std::result::Result<Output, ToolError> {
        let i: CancelInput = input(v)?;
        let id = Seq(i.timer);
        let text = match self.0.cancel(id, &i.reason).map_err(|e| fail(&e))? {
            Cancel::Cancelled => format!("cancelled timer {id}"),
            Cancel::Already(status) => format!("timer {id} is already {}", status.as_str()),
        };
        Ok(Output::text(text))
    }
}

/// `list_timers`. Policy: Rerun.
pub struct ListTimers(pub Arc<dyn TimerBook>);

impl Tool for ListTimers {
    fn def(&self) -> ToolDef {
        ToolDef {
            name: "list_timers".into(),
            description: "List your pending timers.".into(),
            input_schema: json!({"type": "object", "properties": {}, "additionalProperties": false}),
            policy: EffectPolicy::Rerun,
            background: false,
        }
    }

    fn run(&self, _v: &Value, ctx: &StepCtx<'_>) -> std::result::Result<Output, ToolError> {
        let timers = self.0.pending().map_err(|e| fail(&e))?;
        let block = timers_block(&timers, ctx.clock.now(), &self.0.zone());
        Ok(Output::text(if block.is_empty() { "no pending timers".into() } else { block }))
    }
}

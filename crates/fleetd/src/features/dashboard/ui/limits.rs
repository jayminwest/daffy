//! What the builders read from the request they render (`fleetd/
//! dashboard-design.md`, "Settings"; `fleetd/auth.md`, "Writes"): the
//! fleet's `dashboard.clamp_lines` and `dashboard.json_collapse`, and
//! whether the operator may write. A builder takes neither from its page;
//! the request that renders a page runs in [`scope`] of them, and
//! [`current`] reads them there. Work the request hands to another thread
//! or task takes them along: the dashboard's `blocking` and [`spawn`] (the
//! raw calls are disallowed in the dashboard). Outside a scope (a
//! builder's unit test) the defaults hold, and the operator may write.

use std::future::Future;

use crate::Settings;

/// The settings of the builders, and the request's permission to write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Limits {
    /// `dashboard.clamp_lines`: the lines of a prose value shown before
    /// `show all` (a code value's: four times as many).
    pub clamp_lines: usize,
    /// `dashboard.json_collapse`: a JSON value whose rendering is larger
    /// than this many bytes is closed.
    pub json_collapse: usize,
    /// The operator is read-only (`fleetd/auth.md`, "Writes"): no builder
    /// draws an action form or a write button.
    pub read_only: bool,
}

impl Default for Limits {
    fn default() -> Self {
        Self { clamp_lines: 12, json_collapse: 1024, read_only: false }
    }
}

impl Limits {
    /// The fleet's `settings`, for an operator who may write.
    pub fn of(settings: &Settings) -> Self {
        Self {
            clamp_lines: settings.clamp_lines as usize,
            json_collapse: usize::try_from(settings.json_collapse.bytes()).unwrap_or(usize::MAX),
            read_only: false,
        }
    }

    /// `self` for a read-only operator, or for one who may write.
    #[must_use]
    pub fn read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }

    /// The lines of a prose value in a data table before `show all`: a
    /// third of `clamp_lines`, so that a page of `dashboard.page_rows`
    /// messages stays under ten screens; at least one.
    pub fn cell_lines(self) -> usize {
        (self.clamp_lines / 3).max(1)
    }
}

tokio::task_local! {
    static LIMITS: Limits;
}

/// The limits of the request being rendered; the defaults outside one.
pub(crate) fn current() -> Limits {
    LIMITS.try_with(|l| *l).unwrap_or_default()
}

/// Whether the request being rendered may write: `false` for a read-only
/// operator, whose pages draw no action form (`fleetd/auth.md`, "Writes").
pub(crate) fn writes() -> bool {
    !current().read_only
}

/// `f` with `limits` as [`current`].
pub(crate) async fn scope<F: Future>(limits: Limits, f: F) -> F::Output {
    LIMITS.scope(limits, f).await
}

/// `f`, to run on another task, with the current limits.
fn inherit<F: Future>(f: F) -> impl Future<Output = F::Output> {
    LIMITS.scope(current(), f)
}

/// [`tokio::spawn`] of `f` with the current limits.
pub(crate) fn spawn<F>(f: F) -> tokio::task::JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    #[expect(clippy::disallowed_methods, reason = "the one call, with the limits inherited")]
    tokio::spawn(inherit(f))
}

/// `f`, to run on another thread, with the current limits.
pub(crate) fn carry<T>(f: impl FnOnce() -> T) -> impl FnOnce() -> T {
    let limits = current();
    move || LIMITS.sync_scope(limits, f)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_scope_sets_the_limits_and_work_handed_on_keeps_them() {
        assert_eq!(current(), Limits::default());
        let set = Limits { clamp_lines: 3, json_collapse: 10, read_only: true };
        let (inner, task, thread) = scope(set, async {
            let task = spawn(async { current() });
            let thread = crate::features::dashboard::blocking(|| Ok(current()));
            (current(), task.await.unwrap(), thread.await.unwrap())
        })
        .await;
        assert_eq!((inner, task, thread), (set, set, set));
        assert_eq!(current(), Limits::default());
        assert_eq!(set.cell_lines(), 1);
        assert_eq!(Limits::default().cell_lines(), 4);
        // The permission to write goes with the limits; a read-only
        // operator has none.
        assert!(writes());
        scope(set, async { assert!(!writes()) }).await;
        assert!(writes());
    }
}

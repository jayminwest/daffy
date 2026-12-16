//! tasks, planned in fern.
//!
//! Issue in, PR out. A person asks for one piece of work, through an app that uses daffy as its
//! backend, and gets a pull request back. Who may ask is in `plans/self-hosted`

use fern_macros::open;

mod delegated;

// ----------------------------------------------------------------
// decided
// ----------------------------------------------------------------

/// What someone can dispatch
///
/// 2026-12-16: daffy is more than durable agents
pub enum Work {
    /// A conversation with an agent that lives on
    Agent,
    /// A procedure the team wrote
    Procedure,
    /// One issue in, one PR out, then its machine is gone
    Task,
}

// ----------------------------------------------------------------
// placeholders
// ----------------------------------------------------------------

/// What was asked, for which repo, by whom
pub struct Ask;
/// A task that daffy took on
pub struct Task;
/// Where a task is now, and its PR once it has one
pub struct Progress;
/// Why daffy didn't do what was asked
pub struct Refused;

// ----------------------------------------------------------------
// open
// ----------------------------------------------------------------

open! {
    /// Is a task a procedure run underneath?
    ///     procedures have a machine per pass, input, budgets, retries and a cap already
    decision built_on;

    /// Take on a task
    pub fn dispatch(ask: Ask) -> Result<Task, Refused>;

    /// Where is this task?
    pub fn progress(task: &Task) -> Progress;

    /// Stop a task. What happens to the work it already did?
    pub fn cancel(task: &Task) -> Result<(), Refused>;

    /// How does a task's machine push code?
    ///     a procedure's machine has no git relay today
    decision git_push;

    /// What keeps a checkout for the whole task?
    ///     today each agent call's workdir is removed when the call ends
    decision workspace;

    /// What happens to work that was not pushed when the machine goes away?
    ///
    /// warren:
    ///     lost finished work this way
    decision unpushed_work;
}

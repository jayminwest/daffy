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

// -- Tier 3 from a digest --
//
// 2026-12-29: a task arrives two ways: a person asks through an app, or a digest finds a regression
// (`plans/factory`, Tier 3, `Work::Code`) and asks on the app's behalf. Both are one issue in and
// one PR out. A digest's task reports to the app's replica and never to an agent, so a chain of
// wakes ends

/// Where a task came from
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Origin {
    /// A person, through an app that uses daffy as its backend
    Person,
    /// A digest's finding, on the app's behalf
    Digest,
}

/// A digest's finding, as a task's input: the app, the release, and what the digest read
pub struct Finding;

/// What a task is about, so a second one for the same release is refused
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct About;

/// A task's place in a chain of wakes
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Chain {
    /// How many wakes from a person's ask. A person's ask is 0
    pub depth: u8,
    pub about: About,
}

/// Deepest chain that still dispatches. Past it, a person decides (`plans/factory`, `MAX_DEPTH`)
pub const MAX_CHAIN: u8 = 3;

/// Why a digest's finding starts no task
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NotTaken {
    /// A task for this app and release is in flight already
    AlreadyRunning,
    /// The chain is at `MAX_CHAIN`
    TooDeep,
}

/// The whole rule for a task a digest starts. `Ok`: the chain the new task runs in
pub fn from_finding(chain: Chain, running: Option<About>) -> Result<Chain, NotTaken> {
    if running == Some(chain.about) {
        return Err(NotTaken::AlreadyRunning);
    }
    if chain.depth >= MAX_CHAIN {
        return Err(NotTaken::TooDeep);
    }
    Ok(Chain { depth: chain.depth.saturating_add(1), about: chain.about })
}

/// Who a finished task tells
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Reporter {
    /// The person who asked, in the app's own conversation
    Person,
    /// The app's replica, as an `app_event` the next digest reads (`plans/self-hosted`)
    Replica,
}

/// A digest's task never wakes an agent directly: it writes an event
pub fn reports_to(origin: Origin) -> Reporter {
    match origin {
        Origin::Person => Reporter::Person,
        Origin::Digest => Reporter::Replica,
    }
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

    // -- A digest's task ---------------------------------------------------

    /// Take on the work a digest found
    ///     `from_finding` first, so an hourly digest makes one task per release, not one an hour
    pub fn dispatch_finding(found: Finding, chain: Chain) -> Result<Task, NotTaken>;

    /// Who may stop a task that no person asked for?
    ///     proposed: the operator, and the app's own ceiling (`plans/self-hosted`, `Ceiling::Work`)
    decision cancel_digest_task;

    /// Does a digest's task report to the app's replica or to the operator?
    ///     proposed: the replica, as an `app_event`, so the next digest reads it and the operator
    ///     sees it on the dashboard
    decision digest_report;
}

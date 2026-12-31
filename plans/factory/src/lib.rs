//! factory, planned in fern.
//!
//! How daffy takes a task on a repo and delivers a branch worth merging.

use fern_macros::open;

mod delegated;

// ----------------------------------------------------------------
// decided
// ----------------------------------------------------------------

/// The kinds of work daffy runs
///
/// 2026-12-15: Durable agents are one tool for one job, we don't want them for everything. Code
/// delivery is one job among many but daffy has to do it incredibly well, so checkout, commit and
/// push are a native part of daffy and not something each procedure builds for itself.
///
/// Only daffy's own harness runs the work. No adapters for Claude Code, Pi or others
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Work {
    /// A durable agent that owns something and remembers (a PM, an on-call)
    Ownership,
    /// A procedure run that ends with a value (triage, review, a report)
    Answer,
    /// A procedure run that ends with a branch
    Code,
}

// -- Automated SDLC --
//
// 2026-12-29: a scheduled digest reads an app's replica, compares one release with the one before
// it, and answers or fixes. The digest is a procedure on a timer trigger (`spec/core/procedure.md`)
// that returns a `Finding`. Each wake is one deeper than its cause and the depth is capped, so two
// agents cannot wake each other for ever

/// The three tiers. Each includes the one before it
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Tier {
    /// A scheduled digest reads an app's replica and reports. No machine, no work
    Observe,
    /// A procedure run that ends with a value (a triage, a review, an answer)
    Answer,
    /// A procedure run that ends with a branch
    Code,
}

/// What one release of an app says against the one before it, from the app's `verify_release`
/// events (`plans/self-hosted`, `AppEvent`)
pub struct VerifyRelease {
    /// The app's release these events are about (`vN+1`)
    pub version: String,
    /// The one before it (`vN`). `None`: the app's first release
    pub before: Option<String>,
    /// `false`: the app has not finished verifying this release
    pub complete: bool,
    pub checks: Checks,
}

/// What the app's own checks said for one release
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Checks {
    pub passed: u32,
    pub failed: u32,
    /// How many of `failed` failed on the release before too. Not a regression
    pub failed_before: u32,
    pub skipped: u32,
}

/// What a digest found
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Finding {
    /// Nothing regressed, or the release is not verified yet
    Nothing,
    /// A number moved and a person needs it read
    Question,
    /// A check that passed on `vN` fails on `vN+1`
    Regression,
}

/// The whole rule for one release
pub fn finding(release: &VerifyRelease) -> Finding {
    if !release.complete {
        return Finding::Nothing;
    }
    let regressed = release.checks.failed.saturating_sub(release.checks.failed_before);
    if regressed == 0 {
        return Finding::Nothing;
    }
    match release.before {
        // Nothing to compare with, so a person reads it
        None => Finding::Question,
        Some(_) => Finding::Regression,
    }
}

/// `None`: report only. A question is a procedure run, a regression is a branch
pub fn tier(found: Finding) -> Option<Tier> {
    match found {
        Finding::Nothing => None,
        Finding::Question => Some(Tier::Answer),
        Finding::Regression => Some(Tier::Code),
    }
}

/// The work a tier runs. `Observe` runs none
pub fn work(tier: Tier) -> Option<Work> {
    match tier {
        Tier::Observe => None,
        Tier::Answer => Some(Work::Answer),
        Tier::Code => Some(Work::Code),
    }
}

/// How many wakes from the ask that started the chain. A person's ask is 0
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct Depth(pub u8);

/// The deepest depth that still dispatches work. Deeper findings go to the operator
pub const MAX_DEPTH: Depth = Depth(3);

/// What a wake answers: the event or task that caused it, and how deep it is
///
/// Built from an `app_event`'s `causation` (`plans/self-hosted`), so a digest never invents one
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Cause {
    pub from: Option<Seq>,
    pub depth: Depth,
}

/// What the fleet already has for this app
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Waiting {
    /// A wake for this app that has not run yet
    pub deferred: Option<Time>,
}

/// The log's `WakeVerdict`, decided by a digest instead of an inbox item (`core/inbox.md`)
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Wake {
    /// Dispatch now
    Wake,
    /// Join the wake already waiting: one per window, not one per finding
    Defer,
    /// Report to the operator and dispatch nothing
    Drop,
}

/// The whole rule for a digest's wake
pub fn wake(found: Finding, cause: Cause, waiting: Waiting) -> Wake {
    if matches!(found, Finding::Nothing) {
        return Wake::Drop;
    }
    if cause.depth >= MAX_DEPTH {
        return Wake::Drop;
    }
    if waiting.deferred.is_some() {
        return Wake::Defer;
    }
    Wake::Wake
}

/// The cause of the work a wake starts: one deeper than its own
pub fn caused_by(cause: Cause) -> Cause {
    Cause { from: cause.from, depth: Depth(cause.depth.0.saturating_add(1)) }
}

// ----------------------------------------------------------------
// placeholders
// ----------------------------------------------------------------

/// A repo the operator granted to a procedure
pub struct Repo;
/// One commit, by its sha
pub struct Commit;
/// One agent call of one run
pub struct Call;
/// A checkout on a run's machine
pub struct Workspace;
/// What the repo's own checks said
pub struct Verdict;
/// Why it did not happen
pub struct Refused;
/// A position in a log
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct Seq;
/// When something happens
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Time;

// ----------------------------------------------------------------
// open
// ----------------------------------------------------------------

open! {
    // -- The path of one change --------------------------------------------

    /// Give a call a checkout of the repo at a commit
    ///
    /// proposed:
    ///     each call starts from the commit the last one ended on
    ///     the commit is in the journal, so nothing depends on the disk
    pub fn checkout(repo: &Repo, at: &Commit) -> Result<Workspace, Refused>;

    /// Run the repo's own checks on a checkout
    ///
    /// proposed:
    ///     daffy runs them, the agent's word that they passed is not enough
    pub fn check(workspace: &Workspace) -> Result<Verdict, Refused>;

    /// Save a call's commits outside the machine
    ///
    /// proposed:
    ///     daffy pushes, not the agent, to a branch that belongs to the run and the call
    ///     a lost call that runs again replaces its own branch, so a second push is harmless
    pub fn save(call: &Call, workspace: &Workspace) -> Result<Commit, Refused>;

    // -- Not yet a signature -----------------------------------------------

    /// Where do a repo's tools come from (compilers, services, caches)?
    ///     the repo's flake? an image per repo?
    decision environment;

    /// What must be true before a PR opens?
    ///     checks pass? a second agent reviewed it?
    decision ready;

    /// Who answers a red CI or a review comment after the PR is open?
    ///     a new run on the same branch? what starts it, with no GitHub webhook today (K9)?
    decision follow_through;

    /// A call is lost an hour in. Is its work gone, or is it saved as it goes?
    decision lost_work;

    // -- Automated SDLC ----------------------------------------------------

    /// What does a `verify_release` event hold?
    ///     proposed: an `app_event` with `event_type` `verify_release`, a `thread` of the release,
    ///     and `data` with the app's own checks
    decision verify_release_shape;

    /// Does a regression start a branch with no person asking, or does a person approve first?
    ///     proposed: a branch, when the app's ceiling is `Work` and the app's repo was granted to
    ///     the procedure; everything else is answered, not coded
    decision code_on_regression;

    /// How long does a `Wake::Defer` wait?
    ///     proposed: the digest's own period, so a burst of findings is one wake per window
    decision defer_window;

    /// Past `MAX_DEPTH`, who reads the finding?
    ///     proposed: the operator, as a `system` item (`core/inbox.md`), never another agent
    decision at_the_cap;
}

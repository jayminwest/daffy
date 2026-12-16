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
}

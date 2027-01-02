//! What a backend can do in a given [`crate::scope::Scope`].
//!
//! `Backend::capabilities(scope)` (or `BackendKind::capabilities(scope)` without
//! a client, read by `App::capabilities()`) returns these bitflags from one
//! table per backend (`glab::capabilities`, `gh::capabilities`).
//!
//! * `Tab::listing_capability` names the flag a tab's list takes, and
//!   `Tab::is_listable_with(caps)` decides whether it is fetched
//!   (`fetch::spawn_refresh_active_tab`, `refresh_tab`, pipeline jobs prefetch)
//!   and whether its render function draws the group-scope placeholder
//!   (`group_scope_unavailable`) instead of a list.
//! * On a tab that cannot be listed only `keymap::UNLISTED_TAB_ACTIONS` act;
//!   `Place::offers` leaves out every other tab action, which frees its key.
//! * In a GitLab group only Milestones (`LIST_MILESTONES`) is listed among the
//!   flagged tabs: Pipelines, Runners, Releases, Branches and Environments are
//!   not fetched.
//! * In a GitHub org only Pipelines (`LIST_PIPELINES`, enumerating
//!   `orgs/{org}/repos` then `repos/{repo}/actions/runs` per repo) is listed.
//! * `LIST_MR_STATE` is missing only in a GitHub org, whose PRs are listed
//!   without approval, mergeability and check state. A rebase is decided on
//!   the mergeability.
//! * Issues, MRs, Jobs, Todos and Terminal take no flag: issues and MRs
//!   aggregate across the group or org (`search/issues` on GitHub), members
//!   come from `/orgs/{org}/members`, and GitHub's `list_labels` returns empty.
//! * `MANAGE_RUNNERS` (pause, resume, rename) is GitLab repository scope only.
//! * `LIST_FILES` (the Files tab: pipeline artifacts, and secure files where
//!   `SECURE_FILES` holds) is repository scope on both hosts. `SECURE_FILES`
//!   and `KEEP_ARTIFACTS` are GitLab repository scope only: GitHub has no
//!   secure files and expires artifacts by retention alone.
//! * Backend methods still return `Err` outside their capabilities, so a new
//!   capability check goes through the table, never a host or scope test at the
//!   call site.

bitflags::bitflags! {
    /// What a backend can do in a scope. Screens and key handlers read it to
    /// leave out what the host cannot do, instead of offering it and showing
    /// the error the call returns.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct Capabilities: u16 {
        const LIST_PIPELINES = 1;
        const LIST_RUNNERS = 1 << 1;
        /// Pausing, resuming and renaming runners.
        const MANAGE_RUNNERS = 1 << 2;
        const LIST_RELEASES = 1 << 3;
        const LIST_MILESTONES = 1 << 4;
        const LIST_BRANCHES = 1 << 5;
        /// Environments and their deployments.
        const LIST_ENVIRONMENTS = 1 << 6;
        /// The approval, mergeability and check state of the listed MRs/PRs.
        const LIST_MR_STATE = 1 << 7;
        /// The Files tab: the artifacts of one pipeline.
        const LIST_FILES = 1 << 8;
        /// Project secure files, the Files tab's top section.
        const SECURE_FILES = 1 << 9;
        /// Keeping an artifact past its expiry.
        const KEEP_ARTIFACTS = 1 << 10;
    }
}

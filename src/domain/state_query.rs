//! [`StateQuery`] and GitHub repository state-filter narrowing.
//!
//! # State filter -> server state (GitHub repositories only)
//!
//! The Issues and MRs/PRs State filter picks what `gh issue list` /
//! `gh pr list` fetch. `App::state_filter_query` turns one selected state into
//! a [`StateQuery`]. Two or more states, or no filter, give `All`.
//! `Backend::server_state_query` decides what the server is asked for: GitHub
//! narrows repository listings, while GitLab and GitHub org listings keep
//! fetching every state. Every `spawn_refresh_active_tab` /
//! `spawn_refresh_all_tabs` call passes `app.requested_state_queries()`.
//! `IssuesFetched` / `MrsFetched` carry the query they were listed with, and
//! `ProjectCache::issues_state_query` / `mrs_state_query` make
//! `App::restore_cached_issues` / `restore_cached_mrs` skip cached rows listed
//! for a narrower state. `fetch::dispatch_state_query_refetch` (after every
//! `update`) refetches a loaded or loading tab once its requested query
//! changes, whatever path edited the filter, so a result listed for the
//! previous query answers a superseded request. While the server narrows, the
//! State picker offers every state, so the user can switch to one that was not
//! fetched.

use serde::{Deserialize, Serialize};

/// Which issue or MR/PR states a list request asks the server for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StateQuery {
    #[default]
    All,
    Open,
    Closed,
    Merged,
}

impl StateQuery {
    /// Whether rows listed with `self` contain every row a listing with
    /// `narrower` would return.
    pub fn includes(self, narrower: StateQuery) -> bool {
        self == StateQuery::All || self == narrower
    }
}

/// The state query for each tab whose list the server can narrow by state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StateQueries {
    pub issues: StateQuery,
    pub mrs: StateQuery,
}

#[cfg(test)]
mod tests {
    use super::StateQuery;

    #[test]
    fn all_includes_every_state_and_a_single_state_only_itself() {
        let states = [
            StateQuery::All,
            StateQuery::Open,
            StateQuery::Closed,
            StateQuery::Merged,
        ];
        for narrower in states {
            assert!(StateQuery::All.includes(narrower), "All ⊇ {narrower:?}");
        }
        for wider in [StateQuery::Open, StateQuery::Closed, StateQuery::Merged] {
            for narrower in states {
                assert_eq!(
                    wider.includes(narrower),
                    wider == narrower,
                    "{wider:?} ⊇ {narrower:?}"
                );
            }
        }
    }
}

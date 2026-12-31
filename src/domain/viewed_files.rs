//! Per-file reviewed marks, content fingerprints ([`Fingerprint`]), and GitHub
//! pull-request "Viewed" checkbox sync ([`ViewedSync`]).
//!
//! # Reviewed-file marks
//!
//! - `m` toggles `DiffView::reviewed_files` (a `HashSet` of diff-relative file
//!   paths) for the selected file, or for every file below the selected
//!   directory; `M` toggles `DiffView::hide_reviewed`. On GitHub they sync with
//!   the per-user "Viewed" checkboxes (`sync_viewed_files`, default on); GitLab
//!   has no API for its viewed state, so marks there are local only.
//! - The tree is flattened through `DiffTreeNode::flatten_ex`, which stamps
//!   `FlatDiffTreeNode::is_reviewed` (on a directory: every file below it is
//!   reviewed) and, when filtering, drops reviewed files plus directories left
//!   with no unreviewed file.
//! - `DiffTreeNode::sync_expansion_to_review` folds a directory when it
//!   becomes fully reviewed and unfolds it when it stops being fully reviewed,
//!   cascading up through parents.
//! - Marks persist in `CachePrefs::review_marks` (`project_path -> mr_iid ->
//!   path -> fingerprint`, keyed by project like `draft_comments`, since a
//!   group-scope cache serves every project in the group), written via
//!   `App::store_review_marks` on every toggle and every `DiffFetched`, and
//!   re-seeded by `DiffView::restore_review_state`. The [`Fingerprint`] is an
//!   FNV-1a digest of the file's raw diff lines (ANSI-stripped, hashed before
//!   tab expansion and with `\r` kept). A mark whose fingerprint no longer
//!   matches comes back unreviewed and lands in `changed_since_review`
//!   (rendered with `Icons::file_changed_since_review`); it stays in the cache
//!   with its old fingerprint until the file is toggled.
//!
//! # GitHub sync
//!
//! - `fetch::fetch_diff_view` fetches the diff, notes and
//!   `Backend::list_viewed_files` (GraphQL `pullRequest.files { path
//!   viewerViewedState }`, paged by 100) concurrently, gated by
//!   `App::syncs_viewed_files`. `DiffFetched::viewed_files` is `None` on GitLab
//!   or with sync off, and `Err` when the fetch failed: local marks apply then,
//!   and `DiffFetched` raises one `show_cli_error` on every fetch that fails,
//!   merged with a comments failure and led by the held-back drafts notice.
//!   When present the server state replaces local marks (`VIEWED` -> reviewed,
//!   `DISMISSED` -> `changed_since_review`, never hidden by `M`) and
//!   `DiffView::pull_request_id` holds the PR's GraphQL node id. Local marks are
//!   never uploaded unprompted.
//! - Syncs live on `App::viewed_syncs` (node id -> `PullRequestViewedSync`)
//!   for the session, not on the view, so closing the diff loses neither queued
//!   intents nor the request in flight. They survive a scope switch too:
//!   `reset_on_scope_change` leaves them alone, `Event::ViewedSyncFlush` and
//!   `Event::ViewedFilesSynced` travel on the raw `tx` instead of
//!   `app.scoped_sender`, and each batch goes out through the entry's own
//!   client. On `DiffFetched`, `App::reload_viewed_sync` reloads the entry's
//!   confirmed state (`ViewedSync::reload`) and lays over the view the changes
//!   settled since `DiffFetched::fetched_at` (`App::viewed_settles`) and
//!   `ViewedSync::unsettled`.
//! - Writes: `m` queues intents with `App::queue_viewed_sync`, and the first
//!   one schedules `Event::ViewedSyncFlush(node id)` after a 400 ms debounce.
//!   The flush drains up to 50 intents that differ from the server-confirmed
//!   state and sends them through `Backend::set_files_viewed` as one aliased
//!   GraphQL mutation (`f<i>` per change). `GhBackend::run_gh_keeping_graphql_data`
//!   still returns a reply whose `data` is not null, and
//!   `rejected_viewed_paths` lists each null or missing alias as a
//!   [`RejectedViewedPath`]. `ViewedSync` keeps one request in flight per PR.
//!   `ViewedSync::settle` confirms every change but the rejected ones,
//!   `App::apply_viewed_corrections` applies corrections to the open diff and
//!   saved marks across `scopes`, and `ViewedSync::claim_follow_up_flush`
//!   schedules another flush for leftover intents.

use serde::Deserialize;
use std::collections::{HashMap, HashSet};

/// The viewer's GitHub "Viewed" checkbox state for one file of a pull request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum FileViewedState {
    Viewed,
    Unviewed,
    /// Viewed once, but the file has new changes since.
    Dismissed,
}

/// Server-side viewed state of a pull request's files.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrViewedFiles {
    /// GraphQL node ID, the handle the viewed-state mutations take.
    pub pull_request_id: String,
    pub files: HashMap<String, FileViewedState>,
}

/// A change of a viewed-state batch GitHub did not apply, and why.
/// GraphQL runs aliased mutations independently, so one refused path leaves
/// the rest of its batch applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RejectedViewedPath {
    pub path: String,
    pub reason: String,
}

/// Digest of a file's diff text, persisted next to each reviewed mark.
///
/// FNV-1a rather than `std::hash::DefaultHasher`: the value outlives the
/// process, and the standard hasher's algorithm may change between Rust
/// releases, which would silently reset every mark after an upgrade.
#[derive(Clone, Copy, Debug)]
pub struct Fingerprint(u64);

const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0100_0000_01b3;

impl Default for Fingerprint {
    fn default() -> Self {
        Self(FNV_OFFSET_BASIS)
    }
}

impl Fingerprint {
    pub fn update(&mut self, line: &str) {
        for byte in line.bytes().chain(std::iter::once(b'\n')) {
            self.0 ^= u64::from(byte);
            self.0 = self.0.wrapping_mul(FNV_PRIME);
        }
    }

    pub fn finish(self) -> String {
        format!("{:016x}", self.0)
    }
}

/// Files per "Viewed" mutation; every path is a `gh` argument, and Windows
/// caps a command line at 32 KiB.
pub const VIEWED_SYNC_BATCH: usize = 50;

/// Counts the viewed-state requests settled in the session. A diff fetch
/// takes the count when it starts: a request settled later may have landed
/// on GitHub after the fetch read the state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct SettleCount(u64);

impl SettleCount {
    pub fn next(self) -> Self {
        Self(self.0 + 1)
    }
}

/// Pushes local reviewed-mark changes to GitHub's "Viewed" state.
///
/// Toggles are queued and flushed after a short debounce, so rapid toggles of
/// one file collapse into its last state, and a file toggled back to what the
/// server already holds sends nothing. One lives per pull request for the
/// whole session, so closing the diff loses neither queued intents nor the
/// request in flight.
#[derive(Clone, Debug, Default)]
pub struct ViewedSync {
    /// Paths the server is known to hold as viewed.
    confirmed: HashSet<String>,
    /// Latest unsent intent per path.
    pending: HashMap<String, bool>,
    flush_scheduled: bool,
    /// The batch sent and not settled yet. Requests go out one at a time: two
    /// in flight could reach GitHub in either order, and an intent queued
    /// meanwhile can only be told apart from a no-op once the request ahead
    /// of it has landed.
    in_flight: Vec<(String, bool)>,
    /// The state each applied change left on the server and the count it
    /// settled at, for `reload` to lay back over a state fetched before it.
    settled: HashMap<String, (SettleCount, bool)>,
}

impl ViewedSync {
    /// Records the user's latest intent for `paths`. Returns true when the
    /// caller must schedule a flush; one already scheduled picks these up.
    pub fn queue(&mut self, paths: &[String], viewed: bool) -> bool {
        for path in paths {
            self.pending.insert(path.clone(), viewed);
        }
        !std::mem::replace(&mut self.flush_scheduled, true)
    }

    /// Drains up to `VIEWED_SYNC_BATCH` queued intents that differ from the
    /// server state, sorted. Drains nothing while a request is in flight: the
    /// caller flushes again once it settles (`claim_follow_up_flush`).
    pub fn take_changes(&mut self) -> Vec<(String, bool)> {
        self.flush_scheduled = false;
        if !self.in_flight.is_empty() {
            return Vec::new();
        }
        let confirmed = &self.confirmed;
        self.pending
            .retain(|path, viewed| confirmed.contains(path) != *viewed);
        let mut batch: Vec<(&String, bool)> = self
            .pending
            .iter()
            .map(|(path, viewed)| (path, *viewed))
            .collect();
        batch.sort();
        batch.truncate(VIEWED_SYNC_BATCH);
        let changes: Vec<(String, bool)> = batch
            .into_iter()
            .map(|(path, viewed)| (path.clone(), viewed))
            .collect();
        for (path, _) in &changes {
            self.pending.remove(path);
        }
        self.in_flight.clone_from(&changes);
        changes
    }

    /// Settles a finished request and returns the local state each of its
    /// paths must show: the server's. GitHub applied every change but the
    /// `rejected` paths. Paths toggled again since are left out; their newer
    /// intent is still on its way. `settled_at` is the session's count with
    /// this request in it.
    pub fn settle(
        &mut self,
        changes: &[(String, bool)],
        rejected: &HashSet<&str>,
        settled_at: SettleCount,
    ) -> Vec<(String, bool)> {
        self.in_flight.clear();
        changes
            .iter()
            .filter_map(|(path, viewed)| {
                if !rejected.contains(path.as_str()) {
                    self.confirm(path, *viewed);
                    self.settled.insert(path.clone(), (settled_at, *viewed));
                }
                (!self.pending.contains_key(path))
                    .then(|| (path.clone(), self.confirmed.contains(path)))
            })
            .collect()
    }

    fn confirm(&mut self, path: &str, viewed: bool) {
        if viewed {
            self.confirmed.insert(path.to_string());
        } else {
            self.confirmed.remove(path);
        }
    }

    /// Returns true when intents left over by the settled request (queued
    /// while it was in flight, or past its batch) need a flush the caller
    /// must schedule. A flush already scheduled picks them up.
    pub fn claim_follow_up_flush(&mut self) -> bool {
        !self.pending.is_empty() && !std::mem::replace(&mut self.flush_scheduled, true)
    }

    /// Replaces the server state with one whose fetch started at
    /// `fetched_at`. Queued intents and the request in flight are kept.
    /// Changes settled after that are laid back over it and returned, sorted:
    /// the fetch may have read the state they replaced.
    pub fn reload(
        &mut self,
        confirmed: HashSet<String>,
        fetched_at: SettleCount,
    ) -> Vec<(String, bool)> {
        self.confirmed = confirmed;
        let mut settled_since: Vec<(String, bool)> = self
            .settled
            .iter()
            .filter(|(_, (settled_at, _))| *settled_at > fetched_at)
            .map(|(path, (_, viewed))| (path.clone(), *viewed))
            .collect();
        settled_since.sort();
        for (path, viewed) in &settled_since {
            self.confirm(path, *viewed);
        }
        settled_since
    }

    /// The state the user asked for and the server may not show yet: the
    /// batch in flight, overridden by intents queued since, sorted.
    pub fn unsettled(&self) -> Vec<(String, bool)> {
        let mut intents: HashMap<&str, bool> = self
            .in_flight
            .iter()
            .map(|(path, viewed)| (path.as_str(), *viewed))
            .collect();
        intents.extend(
            self.pending
                .iter()
                .map(|(path, viewed)| (path.as_str(), *viewed)),
        );
        let mut unsettled: Vec<(String, bool)> = intents
            .into_iter()
            .map(|(path, viewed)| (path.to_string(), viewed))
            .collect();
        unsettled.sort();
        unsettled
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    fn sync_with_viewed(names: &[&str]) -> ViewedSync {
        let mut sync = ViewedSync::default();
        sync.reload(paths(names).into_iter().collect(), SettleCount::default());
        sync
    }

    fn applied() -> HashSet<&'static str> {
        HashSet::new()
    }

    fn every_path(changes: &[(String, bool)]) -> HashSet<&str> {
        changes.iter().map(|(path, _)| path.as_str()).collect()
    }

    fn first_settle() -> SettleCount {
        SettleCount::default().next()
    }

    #[test]
    fn fingerprint_depends_on_line_boundaries_and_content() {
        let digest = |lines: &[&str]| {
            let mut fp = Fingerprint::default();
            for line in lines {
                fp.update(line);
            }
            fp.finish()
        };
        assert_eq!(digest(&["+a", "-b"]), digest(&["+a", "-b"]));
        assert_ne!(digest(&["+a", "-b"]), digest(&["+a", "-c"]));
        assert_ne!(digest(&["+ab"]), digest(&["+a", "b"]));
        // Persisted in the cache: the value must not drift between builds.
        assert_eq!(digest(&[]), "cbf29ce484222325");
        assert_eq!(digest(&[""]), "af63c74c8601c8dd");
    }

    #[test]
    fn only_the_first_queue_asks_for_a_flush() {
        let mut sync = sync_with_viewed(&[]);
        assert!(sync.queue(&paths(&["a.rs"]), true));
        assert!(!sync.queue(&paths(&["b.rs"]), true));
        sync.take_changes();
        assert!(sync.queue(&paths(&["a.rs"]), false));
    }

    #[test]
    fn rapid_toggles_collapse_to_the_last_state() {
        let mut sync = sync_with_viewed(&["kept.rs"]);
        sync.queue(&paths(&["a.rs"]), true);
        sync.queue(&paths(&["a.rs"]), false);
        sync.queue(&paths(&["a.rs"]), true);
        // Toggled back to what the server already has: nothing to send.
        sync.queue(&paths(&["kept.rs"]), false);
        sync.queue(&paths(&["kept.rs"]), true);
        assert_eq!(sync.take_changes(), vec![("a.rs".to_string(), true)]);
        assert!(sync.take_changes().is_empty());
    }

    #[test]
    fn failure_reverts_to_the_server_state_unless_toggled_again() {
        let mut sync = sync_with_viewed(&["old.rs"]);
        sync.queue(&paths(&["a.rs", "b.rs", "old.rs"]), true);
        sync.queue(&paths(&["old.rs"]), false);
        let changes = sync.take_changes();
        assert_eq!(
            changes,
            vec![
                ("a.rs".to_string(), true),
                ("b.rs".to_string(), true),
                ("old.rs".to_string(), false)
            ]
        );
        // b.rs is toggled again while the request is in flight.
        sync.queue(&paths(&["b.rs"]), false);

        let corrections = sync.settle(&changes, &every_path(&changes), first_settle());
        assert_eq!(
            corrections,
            vec![("a.rs".to_string(), false), ("old.rs".to_string(), true)]
        );
    }

    #[test]
    fn success_confirms_the_new_state() {
        let mut sync = sync_with_viewed(&[]);
        sync.queue(&paths(&["a.rs"]), true);
        let changes = sync.take_changes();
        assert_eq!(
            sync.settle(&changes, &applied(), first_settle()),
            vec![("a.rs".to_string(), true)]
        );
        // The server now holds it, so toggling it twice sends nothing.
        sync.queue(&paths(&["a.rs"]), false);
        sync.queue(&paths(&["a.rs"]), true);
        assert!(sync.take_changes().is_empty());
    }

    #[test]
    fn an_intent_queued_during_a_request_is_sent_once_it_lands() {
        let mut sync = sync_with_viewed(&[]);
        sync.queue(&paths(&["a.rs"]), true);
        let marked = sync.take_changes();
        assert_eq!(marked, vec![("a.rs".to_string(), true)]);
        // Unmarked while the mark is on its way: against the server state
        // before the mark this is a no-op, against the one after it is not.
        assert!(sync.queue(&paths(&["a.rs"]), false));
        assert!(sync.take_changes().is_empty());

        assert!(sync.settle(&marked, &applied(), first_settle()).is_empty());
        assert!(sync.claim_follow_up_flush());
        let unmarked = sync.take_changes();
        assert_eq!(unmarked, vec![("a.rs".to_string(), false)]);
        assert_eq!(
            sync.settle(&unmarked, &applied(), first_settle().next()),
            vec![("a.rs".to_string(), false)]
        );
        assert!(!sync.claim_follow_up_flush());
    }

    #[test]
    fn a_large_toggle_goes_out_one_batch_at_a_time() {
        let names: Vec<String> = (0..=VIEWED_SYNC_BATCH)
            .map(|i| format!("f{i:03}.rs"))
            .collect();
        let mut sync = sync_with_viewed(&[]);
        sync.queue(&names, true);

        let first = sync.take_changes();
        let expected: Vec<(String, bool)> = names[..VIEWED_SYNC_BATCH]
            .iter()
            .map(|name| (name.clone(), true))
            .collect();
        assert_eq!(first, expected);
        assert!(sync.take_changes().is_empty(), "one request at a time");

        sync.settle(&first, &applied(), first_settle());
        assert!(sync.claim_follow_up_flush());
        assert_eq!(
            sync.take_changes(),
            vec![(names[VIEWED_SYNC_BATCH].clone(), true)]
        );
    }

    #[test]
    fn unsettled_is_the_batch_in_flight_overridden_by_newer_intents() {
        let mut sync = sync_with_viewed(&[]);
        sync.queue(&paths(&["a.rs", "b.rs"]), true);
        sync.take_changes();
        sync.queue(&paths(&["b.rs", "c.rs"]), false);
        assert_eq!(
            sync.unsettled(),
            vec![
                ("a.rs".to_string(), true),
                ("b.rs".to_string(), false),
                ("c.rs".to_string(), false),
            ]
        );
    }

    #[test]
    fn a_reload_keeps_the_request_in_flight_and_judges_intents_against_the_new_state() {
        let mut sync = sync_with_viewed(&[]);
        sync.queue(&paths(&["a.rs"]), true);
        let in_flight = sync.take_changes();

        // Viewed in the browser meanwhile: unmarking it is a real change now.
        sync.reload(HashSet::from(["b.rs".to_string()]), SettleCount::default());
        sync.queue(&paths(&["b.rs"]), false);
        assert!(sync.take_changes().is_empty(), "one request at a time");

        sync.settle(&in_flight, &applied(), first_settle());
        assert!(sync.claim_follow_up_flush());
        assert_eq!(sync.take_changes(), vec![("b.rs".to_string(), false)]);
    }

    #[test]
    fn a_partly_rejected_batch_confirms_what_github_applied_and_reverts_the_rest() {
        let mut sync = sync_with_viewed(&["old.rs"]);
        sync.queue(&paths(&["a.rs", "gone.rs"]), true);
        sync.queue(&paths(&["old.rs"]), false);
        let changes = sync.take_changes();

        let corrections = sync.settle(&changes, &HashSet::from(["gone.rs"]), first_settle());
        assert_eq!(
            corrections,
            vec![
                ("a.rs".to_string(), true),
                ("gone.rs".to_string(), false),
                ("old.rs".to_string(), false),
            ]
        );
        // a.rs is confirmed now: toggling it back and forth sends nothing.
        sync.queue(&paths(&["a.rs"]), false);
        sync.queue(&paths(&["a.rs"]), true);
        assert!(sync.take_changes().is_empty());
    }

    #[test]
    fn a_state_fetched_before_a_request_settled_does_not_undo_it() {
        let mut sync = sync_with_viewed(&["old.rs"]);
        let fetched_at = SettleCount::default();
        sync.queue(&paths(&["a.rs", "gone.rs"]), true);
        sync.queue(&paths(&["old.rs"]), false);
        let changes = sync.take_changes();
        sync.settle(&changes, &HashSet::from(["gone.rs"]), fetched_at.next());

        // The fetch read GitHub before the request landed there.
        let settled_since = sync.reload(HashSet::from(["old.rs".to_string()]), fetched_at);

        assert_eq!(
            settled_since,
            vec![("a.rs".to_string(), true), ("old.rs".to_string(), false)]
        );
        // The server state holds both again: toggling them back sends nothing.
        sync.queue(&paths(&["a.rs"]), false);
        sync.queue(&paths(&["a.rs"]), true);
        sync.queue(&paths(&["old.rs"]), true);
        sync.queue(&paths(&["old.rs"]), false);
        assert!(sync.take_changes().is_empty());
    }

    #[test]
    fn a_state_fetched_after_a_request_settled_replaces_what_it_left() {
        let mut sync = sync_with_viewed(&[]);
        sync.queue(&paths(&["a.rs"]), true);
        let changes = sync.take_changes();
        sync.settle(&changes, &applied(), first_settle());

        // Unviewed in the browser since, then fetched.
        assert!(sync.reload(HashSet::new(), first_settle()).is_empty());

        sync.queue(&paths(&["a.rs"]), true);
        assert_eq!(sync.take_changes(), vec![("a.rs".to_string(), true)]);
    }
}

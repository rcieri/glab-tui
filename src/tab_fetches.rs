//! `TabFetches`, the fetch state of every tab: whether a list fetch is in
//! flight, whether the tab holds rows (fetched or restored from the cache),
//! whether a fetch finished since the last invalidation, and whether its
//! last fetch failed.
//!
//! It is the only writer of that state. Code that starts, finishes, abandons
//! or invalidates a tab's fetch calls one of its methods; nothing else edits
//! it. Each tab's state is one `TabState`, whose `Listing` is exactly one
//! of not loaded, loaded, refreshed or failed.
//!
//! - `is_loading`: the UI shows "Loading…" over an empty list, and the
//!   refresh paths that de-duplicate skip the tab.
//! - `is_loaded`: entering the tab shows its rows without a loading mark,
//!   and the background prefetcher skips it.
//! - `is_refreshed`: entering the tab starts no fetch.
//! - `stale`: the red badge over rows from the offline cache
//!   (`restore_from_cache`) or over rows a failed fetch kept (`fail`).
//!   Only the tab's own list arriving (`succeed`) clears it.
//! - `failure_reason`: why the last fetch of a tab without rows failed,
//!   which the Dashboard card shows.
//!
//! What each call does to a tab:
//!
//! | call | listing | loading | stale |
//! |---|---|---|---|
//! | `start` | kept | set | kept |
//! | `stop_loading` | kept | cleared | kept |
//! | `succeed` | refreshed | cleared | cleared |
//! | `complete` | refreshed, a failed tab stays failed | cleared | kept |
//! | `fail` | failed, one more failure in a row | cleared | `RefreshFailed` over kept rows, cleared over incomplete ones, else kept |
//! | `restore_from_cache` | loaded if it was not | kept | `FromCache` |
//! | `invalidate_refreshed` | refreshed and failed become loaded | cleared | kept |
//! | `mark_refresh_failed` / `clear_stale` | kept | kept | set / cleared |
//! | `forget` / `reset` | not loaded | cleared | cleared |
//!
//! `complete` stands for a change that leaves the list current without
//! fetching it (a deleted milestone or release, a Dashboard refresh that
//! reads nothing), so a failed tab stays failed, with its reason and its
//! backoff, until its own fetch succeeds. `invalidate_refreshed` (a
//! page-size change) ends the failure instead: the tab is due at once and
//! its reason is gone.
//!
//! A failed tab counts as loaded but not refreshed. Entering it, the tick
//! and the Dashboard's `Missing` and `Periodic` refreshes ask `is_due`,
//! which holds for it 1 minute after its first failure in a row, then 2, 4,
//! 8 and at most 15 minutes after the last one. F5 and the Dashboard's
//! `Full` refresh do not ask. The time comes in as `now`: `update` reads
//! it from `Event::Tick`, and outside the tick from `App::last_tick`.
//!
//! Each list fetch is a request: `begin` hands out its `RequestId`, which
//! the fetch's `TabSender` stamps on every event it sends. The newest request
//! of a tab is its current one, and `update` applies such an event only while
//! `is_current` holds for it. `forget`, `reset` and `invalidate_refreshed`
//! leave a tab with no current request, so every event still in flight for
//! it is dropped.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::app::StaleData;
use crate::tab::Tab;

/// The wait after a tab's first failed fetch before an automatic fetch is
/// due. Each further failure in a row doubles it.
const FIRST_RETRY_DELAY: Duration = Duration::from_secs(60);
/// The longest wait between automatic retries of a failed tab.
const MAX_RETRY_DELAY: Duration = Duration::from_secs(15 * 60);

/// One list fetch of one tab. Ids are never reused within a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RequestId(u64);

/// What a tab shows after a fetch of it failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kept {
    /// The rows it had, now stale.
    Rows,
    /// The rows the fetch did list, current, while some of the places the
    /// tab reads failed.
    Incomplete,
    /// No rows; `reason` says why the fetch failed.
    Nothing { reason: String },
}

/// What an automatic fetch of a tab that has not failed waits for. A
/// failed tab waits for its backoff instead, whatever the trigger.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    /// The tab is entered, or the Dashboard reads the lists it misses: due
    /// while the tab is not refreshed.
    Unrefreshed,
    /// A refresh timer: due once it `elapsed`.
    Timer { elapsed: bool },
}

#[derive(Debug, Default)]
pub struct TabFetches {
    tabs: HashMap<Tab, TabState>,
    last_request: u64,
}

#[derive(Debug, Default)]
struct TabState {
    current: Option<RequestId>,
    loading: bool,
    listing: Listing,
    stale: Option<StaleData>,
}

#[derive(Debug, Default)]
enum Listing {
    #[default]
    NotLoaded,
    /// Rows from the cache, or from a fetch before the last invalidation.
    Loaded,
    /// A fetch finished since the last invalidation.
    Refreshed,
    /// The last fetch failed and none has succeeded since.
    Failed(Failure),
}

/// The failed fetches of a tab since its last success.
#[derive(Debug)]
struct Failure {
    /// Why the last one failed, while the tab has no rows and no Dashboard
    /// `Full` refresh dropped it.
    reason: Option<String>,
    /// Whether the last one listed some of the tab's places (`Kept::Incomplete`).
    is_incomplete: bool,
    failures: u32,
    last_failure: Instant,
}

impl Failure {
    fn delay(&self) -> Duration {
        let doublings = self.failures.saturating_sub(1).min(31);
        FIRST_RETRY_DELAY
            .saturating_mul(1 << doublings)
            .min(MAX_RETRY_DELAY)
    }

    fn may_retry(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.last_failure) >= self.delay()
    }
}

impl TabFetches {
    fn state(&self, tab: Tab) -> Option<&TabState> {
        self.tabs.get(&tab)
    }

    fn state_mut(&mut self, tab: Tab) -> &mut TabState {
        self.tabs.entry(tab).or_default()
    }

    pub fn is_loading(&self, tab: Tab) -> bool {
        self.state(tab).is_some_and(|state| state.loading)
    }

    pub fn is_loaded(&self, tab: Tab) -> bool {
        self.state(tab)
            .is_some_and(|state| !matches!(state.listing, Listing::NotLoaded))
    }

    pub fn is_refreshed(&self, tab: Tab) -> bool {
        self.state(tab)
            .is_some_and(|state| matches!(state.listing, Listing::Refreshed))
    }

    /// Whether the last fetch of `tab` listed only some of its places
    /// (`Kept::Incomplete`) and none has succeeded since.
    pub fn is_incomplete(&self, tab: Tab) -> bool {
        self.state(tab).is_some_and(
            |state| matches!(&state.listing, Listing::Failed(failure) if failure.is_incomplete),
        )
    }

    /// Why `tab`'s rows may be out of date, until its own fetch succeeds.
    pub fn stale(&self, tab: Tab) -> Option<StaleData> {
        self.state(tab).and_then(|state| state.stale)
    }

    /// Why the last fetch of `tab` failed while it had no rows, until a
    /// fetch of it succeeds or `invalidate_refreshed` runs. The Dashboard
    /// shows it instead of counting an empty list.
    pub fn failure_reason(&self, tab: Tab) -> Option<&str> {
        match &self.state(tab)?.listing {
            Listing::Failed(failure) => failure.reason.as_deref(),
            _ => None,
        }
    }

    /// Whether an automatic fetch of `tab` is due at `now`: a failed tab
    /// once its backoff passed, any other tab as `trigger` says. Entering
    /// the tab, the tick and the Dashboard's `Missing` and `Periodic`
    /// refreshes ask; F5 and the Dashboard's `Full` refresh do not.
    pub fn is_due(&self, tab: Tab, now: Instant, trigger: Trigger) -> bool {
        match self.state(tab).map(|state| &state.listing) {
            Some(Listing::Failed(failure)) => failure.may_retry(now),
            listing => match trigger {
                Trigger::Unrefreshed => !matches!(listing, Some(Listing::Refreshed)),
                Trigger::Timer { elapsed } => elapsed,
            },
        }
    }

    /// Whether a fetch of any tab is in flight.
    pub fn is_any_loading(&self) -> bool {
        self.tabs.values().any(|state| state.loading)
    }

    /// A new request for `tab`, which replaces the one in flight as the
    /// tab's current request.
    pub fn begin(&mut self, tab: Tab) -> RequestId {
        self.last_request += 1;
        let request = RequestId(self.last_request);
        self.state_mut(tab).current = Some(request);
        request
    }

    /// Whether `request` is `tab`'s current request.
    pub fn is_current(&self, tab: Tab, request: RequestId) -> bool {
        self.state(tab)
            .is_some_and(|state| state.current == Some(request))
    }

    /// Marks a fetch of `tab` as in flight.
    pub fn start(&mut self, tab: Tab) {
        self.state_mut(tab).loading = true;
    }

    /// A change left `tab`'s list current without fetching it: the tab is
    /// refreshed, unless it failed, which it stays.
    pub fn complete(&mut self, tab: Tab) {
        let state = self.state_mut(tab);
        state.loading = false;
        if !matches!(state.listing, Listing::Failed(_)) {
            state.listing = Listing::Refreshed;
        }
    }

    /// `tab`'s own list arrived: it is refreshed, its rows are no longer
    /// stale and a failure it had ends.
    pub fn succeed(&mut self, tab: Tab) {
        let state = self.state_mut(tab);
        state.loading = false;
        state.listing = Listing::Refreshed;
        state.stale = None;
    }

    /// A fetch of `tab` failed at `now`. The tab counts as loaded, since it
    /// shows what it has, but not as refreshed. Kept rows are marked
    /// `StaleData::RefreshFailed`, incomplete ones are current; without rows
    /// the reason is kept.
    pub fn fail(&mut self, tab: Tab, kept: Kept, now: Instant) {
        let state = self.state_mut(tab);
        let failures = match &state.listing {
            Listing::Failed(failure) => failure.failures,
            _ => 0,
        };
        let is_incomplete = matches!(kept, Kept::Incomplete);
        let reason = match kept {
            Kept::Rows => {
                state.stale = Some(StaleData::RefreshFailed);
                None
            }
            Kept::Incomplete => {
                state.stale = None;
                None
            }
            Kept::Nothing { reason } => Some(reason),
        };
        state.loading = false;
        state.listing = Listing::Failed(Failure {
            reason,
            is_incomplete,
            failures: failures.saturating_add(1),
            last_failure: now,
        });
    }

    /// Drops `tab`'s failure reason and keeps its backoff, so the next
    /// failure is reported even when its reason is the same.
    pub fn clear_failure_reason(&mut self, tab: Tab) {
        if let Some(TabState {
            listing: Listing::Failed(failure),
            ..
        }) = self.tabs.get_mut(&tab)
        {
            failure.reason = None;
        }
    }

    /// `tab` keeps rows a refresh could not replace. The Dashboard's
    /// activity feed marks itself with it.
    pub fn mark_refresh_failed(&mut self, tab: Tab) {
        self.state_mut(tab).stale = Some(StaleData::RefreshFailed);
    }

    /// `tab`'s rows are current again.
    pub fn clear_stale(&mut self, tab: Tab) {
        self.state_mut(tab).stale = None;
    }

    /// Takes the in-flight mark off `tab` and leaves the rest.
    pub fn stop_loading(&mut self, tab: Tab) {
        self.state_mut(tab).loading = false;
    }

    /// Takes the in-flight mark off every tab but `tab`.
    pub fn keep_loading_only(&mut self, tab: Tab) {
        for (other, state) in &mut self.tabs {
            if *other != tab {
                state.loading = false;
            }
        }
    }

    /// `tab` holds rows read from the offline cache, stale until its own
    /// fetch succeeds.
    pub fn restore_from_cache(&mut self, tab: Tab) {
        let state = self.state_mut(tab);
        if matches!(state.listing, Listing::NotLoaded) {
            state.listing = Listing::Loaded;
        }
        state.stale = Some(StaleData::FromCache);
    }

    /// Forgets everything about `tab`, so it is fetched when next shown,
    /// and drops the replies still in flight for it.
    pub fn forget(&mut self, tab: Tab) {
        self.tabs.remove(&tab);
    }

    /// Every tab is fetched again when next shown, keeping its rows and
    /// its stale mark. A failed tab is due at once, its backoff and reason
    /// dropped. A fetch in flight is no longer loading and has no current
    /// request, so its reply is dropped.
    pub fn invalidate_refreshed(&mut self) {
        for state in self.tabs.values_mut() {
            state.current = None;
            state.loading = false;
            if matches!(state.listing, Listing::Refreshed | Listing::Failed(_)) {
                state.listing = Listing::Loaded;
            }
        }
    }

    /// Forgets every tab, for a new scope. Request ids keep counting, so no
    /// reply from before the reset matches a request begun after it.
    pub fn reset(&mut self) {
        self.tabs.clear();
    }

    #[cfg(test)]
    pub fn current_request(&self, tab: Tab) -> Option<RequestId> {
        self.state(tab).and_then(|state| state.current)
    }

    #[cfg(test)]
    pub fn mark_refreshed(&mut self, tabs: impl IntoIterator<Item = Tab>) {
        for tab in tabs {
            self.state_mut(tab).listing = Listing::Refreshed;
        }
    }

    #[cfg(test)]
    pub fn stop_all_loading(&mut self) {
        for state in self.tabs.values_mut() {
            state.loading = false;
        }
    }
}

#[cfg(test)]
pub(crate) fn minutes(n: u64) -> Duration {
    Duration::from_secs(n * 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    fn nothing(reason: &str) -> Kept {
        Kept::Nothing {
            reason: reason.to_string(),
        }
    }

    #[test]
    fn a_completed_fetch_leaves_the_tab_loaded_and_refreshed() {
        let mut fetches = TabFetches::default();
        fetches.start(Tab::Issues);
        assert!(fetches.is_loading(Tab::Issues));

        fetches.complete(Tab::Issues);

        assert!(!fetches.is_loading(Tab::Issues));
        assert!(fetches.is_loaded(Tab::Issues));
        assert!(fetches.is_refreshed(Tab::Issues));
    }

    #[test]
    fn stopping_a_fetch_keeps_what_the_tab_had() {
        let mut fetches = TabFetches::default();
        fetches.complete(Tab::Jobs);
        fetches.start(Tab::Jobs);

        fetches.stop_loading(Tab::Jobs);

        assert!(!fetches.is_loading(Tab::Jobs));
        assert!(fetches.is_loaded(Tab::Jobs));
        assert!(fetches.is_refreshed(Tab::Jobs));
    }

    #[test]
    fn keep_loading_only_drops_the_other_in_flight_marks() {
        let mut fetches = TabFetches::default();
        fetches.start(Tab::Issues);
        fetches.start(Tab::Branches);

        fetches.keep_loading_only(Tab::Issues);

        assert!(fetches.is_loading(Tab::Issues));
        assert!(!fetches.is_loading(Tab::Branches));
    }

    #[test]
    fn a_cache_restore_marks_the_tab_loaded_and_stale_but_not_refreshed() {
        let mut fetches = TabFetches::default();

        fetches.restore_from_cache(Tab::Releases);

        assert!(fetches.is_loaded(Tab::Releases));
        assert!(!fetches.is_refreshed(Tab::Releases));
        assert_eq!(fetches.stale(Tab::Releases), Some(StaleData::FromCache));
    }

    #[test]
    fn a_failure_over_rows_marks_them_stale_and_keeps_no_reason() {
        let mut fetches = TabFetches::default();
        fetches.restore_from_cache(Tab::Issues);

        fetches.fail(Tab::Issues, Kept::Rows, Instant::now());

        assert_eq!(fetches.stale(Tab::Issues), Some(StaleData::RefreshFailed));
        assert_eq!(fetches.failure_reason(Tab::Issues), None);
    }

    #[test]
    fn a_failure_over_rows_drops_the_reason_an_earlier_failure_kept() {
        let mut fetches = TabFetches::default();
        fetches.fail(Tab::Issues, nothing("HTTP 502"), Instant::now());

        fetches.fail(Tab::Issues, Kept::Rows, Instant::now());

        assert_eq!(fetches.failure_reason(Tab::Issues), None);
        assert_eq!(fetches.stale(Tab::Issues), Some(StaleData::RefreshFailed));
    }

    #[test]
    fn an_incomplete_listing_is_retried_like_a_failure_without_marking_its_rows_stale() {
        let base = Instant::now();
        let mut fetches = TabFetches::default();
        fetches.restore_from_cache(Tab::Variables);

        fetches.fail(Tab::Variables, Kept::Incomplete, base);

        assert_eq!(fetches.stale(Tab::Variables), None);
        assert!(fetches.is_incomplete(Tab::Variables));
        assert!(!fetches.is_due(Tab::Variables, base, Trigger::Unrefreshed));
        assert!(fetches.is_due(Tab::Variables, base + minutes(1), Trigger::Unrefreshed));
    }

    #[test]
    fn a_failure_without_rows_keeps_its_reason_until_the_tab_succeeds() {
        let mut fetches = TabFetches::default();

        fetches.fail(Tab::Issues, nothing("HTTP 502"), Instant::now());
        assert_eq!(fetches.failure_reason(Tab::Issues), Some("HTTP 502"));
        assert_eq!(fetches.stale(Tab::Issues), None);

        fetches.succeed(Tab::Issues);
        assert_eq!(fetches.failure_reason(Tab::Issues), None);
    }

    #[test]
    fn a_failed_fetch_leaves_the_tab_loaded_but_not_refreshed() {
        let mut fetches = TabFetches::default();
        fetches.complete(Tab::Issues);
        fetches.start(Tab::Issues);

        fetches.fail(Tab::Issues, Kept::Rows, Instant::now());

        assert!(!fetches.is_loading(Tab::Issues));
        assert!(fetches.is_loaded(Tab::Issues));
        assert!(!fetches.is_refreshed(Tab::Issues));
    }

    #[test]
    fn each_consecutive_failure_doubles_the_wait_up_to_fifteen_minutes() {
        let base = Instant::now();
        let mut fetches = TabFetches::default();
        for wait in [1, 2, 4, 8, 15, 15].map(minutes) {
            fetches.fail(Tab::Issues, Kept::Rows, base);

            let just_before = base + wait - Duration::from_secs(1);
            assert!(!fetches.is_due(Tab::Issues, just_before, TIMER_ELAPSED));
            assert!(fetches.is_due(Tab::Issues, base + wait, TIMER_ELAPSED));
        }
    }

    const TIMER_ELAPSED: Trigger = Trigger::Timer { elapsed: true };
    const TIMER_RUNNING: Trigger = Trigger::Timer { elapsed: false };

    #[rstest]
    #[case::unrefreshed(Trigger::Unrefreshed)]
    #[case::timer_elapsed(TIMER_ELAPSED)]
    #[case::timer_running(TIMER_RUNNING)]
    fn a_failed_tab_is_due_once_its_wait_since_the_last_failure_passed(#[case] trigger: Trigger) {
        let base = Instant::now();
        let mut fetches = TabFetches::default();

        fetches.fail(Tab::Issues, Kept::Rows, base);
        fetches.fail(Tab::Issues, Kept::Rows, base + minutes(1));

        assert!(!fetches.is_due(Tab::Issues, base + minutes(2), trigger));
        assert!(fetches.is_due(Tab::Issues, base + minutes(3), trigger));
    }

    #[test]
    fn a_tab_that_has_not_failed_is_due_as_its_trigger_says() {
        let now = Instant::now();
        let mut fetches = TabFetches::default();
        fetches.restore_from_cache(Tab::Issues);
        fetches.succeed(Tab::Jobs);

        assert!(fetches.is_due(Tab::Issues, now, Trigger::Unrefreshed));
        assert!(fetches.is_due(Tab::Branches, now, Trigger::Unrefreshed));
        assert!(!fetches.is_due(Tab::Jobs, now, Trigger::Unrefreshed));
        assert!(fetches.is_due(Tab::Jobs, now, TIMER_ELAPSED));
        assert!(!fetches.is_due(Tab::Issues, now, TIMER_RUNNING));
    }

    #[test]
    fn a_success_ends_the_backoff() {
        let base = Instant::now();
        let mut fetches = TabFetches::default();
        fetches.fail(Tab::Issues, nothing("HTTP 502"), base);

        fetches.succeed(Tab::Issues);

        assert!(fetches.is_due(Tab::Issues, base, TIMER_ELAPSED));
        assert_eq!(fetches.failure_reason(Tab::Issues), None);
        assert!(fetches.is_refreshed(Tab::Issues));
    }

    #[test]
    fn forgetting_a_tab_drops_its_backoff_reason_and_stale_mark() {
        let base = Instant::now();
        let mut fetches = TabFetches::default();
        fetches.restore_from_cache(Tab::Issues);
        fetches.fail(Tab::Issues, Kept::Rows, base);
        fetches.fail(Tab::Jobs, nothing("HTTP 502"), base);

        fetches.forget(Tab::Issues);
        fetches.forget(Tab::Jobs);

        assert!(fetches.is_due(Tab::Issues, base, TIMER_ELAPSED));
        assert_eq!(fetches.stale(Tab::Issues), None);
        assert!(fetches.is_due(Tab::Jobs, base, TIMER_ELAPSED));
        assert_eq!(fetches.failure_reason(Tab::Jobs), None);
    }

    #[test]
    fn completing_a_failed_tab_leaves_it_failed() {
        let base = Instant::now();
        let mut fetches = TabFetches::default();
        fetches.fail(Tab::Milestones, nothing("HTTP 502"), base);
        fetches.start(Tab::Milestones);

        fetches.complete(Tab::Milestones);

        assert!(!fetches.is_loading(Tab::Milestones));
        assert!(!fetches.is_refreshed(Tab::Milestones));
        assert_eq!(fetches.failure_reason(Tab::Milestones), Some("HTTP 502"));
        assert!(!fetches.is_due(Tab::Milestones, base, TIMER_ELAPSED));
    }

    #[test]
    fn clearing_the_failure_reason_keeps_the_backoff() {
        let base = Instant::now();
        let mut fetches = TabFetches::default();
        fetches.fail(Tab::Issues, nothing("HTTP 502"), base);

        fetches.clear_failure_reason(Tab::Issues);

        assert_eq!(fetches.failure_reason(Tab::Issues), None);
        assert!(!fetches.is_due(Tab::Issues, base, TIMER_ELAPSED));
    }

    #[test]
    fn a_cache_restore_leaves_a_failed_tab_failed() {
        let base = Instant::now();
        let mut fetches = TabFetches::default();
        fetches.fail(Tab::Issues, nothing("HTTP 502"), base);

        fetches.restore_from_cache(Tab::Issues);

        assert_eq!(fetches.failure_reason(Tab::Issues), Some("HTTP 502"));
        assert!(!fetches.is_due(Tab::Issues, base, Trigger::Unrefreshed));
    }

    #[test]
    fn only_the_tabs_own_success_clears_its_stale_mark() {
        let mut fetches = TabFetches::default();
        fetches.restore_from_cache(Tab::Issues);

        fetches.complete(Tab::Issues);
        assert_eq!(fetches.stale(Tab::Issues), Some(StaleData::FromCache));

        fetches.succeed(Tab::Issues);
        assert_eq!(fetches.stale(Tab::Issues), None);
    }

    #[test]
    fn forget_clears_one_tab_and_leaves_the_others() {
        let mut fetches = TabFetches::default();
        fetches.complete(Tab::Jobs);
        fetches.start(Tab::Jobs);
        fetches.complete(Tab::Issues);

        fetches.forget(Tab::Jobs);

        assert!(!fetches.is_loading(Tab::Jobs));
        assert!(!fetches.is_loaded(Tab::Jobs));
        assert!(!fetches.is_refreshed(Tab::Jobs));
        assert!(fetches.is_refreshed(Tab::Issues));
    }

    #[test]
    fn invalidating_keeps_loaded_tabs_and_drops_fetches_in_flight() {
        let mut fetches = TabFetches::default();
        fetches.complete(Tab::Issues);
        let in_flight = fetches.begin(Tab::MergeRequests);
        fetches.start(Tab::MergeRequests);

        fetches.invalidate_refreshed();

        assert!(!fetches.is_refreshed(Tab::Issues));
        assert!(fetches.is_loaded(Tab::Issues));
        assert!(!fetches.is_loading(Tab::MergeRequests));
        assert!(!fetches.is_current(Tab::MergeRequests, in_flight));
    }

    #[test]
    fn the_newest_request_of_a_tab_is_its_current_one() {
        let mut fetches = TabFetches::default();
        let first = fetches.begin(Tab::Issues);
        let second = fetches.begin(Tab::Issues);
        let other_tab = fetches.begin(Tab::Jobs);

        assert!(!fetches.is_current(Tab::Issues, first));
        assert!(fetches.is_current(Tab::Issues, second));
        assert!(fetches.is_current(Tab::Jobs, other_tab));
        assert!(!fetches.is_current(Tab::Jobs, second));
    }

    #[test]
    fn a_forgotten_tab_has_no_current_request() {
        let mut fetches = TabFetches::default();
        let request = fetches.begin(Tab::Jobs);

        fetches.forget(Tab::Jobs);

        assert!(!fetches.is_current(Tab::Jobs, request));
    }

    #[test]
    fn a_request_from_before_a_reset_never_matches_one_after_it() {
        let mut fetches = TabFetches::default();
        let before = fetches.begin(Tab::Issues);

        fetches.reset();
        let after = fetches.begin(Tab::Issues);

        assert!(!fetches.is_current(Tab::Issues, before));
        assert!(fetches.is_current(Tab::Issues, after));
    }

    #[test]
    fn invalidating_makes_a_failed_tab_due_at_once_and_keeps_its_stale_mark() {
        let now = Instant::now();
        let mut fetches = TabFetches::default();
        fetches.fail(Tab::Issues, Kept::Rows, now);

        fetches.invalidate_refreshed();

        assert!(fetches.is_due(Tab::Issues, now, Trigger::Unrefreshed));
        assert!(fetches.is_loaded(Tab::Issues));
        assert_eq!(fetches.stale(Tab::Issues), Some(StaleData::RefreshFailed));
    }

    #[test]
    fn reset_forgets_every_tab() {
        let mut fetches = TabFetches::default();
        fetches.complete(Tab::Issues);
        fetches.start(Tab::Jobs);

        fetches.fail(Tab::Branches, nothing("HTTP 502"), Instant::now());
        fetches.restore_from_cache(Tab::Releases);

        fetches.reset();

        assert!(!fetches.is_any_loading());
        assert!(!fetches.is_loaded(Tab::Issues));
        assert!(!fetches.is_refreshed(Tab::Issues));
        assert_eq!(fetches.failure_reason(Tab::Branches), None);
        assert_eq!(fetches.stale(Tab::Releases), None);
    }
}

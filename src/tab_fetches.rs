//! `TabFetches`, the fetch state of every tab: whether a list fetch is in
//! flight, whether the tab holds rows (fetched or restored from the cache),
//! and whether a fetch finished since the last invalidation.
//!
//! It is the only writer of that state. Code that starts, finishes, abandons
//! or invalidates a tab's fetch calls one of its methods; nothing else edits
//! the sets.
//!
//! - `is_loading`: the UI shows "Loading…" over an empty list, and the
//!   refresh paths that de-duplicate skip the tab.
//! - `is_loaded`: entering the tab shows its rows without a loading mark,
//!   and the background prefetcher skips it.
//! - `is_refreshed`: entering the tab starts no fetch.
//!
//! `complete` runs on a successful reply and on a failed one alike, so a
//! failed fetch also counts as loaded and refreshed.
//!
//! Each list fetch is a request: `begin` hands out its `RequestId`, which
//! the fetch's `TabSender` stamps on every event it sends. The newest request
//! of a tab is its current one, and `update` applies such an event only while
//! `is_current` holds for it. `forget` and `reset` leave a tab with no
//! current request, so every event still in flight for it is dropped.

use std::collections::{HashMap, HashSet};

use crate::app::Tab;

/// One list fetch of one tab. Ids are never reused within a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RequestId(u64);

#[derive(Debug, Default)]
pub struct TabFetches {
    loading: HashSet<Tab>,
    loaded: HashSet<Tab>,
    refreshed: HashSet<Tab>,
    current: HashMap<Tab, RequestId>,
    last_request: u64,
}

impl TabFetches {
    pub fn is_loading(&self, tab: Tab) -> bool {
        self.loading.contains(&tab)
    }

    pub fn is_loaded(&self, tab: Tab) -> bool {
        self.loaded.contains(&tab)
    }

    pub fn is_refreshed(&self, tab: Tab) -> bool {
        self.refreshed.contains(&tab)
    }

    /// Whether a fetch of any tab is in flight.
    pub fn is_any_loading(&self) -> bool {
        !self.loading.is_empty()
    }

    /// A new request for `tab`, which replaces the one in flight as the
    /// tab's current request.
    pub fn begin(&mut self, tab: Tab) -> RequestId {
        self.last_request += 1;
        let request = RequestId(self.last_request);
        self.current.insert(tab, request);
        request
    }

    /// Whether `request` is `tab`'s current request.
    pub fn is_current(&self, tab: Tab, request: RequestId) -> bool {
        self.current.get(&tab) == Some(&request)
    }

    /// Marks a fetch of `tab` as in flight.
    pub fn start(&mut self, tab: Tab) {
        self.loading.insert(tab);
    }

    /// A fetch of `tab` ended: the tab is loaded and refreshed.
    pub fn complete(&mut self, tab: Tab) {
        self.loading.remove(&tab);
        self.loaded.insert(tab);
        self.refreshed.insert(tab);
    }

    /// Takes the in-flight mark off `tab` and leaves the rest.
    pub fn stop_loading(&mut self, tab: Tab) {
        self.loading.remove(&tab);
    }

    /// Takes the in-flight mark off every tab but `tab`.
    pub fn keep_loading_only(&mut self, tab: Tab) {
        self.loading.retain(|loading| *loading == tab);
    }

    /// `tab` holds rows read from the offline cache.
    pub fn restore_from_cache(&mut self, tab: Tab) {
        self.loaded.insert(tab);
    }

    /// Forgets everything about `tab`, so it is fetched when next shown,
    /// and drops the replies still in flight for it.
    pub fn forget(&mut self, tab: Tab) {
        self.loading.remove(&tab);
        self.loaded.remove(&tab);
        self.refreshed.remove(&tab);
        self.current.remove(&tab);
    }

    /// Every tab is fetched again when next shown, keeping its rows.
    pub fn invalidate_refreshed(&mut self) {
        self.refreshed.clear();
    }

    /// Forgets every tab, for a new scope. Request ids keep counting, so no
    /// reply from before the reset matches a request begun after it.
    pub fn reset(&mut self) {
        *self = Self {
            last_request: self.last_request,
            ..Self::default()
        };
    }

    #[cfg(test)]
    pub fn current_request(&self, tab: Tab) -> Option<RequestId> {
        self.current.get(&tab).copied()
    }

    #[cfg(test)]
    pub fn mark_refreshed(&mut self, tabs: impl IntoIterator<Item = Tab>) {
        self.refreshed.extend(tabs);
    }

    #[cfg(test)]
    pub fn stop_all_loading(&mut self) {
        self.loading.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn a_cache_restore_marks_the_tab_loaded_but_not_refreshed() {
        let mut fetches = TabFetches::default();

        fetches.restore_from_cache(Tab::Releases);

        assert!(fetches.is_loaded(Tab::Releases));
        assert!(!fetches.is_refreshed(Tab::Releases));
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
    fn invalidating_keeps_loaded_tabs_and_in_flight_fetches() {
        let mut fetches = TabFetches::default();
        fetches.complete(Tab::Issues);
        fetches.start(Tab::MergeRequests);

        fetches.invalidate_refreshed();

        assert!(!fetches.is_refreshed(Tab::Issues));
        assert!(fetches.is_loaded(Tab::Issues));
        assert!(fetches.is_loading(Tab::MergeRequests));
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
    fn reset_forgets_every_tab() {
        let mut fetches = TabFetches::default();
        fetches.complete(Tab::Issues);
        fetches.start(Tab::Jobs);

        fetches.reset();

        assert!(!fetches.is_any_loading());
        assert!(!fetches.is_loaded(Tab::Issues));
        assert!(!fetches.is_refreshed(Tab::Issues));
    }
}

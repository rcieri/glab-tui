//! Where the Dashboard's selection is, whose work it shows, and what each
//! selectable row lists.
//!
//! * **Opt-in tab:** `App::available_tabs` lists `Tab::Dashboard` only with
//!   `[dashboard] enabled = true` (`config::DashboardConfig`: `person`,
//!   `mr_idle_days`, `issue_idle_days`, `cards`). It is first in `Tab::ALL`,
//!   has no list/pane/columns of its own, and exposes
//!   `Action::DashboardCycleWindow` (`[keybindings.dashboard] cycle_window`).
//!   `Tab::dashboard_sources(scope, kind)` names the tabs it can summarize;
//!   `App::dashboard_cards()` takes the configured `[dashboard] cards` subset
//!   and order (dropping cards whose tab `layout.tabs` hides, and Contributors
//!   when neither MR/PR nor Issues is available) or, when `cards` is unset,
//!   every shown source in built-in order with Contributors after MR/PR and
//!   Issues.
//! * **Refreshing:** `fetch::spawn_refresh_dashboard` (via
//!   `spawn_refresh_shown_tab`) drives refreshes, never
//!   `spawn_refresh_active_tab` (`refresh_tab(Tab::Dashboard)` only sends
//!   `Event::DashboardRefreshed`). `App::dashboard_fetch_plan(DashboardRefresh)`
//!   picks sources from `App::needed_dashboard_sources()` (only the lists the
//!   shown tiles need, including MR/PR and Issues for Contributors, MR/PR
//!   while `person = "me"` still needs the signed-in login, and Issues in
//!   group scope when Milestones is shown) and whether the
//!   activity feed is read (when Contributors is shown in repo scope): `Full`
//!   reads every needed source; `Missing` only sources not yet refreshed
//!   (`TabFetches::is_refreshed`) and a `NotLoaded` feed; `Periodic` nothing
//!   until `SLOW_REFRESH_INTERVAL` (5 min) passes since `slow_refreshed_at`,
//!   then every needed source and the feed (except org pipelines, which only
//!   `Full`/`Missing` read). Every plan skips hidden or already-loading tabs
//!   and marks fetched tabs loading, and `Missing` and `Periodic` skip a
//!   source whose failure backoff has not passed (`TabFetches::is_due`).
//! * **Activity feed:** Repository scope reads `HISTORY_DAYS` (30) via
//!   `domain::contributions::list_contributions` into
//!   `DashboardState::contributions` (`ContributionFeed`, reset on scope
//!   change). Failed refreshes over a loaded feed (or a feed cut short by
//!   `read_error` over a complete one) keep the old feed and set
//!   `StaleData::RefreshFailed`.
//! * **Focus & navigation:** `DashboardFocus` (`Tab` -> `Cards` -> `Rows` ->
//!   `List`; cards without rows skip `Rows`). `DashboardState::leave` resets
//!   focus to `Tab` on any tab switch while keeping selections;
//!   `reset_for_scope` keeps the contributors view/sort and restores the
//!   configured person (never overwritten by `apply_config`). `step_card`
//!   strides by `grid_columns` from the last draw.
//! * **Queues, failures & counts:** MR queues use `MergeRequest::workflow` for
//!   the signed-in user and approvals otherwise; `needs_review_state` is
//!   omitted in GitHub orgs and `needs_due_dates` on GitHub. Cards show
//!   `Loading` or `TabFetches::failure_reason` (which `dashboard_card_shows_failure`
//!   suppresses duplicate toasts for) and `App::dashboard_count_cut`
//!   (`StateFilter` or `FetchLimit` at `Backend::max_listed_rows`).
//! * **Clock:** `App::dashboard_now()` reads `App::dashboard_clock`, which
//!   `advance_dashboard_clock` moves on from `Event::Tick` once the minute
//!   or the local date changed, so the cards and the queue tables count from
//!   one moment.
//! * **Queue tables:** `Enter` on an MR/PR or Issues queue row calls
//!   `App::open_queue_table`, setting `DashboardState::queue_table`
//!   (`QueueTable::Mrs` / `Issues`) and switching to that tab while keeping
//!   `App::shown_tab()` on the Dashboard; the MRs/PRs and Issues views
//!   (`shown_mr_queue`, `shown_issue_queue`, keyed row filters) filter live
//!   to the queue, `Esc` calls `close_queue_table`, and
//!   `shown_queue()` previews the hovered queue unfocused before `Enter`.
//! * **E2E coverage:** `tests/e2e/dashboard.rs` (driven by `events.json` /
//!   `gh_events.json` with `cat_relative` `HOURS_AGO_<n>` placeholders).

use crate::app::App;
use crate::backend::BackendKind;
use crate::domain::contributions::{Contribution, ContributionHistory, TargetKind};
use crate::domain::dashboard::{
    self, Activity, ActivityWindow, IssueQueue, MilestoneProgress, MrQueue, Now, Person,
    recent_activity,
};
use crate::domain::issues::Issue;
use crate::domain::mr::MergeRequest;
use crate::domain::pipelines::Pipeline;
use crate::domain::releases::Release;
use crate::domain::state_query::StateQuery;
use crate::tab::Tab;
use crate::tab_fetches::Trigger;
use crate::utils::format::parse_rfc3339;
use chrono::{DateTime, Utc};
use ratatui::layout::Rect;
use std::cell::Cell;
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// How often the periodic refresh reads the Dashboard's lists and activity
/// feed again. The Dashboard reads several lists per refresh, so it waits
/// longer than a single list tab does.
pub const SLOW_REFRESH_INTERVAL: Duration = Duration::from_secs(5 * 60);

/// How much a Dashboard refresh reads again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DashboardRefresh {
    /// Every list and the activity feed: startup, a scope switch, the
    /// refresh key, a page size change.
    Full,
    /// Only what was not read yet: switching to the tab.
    Missing,
    /// The timer: every list but org pipelines, and the activity feed, once
    /// `SLOW_REFRESH_INTERVAL` has passed since they were last read.
    Periodic,
}

/// What one Dashboard refresh fetches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DashboardFetchPlan {
    pub sources: Vec<Tab>,
    pub reads_activity: bool,
    /// Whether this refresh restarts `SLOW_REFRESH_INTERVAL`. Unlike
    /// `reads_activity`, also in group scope, which has no activity feed, so
    /// there entering the tab restarts it only when a list is read.
    pub restarts_slow_refresh: bool,
}

impl DashboardFetchPlan {
    pub fn fetches_nothing(&self) -> bool {
        self.sources.is_empty() && !self.reads_activity
    }
}

/// The repository's activity feed as the Dashboard last fetched it.
#[derive(Debug, Default, Clone)]
pub enum ContributionFeed {
    /// Not fetched yet, or not available in the current scope.
    #[default]
    NotLoaded,
    Loaded(ContributionHistory),
    Failed(String),
}

impl ContributionFeed {
    pub fn contributions(&self) -> &[Contribution] {
        match self {
            ContributionFeed::Loaded(history) => &history.contributions,
            ContributionFeed::NotLoaded | ContributionFeed::Failed(_) => &[],
        }
    }

    /// The oldest event read when the feed stopped short of `since`.
    pub fn cut_off_after(&self, since: DateTime<Utc>) -> Option<&str> {
        let ContributionFeed::Loaded(history) = self else {
            return None;
        };
        let cut_off_at = history.cut_off_at.as_deref()?;
        parse_rfc3339(cut_off_at)
            .is_some_and(|at| at > since)
            .then_some(cut_off_at)
    }

    /// Why the shown feed stopped early, when a page after the first failed.
    pub fn read_error(&self) -> Option<&str> {
        match self {
            ContributionFeed::Loaded(history) => history.read_error.as_deref(),
            ContributionFeed::NotLoaded | ContributionFeed::Failed(_) => None,
        }
    }
}

/// Why a card's counts may leave out open MRs/PRs or issues.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CountCut {
    /// The list holds as many rows as one fetch returns, so older rows may
    /// not have been read.
    FetchLimit(usize),
    /// The State filter had the server list no open rows.
    StateFilter,
}

/// What the Contributors card counts per person.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum ContributorsView {
    /// Open MRs/PRs, pending reviews, assigned and overdue issues.
    #[default]
    OpenWork,
    /// Pushes, comments, thread comments and reviews in the window.
    Activity(ActivityWindow),
}

impl ContributorsView {
    pub const ALL: [ContributorsView; 4] = [
        ContributorsView::OpenWork,
        ContributorsView::Activity(ActivityWindow::Day),
        ContributorsView::Activity(ActivityWindow::Week),
        ContributorsView::Activity(ActivityWindow::Month),
    ];
    pub const COLUMN_COUNT: usize = 4;

    pub fn next(self) -> Self {
        let current = Self::ALL.iter().position(|view| *view == self).unwrap_or(0);
        Self::ALL[(current + 1) % Self::ALL.len()]
    }

    pub fn columns(self, kind: BackendKind) -> [&'static str; Self::COLUMN_COUNT] {
        match self {
            ContributorsView::OpenWork => [
                if kind.is_github() { "PRs" } else { "MRs" },
                "rev",
                "iss",
                "ovd",
            ],
            ContributorsView::Activity(_) => ["psh", "com", "thr", "rvw"],
        }
    }

    /// The column of overdue issues, whose count turns a person's row red.
    pub fn overdue_column(self) -> Option<usize> {
        match self {
            ContributorsView::OpenWork => Some(3),
            ContributorsView::Activity(_) => None,
        }
    }

    /// The window whose contributions the item list shows. Open work counts
    /// none, so its list shows all of the feed that is read.
    pub fn activity_window(self) -> ActivityWindow {
        match self {
            ContributorsView::OpenWork => ActivityWindow::Month,
            ContributorsView::Activity(window) => window,
        }
    }

    pub fn activity_since(self, now: Now) -> DateTime<Utc> {
        self.activity_window().starts_at(now)
    }
}

/// The Contributors column people are ordered by. Unsorted, they are listed
/// by login, so the card is not a ranking unless asked to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContributorSort {
    pub column: usize,
    pub is_descending: bool,
}

/// Whose work the Dashboard shows.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub enum DashboardPerson {
    /// The signed-in user.
    #[default]
    Me,
    Everyone,
    User(String),
}

impl DashboardPerson {
    /// `me`, `everyone` or a login, each with or without an `@` (`@me` is
    /// how `gh` and `glab` spell the signed-in user), as `dashboard.person`
    /// takes it.
    pub fn from_config(value: &str) -> Self {
        let value = value.trim().trim_start_matches('@');
        if value.is_empty() || value.eq_ignore_ascii_case("me") {
            DashboardPerson::Me
        } else if value.eq_ignore_ascii_case("everyone") {
            DashboardPerson::Everyone
        } else {
            DashboardPerson::User(value.to_string())
        }
    }

    /// `Me` is the signed-in user, and everyone while their login is unknown.
    pub fn resolve<'a>(&'a self, signed_in: Option<&'a str>) -> Person<'a> {
        match self {
            DashboardPerson::Everyone => Person::Everyone,
            DashboardPerson::Me => signed_in.map_or(Person::Everyone, Person::User),
            DashboardPerson::User(login) => Person::User(login),
        }
    }
}

/// A card on the Dashboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DashboardCard {
    MergeRequests,
    Issues,
    Contributors,
    Pipelines,
    Milestones,
    Releases,
}

impl DashboardCard {
    pub const ALL: [DashboardCard; 6] = [
        Self::MergeRequests,
        Self::Issues,
        Self::Contributors,
        Self::Pipelines,
        Self::Milestones,
        Self::Releases,
    ];

    pub fn config_name(self) -> &'static str {
        match self {
            Self::MergeRequests => "merge_requests",
            Self::Issues => "issues",
            Self::Contributors => "contributors",
            Self::Pipelines => "pipelines",
            Self::Milestones => "milestones",
            Self::Releases => "releases",
        }
    }

    pub fn from_config_name(name: &str) -> Option<Self> {
        match name.to_lowercase().as_str() {
            "merge_requests" => Some(Self::MergeRequests),
            "contributors" => Some(Self::Contributors),
            _ => Tab::from_str(name).and_then(Self::for_tab),
        }
    }

    pub fn title(self, kind: BackendKind, icons: &crate::config::Icons) -> String {
        match self {
            Self::MergeRequests => Tab::MergeRequests.title(kind, icons),
            Self::Issues => Tab::Issues.title(kind, icons),
            Self::Contributors => format!("{} Contributors", icons.user),
            Self::Pipelines => Tab::Pipelines.title(kind, icons),
            Self::Milestones => Tab::Milestones.title(kind, icons),
            Self::Releases => Tab::Releases.title(kind, icons),
        }
    }

    /// The card summarizing `tab`'s list.
    pub fn for_tab(tab: Tab) -> Option<Self> {
        match tab {
            Tab::MergeRequests => Some(Self::MergeRequests),
            Tab::Issues => Some(Self::Issues),
            Tab::Pipelines => Some(Self::Pipelines),
            Tab::Milestones => Some(Self::Milestones),
            Tab::Releases => Some(Self::Releases),
            _ => None,
        }
    }

    /// The tab whose list the card summarizes. Contributors draws on several.
    pub fn tab(self) -> Option<Tab> {
        match self {
            Self::MergeRequests => Some(Tab::MergeRequests),
            Self::Issues => Some(Tab::Issues),
            Self::Contributors => None,
            Self::Pipelines => Some(Tab::Pipelines),
            Self::Milestones => Some(Tab::Milestones),
            Self::Releases => Some(Tab::Releases),
        }
    }

    /// Whether the card has lines of its own to pick before its item list.
    pub fn has_rows(self) -> bool {
        matches!(
            self,
            Self::MergeRequests | Self::Issues | Self::Contributors
        )
    }
}

/// One selectable line of the Dashboard: a queue, a person, or a whole card
/// that has no lines of its own to pick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DashboardRow {
    Mr(MrQueue),
    Issue(IssueQueue),
    Contributor(DashboardPerson),
    Card(DashboardCard),
}

impl DashboardRow {
    pub fn card(&self) -> DashboardCard {
        match self {
            DashboardRow::Mr(_) => DashboardCard::MergeRequests,
            DashboardRow::Issue(_) => DashboardCard::Issues,
            DashboardRow::Contributor(_) => DashboardCard::Contributors,
            DashboardRow::Card(card) => *card,
        }
    }
}

/// A queue of the MR/PR or Issues card listed in its tab's own table, with
/// that tab's keys: while one is open its tab is the active tab, drawn below
/// the Dashboard's cards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueTable {
    Mrs(MrQueue),
    Issues(IssueQueue),
}

impl QueueTable {
    pub fn of_row(row: &DashboardRow) -> Option<Self> {
        match row {
            DashboardRow::Mr(queue) => Some(Self::Mrs(*queue)),
            DashboardRow::Issue(queue) => Some(Self::Issues(*queue)),
            DashboardRow::Contributor(_) | DashboardRow::Card(_) => None,
        }
    }

    pub fn tab(self) -> Tab {
        match self {
            Self::Mrs(_) => Tab::MergeRequests,
            Self::Issues(_) => Tab::Issues,
        }
    }
}

/// An issue queue with everything besides the issue that
/// `IssueQueue::holds` reads, the key of the Issues view's row filter.
#[derive(Debug, Clone, Hash)]
pub struct IssueQueueView {
    queue: IssueQueue,
    /// `None` for everyone.
    person: Option<String>,
    now: Now,
}

impl IssueQueueView {
    pub fn holds(&self, issue: &Issue) -> bool {
        let person = self
            .person
            .as_deref()
            .map_or(Person::Everyone, Person::User);
        self.queue.holds(issue, person, self.now)
    }
}

/// An MR/PR queue with everything besides the MR/PR that
/// `MrQueue::holds` reads, the key of the MRs/PRs view's row filter.
#[derive(Debug, Clone, Hash)]
pub struct MrQueueView {
    queue: MrQueue,
    /// `None` for everyone.
    person: Option<String>,
    /// The signed-in user's login, once the MR/PR list reports it.
    signed_in: Option<String>,
    now: Now,
}

impl MrQueueView {
    pub fn holds(&self, mr: &MergeRequest) -> bool {
        let person = self
            .person
            .as_deref()
            .map_or(Person::Everyone, Person::User);
        self.queue
            .holds(mr, person, self.signed_in.as_deref(), self.now)
    }
}

/// One entry of the list below the cards.
#[derive(Debug, Clone, Copy)]
pub enum DashboardItem<'a> {
    Activity(Activity<'a>),
    Pipeline(&'a Pipeline),
    Milestone(MilestoneProgress<'a>),
    Release(&'a Release),
}

/// Where the Dashboard's keys go. Each `Enter` goes one level down and each
/// `Esc` one level up.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum DashboardFocus {
    /// The tab itself: `h`/`l` still switch tabs.
    #[default]
    Tab,
    /// `h`/`j`/`k`/`l` move between cards.
    Cards,
    /// `j`/`k` pick a queue or a person of the selected card.
    Rows,
    /// `j`/`k` walk the item list.
    List,
}

/// A move between cards on the grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CardStep {
    Left,
    Right,
    Up,
    Down,
}

/// What `Enter` on the Dashboard leads to outside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DashboardAction {
    Stay,
    OpenIssue { project: String, iid: u64 },
    OpenMr { project: String, iid: u64 },
    OpenPipeline(u64),
    OpenMilestone(u64),
    OpenRelease(String),
}

#[derive(Debug, Default, Clone)]
pub struct DashboardState {
    pub person: DashboardPerson,
    pub focus: DashboardFocus,
    /// `None` until the first move, which leaves the first card selected.
    card: Option<DashboardCard>,
    /// The row last picked on each card.
    rows_by_card: HashMap<DashboardCard, DashboardRow>,
    pub list_cursor: usize,
    /// Cards per grid line in the last draw, the stride of `j`/`k` between
    /// cards. Only the draw knows the width that decides it.
    pub grid_columns: Cell<usize>,
    pub contributions: ContributionFeed,
    pub contributors_view: ContributorsView,
    pub contributors_sort: Option<ContributorSort>,
    /// When the activity feed and the slow lists were last requested.
    pub slow_refreshed_at: Option<Instant>,
    pub queue_table: Option<QueueTable>,
    /// Where the last draw put the open queue table, for mouse clicks.
    pub queue_table_area: Option<Rect>,
}

/// The cards `rows` belong to, in order.
fn cards_of(rows: &[DashboardRow]) -> Vec<DashboardCard> {
    let mut cards: Vec<DashboardCard> = Vec::new();
    for row in rows {
        if cards.last() != Some(&row.card()) {
            cards.push(row.card());
        }
    }
    cards
}

impl DashboardState {
    /// Leaving the tab hands `h`/`l` back to tab switching on return and
    /// closes the queue table. The selected card and rows stay.
    pub fn leave(&mut self) {
        self.focus = DashboardFocus::Tab;
        self.queue_table = None;
        self.queue_table_area = None;
    }

    /// A new repository or group: nothing selected, the configured person,
    /// the same view and sort.
    pub fn reset_for_scope(&mut self, person: DashboardPerson) {
        *self = DashboardState {
            person,
            contributors_view: self.contributors_view,
            contributors_sort: self.contributors_sort,
            ..DashboardState::default()
        };
    }

    /// The selected card among the ones `rows` belong to, the first one when
    /// the selection left them.
    pub fn selected_card(&self, rows: &[DashboardRow]) -> Option<DashboardCard> {
        self.card
            .filter(|card| rows.iter().any(|row| row.card() == *card))
            .or_else(|| rows.first().map(DashboardRow::card))
    }

    /// The selected card's picked row, its first one when the pick left the
    /// rows (a contributor with nothing open any more).
    pub fn selected_row<'a>(&'a self, rows: &'a [DashboardRow]) -> Option<&'a DashboardRow> {
        let card = self.selected_card(rows)?;
        self.rows_by_card
            .get(&card)
            .filter(|row| rows.contains(row))
            .or_else(|| rows.iter().find(|row| row.card() == card))
    }

    /// Move one row forward or back within the selected card, wrapping.
    pub fn step_row(&mut self, rows: &[DashboardRow], forward: bool) {
        let Some(card) = self.selected_card(rows) else {
            return;
        };
        let in_card: Vec<&DashboardRow> = rows.iter().filter(|row| row.card() == card).collect();
        let current = self
            .selected_row(rows)
            .and_then(|row| in_card.iter().position(|r| *r == row))
            .unwrap_or(0);
        let next = if forward {
            (current + 1) % in_card.len()
        } else {
            (current + in_card.len() - 1) % in_card.len()
        };
        let row = in_card[next].clone();
        self.rows_by_card.insert(card, row);
    }

    /// Select `row` and the card it belongs to.
    pub fn select_row(&mut self, row: Option<&DashboardRow>) {
        if let Some(row) = row {
            self.card = Some(row.card());
            self.rows_by_card.insert(row.card(), row.clone());
        }
    }

    /// Fixes the selected card to what `selected_card(rows)` currently
    /// resolves to, so reordering cards does not silently move the selection
    /// to whichever card lands first.
    pub fn pin_selected_card(&mut self, rows: &[DashboardRow]) {
        self.card = self.selected_card(rows);
    }

    /// Move to the neighbouring card on a grid `grid_columns` wide. A step
    /// off the grid stays put; down from a line whose card below is missing
    /// lands on the last card.
    pub fn step_card(&mut self, rows: &[DashboardRow], step: CardStep) {
        let cards = cards_of(rows);
        let Some(last) = cards.len().checked_sub(1) else {
            return;
        };
        let columns = self.grid_columns.get().max(1);
        let current = self
            .selected_card(rows)
            .and_then(|card| cards.iter().position(|c| *c == card))
            .unwrap_or(0);
        let next = match step {
            CardStep::Left => (!current.is_multiple_of(columns)).then(|| current - 1),
            CardStep::Right => {
                (current % columns + 1 < columns && current < last).then(|| current + 1)
            }
            CardStep::Up => current.checked_sub(columns),
            CardStep::Down if current + columns <= last => Some(current + columns),
            CardStep::Down => (current / columns < last / columns).then_some(last),
        };
        if let Some(next) = next {
            self.card = Some(cards[next]);
        }
    }

    fn select_edge_card(&mut self, rows: &[DashboardRow], is_last: bool) {
        let cards = cards_of(rows);
        let card = if is_last { cards.last() } else { cards.first() };
        if let Some(card) = card {
            self.card = Some(*card);
        }
    }

    /// Move the list cursor one item, staying within `len` items. A refresh
    /// can shrink the list under a cursor the readers only clamp, so the
    /// step starts from the clamped position.
    pub fn step_list(&mut self, len: usize, forward: bool) {
        let last = len.saturating_sub(1);
        let cursor = self.list_cursor.min(last);
        self.list_cursor = if forward {
            (cursor + 1).min(last)
        } else {
            cursor.saturating_sub(1)
        };
    }

    pub fn focus_list(&mut self) {
        self.focus = DashboardFocus::List;
        self.list_cursor = 0;
    }
}

/// Whole minutes since the epoch: the dashboard clock moves on when they
/// change.
fn minute_of(instant: DateTime<Utc>) -> i64 {
    instant.timestamp().div_euclid(60)
}

impl App {
    /// The dashboard clock, with the configured idle thresholds.
    pub fn dashboard_now(&self) -> Now {
        Now {
            idle: self.config.dashboard.idle_days(),
            ..self.dashboard_clock
        }
    }

    /// Moves the dashboard clock to the current moment once the minute or
    /// the local date changed. Called on every tick.
    pub fn advance_dashboard_clock(&mut self) {
        self.advance_dashboard_clock_to(Now::current(self.config.dashboard.idle_days()));
    }

    /// Moves the dashboard clock to `current` once the minute or the local
    /// date differs from the clock's. Returns whether it moved.
    pub(crate) fn advance_dashboard_clock_to(&mut self, current: Now) -> bool {
        let clock = self.dashboard_clock;
        let moved =
            current.today != clock.today || minute_of(current.instant) != minute_of(clock.instant);
        if moved {
            self.dashboard_clock = current;
        }
        moved
    }

    /// The tab the sidebar and the title show: the Dashboard while one of
    /// its queues is listed in the MRs/PRs or Issues table.
    pub fn shown_tab(&self) -> Tab {
        if self.dashboard.queue_table.is_some() {
            Tab::Dashboard
        } else {
            self.active_tab
        }
    }

    /// The queue whose rows the MRs/PRs or Issues table shows: the open
    /// queue table, or on the Dashboard the selected queue row, previewed
    /// in the same table before `Enter` opens it.
    pub fn shown_queue(&self) -> Option<QueueTable> {
        if self.dashboard.queue_table.is_some() {
            return self.dashboard.queue_table;
        }
        if self.active_tab != Tab::Dashboard {
            return None;
        }
        self.dashboard_selected_row(self.dashboard_now())
            .as_ref()
            .and_then(QueueTable::of_row)
    }

    /// The MR/PR queue the MRs/PRs table shows, if `shown_queue` is one.
    pub fn shown_mr_queue(&self) -> Option<MrQueueView> {
        let Some(QueueTable::Mrs(queue)) = self.shown_queue() else {
            return None;
        };
        let person = match self.dashboard_person() {
            Person::Everyone => None,
            Person::User(login) => Some(login.to_string()),
        };
        Some(MrQueueView {
            queue,
            person,
            signed_in: self.dashboard_signed_in_user().map(str::to_string),
            now: self.dashboard_now(),
        })
    }

    /// The issue queue the Issues table shows, if `shown_queue` is one.
    pub fn shown_issue_queue(&self) -> Option<IssueQueueView> {
        let Some(QueueTable::Issues(queue)) = self.shown_queue() else {
            return None;
        };
        let person = match self.dashboard_person() {
            Person::Everyone => None,
            Person::User(login) => Some(login.to_string()),
        };
        Some(IssueQueueView {
            queue,
            person,
            now: self.dashboard_now(),
        })
    }

    /// Lists `table` in its tab's table below the cards, on its first item.
    fn open_queue_table(&mut self, table: QueueTable) {
        self.switch_to_tab(table.tab());
        self.dashboard.queue_table = Some(table);
        self.dashboard.focus = DashboardFocus::List;
        match table {
            QueueTable::Mrs(_) => self.mrs.reset_cursor(),
            QueueTable::Issues(_) => self.issues.reset_cursor(),
        }
        self.update_filter_selection();
    }

    /// `Esc` in a queue table: back to the queues. Returns false when no
    /// queue table is open.
    pub fn close_queue_table(&mut self) -> bool {
        if self.dashboard.queue_table.is_none() {
            return false;
        }
        self.switch_to_tab(Tab::Dashboard);
        self.dashboard.focus = DashboardFocus::Rows;
        true
    }

    /// Where the active tab's table was last drawn: below the cards while a
    /// queue table is open, else the whole content area.
    pub fn table_area(&self) -> Option<Rect> {
        self.dashboard
            .queue_table_area
            .or(self.content_rect)
            .or_else(|| self.layout.as_ref().map(|l| l.content_area))
    }

    /// The Dashboard's cards in the current scope, in order, without the
    /// tabs the config disables. When `[dashboard] cards` is unset, uses the
    /// built-in order with Contributors following the MR/PR and issue cards
    /// it draws on.
    pub fn dashboard_cards(&self) -> Vec<DashboardCard> {
        let available = self.available_tabs();
        let sources = Tab::dashboard_sources(&self.scope, self.kind());
        if let Some(configured) = &self.config.dashboard.cards {
            let mut cards = Vec::with_capacity(configured.len());
            for &card in configured {
                if cards.contains(&card) {
                    continue;
                }
                let is_allowed = match card.tab() {
                    Some(tab) => sources.contains(&tab) && available.contains(&tab),
                    None => [Tab::MergeRequests, Tab::Issues]
                        .iter()
                        .any(|tab| sources.contains(tab) && available.contains(tab)),
                };
                if is_allowed {
                    cards.push(card);
                }
            }
            return cards;
        }
        let mut cards: Vec<DashboardCard> = self
            .shown_dashboard_sources()
            .filter_map(DashboardCard::for_tab)
            .collect();
        if let Some(last_source) = cards
            .iter()
            .rposition(|card| matches!(card, DashboardCard::MergeRequests | DashboardCard::Issues))
        {
            cards.insert(last_source + 1, DashboardCard::Contributors);
        }
        cards
    }

    /// The tabs the Dashboard summarizes in this scope that the config does
    /// not hide.
    fn shown_dashboard_sources(&self) -> impl Iterator<Item = Tab> + '_ {
        let available = self.available_tabs();
        Tab::dashboard_sources(&self.scope, self.kind())
            .iter()
            .copied()
            .filter(move |tab| available.contains(tab))
    }

    /// The tabs whose lists the shown Dashboard cards summarize (including
    /// MR/PR and Issues when Contributors is shown, MR/PR while `person` is
    /// `Me` and the signed-in login is still unknown, and Issues in group
    /// scope when Milestones is shown).
    pub(crate) fn needed_dashboard_sources(&self) -> Vec<Tab> {
        let cards = self.dashboard_cards();
        let has_contributors = cards.contains(&DashboardCard::Contributors);
        let needs_signed_in_for_issues = cards.contains(&DashboardCard::Issues)
            && self.dashboard.person == DashboardPerson::Me
            && self.dashboard_signed_in_user().is_none();
        let needs_issues_for_group_milestones =
            self.scope.is_group() && cards.contains(&DashboardCard::Milestones);
        self.shown_dashboard_sources()
            .filter(|tab| {
                let card_shown = DashboardCard::for_tab(*tab).is_some_and(|c| cards.contains(&c));
                let needed_by_contributors =
                    has_contributors && matches!(tab, Tab::MergeRequests | Tab::Issues);
                let needed_for_login = needs_signed_in_for_issues && *tab == Tab::MergeRequests;
                let needed_for_milestones =
                    needs_issues_for_group_milestones && *tab == Tab::Issues;
                card_shown || needed_by_contributors || needed_for_login || needed_for_milestones
            })
            .collect()
    }

    /// The lists, and whether the activity feed, a `refresh` reads. Lists
    /// already loading are left to the fetch in flight.
    pub fn dashboard_fetch_plan(&self, refresh: DashboardRefresh) -> DashboardFetchPlan {
        let is_slow_refresh_due = self
            .dashboard
            .slow_refreshed_at
            .is_none_or(|at| at.elapsed() >= SLOW_REFRESH_INTERVAL);
        let sources: Vec<Tab> = self
            .needed_dashboard_sources()
            .into_iter()
            .filter(|tab| {
                tab.is_listable_with(self.capabilities()) && !self.tab_fetches.is_loading(*tab)
            })
            .filter(|tab| match refresh {
                DashboardRefresh::Full => true,
                DashboardRefresh::Missing => {
                    self.tab_fetches
                        .is_due(*tab, self.last_tick, Trigger::Unrefreshed)
                }
                DashboardRefresh::Periodic => {
                    is_slow_refresh_due
                        && !self.is_read_only_on_request(*tab)
                        && self.tab_fetches.is_due(
                            *tab,
                            self.last_tick,
                            Trigger::Timer { elapsed: true },
                        )
                }
            })
            .collect();
        let needs_activity = self.scope.is_repository()
            && self
                .dashboard_cards()
                .contains(&DashboardCard::Contributors);
        let restarts_slow_refresh = match refresh {
            DashboardRefresh::Full => true,
            DashboardRefresh::Missing if !needs_activity => !sources.is_empty(),
            DashboardRefresh::Missing => {
                matches!(self.dashboard.contributions, ContributionFeed::NotLoaded)
            }
            DashboardRefresh::Periodic => is_slow_refresh_due,
        };
        DashboardFetchPlan {
            sources,
            reads_activity: needs_activity && restarts_slow_refresh,
            restarts_slow_refresh,
        }
    }

    /// Org pipelines cost one call per repository of the org, so the timer
    /// never reads them: only `Full` and `Missing` refreshes do.
    fn is_read_only_on_request(&self, tab: Tab) -> bool {
        tab == Tab::Pipelines && self.scope.is_group()
    }

    pub fn dashboard_signed_in_user(&self) -> Option<&str> {
        dashboard::signed_in_user(self.mrs.items())
    }

    /// Whose work the MR/PR and issue cards count.
    pub fn dashboard_person(&self) -> Person<'_> {
        self.dashboard
            .person
            .resolve(self.dashboard_signed_in_user())
    }

    /// GitHub issues have no due date.
    fn shows_due_dates(&self) -> bool {
        self.kind().is_gitlab()
    }

    /// A GitHub organization's PR search carries no review state.
    fn shows_review_state(&self) -> bool {
        !(self.kind().is_github() && self.scope.is_group())
    }

    /// Every selectable row, card by card.
    pub fn dashboard_rows(&self, now: Now) -> Vec<DashboardRow> {
        let shows_due_dates = self.shows_due_dates();
        let shows_review_state = self.shows_review_state();
        let mut rows = Vec::new();
        for card in self.dashboard_cards() {
            match card {
                DashboardCard::MergeRequests => rows.extend(
                    MrQueue::ALL
                        .into_iter()
                        .filter(|queue| shows_review_state || !queue.needs_review_state())
                        .map(DashboardRow::Mr),
                ),
                DashboardCard::Issues => rows.extend(
                    IssueQueue::ALL
                        .into_iter()
                        .filter(|queue| shows_due_dates || !queue.needs_due_dates())
                        .map(DashboardRow::Issue),
                ),
                DashboardCard::Contributors => {
                    rows.push(DashboardRow::Contributor(DashboardPerson::Everyone));
                    rows.push(DashboardRow::Contributor(DashboardPerson::Me));
                    rows.extend(self.sorted_contributors(now).into_iter().map(|login| {
                        DashboardRow::Contributor(DashboardPerson::User(login.to_string()))
                    }));
                }
                card => rows.push(DashboardRow::Card(card)),
            }
        }
        rows
    }

    /// What the list below the cards shows for the selected row.
    pub fn dashboard_items(&self, now: Now) -> Vec<DashboardItem<'_>> {
        let rows = self.dashboard_rows(now);
        self.dashboard_items_for(self.dashboard.selected_row(&rows), now)
    }

    /// What `row` lists: a queue's items, a contributor's activity, a
    /// card's pipelines, milestones or releases.
    pub fn dashboard_items_for(
        &self,
        row: Option<&DashboardRow>,
        now: Now,
    ) -> Vec<DashboardItem<'_>> {
        let signed_in = self.dashboard_signed_in_user();
        let person = self.dashboard_person();
        let (issues, mrs) = (self.issues.items(), self.mrs.items());
        let contributions = self.dashboard.contributions.contributions();
        let since = self.dashboard.contributors_view.activity_since(now);
        match row {
            Some(DashboardRow::Mr(queue)) => queue
                .list(mrs, person, signed_in, now)
                .into_iter()
                .map(|mr| DashboardItem::Activity(Activity::MergeRequest(mr)))
                .collect(),
            Some(DashboardRow::Issue(queue)) => queue
                .list(issues, person, now)
                .into_iter()
                .map(|issue| DashboardItem::Activity(Activity::Issue(issue)))
                .collect(),
            Some(DashboardRow::Contributor(contributor)) => recent_activity(
                issues,
                mrs,
                contributions,
                contributor.resolve(signed_in),
                since,
            )
            .into_iter()
            .map(DashboardItem::Activity)
            .collect(),
            Some(DashboardRow::Card(DashboardCard::Pipelines)) => self
                .root_pipelines()
                .iter()
                .map(DashboardItem::Pipeline)
                .collect(),
            Some(DashboardRow::Card(DashboardCard::Milestones)) => dashboard::upcoming_milestones(
                self.milestones.items(),
                |iid| self.milestone_progress(iid),
                now.today,
                usize::MAX,
            )
            .into_iter()
            .map(DashboardItem::Milestone)
            .collect(),
            Some(DashboardRow::Card(DashboardCard::Releases)) => self
                .releases
                .items()
                .iter()
                .map(DashboardItem::Release)
                .collect(),
            Some(DashboardRow::Card(_)) | None => {
                recent_activity(issues, mrs, contributions, person, since)
                    .into_iter()
                    .map(DashboardItem::Activity)
                    .collect()
            }
        }
    }

    /// Why `card`'s counts may be short. Activity counts carry their own
    /// note, `ContributionFeed::cut_off_after`.
    pub fn dashboard_count_cut(&self, card: DashboardCard) -> Option<CountCut> {
        match card {
            DashboardCard::MergeRequests => self.listing_cut(Tab::MergeRequests),
            DashboardCard::Issues => self.listing_cut(Tab::Issues),
            DashboardCard::Contributors
                if self.dashboard.contributors_view == ContributorsView::OpenWork =>
            {
                self.listing_cut(Tab::MergeRequests)
                    .or_else(|| self.listing_cut(Tab::Issues))
            }
            _ => None,
        }
    }

    /// Why `tab`'s list may be missing open rows the queues count.
    fn listing_cut(&self, tab: Tab) -> Option<CountCut> {
        if !self.requested_state_query(tab).includes(StateQuery::Open) {
            return Some(CountCut::StateFilter);
        }
        let listed = match tab {
            Tab::MergeRequests => self.mrs.items().len(),
            Tab::Issues => self.issues.items().len(),
            _ => return None,
        };
        let client = self.gitlab_client.as_ref()?;
        let limit =
            client
                .backend
                .max_listed_rows(&self.scope, client.page_size, client.api_per_page);
        (listed >= limit).then_some(CountCut::FetchLimit(limit))
    }

    /// Whether a Dashboard card on screen already draws `reason` as why
    /// `tab`'s list failed, so a toast would only repeat it.
    pub fn dashboard_card_shows_failure(&self, tab: Tab, reason: &str) -> bool {
        self.shown_tab() == Tab::Dashboard
            && self
                .tab_fetches
                .failure_reason(tab)
                .is_some_and(|shown| shown == reason)
            && self
                .dashboard_cards()
                .into_iter()
                .any(|card| card.tab() == Some(tab))
    }

    /// The Contributors card's numbers for `person` in its current view.
    /// `None` for the signed-in user while their login is unknown, and a
    /// `None` cell for a column the host or scope cannot fill.
    pub fn contributor_stats(
        &self,
        person: &DashboardPerson,
        now: Now,
    ) -> Option<[Option<usize>; ContributorsView::COLUMN_COUNT]> {
        let signed_in = self.dashboard_signed_in_user();
        if *person == DashboardPerson::Me && signed_in.is_none() {
            return None;
        }
        let person = person.resolve(signed_in);
        Some(match self.dashboard.contributors_view {
            ContributorsView::OpenWork => {
                let load = dashboard::workload(
                    self.issues.items(),
                    self.mrs.items(),
                    person,
                    signed_in,
                    now,
                );
                [
                    Some(load.open_mrs),
                    self.shows_review_state().then_some(load.reviews),
                    Some(load.open_issues),
                    self.shows_due_dates().then_some(load.overdue_issues),
                ]
            }
            ContributorsView::Activity(window) => {
                let counts = dashboard::activity_counts(
                    self.dashboard.contributions.contributions(),
                    person,
                    window.starts_at(now),
                );
                [
                    Some(counts.pushes),
                    Some(counts.comments),
                    Some(counts.threads),
                    Some(counts.reviews),
                ]
            }
        })
    }

    /// Contributors other than the signed-in user, by login, or by the
    /// sort column with the login breaking ties.
    fn sorted_contributors(&self, now: Now) -> Vec<&str> {
        let mut logins = dashboard::contributor_logins(
            self.issues.items(),
            self.mrs.items(),
            self.dashboard.contributions.contributions(),
            self.dashboard_signed_in_user(),
        );
        let Some(sort) = self.dashboard.contributors_sort else {
            return logins;
        };
        logins.sort_by_cached_key(|login| {
            let value = self
                .contributor_stats(&DashboardPerson::User(login.to_string()), now)
                .and_then(|stats| stats[sort.column])
                .unwrap_or(0);
            let key = if sort.is_descending {
                usize::MAX - value
            } else {
                value
            };
            (key, login.to_string())
        });
        logins
    }

    /// A fetched activity feed replaces the shown one. A failed refresh over
    /// a feed already shown keeps it and marks the Dashboard stale, the way
    /// a list tab keeps its rows, and so does a feed cut short by a failed
    /// page over a complete one.
    pub fn apply_contributions(&mut self, result: Result<ContributionHistory, String>) {
        let is_complete_feed_shown = matches!(
            &self.dashboard.contributions,
            ContributionFeed::Loaded(history) if history.read_error.is_none()
        );
        match result {
            Ok(history) if history.read_error.is_some() && is_complete_feed_shown => {
                self.tab_fetches.mark_refresh_failed(Tab::Dashboard);
            }
            Ok(history) if history.read_error.is_some() => {
                self.dashboard.contributions = ContributionFeed::Loaded(history);
            }
            Ok(history) => {
                self.dashboard.contributions = ContributionFeed::Loaded(history);
                self.tab_fetches.clear_stale(Tab::Dashboard);
            }
            Err(_) if matches!(self.dashboard.contributions, ContributionFeed::Loaded(_)) => {
                self.tab_fetches.mark_refresh_failed(Tab::Dashboard);
            }
            Err(reason) => self.dashboard.contributions = ContributionFeed::Failed(reason),
        }
    }

    /// `cycle_window`: count open work, then the last day, week and month
    /// of activity.
    pub fn cycle_contributors_view(&mut self) {
        self.dashboard.contributors_view = self.dashboard.contributors_view.next();
    }

    /// `>` / `<` on the Dashboard: sort contributors by the next or previous
    /// column, highest first, with "by login" between the last and the first.
    pub fn cycle_contributors_sort(&mut self, forward: bool) {
        let positions = ContributorsView::COLUMN_COUNT + 1;
        let current = self
            .dashboard
            .contributors_sort
            .map_or(0, |sort| sort.column + 1);
        let next = if forward {
            (current + 1) % positions
        } else {
            (current + positions - 1) % positions
        };
        self.dashboard.contributors_sort = next.checked_sub(1).map(|column| ContributorSort {
            column,
            is_descending: true,
        });
    }

    /// `=` on the Dashboard: flip the contributor sort, if any.
    pub fn reverse_contributors_sort(&mut self) {
        if let Some(sort) = &mut self.dashboard.contributors_sort {
            sort.is_descending = !sort.is_descending;
        }
    }

    pub fn dashboard_selected_row(&self, now: Now) -> Option<DashboardRow> {
        let rows = self.dashboard_rows(now);
        self.dashboard.selected_row(&rows).cloned()
    }

    pub(crate) fn dashboard_selected_card(&self, now: Now) -> Option<DashboardCard> {
        let rows = self.dashboard_rows(now);
        self.dashboard.selected_card(&rows)
    }

    /// `j`/`k`: the card below or above, the next or previous row of the
    /// card, or item of the list, depending on the focus.
    pub fn step_dashboard(&mut self, forward: bool) {
        let now = self.dashboard_now();
        match self.dashboard.focus {
            DashboardFocus::Tab => {}
            DashboardFocus::Cards => {
                let rows = self.dashboard_rows(now);
                let step = if forward {
                    CardStep::Down
                } else {
                    CardStep::Up
                };
                self.dashboard.step_card(&rows, step);
            }
            DashboardFocus::Rows => {
                let rows = self.dashboard_rows(now);
                self.dashboard.step_row(&rows, forward);
            }
            DashboardFocus::List => {
                let len = self.dashboard_items(now).len();
                self.dashboard.step_list(len, forward);
            }
        }
    }

    /// `h`/`l` while the cards have the keys. Returns whether the Dashboard
    /// took the key: everywhere below the tab level, so a drill-down is not
    /// left for another tab by accident.
    pub fn step_dashboard_sideways(&mut self, step: CardStep) -> bool {
        if self.dashboard_cards().is_empty() {
            return false;
        }
        match self.dashboard.focus {
            DashboardFocus::Tab => false,
            DashboardFocus::Cards => {
                let rows = self.dashboard_rows(self.dashboard_now());
                self.dashboard.step_card(&rows, step);
                true
            }
            DashboardFocus::Rows | DashboardFocus::List => true,
        }
    }

    pub fn select_first_on_dashboard(&mut self) {
        self.select_edge_on_dashboard(false);
    }

    pub fn select_last_on_dashboard(&mut self) {
        self.select_edge_on_dashboard(true);
    }

    fn select_edge_on_dashboard(&mut self, is_last: bool) {
        let now = self.dashboard_now();
        match self.dashboard.focus {
            DashboardFocus::Tab => {}
            DashboardFocus::Cards => {
                let rows = self.dashboard_rows(now);
                self.dashboard.select_edge_card(&rows, is_last);
            }
            DashboardFocus::Rows => {
                let rows = self.dashboard_rows(now);
                let Some(card) = self.dashboard.selected_card(&rows) else {
                    return;
                };
                let mut in_card = rows.iter().filter(|row| row.card() == card);
                let row = if is_last {
                    in_card.next_back()
                } else {
                    in_card.next()
                };
                self.dashboard.select_row(row);
            }
            DashboardFocus::List => {
                self.dashboard.list_cursor = if is_last {
                    self.dashboard_items(now).len().saturating_sub(1)
                } else {
                    0
                };
            }
        }
    }

    /// `Enter` on the Dashboard: from the tab into the cards, from a card
    /// into its queues or people (or straight to its list when it has none),
    /// from a queue or person into its list, and from a listed item out to
    /// it in its tab. A person also becomes the one the cards count for.
    pub fn enter_dashboard(&mut self) -> DashboardAction {
        if self.dashboard_cards().is_empty() {
            self.dashboard.leave();
            return DashboardAction::Stay;
        }
        let now = self.dashboard_now();
        match self.dashboard.focus {
            DashboardFocus::Tab => {
                self.dashboard.focus = DashboardFocus::Cards;
                DashboardAction::Stay
            }
            DashboardFocus::Cards => {
                if self
                    .dashboard_selected_card(now)
                    .is_some_and(DashboardCard::has_rows)
                {
                    self.dashboard.focus = DashboardFocus::Rows;
                } else {
                    self.open_dashboard_list(now);
                }
                DashboardAction::Stay
            }
            DashboardFocus::Rows => {
                let row = self.dashboard_selected_row(now);
                if let Some(DashboardRow::Contributor(person)) = &row {
                    self.dashboard.person = person.clone();
                    self.dashboard.select_row(row.as_ref());
                }
                match row.as_ref().and_then(QueueTable::of_row) {
                    Some(_) if self.dashboard_items(now).is_empty() => {
                        self.show_notice("Nothing to list here".to_string());
                    }
                    Some(table) => self.open_queue_table(table),
                    None => self.open_dashboard_list(now),
                }
                DashboardAction::Stay
            }
            DashboardFocus::List => self.open_dashboard_item(now),
        }
    }

    fn open_dashboard_list(&mut self, now: Now) {
        if self.dashboard_items(now).is_empty() {
            self.show_notice("Nothing to list here".to_string());
        } else {
            self.dashboard.focus_list();
        }
    }

    fn open_dashboard_item(&mut self, now: Now) -> DashboardAction {
        let items = self.dashboard_items(now);
        let cursor = self
            .dashboard
            .list_cursor
            .min(items.len().saturating_sub(1));
        let mut notice = None;
        let action = match items.get(cursor) {
            Some(DashboardItem::Activity(Activity::Issue(issue))) => DashboardAction::OpenIssue {
                project: self.scope.project_of(&issue.project_path).to_string(),
                iid: issue.iid,
            },
            Some(DashboardItem::Activity(Activity::MergeRequest(mr))) => DashboardAction::OpenMr {
                project: self.scope.project_of(&mr.project_path).to_string(),
                iid: mr.iid,
            },
            Some(DashboardItem::Activity(Activity::Contribution(contribution))) => {
                match &contribution.target {
                    Some(target) => {
                        let project = self.scope.as_str().to_string();
                        let iid = target.iid;
                        match target.kind {
                            TargetKind::Issue => DashboardAction::OpenIssue { project, iid },
                            TargetKind::MergeRequest => DashboardAction::OpenMr { project, iid },
                        }
                    }
                    None => {
                        notice = Some("This activity has no issue or MR/PR to open");
                        DashboardAction::Stay
                    }
                }
            }
            Some(DashboardItem::Pipeline(pipeline)) => DashboardAction::OpenPipeline(pipeline.id),
            Some(DashboardItem::Milestone(progress)) => {
                DashboardAction::OpenMilestone(progress.milestone.iid)
            }
            Some(DashboardItem::Release(release)) => {
                DashboardAction::OpenRelease(release.tag_name.clone())
            }
            None => DashboardAction::Stay,
        };
        if let Some(notice) = notice {
            self.show_notice(notice);
        }
        action
    }

    /// `Esc` on the Dashboard: one level up. Returns false at the tab level,
    /// where `Esc` keeps its other meanings.
    pub fn leave_dashboard_level(&mut self) -> bool {
        self.dashboard.focus = match self.dashboard.focus {
            DashboardFocus::Tab => return false,
            DashboardFocus::Cards => DashboardFocus::Tab,
            DashboardFocus::Rows => DashboardFocus::Cards,
            DashboardFocus::List => {
                let now = self.dashboard_now();
                if self
                    .dashboard_selected_card(now)
                    .is_some_and(DashboardCard::has_rows)
                {
                    DashboardFocus::Rows
                } else {
                    DashboardFocus::Cards
                }
            }
        };
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scope::Scope;
    use rstest::rstest;

    /// Five cards on a grid two wide: MRs and Contributors with rows, then
    /// Pipelines, Milestones and Releases.
    fn rows() -> Vec<DashboardRow> {
        vec![
            DashboardRow::Mr(MrQueue::Open),
            DashboardRow::Mr(MrQueue::Drafts),
            DashboardRow::Contributor(DashboardPerson::Everyone),
            DashboardRow::Contributor(DashboardPerson::User("ada".to_string())),
            DashboardRow::Card(DashboardCard::Pipelines),
            DashboardRow::Card(DashboardCard::Milestones),
            DashboardRow::Card(DashboardCard::Releases),
        ]
    }

    fn grid_state() -> DashboardState {
        let state = DashboardState::default();
        state.grid_columns.set(2);
        state
    }

    #[test]
    fn the_dashboard_clock_moves_on_with_the_minute_or_the_local_date() {
        use chrono::{NaiveDate, TimeZone};
        let at = |minute, second, day| Now {
            instant: Utc
                .with_ymd_and_hms(2026, 12, 6, 15, minute, second)
                .unwrap(),
            today: NaiveDate::from_ymd_opt(2026, 12, day).unwrap(),
            idle: dashboard::IdleDays::default(),
        };
        let mut app = App::default();
        app.dashboard_clock = at(37, 10, 6);

        assert!(!app.advance_dashboard_clock_to(at(37, 59, 6)));
        assert_eq!(app.dashboard_now().instant, at(37, 10, 6).instant);
        assert!(app.advance_dashboard_clock_to(at(38, 0, 6)));
        assert_eq!(app.dashboard_now().instant, at(38, 0, 6).instant);
        assert!(
            app.advance_dashboard_clock_to(at(38, 1, 7)),
            "the local date changed within the minute"
        );
        assert_eq!(app.dashboard_now().today, at(38, 1, 7).today);

        app.config.dashboard.issue_idle_days = 3;
        assert_eq!(app.dashboard_now().idle.issues, 3);
    }

    fn queue_issue(iid: u64, assignee: Option<&str>, updated_at: &str, due_date: &str) -> Issue {
        Issue {
            iid,
            title: format!("Issue {iid}"),
            state: "opened".to_string(),
            labels: vec![],
            updated_at: updated_at.to_string(),
            created_at: None,
            closed_at: None,
            author: crate::domain::issues::Author {
                username: "author".to_string(),
            },
            milestone: None,
            assignees: assignee
                .map(|login| crate::domain::issues::Assignee {
                    username: login.to_string(),
                })
                .into_iter()
                .collect(),
            description: None,
            due_date: Some(due_date.to_string()),
            web_url: String::new(),
            project_path: "group/project".to_string(),
            related_mrs: None,
        }
    }

    /// An app on the Dashboard with `issues` listed and `queue` selected.
    fn previewing(issues: Vec<Issue>, queue: IssueQueue) -> App {
        let mut app = App::default();
        app.issues.set_items(issues);
        app.active_tab = Tab::Dashboard;
        app.dashboard.person = DashboardPerson::Everyone;
        app.dashboard.select_row(Some(&DashboardRow::Issue(queue)));
        app
    }

    fn previewed(app: &mut App) -> Vec<u64> {
        app.sync_list_views();
        app.issues.view_rows().map(|issue| issue.iid).collect()
    }

    #[test]
    fn previewing_a_queue_leaves_the_issues_cursor_on_its_issue() {
        let issues = vec![
            queue_issue(1, None, "", "2026-12-31"),
            queue_issue(2, Some("ada"), "", "2026-12-31"),
            queue_issue(3, None, "", "2026-12-31"),
        ];
        let mut app = previewing(issues, IssueQueue::Unassigned);
        app.active_tab = Tab::Issues;
        app.sync_list_views();
        app.issues.select(&("group/project".to_string(), 2));
        app.sync_list_views();

        app.active_tab = Tab::Dashboard;
        assert_eq!(previewed(&mut app), [1, 3]);

        app.active_tab = Tab::Issues;
        app.sync_list_views();
        assert_eq!(app.issues.cursor_row().map(|issue| issue.iid), Some(2));
    }

    #[test]
    fn the_issue_queue_preview_follows_every_input_the_queue_reads() {
        use chrono::{NaiveDate, TimeZone};
        let at = |minute, day| Now {
            instant: Utc.with_ymd_and_hms(2026, 12, 6, 15, minute, 0).unwrap(),
            today: NaiveDate::from_ymd_opt(2026, 12, day).unwrap(),
            idle: dashboard::IdleDays::default(),
        };
        let issues = vec![
            queue_issue(1, Some("ada"), "2026-12-01T15:00:00Z", "2026-12-31"),
            queue_issue(2, Some("bob"), "2026-12-05T15:00:30Z", "2026-12-06"),
            queue_issue(3, None, "2026-12-06T12:00:00Z", "2026-12-31"),
        ];
        let mut app = previewing(issues, IssueQueue::Idle);
        app.dashboard_clock = at(0, 6);
        app.config.dashboard.issue_idle_days = 3;
        assert_eq!(previewed(&mut app), [1]);

        app.config.dashboard.issue_idle_days = 0;
        assert_eq!(previewed(&mut app), [1, 2, 3], "the idle days changed");

        app.config.dashboard.issue_idle_days = 1;
        assert_eq!(previewed(&mut app), [1], "issue 2 is idle for under a day");

        assert!(app.advance_dashboard_clock_to(at(1, 6)));
        assert_eq!(previewed(&mut app), [1, 2], "the minute moved on");

        app.dashboard.person = DashboardPerson::User("ada".to_string());
        assert_eq!(previewed(&mut app), [1], "the person changed");

        app.dashboard.person = DashboardPerson::Everyone;
        app.dashboard
            .select_row(Some(&DashboardRow::Issue(IssueQueue::Overdue)));
        assert_eq!(previewed(&mut app), Vec::<u64>::new(), "the queue changed");

        assert!(app.advance_dashboard_clock_to(at(1, 7)));
        assert_eq!(previewed(&mut app), [2], "the local date moved on");
    }

    fn queue_mr(iid: u64, author: &str, updated_at: &str, draft: bool) -> MergeRequest {
        serde_json::from_value(serde_json::json!({
            "iid": iid,
            "title": format!("MR {iid}"),
            "state": "opened",
            "updated_at": updated_at,
            "author": { "username": author },
            "target_branch": "main",
            "draft": draft,
            "project_path": "group/project",
        }))
        .expect("a valid merge request")
    }

    /// An app on the Dashboard with `mrs` listed and `queue` selected.
    fn previewing_mrs(mrs: Vec<MergeRequest>, queue: MrQueue) -> App {
        let mut app = App::default();
        app.mrs.set_items(mrs);
        app.active_tab = Tab::Dashboard;
        app.dashboard.person = DashboardPerson::Everyone;
        app.dashboard.select_row(Some(&DashboardRow::Mr(queue)));
        app
    }

    fn previewed_mrs(app: &mut App) -> Vec<u64> {
        app.sync_list_views();
        app.mrs.view_rows().map(|mr| mr.iid).collect()
    }

    #[test]
    fn previewing_a_queue_leaves_the_mrs_cursor_on_its_mr() {
        let mrs = vec![
            queue_mr(1, "ada", "", true),
            queue_mr(2, "bob", "", false),
            queue_mr(3, "cy", "", true),
        ];
        let mut app = previewing_mrs(mrs, MrQueue::Drafts);
        app.active_tab = Tab::MergeRequests;
        app.sync_list_views();
        app.mrs.select(&("group/project".to_string(), 2));
        app.sync_list_views();

        app.active_tab = Tab::Dashboard;
        assert_eq!(previewed_mrs(&mut app), [1, 3]);

        app.active_tab = Tab::MergeRequests;
        app.sync_list_views();
        assert_eq!(app.mrs.cursor_row().map(|mr| mr.iid), Some(2));
    }

    #[test]
    fn the_mr_queue_preview_follows_every_input_the_queue_reads() {
        use chrono::{NaiveDate, TimeZone};
        let at = |minute| Now {
            instant: Utc.with_ymd_and_hms(2026, 12, 6, 15, minute, 0).unwrap(),
            today: NaiveDate::from_ymd_opt(2026, 12, 6).unwrap(),
            idle: dashboard::IdleDays::default(),
        };
        let mrs = vec![
            queue_mr(1, "ada", "2026-12-01T15:00:00Z", false),
            queue_mr(2, "bob", "2026-12-05T15:00:30Z", true),
            queue_mr(3, "cy", "2026-12-06T12:00:00Z", false),
        ];
        let mut app = previewing_mrs(mrs, MrQueue::Idle);
        app.dashboard_clock = at(0);
        app.config.dashboard.mr_idle_days = 3;
        assert_eq!(previewed_mrs(&mut app), [1]);

        app.config.dashboard.mr_idle_days = 0;
        assert_eq!(previewed_mrs(&mut app), [1, 2, 3], "the idle days changed");

        app.config.dashboard.mr_idle_days = 1;
        assert_eq!(previewed_mrs(&mut app), [1], "MR 2 is idle for under a day");

        assert!(app.advance_dashboard_clock_to(at(1)));
        assert_eq!(previewed_mrs(&mut app), [1, 2], "the minute moved on");

        app.dashboard.person = DashboardPerson::User("ada".to_string());
        assert_eq!(previewed_mrs(&mut app), [1], "the person changed");

        app.dashboard.person = DashboardPerson::Everyone;
        app.dashboard
            .select_row(Some(&DashboardRow::Mr(MrQueue::Drafts)));
        assert_eq!(previewed_mrs(&mut app), [2], "the queue changed");
    }

    #[test]
    fn row_steps_stay_inside_the_selected_card_and_wrap() {
        let rows = rows();
        let mut state = grid_state();
        assert_eq!(state.selected_row(&rows), Some(&rows[0]));

        state.step_row(&rows, false);
        assert_eq!(state.selected_row(&rows), Some(&rows[1]));
        state.step_row(&rows, true);
        assert_eq!(state.selected_row(&rows), Some(&rows[0]));
    }

    #[test]
    fn card_steps_follow_the_grid_and_stop_at_its_edges() {
        let rows = rows();
        let mut state = grid_state();
        let card = |state: &DashboardState| state.selected_card(&rows);

        state.step_card(&rows, CardStep::Left);
        state.step_card(&rows, CardStep::Up);
        assert_eq!(card(&state), Some(DashboardCard::MergeRequests));
        state.step_card(&rows, CardStep::Right);
        assert_eq!(card(&state), Some(DashboardCard::Contributors));
        state.step_card(&rows, CardStep::Right);
        assert_eq!(card(&state), Some(DashboardCard::Contributors));
        state.step_card(&rows, CardStep::Down);
        assert_eq!(card(&state), Some(DashboardCard::Milestones));
        state.step_card(&rows, CardStep::Down);
        assert_eq!(
            card(&state),
            Some(DashboardCard::Releases),
            "down from a line with no card below lands on the last card"
        );
        state.step_card(&rows, CardStep::Up);
        assert_eq!(card(&state), Some(DashboardCard::Pipelines));
    }

    #[test]
    fn each_card_remembers_its_row_across_card_moves() {
        let rows = rows();
        let mut state = grid_state();
        state.step_row(&rows, true);
        state.step_card(&rows, CardStep::Right);
        assert_eq!(state.selected_row(&rows), Some(&rows[2]));
        state.step_card(&rows, CardStep::Left);
        assert_eq!(state.selected_row(&rows), Some(&rows[1]));
    }

    #[test]
    fn a_picked_contributor_who_left_the_rows_falls_back_to_the_cards_first_row() {
        let mut rows = rows();
        let mut state = grid_state();
        state.select_row(Some(&rows[3].clone()));
        rows.remove(3);

        assert_eq!(state.selected_row(&rows), Some(&rows[2]));
    }

    #[test]
    fn enter_drills_down_level_by_level_and_esc_climbs_back() {
        let mut app = App::default();
        app.config.dashboard.enabled = true;
        app.dashboard.grid_columns.set(3);
        assert_eq!(app.dashboard.focus, DashboardFocus::Tab);
        assert!(!app.leave_dashboard_level());

        app.enter_dashboard();
        assert_eq!(app.dashboard.focus, DashboardFocus::Cards);
        app.enter_dashboard();
        assert_eq!(app.dashboard.focus, DashboardFocus::Rows);

        assert!(app.leave_dashboard_level());
        assert_eq!(app.dashboard.focus, DashboardFocus::Cards);
        assert!(app.leave_dashboard_level());
        assert_eq!(app.dashboard.focus, DashboardFocus::Tab);
    }

    #[test]
    fn a_card_without_rows_lists_its_own_items() {
        use crate::domain::pipelines::Pipeline;
        let mut app = App::default();
        app.config.dashboard.enabled = true;
        app.pipeline_descent.on_screen_mut().set_items(vec![
            serde_json::from_value::<Pipeline>(serde_json::json!({
                "id": 41, "status": "failed", "ref": "main", "updated_at": "2026-10-28T00:00:00Z"
            }))
            .expect("valid pipeline"),
        ]);
        let now = app.dashboard_now();
        let pipelines = DashboardRow::Card(DashboardCard::Pipelines);
        app.dashboard.select_row(Some(&pipelines));
        app.dashboard.focus = DashboardFocus::Cards;

        app.enter_dashboard();
        assert_eq!(app.dashboard.focus, DashboardFocus::List);
        assert!(matches!(
            app.dashboard_items(now).as_slice(),
            [DashboardItem::Pipeline(pipeline)] if pipeline.id == 41
        ));
        assert_eq!(app.enter_dashboard(), DashboardAction::OpenPipeline(41));
        app.dashboard.focus = DashboardFocus::List;
        assert!(app.leave_dashboard_level());
        assert_eq!(app.dashboard.focus, DashboardFocus::Cards);
    }

    #[test]
    fn the_configured_person_accepts_me_everyone_and_a_login() {
        assert_eq!(DashboardPerson::from_config("me"), DashboardPerson::Me);
        assert_eq!(
            DashboardPerson::from_config("Everyone"),
            DashboardPerson::Everyone
        );
        assert_eq!(
            DashboardPerson::from_config("@ada"),
            DashboardPerson::User("ada".to_string())
        );
        assert_eq!(DashboardPerson::from_config("@me"), DashboardPerson::Me);
        assert_eq!(
            DashboardPerson::from_config("@Everyone"),
            DashboardPerson::Everyone
        );
    }

    #[test]
    fn the_open_work_header_names_prs_on_github_and_mrs_on_gitlab() {
        assert_eq!(
            ContributorsView::OpenWork.columns(BackendKind::GitHub),
            ["PRs", "rev", "iss", "ovd"]
        );
        assert_eq!(
            ContributorsView::OpenWork.columns(BackendKind::GitLab),
            ["MRs", "rev", "iss", "ovd"]
        );
    }

    #[test]
    fn only_open_work_has_an_overdue_column_and_it_is_the_ovd_one() {
        let columns = ContributorsView::OpenWork.columns(BackendKind::GitLab);
        assert_eq!(
            ContributorsView::OpenWork
                .overdue_column()
                .map(|column| columns[column]),
            Some("ovd")
        );
        assert_eq!(
            ContributorsView::Activity(ActivityWindow::Week).overdue_column(),
            None
        );
    }

    #[test]
    fn the_dashboard_tab_is_listed_only_once_enabled() {
        let mut app = App::default();
        assert!(!app.available_tabs().contains(&Tab::Dashboard));
        app.config.dashboard.enabled = true;
        assert!(app.available_tabs().contains(&Tab::Dashboard));
        app.config.layout.tabs = Some(
            Tab::ALL
                .into_iter()
                .filter(|&t| t != Tab::Dashboard)
                .collect(),
        );
        assert!(!app.available_tabs().contains(&Tab::Dashboard));
    }

    #[test]
    fn the_list_cursor_stays_on_the_listed_items() {
        let mut state = DashboardState::default();
        state.focus_list();
        state.step_list(2, true);
        state.step_list(2, true);
        assert_eq!(state.list_cursor, 1);
        state.step_list(2, false);
        state.step_list(2, false);
        assert_eq!(state.list_cursor, 0);

        state.list_cursor = 9;
        state.step_list(3, false);
        assert_eq!(state.list_cursor, 1);
    }

    #[test]
    fn contributors_list_by_login_until_sorted_by_a_column_highest_first() {
        use crate::domain::contributions::ContributionKind;
        let now = Now {
            instant: DateTime::parse_from_rfc3339("2026-10-29T12:00:00Z")
                .expect("valid time")
                .with_timezone(&Utc),
            today: chrono::NaiveDate::from_ymd_opt(2026, 10, 29).expect("valid date"),
            idle: dashboard::IdleDays::default(),
        };
        let commit = |author: &str| Contribution {
            id: format!("{author}-commit"),
            author: author.to_string(),
            kind: ContributionKind::Commit,
            created_at: "2026-10-28T00:00:00Z".to_string(),
            made_at: DateTime::parse_from_rfc3339("2026-10-28T00:00:00Z")
                .expect("valid time")
                .with_timezone(&Utc),
            summary: String::new(),
            target: None,
            location: None,
        };
        let mut app = App::default();
        app.dashboard.contributions = ContributionFeed::Loaded(ContributionHistory {
            contributions: vec![commit("bob"), commit("cy"), commit("cy")],
            cut_off_at: None,
            read_error: None,
        });
        app.dashboard.contributors_view = ContributorsView::Activity(ActivityWindow::Week);
        let contributors = |app: &App| -> Vec<String> {
            app.dashboard_rows(now)
                .into_iter()
                .filter_map(|row| match row {
                    DashboardRow::Contributor(DashboardPerson::User(login)) => Some(login),
                    _ => None,
                })
                .collect()
        };

        assert_eq!(contributors(&app), vec!["bob", "cy"]);
        app.cycle_contributors_sort(true);
        assert_eq!(
            app.contributor_stats(&DashboardPerson::User("cy".into()), now),
            Some([Some(2), Some(0), Some(0), Some(0)])
        );
        assert_eq!(contributors(&app), vec!["cy", "bob"]);
        app.reverse_contributors_sort();
        assert_eq!(contributors(&app), vec!["bob", "cy"]);
        app.cycle_contributors_sort(false);
        assert_eq!(app.dashboard.contributors_sort, None);
    }

    #[test]
    fn the_window_key_steps_from_open_work_through_day_week_and_month() {
        let mut view = ContributorsView::default();
        let mut seen = Vec::new();
        for _ in 0..ContributorsView::ALL.len() {
            view = view.next();
            seen.push(view);
        }
        assert_eq!(
            seen,
            vec![
                ContributorsView::Activity(ActivityWindow::Day),
                ContributorsView::Activity(ActivityWindow::Week),
                ContributorsView::Activity(ActivityWindow::Month),
                ContributorsView::OpenWork,
            ]
        );
    }

    #[test]
    fn me_stands_for_everyone_until_the_signed_in_login_is_known() {
        assert_eq!(DashboardPerson::Me.resolve(None), Person::Everyone);
        assert_eq!(
            DashboardPerson::Me.resolve(Some("ada")),
            Person::User("ada")
        );
    }

    fn repository_app() -> App {
        let mut app = App::default();
        app.config.dashboard.enabled = true;
        app.scope = crate::scope::Scope::Repository("group/project".to_string());
        app
    }

    #[test]
    fn the_periodic_refresh_reads_the_lists_and_activity_only_once_due() {
        let mut app = repository_app();
        app.dashboard.slow_refreshed_at = Some(Instant::now());
        assert_eq!(
            app.dashboard_fetch_plan(DashboardRefresh::Periodic),
            DashboardFetchPlan {
                sources: vec![],
                reads_activity: false,
                restarts_slow_refresh: false,
            }
        );

        app.dashboard.slow_refreshed_at = Instant::now().checked_sub(SLOW_REFRESH_INTERVAL);
        assert_eq!(
            app.dashboard_fetch_plan(DashboardRefresh::Periodic),
            DashboardFetchPlan {
                sources: vec![
                    Tab::MergeRequests,
                    Tab::Issues,
                    Tab::Pipelines,
                    Tab::Milestones,
                    Tab::Releases,
                ],
                reads_activity: true,
                restarts_slow_refresh: true,
            }
        );
    }

    #[test]
    fn the_periodic_refresh_in_group_scope_reads_milestones_only_once_due() {
        let mut app = App::default();
        app.config.dashboard.enabled = true;
        app.scope = crate::scope::Scope::Group("group".to_string());
        assert_eq!(
            app.dashboard_fetch_plan(DashboardRefresh::Periodic),
            DashboardFetchPlan {
                sources: vec![Tab::MergeRequests, Tab::Issues, Tab::Milestones],
                reads_activity: false,
                restarts_slow_refresh: true,
            }
        );

        app.dashboard.slow_refreshed_at = Some(Instant::now());
        assert_eq!(
            app.dashboard_fetch_plan(DashboardRefresh::Periodic),
            DashboardFetchPlan {
                sources: vec![],
                reads_activity: false,
                restarts_slow_refresh: false,
            }
        );
    }

    #[test]
    fn entering_a_group_dashboard_restarts_the_timer_only_when_it_reads_a_list() {
        let mut app = App::default();
        app.config.dashboard.enabled = true;
        app.scope = crate::scope::Scope::Group("group".to_string());
        assert!(
            app.dashboard_fetch_plan(DashboardRefresh::Missing)
                .restarts_slow_refresh
        );

        app.tab_fetches
            .mark_refreshed([Tab::MergeRequests, Tab::Issues, Tab::Milestones]);
        assert_eq!(
            app.dashboard_fetch_plan(DashboardRefresh::Missing),
            DashboardFetchPlan {
                sources: vec![],
                reads_activity: false,
                restarts_slow_refresh: false,
            }
        );
    }

    #[test]
    fn the_periodic_refresh_in_a_github_org_never_reads_pipelines() {
        let mut app = App::default();
        app.config.dashboard.enabled = true;
        app.scope = crate::scope::Scope::Group("org".to_string());
        app.gitlab_client = Some(crate::domain::client::GitlabClient {
            is_github: true,
            backend: crate::backend::create_backend(true),
            tx: None,
            page_size: 30,
            api_per_page: 30,
            show_read_notifications: false,
            opened_pipeline: None,
        });
        assert_eq!(
            app.dashboard_fetch_plan(DashboardRefresh::Periodic).sources,
            vec![Tab::MergeRequests, Tab::Issues]
        );
        assert_eq!(
            app.dashboard_fetch_plan(DashboardRefresh::Full).sources,
            vec![Tab::MergeRequests, Tab::Issues, Tab::Pipelines]
        );
    }

    #[test]
    fn a_github_org_lists_only_the_mr_queues_its_pr_search_can_fill() {
        let mut app = App::default();
        app.config.dashboard.enabled = true;
        app.scope = crate::scope::Scope::Group("org".to_string());
        app.gitlab_client = Some(crate::domain::client::GitlabClient {
            is_github: true,
            backend: crate::backend::create_backend(true),
            tx: None,
            page_size: 30,
            api_per_page: 30,
            show_read_notifications: false,
            opened_pipeline: None,
        });
        let mr_rows = |app: &App| -> Vec<MrQueue> {
            app.dashboard_rows(app.dashboard_now())
                .into_iter()
                .filter_map(|row| match row {
                    DashboardRow::Mr(queue) => Some(queue),
                    _ => None,
                })
                .collect()
        };

        assert_eq!(
            mr_rows(&app),
            vec![MrQueue::Open, MrQueue::Idle, MrQueue::Drafts]
        );
        app.scope = crate::scope::Scope::Repository("org/repo".to_string());
        assert_eq!(mr_rows(&app), MrQueue::ALL.to_vec());
    }

    #[test]
    fn open_work_leaves_the_columns_a_github_host_cannot_fill_unknown() {
        let mut app = App::default();
        app.config.dashboard.enabled = true;
        app.dashboard.contributors_view = ContributorsView::OpenWork;
        let now = app.dashboard_now();
        let ada = DashboardPerson::User("ada".to_string());

        assert_eq!(
            app.contributor_stats(&ada, now),
            Some([Some(0), Some(0), Some(0), Some(0)])
        );
        app.scope = crate::scope::Scope::Group("org".to_string());
        app.gitlab_client = Some(crate::domain::client::GitlabClient {
            is_github: true,
            backend: crate::backend::create_backend(true),
            tx: None,
            page_size: 30,
            api_per_page: 30,
            show_read_notifications: false,
            opened_pipeline: None,
        });
        assert_eq!(
            app.contributor_stats(&ada, now),
            Some([Some(0), None, Some(0), None])
        );
        app.scope = crate::scope::Scope::Repository("org/repo".to_string());
        assert_eq!(
            app.contributor_stats(&ada, now),
            Some([Some(0), Some(0), Some(0), None])
        );
    }

    #[test]
    fn a_refresh_skips_hidden_tabs_and_lists_already_loading() {
        let mut app = repository_app();
        app.config.layout.tabs = Some(
            Tab::ALL
                .into_iter()
                .filter(|&t| t != Tab::Releases)
                .collect(),
        );
        app.tab_fetches.start(Tab::Issues);

        assert_eq!(
            app.dashboard_fetch_plan(DashboardRefresh::Full).sources,
            vec![Tab::MergeRequests, Tab::Pipelines, Tab::Milestones]
        );
    }

    #[test]
    fn entering_the_tab_reads_only_what_was_not_read_yet() {
        let mut app = repository_app();
        app.tab_fetches
            .mark_refreshed([Tab::MergeRequests, Tab::Issues, Tab::Pipelines]);
        app.dashboard.contributions = ContributionFeed::Loaded(ContributionHistory::default());

        assert_eq!(
            app.dashboard_fetch_plan(DashboardRefresh::Missing),
            DashboardFetchPlan {
                sources: vec![Tab::Milestones, Tab::Releases],
                reads_activity: false,
                restarts_slow_refresh: false,
            }
        );
    }

    #[test]
    fn a_failed_activity_refresh_keeps_the_shown_feed_and_marks_it_stale() {
        let mut app = repository_app();
        app.apply_contributions(Err("boom".to_string()));
        assert!(matches!(
            &app.dashboard.contributions,
            ContributionFeed::Failed(reason) if reason == "boom"
        ));

        app.apply_contributions(Ok(ContributionHistory::default()));
        app.apply_contributions(Err("boom".to_string()));
        assert!(matches!(
            app.dashboard.contributions,
            ContributionFeed::Loaded(_)
        ));
        assert_eq!(
            app.tab_fetches.stale(Tab::Dashboard),
            Some(crate::app::StaleData::RefreshFailed)
        );

        app.apply_contributions(Ok(ContributionHistory::default()));
        assert_eq!(app.tab_fetches.stale(Tab::Dashboard), None);
    }

    #[test]
    fn a_feed_cut_short_by_a_failed_page_is_shown_but_never_replaces_a_complete_one() {
        let cut_short = ContributionHistory {
            cut_off_at: Some("2026-10-20T00:00:00Z".to_string()),
            read_error: Some("HTTP 502".to_string()),
            ..ContributionHistory::default()
        };
        let mut app = repository_app();
        app.apply_contributions(Ok(cut_short.clone()));
        assert!(matches!(
            &app.dashboard.contributions,
            ContributionFeed::Loaded(history) if history.read_error.is_some()
        ));
        assert_eq!(app.tab_fetches.stale(Tab::Dashboard), None);

        app.apply_contributions(Ok(ContributionHistory::default()));
        app.apply_contributions(Ok(cut_short));
        assert!(matches!(
            &app.dashboard.contributions,
            ContributionFeed::Loaded(history) if history.read_error.is_none()
        ));
        assert_eq!(
            app.tab_fetches.stale(Tab::Dashboard),
            Some(crate::app::StaleData::RefreshFailed)
        );
    }

    #[test]
    fn changing_the_theme_keeps_the_picked_contributor() {
        let mut app = repository_app();
        app.dashboard.person = DashboardPerson::User("ada".to_string());
        app.config.theme_preset = Some("nord".to_string());
        app.apply_config();

        assert_eq!(
            app.dashboard.person,
            DashboardPerson::User("ada".to_string())
        );
    }

    #[test]
    fn leaving_the_tab_hands_h_and_l_back_to_tab_switching() {
        let mut app = repository_app();
        app.active_tab = Tab::Dashboard;
        app.dashboard.focus = DashboardFocus::List;
        app.switch_to_tab(Tab::Issues);
        app.switch_to_tab(Tab::Dashboard);

        assert_eq!(app.dashboard.focus, DashboardFocus::Tab);
    }

    #[rstest]
    #[case::issue(|app: &mut App| {
        app.focus_issue(None, 1);
    })]
    #[case::mr(|app: &mut App| {
        app.focus_mr(None, 1);
    })]
    fn jumping_to_an_issue_or_mr_hands_h_and_l_back_on_return(#[case] jump: fn(&mut App)) {
        let mut app = repository_app();
        app.active_tab = Tab::Dashboard;
        app.dashboard.focus = DashboardFocus::List;
        jump(&mut app);
        app.switch_to_tab(Tab::Dashboard);

        assert_eq!(app.dashboard.focus, DashboardFocus::Tab);
    }

    #[test]
    fn a_scope_switch_drops_the_selection_and_restores_the_configured_person() {
        let mut app = repository_app();
        app.config.dashboard.person = "everyone".to_string();
        app.dashboard.person = DashboardPerson::User("ada".to_string());
        app.dashboard.focus = DashboardFocus::List;
        app.dashboard.list_cursor = 4;
        app.dashboard.contributors_view = ContributorsView::Activity(ActivityWindow::Week);
        app.reset_on_scope_change();

        assert_eq!(app.dashboard.person, DashboardPerson::Everyone);
        assert_eq!(app.dashboard.focus, DashboardFocus::Tab);
        assert_eq!(app.dashboard.list_cursor, 0);
        assert_eq!(
            app.dashboard.contributors_view,
            ContributorsView::Activity(ActivityWindow::Week)
        );
    }

    #[test]
    fn the_pipelines_card_lists_the_top_level_runs_during_a_descent() {
        let mut app = repository_app();
        let pipeline = |id: u64| {
            serde_json::from_value::<Pipeline>(serde_json::json!({
                "id": id, "status": "success", "ref": "main", "updated_at": "2026-10-28T00:00:00Z"
            }))
            .expect("a valid pipeline")
        };
        app.pipeline_descent
            .on_screen_mut()
            .set_items(vec![pipeline(41)]);
        app.descend_into(
            41,
            crate::domain::pipelines::ChildLevel {
                children: vec![pipeline(7)],
                ..Default::default()
            },
        );
        let ids: Vec<u64> = app
            .dashboard_items_for(
                Some(&DashboardRow::Card(DashboardCard::Pipelines)),
                app.dashboard_now(),
            )
            .iter()
            .filter_map(|item| match item {
                DashboardItem::Pipeline(pipeline) => Some(pipeline.id),
                _ => None,
            })
            .collect();

        assert_eq!(ids, vec![41]);
    }

    fn listing_app(is_github: bool, scope: Scope, page_size: usize) -> App {
        let mut app = App::default();
        app.scope = scope;
        app.gitlab_client = Some(crate::domain::client::GitlabClient {
            is_github,
            backend: crate::backend::create_backend(is_github),
            tx: None,
            page_size,
            api_per_page: page_size,
            show_read_notifications: false,
            opened_pipeline: None,
        });
        app
    }

    fn open_mrs(count: u64) -> Vec<crate::domain::mr::MergeRequest> {
        (1..=count)
            .map(|iid| {
                serde_json::from_value(serde_json::json!({
                    "iid": iid,
                    "title": format!("mr {iid}"),
                    "state": "opened",
                    "updated_at": "2026-10-28T00:00:00Z",
                    "author": { "username": "bob" },
                    "milestone": null,
                    "target_branch": "main",
                    "draft": false,
                    "description": null,
                }))
                .expect("a valid merge request")
            })
            .collect()
    }

    /// The numbers of the MRs/PRs the MRs/PRs table lists, in table order.
    fn listed_mr_iids(app: &mut App) -> Vec<u64> {
        app.refresh_list_view(Tab::MergeRequests);
        app.mrs.view_rows().map(|mr| mr.iid).collect()
    }

    #[test]
    fn enter_on_a_queue_lists_only_its_items_in_the_mrs_table_until_esc() {
        let mut app = App::default();
        app.config.dashboard.enabled = true;
        app.active_tab = Tab::Dashboard;
        app.mrs.set_items(open_mrs(3));
        app.mrs.update_all(|mrs| mrs[1].draft = true);
        app.dashboard.person = DashboardPerson::Everyone;
        app.dashboard
            .select_row(Some(&DashboardRow::Mr(MrQueue::Drafts)));
        app.dashboard.focus = DashboardFocus::Rows;

        assert_eq!(app.enter_dashboard(), DashboardAction::Stay);
        assert_eq!(app.active_tab, Tab::MergeRequests);
        assert_eq!(app.shown_tab(), Tab::Dashboard);
        assert_eq!(listed_mr_iids(&mut app), vec![2]);

        assert!(app.close_queue_table());
        assert_eq!(app.active_tab, Tab::Dashboard);
        assert_eq!(app.dashboard.focus, DashboardFocus::Rows);
        assert!(!app.close_queue_table());
        app.switch_to_tab(Tab::MergeRequests);
        assert_eq!(listed_mr_iids(&mut app).len(), 3);
    }

    #[test]
    fn switching_tabs_from_a_queue_table_closes_it() {
        let mut app = App::default();
        app.config.dashboard.enabled = true;
        app.active_tab = Tab::Dashboard;
        app.mrs.set_items(open_mrs(2));
        app.dashboard.person = DashboardPerson::Everyone;
        app.dashboard.focus = DashboardFocus::Rows;
        app.enter_dashboard();
        assert_eq!(app.active_tab, Tab::MergeRequests);

        app.switch_to_tab(Tab::MergeRequests);
        assert_eq!(app.dashboard.queue_table, None);
        assert_eq!(app.shown_tab(), Tab::MergeRequests);
        assert_eq!(listed_mr_iids(&mut app).len(), 2);
    }

    /// The Drafts queue of three MRs, the first `drafts` of them drafts,
    /// listed in the MRs table below the cards.
    fn drafts_queue_table(drafts: usize) -> App {
        let mut app = App::default();
        app.config.dashboard.enabled = true;
        app.scope = Scope::Repository("g/r".to_string());
        app.active_tab = Tab::Dashboard;
        app.mrs.set_items(open_mrs(3));
        app.mrs.update_all(|mrs| {
            for mr in mrs.iter_mut().take(drafts) {
                mr.draft = true;
            }
        });
        app.dashboard.person = DashboardPerson::Everyone;
        app.dashboard
            .select_row(Some(&DashboardRow::Mr(MrQueue::Drafts)));
        app.dashboard.focus = DashboardFocus::Rows;
        app.enter_dashboard();
        assert_eq!(
            app.dashboard.queue_table,
            Some(QueueTable::Mrs(MrQueue::Drafts))
        );
        app
    }

    fn test_client() -> crate::domain::client::GitlabClient {
        crate::domain::client::GitlabClient {
            is_github: false,
            backend: crate::backend::create_backend(false),
            tx: None,
            page_size: 30,
            api_per_page: 30,
            show_read_notifications: false,
            opened_pipeline: None,
        }
    }

    fn press(
        app: &mut App,
        code: crossterm::event::KeyCode,
        modifiers: crossterm::event::KeyModifiers,
    ) {
        let key = crossterm::event::KeyEvent::new(code, modifiers);
        crate::update::update(
            app,
            crate::event::Event::KeyPress(crate::keybinding::KeyPress::from(key)),
        );
    }

    #[test]
    fn jumping_to_an_mr_outside_the_open_queue_table_closes_it() {
        let mut app = drafts_queue_table(2);

        assert!(app.focus_mr(None, 3));
        assert_eq!(app.dashboard.queue_table, None);
        assert_eq!(app.shown_tab(), Tab::MergeRequests);
        app.refresh_list_view(Tab::MergeRequests);
        assert_eq!(app.mrs.cursor_row().map(|mr| mr.iid), Some(3));
    }

    #[test]
    fn refreshing_inside_a_queue_table_refreshes_every_dashboard_list() {
        let mut app = drafts_queue_table(2);
        app.gitlab_client = Some(test_client());

        press(
            &mut app,
            crossterm::event::KeyCode::F(5),
            crossterm::event::KeyModifiers::NONE,
        );

        assert!(app.tab_fetches.is_loading(Tab::Dashboard));
        assert!(app.tab_fetches.is_loading(Tab::Issues));
        assert!(app.tab_fetches.is_loading(Tab::Pipelines));
    }

    #[test]
    fn esc_in_a_filtered_queue_table_clears_the_search_before_closing_it() {
        let mut app = drafts_queue_table(2);
        app.search_query = "mr".to_string();

        press(
            &mut app,
            crossterm::event::KeyCode::Esc,
            crossterm::event::KeyModifiers::NONE,
        );
        assert_eq!(app.search_query, "");
        assert_eq!(app.shown_tab(), Tab::Dashboard);
        assert_eq!(app.active_tab, Tab::MergeRequests);

        press(
            &mut app,
            crossterm::event::KeyCode::Esc,
            crossterm::event::KeyModifiers::NONE,
        );
        assert_eq!(app.active_tab, Tab::Dashboard);
        assert_eq!(app.dashboard.focus, DashboardFocus::Rows);
    }

    fn toggle_tab_in_configure(app: &mut App, tab: Tab) {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        crate::handlers::overlays::configure::activate_row(
            app,
            crate::configure_view::ConfigureRow::Tab(tab),
            &tx,
            &mut crate::effect::Effects::default(),
        );
    }

    #[test]
    fn hiding_the_dashboard_from_its_queue_table_lands_on_a_shown_tab() {
        let mut app = drafts_queue_table(2);

        toggle_tab_in_configure(&mut app, Tab::Dashboard);

        assert_eq!(app.dashboard.queue_table, None);
        assert_ne!(app.shown_tab(), Tab::Dashboard);
        assert!(app.available_tabs().contains(&app.shown_tab()));
    }

    #[test]
    fn hiding_the_mrs_tab_from_its_queue_table_returns_to_the_dashboard() {
        let mut app = drafts_queue_table(2);

        toggle_tab_in_configure(&mut app, Tab::MergeRequests);

        assert_eq!(app.active_tab, Tab::Dashboard);
        assert_eq!(app.dashboard.queue_table, None);
        assert_eq!(app.dashboard.focus, DashboardFocus::Rows);
    }

    #[test]
    fn a_card_above_a_queue_table_already_shows_its_list_failure() {
        let mut app = drafts_queue_table(2);
        app.tab_fetches.fail(
            Tab::Issues,
            crate::tab_fetches::Kept::Nothing {
                reason: "HTTP 500".to_string(),
            },
            std::time::Instant::now(),
        );

        assert!(app.dashboard_card_shows_failure(Tab::Issues, "HTTP 500"));
    }

    #[test]
    fn half_a_page_in_a_queue_table_is_half_the_table_not_the_content_area() {
        let mut app = App::default();
        app.config.dashboard.enabled = true;
        app.active_tab = Tab::Dashboard;
        app.mrs.set_items(open_mrs(30));
        app.dashboard.person = DashboardPerson::Everyone;
        app.dashboard.focus = DashboardFocus::Rows;
        app.enter_dashboard();
        app.content_rect = Some(Rect::new(0, 0, 100, 40));
        app.dashboard.queue_table_area = Some(Rect::new(0, 30, 100, 10));
        app.detail_visible = false;

        press(
            &mut app,
            crossterm::event::KeyCode::Char('d'),
            crossterm::event::KeyModifiers::CONTROL,
        );

        assert_eq!(app.mrs.cursor_pos(), Some(3));
    }

    fn filter_state(app: &mut App, tab: Tab, state: &str) {
        app.set_column_filter(tab, "State", [state.to_string()].into());
    }

    #[test]
    fn a_gitlab_list_as_long_as_its_fetch_budget_marks_its_counts_cut() {
        let mut app = listing_app(false, Scope::Repository("g/r".to_string()), 2);
        app.mrs.set_items(open_mrs(1));
        assert_eq!(app.dashboard_count_cut(DashboardCard::MergeRequests), None);

        app.mrs.set_items(open_mrs(2));
        assert_eq!(
            app.dashboard_count_cut(DashboardCard::MergeRequests),
            Some(CountCut::FetchLimit(2))
        );
        assert_eq!(app.dashboard_count_cut(DashboardCard::Issues), None);
        assert_eq!(
            app.dashboard_count_cut(DashboardCard::Contributors),
            Some(CountCut::FetchLimit(2))
        );

        app.dashboard.contributors_view = ContributorsView::Activity(ActivityWindow::Week);
        assert_eq!(app.dashboard_count_cut(DashboardCard::Contributors), None);
    }

    #[test]
    fn a_github_list_is_cut_only_at_its_own_limit() {
        let mut repo = listing_app(true, Scope::Repository("o/r".to_string()), 2);
        repo.mrs.set_items(open_mrs(2));
        assert_eq!(repo.dashboard_count_cut(DashboardCard::MergeRequests), None);
        repo.mrs.set_items(open_mrs(20));
        assert_eq!(
            repo.dashboard_count_cut(DashboardCard::MergeRequests),
            Some(CountCut::FetchLimit(20))
        );

        let mut org = listing_app(true, Scope::Group("o".to_string()), 20);
        org.mrs.set_items(open_mrs(100));
        assert_eq!(
            org.dashboard_count_cut(DashboardCard::MergeRequests),
            Some(CountCut::FetchLimit(100))
        );
    }

    #[test]
    fn only_a_state_filter_the_server_applies_without_open_rows_cuts_the_counts() {
        let mut github = listing_app(true, Scope::Repository("o/r".to_string()), 100);
        filter_state(&mut github, Tab::MergeRequests, "MERGED");
        assert_eq!(
            github.dashboard_count_cut(DashboardCard::MergeRequests),
            Some(CountCut::StateFilter)
        );
        filter_state(&mut github, Tab::MergeRequests, "OPEN");
        assert_eq!(
            github.dashboard_count_cut(DashboardCard::MergeRequests),
            None
        );

        let mut gitlab = listing_app(false, Scope::Repository("g/r".to_string()), 100);
        filter_state(&mut gitlab, Tab::MergeRequests, "merged");
        assert_eq!(
            gitlab.dashboard_count_cut(DashboardCard::MergeRequests),
            None
        );
    }

    #[test]
    fn dashboard_cards_honors_custom_order_subset_empty_and_tab_gating() {
        let mut app = App::default();
        app.config.dashboard.enabled = true;
        app.config.dashboard.cards = Some(vec![
            DashboardCard::Releases,
            DashboardCard::Contributors,
            DashboardCard::Pipelines,
        ]);
        assert_eq!(
            app.dashboard_cards(),
            vec![
                DashboardCard::Releases,
                DashboardCard::Contributors,
                DashboardCard::Pipelines,
            ]
        );

        // Disabling the Pipelines tab hides the Pipelines card, and hiding both
        // MRs and Issues also hides Contributors.
        app.config.layout.tabs = Some(vec![Tab::Dashboard, Tab::Releases]);
        assert_eq!(app.dashboard_cards(), vec![DashboardCard::Releases]);

        app.config.layout.tabs = Some(vec![Tab::Dashboard, Tab::Releases, Tab::Issues]);
        assert_eq!(
            app.dashboard_cards(),
            vec![DashboardCard::Releases, DashboardCard::Contributors]
        );

        // Empty list yields zero cards.
        app.config.dashboard.cards = Some(vec![]);
        assert!(app.dashboard_cards().is_empty());
    }

    #[test]
    fn dashboard_fetch_plan_respects_configured_cards() {
        let mut app = listing_app(false, Scope::Repository("g/r".to_string()), 50);
        app.config.dashboard.cards = Some(vec![DashboardCard::Pipelines]);
        let plan = app.dashboard_fetch_plan(DashboardRefresh::Full);
        assert_eq!(plan.sources, vec![Tab::Pipelines]);
        assert!(!plan.reads_activity);

        app.config.dashboard.cards = Some(vec![]);
        let empty_plan = app.dashboard_fetch_plan(DashboardRefresh::Full);
        assert!(empty_plan.fetches_nothing());

        app.config.dashboard.cards = Some(vec![DashboardCard::Contributors]);
        let contrib_plan = app.dashboard_fetch_plan(DashboardRefresh::Full);
        assert_eq!(contrib_plan.sources, vec![Tab::MergeRequests, Tab::Issues]);
        assert!(contrib_plan.reads_activity);

        // Issues-only with person = "me" still fetches MRs until login is known.
        app.config.dashboard.cards = Some(vec![DashboardCard::Issues]);
        app.dashboard.person = DashboardPerson::Me;
        let issues_me_plan = app.dashboard_fetch_plan(DashboardRefresh::Full);
        assert_eq!(
            issues_me_plan.sources,
            vec![Tab::MergeRequests, Tab::Issues]
        );
    }

    #[test]
    fn dashboard_navigation_works_with_reordered_subset_and_zero_cards() {
        let mut app = App::default();
        app.config.dashboard.enabled = true;
        app.config.dashboard.cards = Some(vec![
            DashboardCard::Releases,
            DashboardCard::Pipelines,
            DashboardCard::Issues,
        ]);
        app.dashboard.grid_columns.set(3);
        app.dashboard.focus = DashboardFocus::Cards;

        let now = app.dashboard_now();
        let rows = app.dashboard_rows(now);
        assert_eq!(
            app.dashboard.selected_card(&rows),
            Some(DashboardCard::Releases)
        );

        app.step_dashboard_sideways(CardStep::Right);
        assert_eq!(
            app.dashboard.selected_card(&rows),
            Some(DashboardCard::Pipelines)
        );

        app.step_dashboard_sideways(CardStep::Right);
        assert_eq!(
            app.dashboard.selected_card(&rows),
            Some(DashboardCard::Issues)
        );

        // Zero cards: navigation and Enter/Esc do not panic, and focus leaves
        // any hidden card/list back to the tab level so h/l switch tabs.
        app.config.dashboard.cards = Some(vec![]);
        app.step_dashboard(true);
        assert!(!app.step_dashboard_sideways(CardStep::Left));
        app.select_first_on_dashboard();
        app.select_last_on_dashboard();
        let empty_rows = app.dashboard_rows(app.dashboard_now());
        assert_eq!(app.dashboard.selected_card(&empty_rows), None);
        assert_eq!(app.enter_dashboard(), DashboardAction::Stay);
        assert_eq!(app.dashboard.focus, DashboardFocus::Tab);
    }

    #[test]
    fn group_milestones_tile_includes_issues_source_for_progress() {
        let mut app = App::default();
        app.scope = crate::scope::Scope::Group("group".to_string());
        app.config.dashboard.enabled = true;
        app.config.dashboard.cards = Some(vec![DashboardCard::Milestones]);

        assert_eq!(
            app.needed_dashboard_sources(),
            vec![Tab::Issues, Tab::Milestones]
        );
    }
}

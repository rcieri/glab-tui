//! A list tab whose columns are typed and whose selection follows the row,
//! not its position.
//!
//! `ListTab` owns the rows, the filtered and sorted view over them, and a
//! cursor holding the selected row's natural key. The view is rebuilt only
//! when the rows or the view inputs (search query, visible columns, column
//! filters and exclusions, sort, scope, the key of a `RowFilter` passed to
//! `refresh_filtered` or of the tab state `refresh_with_extra` searches and
//! sorts by, the ages a search, filter or sort reads) change, so renderers
//! and handlers read it instead of re-running the pipeline.
//!
//! `App::sync_list_views` runs before each draw and rebuilds the active tab's
//! view if its rows or inputs changed. Handlers move the cursor through
//! `App::list_navigation_mut`, which syncs the views first.
//!
//! `ColumnDef::Extra` hands a cell, `extra_search_texts` or `extra_sort_key`
//! the tab state it reads beyond its row.
//!
//! The Dashboard queue preview draws the Issues or MRs view while that tab
//! is hidden: `TableContext::show_cursor` draws it without its cursor, and
//! `RowFilter::keeping_cursor` leaves the cursor's key alone.

pub mod branches;
pub mod environments;
pub mod issues;
pub mod jobs;
pub mod milestones;
pub mod mrs;
pub mod pipelines;
pub mod releases;
pub mod runners;
pub mod todos;

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::hash::{Hash, Hasher};

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Cell, Row as TableRow, Table, TableState};

use crate::backend::BackendKind;
use crate::config::{Icons, Theme};
use crate::ui::helpers::{badge_style_for, render_fuzzy_cell, sort_header_label};

/// Rows the column header takes above a table's lines.
const HEADER_ROWS: u16 = 1;

/// A row with a natural key that survives refreshes, sorts and filters.
pub trait Row {
    type Key: Eq + Hash + Clone + std::fmt::Debug;

    fn key(&self) -> Self::Key;

    /// Override when `key()` allocates, so lookups stay allocation-free.
    fn has_key(&self, key: &Self::Key) -> bool {
        self.key() == *key
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum SortKey {
    Number(u64),
    Text(String),
}

/// What a column cell needs from the frame being drawn.
pub struct CellContext<'a, X = ()> {
    pub kind: BackendKind,
    pub theme: &'a Theme,
    pub icons: &'a Icons,
    pub query: &'a str,
    pub is_highlighted: bool,
    /// The style of the whole row: the highlight style on the cursor row.
    pub row_style: Style,
    /// The tab's own state the cells read, `ColumnDef::Extra`.
    pub extra: &'a X,
}

/// What a group header summarises.
pub struct GroupHeader<'a, R> {
    pub name: &'a str,
    /// Every row of the group, folded away or not.
    pub rows: Vec<&'a R>,
    pub is_folded: bool,
    /// The header is the highlighted row (a folded group stands in for its
    /// first row).
    pub is_highlighted: bool,
}

/// `value` as the pill `badge_style_for` gives `label`, or plain text for
/// a value it has no pill for, on the row's style.
pub(super) fn badge_cell(
    label: &str,
    value: &str,
    alignment: Alignment,
    ctx: &CellContext,
) -> Cell<'static> {
    let row_bg = ctx.row_style.bg.unwrap_or(Color::Reset);
    let (fg, bg, is_bold, text) = badge_style_for(
        label,
        value,
        ctx.is_highlighted,
        row_bg,
        ctx.theme,
        ctx.icons,
    );
    let mut style = ctx.row_style.fg(fg).bg(bg.unwrap_or(row_bg));
    if is_bold {
        style = style.add_modifier(Modifier::BOLD);
    }
    render_fuzzy_cell(
        &text.unwrap_or_else(|| value.to_string()),
        ctx.query,
        ctx.is_highlighted,
        false,
        style,
        alignment,
        ctx.theme,
    )
}

/// A column width that is `base` in a table at least 120 cells wide and
/// narrower below 120 and 90 cells.
pub(crate) fn col_w(table_width: u16, base: u16) -> Constraint {
    if table_width >= 120 {
        Constraint::Length(base)
    } else if table_width >= 90 {
        Constraint::Length(base.min(14))
    } else {
        Constraint::Length(base.min(10))
    }
}

/// Values a column filter offers and matches for a cell showing `text`; an
/// empty cell offers none.
fn cell_filter_values(text: Cow<'_, str>) -> Vec<String> {
    if text.is_empty() {
        Vec::new()
    } else {
        vec![text.into_owned()]
    }
}

/// One column of a list tab: its header, cell, search text, filter values
/// and sort key, defined once.
pub trait ColumnDef: Copy + Eq + 'static {
    type Row: Row;

    /// App state beyond the row that the tab's cells read, such as label
    /// colours; `()` for a tab whose cells read only the row.
    type Extra<'a>;

    /// Every column the tab can show, in display order.
    const ALL: &'static [Self];

    /// The header text, which is also the column's name in config files,
    /// the column picker and saved column filters.
    fn label(self) -> &'static str;

    fn is_default(self) -> bool;

    /// The one host whose data this column shows; `None` for both hosts.
    /// On the other host the column is left out of the table, the column
    /// picker, the search and the column filters.
    fn only_on(self) -> Option<BackendKind> {
        None
    }

    fn is_available_on(self, kind: BackendKind) -> bool {
        self.only_on().is_none_or(|only| only == kind)
    }

    /// Whether the column shows data only a group or organization listing
    /// carries. In repository scope it is left out of the table, the column
    /// picker, the search and the column filters.
    fn only_in_group(self) -> bool {
        false
    }

    /// Whether rows listed from `kind`'s host, in group scope when
    /// `is_group`, have this column.
    fn is_available(self, kind: BackendKind, is_group: bool) -> bool {
        self.is_available_on(kind) && (is_group || !self.only_in_group())
    }

    /// The column's width in a table `table_width` cells wide.
    fn width(self, table_width: u16) -> Constraint;

    fn header_alignment(self) -> Alignment {
        Alignment::Left
    }

    /// The value the column filter and the sort read, and the search unless
    /// `search_text` says otherwise, for rows listed from `kind`'s host.
    fn text(self, row: &Self::Row, kind: BackendKind) -> Cow<'_, str>;

    /// The value the search query matches.
    fn search_text(self, row: &Self::Row, kind: BackendKind) -> Cow<'_, str> {
        self.text(row, kind)
    }

    /// Texts the search matches besides `search_text`, read from the tab's
    /// own state and each matched on its own. Only `ListTab::refresh_with_extra`
    /// reads them.
    fn extra_search_texts<'e>(self, _row: &Self::Row, _extra: &'e Self::Extra<'_>) -> Vec<&'e str> {
        Vec::new()
    }

    fn cell(self, row: &Self::Row, ctx: &CellContext<'_, Self::Extra<'_>>) -> Cell<'static>;

    fn sort_key(self, row: &Self::Row, kind: BackendKind) -> SortKey {
        SortKey::Text(self.text(row, kind).into_owned())
    }

    /// The sort key of a column whose value is read from the tab's own
    /// state; `None` sorts by `sort_key`. Only `ListTab::refresh_with_extra`
    /// reads it.
    fn extra_sort_key(self, _row: &Self::Row, _extra: &Self::Extra<'_>) -> Option<SortKey> {
        None
    }

    fn searchable(self) -> bool {
        true
    }

    /// The text is an age relative to the current time ("5 mins ago"), so
    /// it changes while the rows stay the same.
    fn shows_age(self) -> bool {
        false
    }

    /// Values the column filter offers and matches; an empty cell offers none.
    fn filter_values(self, row: &Self::Row, kind: BackendKind) -> Vec<String> {
        cell_filter_values(self.text(row, kind))
    }

    fn matches_filter(
        self,
        row: &Self::Row,
        selected: &HashSet<String>,
        kind: BackendKind,
    ) -> bool {
        crate::app::column_filter_matches(self.label(), &self.filter_values(row, kind), selected)
    }

    /// The group a row is listed under. Consecutive rows of one group get a
    /// header above them, which `ListTab::toggle_cursor_group` folds into
    /// the group's first row. A tab with no groups keeps the default.
    fn group_of(_row: &Self::Row) -> Option<&str> {
        None
    }

    /// The column whose cell carries a group header's text. A header sits in
    /// the first visible column when this one is hidden.
    fn group_label_column() -> Option<Self> {
        None
    }

    /// The cell of `group`'s header in this column.
    fn group_cell(
        self,
        _group: &GroupHeader<'_, Self::Row>,
        _ctx: &CellContext<'_, Self::Extra<'_>>,
    ) -> Cell<'static> {
        Cell::from("")
    }

    /// Lines listed under the highlighted row, such as a job's steps.
    fn detail_line_count(_row: &Self::Row) -> usize {
        0
    }

    /// The cell of the `index`-th detail line of `row` in this column.
    fn detail_cell(
        self,
        _row: &Self::Row,
        _index: usize,
        _ctx: &CellContext<'_, Self::Extra<'_>>,
    ) -> Cell<'static> {
        Cell::from("")
    }

    /// The cell, in this column, of the last line under the highlighted row
    /// when the table has no room for `hidden` of its detail lines.
    fn detail_overflow_cell(
        self,
        _hidden: usize,
        _ctx: &CellContext<'_, Self::Extra<'_>>,
    ) -> Cell<'static> {
        Cell::from("")
    }

    /// Whether the column exclusion `excluded` hides `row`.
    fn matches_exclusion(
        self,
        row: &Self::Row,
        excluded: &HashSet<String>,
        kind: BackendKind,
    ) -> bool {
        if crate::app::is_text_column(self.label()) {
            crate::app::column_filter_excludes(
                self.label(),
                &self.filter_values(row, kind),
                excluded,
            )
        } else {
            self.matches_filter(row, excluded, kind)
        }
    }

    fn from_label(label: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|c| c.label() == label)
    }

    /// The column `kind`'s host has under `name`, or under the other
    /// host's name for the same column (`MRs` / `PRs`), so a filter or sort
    /// saved on one host holds on the other.
    fn named_on(name: &str, kind: BackendKind) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .filter(|col| col.is_available_on(kind))
            .find(|col| crate::column_order::same_column(col.label(), name))
    }
}

/// The inputs a view is computed from, borrowed from the app state.
#[derive(Clone, Copy)]
pub struct ViewInputs<'a> {
    pub kind: BackendKind,
    /// Whether the rows come from a group or organization listing.
    pub is_group: bool,
    pub query: &'a str,
    /// `None` shows every column.
    pub enabled_columns: Option<&'a HashSet<String>>,
    /// The user's column order; `None` keeps `ColumnDef::ALL` order.
    pub column_order: Option<&'a [String]>,
    pub column_filters: Option<&'a HashMap<String, HashSet<String>>>,
    pub column_exclusions: Option<&'a HashMap<String, HashSet<String>>>,
    /// Column label to sort by, and whether ascending.
    pub sort: Option<(&'a str, bool)>,
}

/// Rows a view keeps beyond what the search and the column filters pass,
/// such as the issues of a Dashboard queue.
pub struct RowFilter<'a, R> {
    key: u64,
    keeps: &'a dyn Fn(&R) -> bool,
    keeps_cursor: bool,
}

impl<'a, R> RowFilter<'a, R> {
    /// `key` holds every input besides the row that `keeps` reads. The view
    /// is filtered again when the rows or the key change, and only then, so
    /// a key that leaves out an input `keeps` reads leaves rows in the view
    /// that no longer pass.
    pub fn new(key: &impl Hash, keeps: &'a dyn Fn(&R) -> bool) -> Self {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        key.hash(&mut hasher);
        Self {
            key: hasher.finish(),
            keeps,
            keeps_cursor: false,
        }
    }

    /// For a view drawn without its cursor (`TableContext::show_cursor`
    /// false): a cursor on a row the filter drops keeps that row's key, so
    /// the view without the filter lands on the same row again.
    pub fn keeping_cursor(self) -> Self {
        Self {
            keeps_cursor: true,
            ..self
        }
    }
}

/// An owned copy of the `ViewInputs` the current view was built from.
#[derive(Debug)]
struct ViewSpec {
    kind: BackendKind,
    is_group: bool,
    query: String,
    enabled_columns: Option<HashSet<String>>,
    column_order: Option<Vec<String>>,
    column_filters: HashMap<String, HashSet<String>>,
    column_exclusions: HashMap<String, HashSet<String>>,
    sort: Option<(String, bool)>,
    /// What `age_texts` returned when the view was built.
    ages: Vec<String>,
    /// The `RowFilter` key, hashed.
    row_filter: Option<u64>,
    /// The key of the tab state `extra_search_texts` and `extra_sort_key`
    /// read, hashed.
    extra: Option<u64>,
}

impl ViewSpec {
    fn from_inputs(
        inputs: ViewInputs,
        ages: Vec<String>,
        row_filter: Option<u64>,
        extra: Option<u64>,
    ) -> Self {
        Self {
            kind: inputs.kind,
            is_group: inputs.is_group,
            query: inputs.query.to_string(),
            enabled_columns: inputs.enabled_columns.cloned(),
            column_order: inputs.column_order.map(<[String]>::to_vec),
            column_filters: inputs.column_filters.cloned().unwrap_or_default(),
            column_exclusions: inputs.column_exclusions.cloned().unwrap_or_default(),
            sort: inputs.sort.map(|(col, asc)| (col.to_string(), asc)),
            ages,
            row_filter,
            extra,
        }
    }

    fn matches(&self, inputs: ViewInputs, row_filter: Option<u64>, extra: Option<u64>) -> bool {
        self.row_filter == row_filter
            && self.extra == extra
            && self.kind == inputs.kind
            && self.is_group == inputs.is_group
            && self.query == inputs.query
            && self.enabled_columns.as_ref() == inputs.enabled_columns
            && self.column_order.as_deref() == inputs.column_order
            && match inputs.column_filters {
                Some(filters) => self.column_filters == *filters,
                None => self.column_filters.is_empty(),
            }
            && match inputs.column_exclusions {
                Some(exclusions) => self.column_exclusions == *exclusions,
                None => self.column_exclusions.is_empty(),
            }
            && self.sort.as_ref().map(|(col, asc)| (col.as_str(), *asc)) == inputs.sort
    }

    fn is_column_visible<C: ColumnDef>(&self, col: C) -> bool {
        col.is_available(self.kind, self.is_group)
            && self.enabled_columns.as_ref().is_none_or(|set| {
                set.iter()
                    .any(|name| crate::column_order::same_column(name, col.label()))
            })
    }
}

pub struct ListTab<C: ColumnDef> {
    items: Vec<C::Row>,
    /// Indices into `items`, filtered and sorted, with every folded group
    /// down to its first row: the rows the cursor moves over.
    view: Vec<usize>,
    /// `view` before folding: every row the filters and the search leave.
    unfolded: Vec<usize>,
    /// Groups folded into their first row, while `is_grouped`.
    folded_groups: HashSet<String>,
    /// Whether the rows are listed in their natural order, the only order a
    /// group's rows are consecutive in: no sort and no search.
    is_grouped: bool,
    /// The `view` position each drawn line stands for, as of the last draw.
    /// Empty before the first draw.
    line_positions: Vec<usize>,
    cursor: Option<<C::Row as Row>::Key>,
    /// The cursor's position in `view`, kept so a cursor whose row leaves
    /// the view lands on the row now at the same position.
    cursor_pos: Option<usize>,
    /// The row a visual selection range starts at, set by `anchor_at_cursor`.
    anchor: Option<<C::Row as Row>::Key>,
    /// Set by `clear_cursor`: a refresh leaves the cursor empty instead of
    /// selecting a row, until `select` or a cursor key places it.
    cursor_cleared: bool,
    /// `None` until built, and again whenever `items` changes or the cursor
    /// is reset.
    spec: Option<ViewSpec>,
    table_state: TableState,
}

impl<C: ColumnDef> Default for ListTab<C> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            view: Vec::new(),
            unfolded: Vec::new(),
            folded_groups: HashSet::new(),
            is_grouped: false,
            line_positions: Vec::new(),
            cursor: None,
            cursor_pos: None,
            anchor: None,
            cursor_cleared: false,
            spec: None,
            table_state: TableState::default(),
        }
    }
}

impl<C: ColumnDef> ListTab<C> {
    pub fn items(&self) -> &[C::Row] {
        &self.items
    }

    pub fn set_items(&mut self, items: Vec<C::Row>) {
        self.items = items;
        self.view.clear();
        self.unfolded.clear();
        self.spec = None;
    }

    /// Apply `update` to the row with `key`; false when no row has it.
    pub fn update(&mut self, key: &<C::Row as Row>::Key, update: impl FnOnce(&mut C::Row)) -> bool {
        let Some(row) = self.items.iter_mut().find(|r| r.has_key(key)) else {
            return false;
        };
        update(row);
        self.spec = None;
        true
    }

    /// Apply `update` to the first row `pick` accepts; false when none does.
    pub fn update_first(
        &mut self,
        mut pick: impl FnMut(&C::Row) -> bool,
        update: impl FnOnce(&mut C::Row),
    ) -> bool {
        let Some(row) = self.items.iter_mut().find(|row| pick(row)) else {
            return false;
        };
        update(row);
        self.spec = None;
        true
    }

    /// Apply `update` to every row at once, for a change that reads several
    /// rows, such as linking them to another list's.
    pub fn update_all(&mut self, update: impl FnOnce(&mut [C::Row])) {
        update(&mut self.items);
        self.spec = None;
    }

    pub fn push(&mut self, row: C::Row) {
        self.items.push(row);
        self.spec = None;
    }

    pub fn retain(&mut self, keep: impl FnMut(&C::Row) -> bool) {
        self.items.retain(keep);
        self.view.clear();
        self.unfolded.clear();
        self.spec = None;
    }

    pub fn get(&self, key: &<C::Row as Row>::Key) -> Option<&C::Row> {
        self.items.iter().find(|r| r.has_key(key))
    }

    /// Put the cursor on the row with `key`; false when no row has it. The
    /// next refresh places it in the view.
    pub fn select(&mut self, key: &<C::Row as Row>::Key) -> bool {
        if self.get(key).is_none() {
            return false;
        }
        self.cursor = Some(key.clone());
        self.cursor_cleared = false;
        self.spec = None;
        true
    }

    /// Rebuild the view if the rows, `inputs` or an age the view reads
    /// changed since the last build.
    pub fn refresh(&mut self, inputs: ViewInputs) {
        self.refresh_filtered(inputs, None);
    }

    /// `refresh`, keeping only the rows `row_filter` keeps.
    pub fn refresh_filtered(
        &mut self,
        inputs: ViewInputs,
        row_filter: Option<RowFilter<'_, C::Row>>,
    ) {
        self.rebuild(inputs, row_filter, None);
    }

    /// `refresh`, with the search also matching the texts
    /// `ColumnDef::extra_search_texts` reads from `extra` and the sort
    /// reading `ColumnDef::extra_sort_key` from it. `key` holds what those
    /// texts and sort keys are read from: the view is rebuilt when it
    /// changes, and only then, like a `RowFilter` key.
    pub fn refresh_with_extra(
        &mut self,
        inputs: ViewInputs,
        extra: &C::Extra<'_>,
        key: &impl Hash,
    ) {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        key.hash(&mut hasher);
        self.rebuild(inputs, None, Some((extra, hasher.finish())));
    }

    fn rebuild(
        &mut self,
        inputs: ViewInputs,
        row_filter: Option<RowFilter<'_, C::Row>>,
        extra: Option<(&C::Extra<'_>, u64)>,
    ) {
        let key = row_filter.as_ref().map(|filter| filter.key);
        let extra_key = extra.map(|(_, key)| key);
        let keeps_cursor = row_filter
            .as_ref()
            .is_some_and(|filter| filter.keeps_cursor);
        let ages = age_texts::<C>(&self.items, inputs);
        if self
            .spec
            .as_ref()
            .is_some_and(|spec| spec.matches(inputs, key, extra_key) && spec.ages == ages)
        {
            return;
        }
        let spec = ViewSpec::from_inputs(inputs, ages, key, extra_key);
        let extra = extra.map(|(extra, _)| extra);
        self.unfolded = build_view::<C>(&self.items, &spec, row_filter, extra);
        self.is_grouped = spec.sort.is_none() && spec.query.trim().is_empty();
        self.view = self.fold_groups();
        self.spec = Some(spec);
        self.settle_cursor(keeps_cursor);
        self.settle_anchor();
    }

    /// Moves an anchor whose row the view lacks to the cursor row, so the
    /// range starts where the cursor stood when the anchor row left. Without
    /// a cursor (an empty view) the anchor stays until the rows return.
    fn settle_anchor(&mut self) {
        let listed = self
            .anchor
            .as_ref()
            .is_some_and(|key| self.view.iter().any(|&idx| self.items[idx].has_key(key)));
        if self.anchor.is_some() && self.cursor.is_some() && !listed {
            self.anchor = self.cursor.clone();
        }
    }

    /// `keeps_cursor` leaves a cursor whose row the view lacks on that row's
    /// key and only clamps its position.
    fn settle_cursor(&mut self, keeps_cursor: bool) {
        let found = self.cursor.as_ref().and_then(|key| {
            self.view
                .iter()
                .position(|&idx| self.items[idx].has_key(key))
        });
        match found {
            Some(pos) => self.cursor_pos = Some(pos),
            None if keeps_cursor => {
                self.cursor_pos = self
                    .view
                    .len()
                    .checked_sub(1)
                    .map(|last| self.cursor_pos.unwrap_or(0).min(last));
            }
            None if self.view.is_empty() || self.cursor_cleared => {
                self.cursor = None;
                self.cursor_pos = None;
            }
            None => {
                let pos = self.cursor_pos.unwrap_or(0).min(self.view.len() - 1);
                self.move_cursor_to(pos);
            }
        }
    }

    /// Forget the selection; the next refresh selects the first row.
    pub fn reset_cursor(&mut self) {
        self.cursor = None;
        self.cursor_pos = None;
        self.cursor_cleared = false;
        self.spec = None;
        self.table_state = TableState::default();
    }

    /// Forget the selection and select no row until `select` or a cursor
    /// key places the cursor, for a row the list does not hold yet.
    pub fn clear_cursor(&mut self) {
        self.reset_cursor();
        self.cursor_cleared = true;
    }

    pub fn cursor_pos(&self) -> Option<usize> {
        self.cursor_pos
    }

    /// Start a visual selection range at the cursor row.
    pub fn anchor_at_cursor(&mut self) {
        self.anchor = self.cursor.clone();
    }

    /// The view positions from the anchored row to the cursor, smaller
    /// first. The anchor follows its row through a re-sort; once its row
    /// leaves the view, the next rebuild moves it to the cursor row.
    pub fn visual_range(&mut self) -> Option<std::ops::RangeInclusive<usize>> {
        let curr = self.cursor_pos?;
        let anchored = self.anchor.as_ref().and_then(|key| {
            self.view
                .iter()
                .position(|&idx| self.items[idx].has_key(key))
        });
        let anchor = anchored.unwrap_or_else(|| {
            self.anchor = self.cursor.clone();
            curr
        });
        Some(anchor.min(curr)..=anchor.max(curr))
    }

    /// The rows on screen at `range`, positions in `displayed_rows` like
    /// `cursor_pos`.
    pub fn displayed_rows_in(
        &self,
        range: std::ops::RangeInclusive<usize>,
    ) -> impl Iterator<Item = &C::Row> + '_ {
        let (start, end) = range.into_inner();
        self.displayed_rows().take(end + 1).skip(start)
    }

    pub fn cursor_row(&self) -> Option<&C::Row> {
        self.cursor.as_ref().and_then(|key| self.get(key))
    }

    /// The rows the filters and the search leave, including those a folded
    /// group hides.
    pub fn view_rows(&self) -> impl Iterator<Item = &C::Row> + '_ {
        self.unfolded.iter().map(|&idx| &self.items[idx])
    }

    /// The rows on screen: `view_rows` with every folded group down to its
    /// first row. `cursor_pos` is a position in these.
    pub fn displayed_rows(&self) -> impl Iterator<Item = &C::Row> + '_ {
        self.view.iter().map(|&idx| &self.items[idx])
    }

    /// Whether the cursor row's group can be folded: the rows are in their
    /// natural order and the row belongs to a group.
    pub fn can_fold_cursor_group(&self) -> bool {
        self.is_grouped && self.cursor_row().and_then(C::group_of).is_some()
    }

    /// Folds the cursor row's group into its first row, which takes the
    /// cursor, or unfolds it. False when `can_fold_cursor_group` does not
    /// hold.
    pub fn toggle_cursor_group(&mut self) -> bool {
        let Some(group) = self
            .is_grouped
            .then(|| self.cursor_row().and_then(C::group_of).map(str::to_owned))
            .flatten()
        else {
            return false;
        };
        if !self.folded_groups.remove(&group) {
            let first = self
                .unfolded
                .iter()
                .map(|&idx| &self.items[idx])
                .find(|row| C::group_of(row) == Some(group.as_str()))
                .map(Row::key);
            self.cursor = first.or(self.cursor.take());
            self.folded_groups.insert(group);
        }
        self.spec = None;
        true
    }

    /// Folds every group, or unfolds them all when any is folded. Does
    /// nothing unless the rows are in their natural order.
    pub fn toggle_all_groups(&mut self) {
        if !self.is_grouped {
            return;
        }
        if self.folded_groups.is_empty() {
            let cursor_group = self.cursor_row().and_then(C::group_of).map(str::to_owned);
            self.folded_groups = self
                .items
                .iter()
                .filter_map(C::group_of)
                .map(str::to_owned)
                .collect();
            let first = cursor_group.and_then(|group| {
                self.unfolded
                    .iter()
                    .map(|&idx| &self.items[idx])
                    .find(|row| C::group_of(row) == Some(group.as_str()))
                    .map(Row::key)
            });
            self.cursor = first.or(self.cursor.take());
        } else {
            self.folded_groups.clear();
        }
        self.spec = None;
    }

    /// Unfolds every group, as for a different list of rows.
    pub fn unfold_groups(&mut self) {
        if !self.folded_groups.is_empty() {
            self.folded_groups.clear();
            self.spec = None;
        }
    }

    /// `unfolded` with every folded group down to its first row.
    fn fold_groups(&self) -> Vec<usize> {
        if !self.is_grouped || self.folded_groups.is_empty() {
            return self.unfolded.clone();
        }
        let mut previous: Option<&str> = None;
        let mut kept = Vec::with_capacity(self.unfolded.len());
        for &idx in &self.unfolded {
            let group = C::group_of(&self.items[idx]);
            let continues_group = group.is_some() && group == previous;
            previous = group;
            let is_folded = group.is_some_and(|name| self.folded_groups.contains(name));
            if !(continues_group && is_folded) {
                kept.push(idx);
            }
        }
        kept
    }

    /// Columns shown by the last refresh, in display order.
    pub fn visible_columns(&self) -> Vec<C> {
        let labels: Vec<&'static str> = C::ALL
            .iter()
            .filter(|&&col| {
                self.spec
                    .as_ref()
                    .is_none_or(|spec| spec.is_column_visible(col))
            })
            .map(|col| col.label())
            .collect();
        let order = self
            .spec
            .as_ref()
            .and_then(|spec| spec.column_order.as_deref());
        crate::column_order::order_columns(&labels, order)
            .into_iter()
            .filter_map(C::from_label)
            .collect()
    }

    fn move_cursor_to(&mut self, pos: usize) {
        let Some(&idx) = self.view.get(pos) else {
            return;
        };
        self.cursor = Some(self.items[idx].key());
        self.cursor_pos = Some(pos);
        self.cursor_cleared = false;
    }

    /// Distinct column-filter values over every row, not just the view, so
    /// a value that the current filter hides can still be picked.
    pub fn distinct_filter_values(&self, column: &str, kind: BackendKind) -> Vec<String> {
        let Some(col) = C::named_on(column, kind) else {
            return Vec::new();
        };
        let values: BTreeSet<String> = self
            .items
            .iter()
            .flat_map(|row| col.filter_values(row, kind))
            .collect();
        values.into_iter().collect()
    }

    pub fn render(
        &mut self,
        f: &mut Frame,
        area: Rect,
        table: TableContext<'_, C::Row, C::Extra<'_>>,
    ) {
        self.render_with_trailing_rows(f, area, table, &[]);
    }

    /// `render`, with `trailing` drawn under the view: rows that the
    /// search, the column filters, the sort and the cursor never reach.
    pub fn render_with_trailing_rows(
        &mut self,
        f: &mut Frame,
        area: Rect,
        table: TableContext<'_, C::Row, C::Extra<'_>>,
        trailing: &[C::Row],
    ) {
        let columns = self.visible_columns();
        let show_checked_column = table.is_checked.is_some();
        let label_column = C::group_label_column()
            .filter(|col| columns.contains(col))
            .or_else(|| columns.first().copied());
        let mut lines: Vec<TableRow> = Vec::with_capacity(self.view.len());
        let mut line_positions: Vec<usize> = Vec::with_capacity(self.view.len());
        let mut cursor_line = None;
        let mut cursor_detail_lines = 0;
        let body_rows = usize::from(table.block.inner(area).height.saturating_sub(HEADER_ROWS));
        let mut previous_group: Option<&str> = None;
        let with_checked_bar = |mut cells: Vec<Cell<'static>>, is_checked: bool| {
            if show_checked_column {
                cells.insert(
                    0,
                    Cell::from(Span::styled(
                        " ",
                        if is_checked {
                            Style::default().bg(table.theme.checked_bg)
                        } else {
                            Style::default()
                        },
                    )),
                );
            }
            cells
        };
        let cursor_pos = self.cursor_pos.filter(|_| table.show_cursor);
        for (pos, &idx) in self.view.iter().enumerate() {
            let is_highlighted = cursor_pos == Some(pos);
            let row_style = if is_highlighted {
                table.highlight_style
            } else {
                Style::default()
            };
            let ctx = CellContext {
                kind: table.kind,
                theme: table.theme,
                icons: table.icons,
                query: table.query,
                is_highlighted,
                row_style,
                extra: &table.extra,
            };
            let row = &self.items[idx];
            let group = self.is_grouped.then(|| C::group_of(row)).flatten();
            let starts_group = group.is_some() && group != previous_group;
            previous_group = group;
            if let (true, Some(name)) = (starts_group, group) {
                let is_folded = self.folded_groups.contains(name);
                let header = GroupHeader {
                    name,
                    rows: self.group_rows(idx, name),
                    is_folded,
                    is_highlighted: is_highlighted && is_folded,
                };
                let cells = columns
                    .iter()
                    .map(|col| {
                        if Some(*col) == label_column {
                            col.group_cell(&header, &ctx)
                        } else {
                            col.group_cell(
                                &GroupHeader {
                                    name: "",
                                    rows: Vec::new(),
                                    ..header
                                },
                                &ctx,
                            )
                        }
                    })
                    .collect();
                lines.push(
                    TableRow::new(with_checked_bar(cells, false))
                        .style(if is_folded {
                            row_style
                        } else {
                            Style::default()
                        })
                        .height(1),
                );
                line_positions.push(pos);
                if is_folded {
                    cursor_line = cursor_line.or(is_highlighted.then_some(lines.len() - 1));
                    continue;
                }
            }
            let cells: Vec<Cell> = columns.iter().map(|col| col.cell(row, &ctx)).collect();
            let is_checked = table.is_checked.is_some_and(|is_checked| is_checked(row));
            lines.push(
                TableRow::new(with_checked_bar(cells, is_checked))
                    .style(row_style)
                    .height(1),
            );
            line_positions.push(pos);
            if is_highlighted {
                let row_line = lines.len() - 1;
                cursor_line = Some(row_line);
                let detail_count = C::detail_line_count(row);
                let room = body_rows.saturating_sub(1);
                let shown = if detail_count > room {
                    room.saturating_sub(1)
                } else {
                    detail_count
                };
                for index in 0..shown {
                    let cells: Vec<Cell> = columns
                        .iter()
                        .map(|col| col.detail_cell(row, index, &ctx))
                        .collect();
                    lines.push(TableRow::new(with_checked_bar(cells, false)).height(1));
                    line_positions.push(pos);
                }
                let hidden = detail_count - shown;
                if hidden > 0 && room > 0 {
                    let cells: Vec<Cell> = columns
                        .iter()
                        .map(|col| col.detail_overflow_cell(hidden, &ctx))
                        .collect();
                    lines.push(TableRow::new(with_checked_bar(cells, false)).height(1));
                    line_positions.push(pos);
                }
                cursor_detail_lines = lines.len() - 1 - row_line;
            }
        }
        for row in trailing {
            let ctx = CellContext {
                kind: table.kind,
                theme: table.theme,
                icons: table.icons,
                query: table.query,
                is_highlighted: false,
                row_style: Style::default(),
                extra: &table.extra,
            };
            let cells: Vec<Cell> = columns.iter().map(|col| col.cell(row, &ctx)).collect();
            let is_checked = table.is_checked.is_some_and(|is_checked| is_checked(row));
            lines.push(TableRow::new(with_checked_bar(cells, is_checked)).height(1));
        }
        self.line_positions = line_positions;
        let sort = self
            .spec
            .as_ref()
            .and_then(|spec| spec.sort.as_ref())
            .map(|(col, ascending)| (col.as_str(), *ascending));
        let mut header_cells: Vec<Cell> = columns
            .iter()
            .map(|col| {
                let label = sort_header_label(col.label(), sort, table.icons);
                Cell::from(Line::from(label).alignment(col.header_alignment()))
            })
            .collect();
        let mut widths: Vec<Constraint> = columns.iter().map(|col| col.width(area.width)).collect();
        if show_checked_column {
            header_cells.insert(0, Cell::from(""));
            widths.insert(0, Constraint::Length(1));
        }
        if widths.is_empty() {
            widths.push(Constraint::Min(0));
        }
        let header = TableRow::new(header_cells)
            .style(table.header_style)
            .height(HEADER_ROWS);
        let widget = Table::new(lines, widths)
            .header(header)
            .block(table.block)
            .row_highlight_style(Style::default())
            .highlight_symbol(format!(" {} ", table.icons.highlight_arrow));
        if table.show_cursor {
            if let Some(cursor) = cursor_line {
                self.scroll_lines_into_view(cursor, cursor + cursor_detail_lines, body_rows);
            }
            self.table_state.select(cursor_line);
            f.render_stateful_widget(widget, area, &mut self.table_state);
        } else {
            f.render_stateful_widget(widget, area, &mut TableState::default());
        }
    }

    /// Scrolls down until line `last` fits in the `body_rows` the table
    /// shows, never past line `first`. Ratatui only scrolls the selected
    /// line into view, which would leave the cursor row's detail lines
    /// below the viewport.
    fn scroll_lines_into_view(&mut self, first: usize, last: usize, body_rows: usize) {
        if body_rows > 0 && last >= self.table_state.offset() + body_rows {
            *self.table_state.offset_mut() = (last + 1 - body_rows).min(first);
        }
    }

    /// The rows of group `name` from the one at `items[first]` on, which are
    /// consecutive in `unfolded`.
    fn group_rows(&self, first: usize, name: &str) -> Vec<&C::Row> {
        self.unfolded
            .iter()
            .skip_while(|&&idx| idx != first)
            .map(|&idx| &self.items[idx])
            .take_while(|row| C::group_of(row) == Some(name))
            .collect()
    }
}

/// Everything a list-tab table needs from the frame being drawn.
pub struct TableContext<'a, R = (), X = ()> {
    pub kind: BackendKind,
    pub block: Block<'a>,
    pub header_style: Style,
    pub highlight_style: Style,
    pub theme: &'a Theme,
    pub icons: &'a Icons,
    pub query: &'a str,
    pub is_checked: Option<&'a dyn Fn(&R) -> bool>,
    /// Whether the cursor row is highlighted. Without it the table is drawn
    /// from its first row, and the cursor and the scroll position the
    /// cursor-drawn table keeps are left alone.
    pub show_cursor: bool,
    /// What the cells read beyond the row, `ColumnDef::Extra`.
    pub extra: X,
}

/// The text of every `shows_age` column of every row, when a search, a
/// filter or a sort can read it; empty otherwise.
fn age_texts<C: ColumnDef>(items: &[C::Row], inputs: ViewInputs) -> Vec<String> {
    let reads_text = !inputs.query.trim().is_empty()
        || inputs
            .column_filters
            .is_some_and(|filters| filters.values().any(|selected| !selected.is_empty()))
        || inputs
            .column_exclusions
            .is_some_and(|exclusions| exclusions.values().any(|excluded| !excluded.is_empty()))
        || inputs.sort.is_some();
    if !reads_text {
        return Vec::new();
    }
    let columns: Vec<C> = C::ALL
        .iter()
        .copied()
        .filter(|col| col.shows_age() && col.is_available(inputs.kind, inputs.is_group))
        .collect();
    if columns.is_empty() {
        return Vec::new();
    }
    items
        .iter()
        .flat_map(|row| {
            columns
                .iter()
                .map(|col| col.text(row, inputs.kind).into_owned())
        })
        .collect()
}

/// The non-empty value sets of `by_label` with the columns they are for,
/// leaving out columns the host or scope lacks.
fn values_by_column<'a, C: ColumnDef>(
    by_label: &'a HashMap<String, HashSet<String>>,
    spec: &ViewSpec,
) -> Vec<(C, &'a HashSet<String>)> {
    by_label
        .iter()
        .filter(|(_, values)| !values.is_empty())
        .filter_map(|(label, values)| C::named_on(label, spec.kind).map(|col| (col, values)))
        .filter(|(col, _)| col.is_available(spec.kind, spec.is_group))
        .collect()
}

fn build_view<C: ColumnDef>(
    items: &[C::Row],
    spec: &ViewSpec,
    row_filter: Option<RowFilter<'_, C::Row>>,
    extra: Option<&C::Extra<'_>>,
) -> Vec<usize> {
    let query = spec.query.trim();
    let searchable: Vec<C> = C::ALL
        .iter()
        .copied()
        .filter(|&col| col.searchable() && spec.is_column_visible(col))
        .collect();
    let filters = values_by_column::<C>(&spec.column_filters, spec);
    let exclusions = values_by_column::<C>(&spec.column_exclusions, spec);
    let matcher = &*crate::app::FUZZY_MATCHER;
    let mut scored: Vec<(usize, Option<i64>)> = items
        .iter()
        .enumerate()
        .filter(|(_, row)| row_filter.as_ref().is_none_or(|filter| (filter.keeps)(row)))
        .filter_map(|(idx, row)| {
            if query.is_empty() {
                Some((idx, None))
            } else {
                let mut best: Option<i64> = None;
                let mut check = |text: &str| {
                    if let Some(score) =
                        fuzzy_matcher::FuzzyMatcher::fuzzy_match(matcher, text, query)
                    {
                        best = Some(best.map_or(score, |b| b.max(score)));
                    }
                };
                for col in &searchable {
                    check(&col.search_text(row, spec.kind));
                    if let Some(extra) = extra {
                        for text in col.extra_search_texts(row, extra) {
                            check(text);
                        }
                    }
                }
                best.map(|score| (idx, Some(score)))
            }
        })
        .filter(|(idx, _)| {
            let row = &items[*idx];
            filters
                .iter()
                .all(|(col, selected)| col.matches_filter(row, selected, spec.kind))
                && !exclusions
                    .iter()
                    .any(|(col, excluded)| col.matches_exclusion(row, excluded, spec.kind))
        })
        .collect();
    if !query.is_empty() {
        scored.sort_by_key(|a| std::cmp::Reverse(a.1));
    }
    let mut view: Vec<usize> = scored.into_iter().map(|(idx, _)| idx).collect();
    let sort = spec.sort.as_ref().and_then(|(label, asc)| {
        C::named_on(label, spec.kind)
            .or_else(|| C::from_label(label))
            .map(|col| (col, *asc))
    });
    if let Some((col, ascending)) = sort {
        let mut keyed: Vec<(SortKey, usize)> = view
            .into_iter()
            .map(|idx| {
                let row = &items[idx];
                let key = extra
                    .and_then(|extra| col.extra_sort_key(row, extra))
                    .unwrap_or_else(|| col.sort_key(row, spec.kind));
                (key, idx)
            })
            .collect();
        keyed.sort_by(|(a, _), (b, _)| {
            let order = a.cmp(b);
            if ascending { order } else { order.reverse() }
        });
        view = keyed.into_iter().map(|(_, idx)| idx).collect();
    }
    view
}

/// Navigation and column-filter lookups shared by every list tab, so the
/// app can dispatch on the active tab without knowing its row type.
pub trait ListNavigation {
    fn next(&mut self);
    fn previous(&mut self);
    fn first(&mut self);
    fn last(&mut self);
    /// Select the row drawn `row` lines below the first visible one.
    fn select_visible_row(&mut self, row: usize);
    /// Move one row without wrapping.
    fn step(&mut self, down: bool);
    /// Move `rows` rows without wrapping.
    fn move_by(&mut self, down: bool, rows: usize);
    fn has_cursor_row(&self) -> bool;
    fn distinct_filter_values(&self, column: &str, kind: BackendKind) -> Vec<String>;
}

impl<C: ColumnDef> ListNavigation for ListTab<C> {
    fn next(&mut self) {
        let len = self.view.len();
        if len == 0 {
            return;
        }
        let pos = match self.cursor_pos {
            Some(pos) if pos + 1 < len => pos + 1,
            _ => 0,
        };
        self.move_cursor_to(pos);
    }

    fn previous(&mut self) {
        let len = self.view.len();
        if len == 0 {
            return;
        }
        let pos = match self.cursor_pos {
            Some(0) => len - 1,
            Some(pos) => pos - 1,
            None => 0,
        };
        self.move_cursor_to(pos);
    }

    fn first(&mut self) {
        self.move_cursor_to(0);
    }

    fn last(&mut self) {
        if let Some(pos) = self.view.len().checked_sub(1) {
            self.move_cursor_to(pos);
        }
    }

    fn select_visible_row(&mut self, row: usize) {
        let line = self.table_state.offset() + row;
        let pos = match self.line_positions.get(line) {
            Some(&pos) => pos,
            None if self.line_positions.is_empty() => line,
            None => return,
        };
        self.move_cursor_to(pos);
    }

    fn step(&mut self, down: bool) {
        let Some(last) = self.view.len().checked_sub(1) else {
            return;
        };
        let pos = self.cursor_pos.unwrap_or(0);
        let pos = if down {
            (pos + 1).min(last)
        } else {
            pos.saturating_sub(1)
        };
        self.move_cursor_to(pos);
    }

    fn move_by(&mut self, down: bool, rows: usize) {
        if self.view.is_empty() {
            return;
        }
        let pos = crate::utils::ui::step_clamped(
            self.cursor_pos.unwrap_or(0),
            self.view.len(),
            down,
            rows,
        );
        self.move_cursor_to(pos);
    }

    fn has_cursor_row(&self) -> bool {
        self.cursor_row().is_some()
    }

    fn distinct_filter_values(&self, column: &str, kind: BackendKind) -> Vec<String> {
        ListTab::distinct_filter_values(self, column, kind)
    }
}

/// Labels of the columns `kind` has, in group scope when `is_group`, in
/// display order, for `Tab::columns`.
pub fn column_labels<C: ColumnDef>(kind: BackendKind, is_group: bool) -> Vec<&'static str> {
    C::ALL
        .iter()
        .filter(|col| col.is_available(kind, is_group))
        .map(|col| col.label())
        .collect()
}

/// Labels of the columns `kind` shows, in group scope when `is_group`,
/// before the user configures any.
pub fn default_column_labels<C: ColumnDef>(kind: BackendKind, is_group: bool) -> Vec<&'static str> {
    C::ALL
        .iter()
        .filter(|col| col.is_default() && col.is_available(kind, is_group))
        .map(|col| col.label())
        .collect()
}

#[cfg(test)]
mod tests {
    use std::cell::Cell as CallCount;
    use std::collections::{HashMap, HashSet};

    use super::branches::BranchColumn;
    use super::releases::ReleaseColumn;
    use super::*;
    use crate::domain::branches::Branch;

    #[test]
    fn a_changed_age_rebuilds_a_view_that_reads_it() {
        let mut list: ListTab<BranchColumn> = ListTab::default();
        let rows: Vec<Branch> = serde_json::from_value(serde_json::json!([
            {"name": "main", "default": true, "protected": true, "web_url": "",
             "commit_date": "2020-01-01T00:00:00Z"}
        ]))
        .expect("branch fixture");
        list.set_items(rows);
        let inputs = ViewInputs {
            kind: BackendKind::GitLab,
            query: "main",
            is_group: false,
            enabled_columns: None,
            column_order: None,
            column_filters: None,
            column_exclusions: None,
            sort: None,
        };
        list.refresh(inputs);
        assert_eq!(list.view, [0]);

        list.view.clear();
        list.refresh(inputs);
        assert!(list.view.is_empty(), "unchanged ages keep the built view");

        list.spec.as_mut().expect("built").ages = vec!["just now".to_string()];
        list.refresh(inputs);
        assert_eq!(list.view, [0], "a changed age rebuilds the view");
    }

    #[test]
    fn a_view_reading_no_text_records_no_ages() {
        let mut list: ListTab<BranchColumn> = ListTab::default();
        let rows: Vec<Branch> = serde_json::from_value(serde_json::json!([
            {"name": "main", "default": true, "protected": true, "web_url": "",
             "commit_date": "2020-01-01T00:00:00Z"}
        ]))
        .expect("branch fixture");
        list.set_items(rows);
        list.refresh(ViewInputs {
            kind: BackendKind::GitLab,
            query: "",
            is_group: false,
            enabled_columns: None,
            column_order: None,
            column_filters: None,
            column_exclusions: None,
            sort: None,
        });
        assert!(list.spec.as_ref().expect("built").ages.is_empty());
    }

    fn releases(json: serde_json::Value) -> ListTab<ReleaseColumn> {
        let mut list = ListTab::default();
        list.set_items(serde_json::from_value(json).expect("release fixture"));
        list
    }

    fn release_fixture() -> serde_json::Value {
        serde_json::json!([
            {"name": "Beta", "tag_name": "v2.0.0", "released_at": "2026-02-01T00:00:00Z",
             "description": "adds widgets", "author_name": "bob"},
            {"name": "Alpha", "tag_name": "v1.0.0", "released_at": "2026-01-01T00:00:00Z",
             "description": "first cut", "author_name": "alice"},
            {"name": "Gamma", "tag_name": "v3.0.0", "released_at": "2026-03-01T00:00:00Z",
             "description": "removes widgets", "author_name": "carol"}
        ])
    }

    fn inputs<'a>(
        query: &'a str,
        filters: Option<&'a HashMap<String, HashSet<String>>>,
        sort: Option<(&'a str, bool)>,
    ) -> ViewInputs<'a> {
        ViewInputs {
            kind: BackendKind::GitLab,
            is_group: false,
            query,
            enabled_columns: None,
            column_order: None,
            column_filters: filters,
            column_exclusions: None,
            sort,
        }
    }

    fn view_tags(list: &ListTab<ReleaseColumn>) -> Vec<&str> {
        list.view_rows().map(|r| r.tag_name.as_str()).collect()
    }

    fn cursor_tag(list: &ListTab<ReleaseColumn>) -> Option<&str> {
        list.cursor_row().map(|r| r.tag_name.as_str())
    }

    #[test]
    fn a_sort_keeps_the_better_search_match_first_among_equal_keys() {
        let mut list = releases(serde_json::json!([
            {"name": "a-b", "tag_name": "v1", "released_at": "", "author_name": "bob"},
            {"name": "ab", "tag_name": "v2", "released_at": "", "author_name": "bob"}
        ]));

        list.refresh(inputs("ab", None, Some(("Author", true))));

        assert_eq!(view_tags(&list), ["v2", "v1"]);
    }

    #[test]
    fn selection_stays_on_the_same_release_when_the_sort_reorders_rows() {
        let mut list = releases(release_fixture());
        list.refresh(inputs("", None, None));
        list.next();
        assert_eq!(cursor_tag(&list), Some("v1.0.0"));

        list.refresh(inputs("", None, Some(("Tag", false))));

        assert_eq!(view_tags(&list), ["v3.0.0", "v2.0.0", "v1.0.0"]);
        assert_eq!(cursor_tag(&list), Some("v1.0.0"));
        list.previous();
        assert_eq!(cursor_tag(&list), Some("v2.0.0"));
    }

    #[test]
    fn selection_survives_a_refresh_that_reorders_the_rows() {
        let mut list = releases(release_fixture());
        list.refresh(inputs("", None, None));
        list.last();
        assert_eq!(cursor_tag(&list), Some("v3.0.0"));

        list.set_items(
            serde_json::from_value(serde_json::json!([
                {"name": "Gamma", "tag_name": "v3.0.0", "released_at": "2026-03-01T00:00:00Z"},
                {"name": "Delta", "tag_name": "v4.0.0", "released_at": "2026-04-01T00:00:00Z"}
            ]))
            .expect("refreshed releases"),
        );
        list.refresh(inputs("", None, None));

        assert_eq!(cursor_tag(&list), Some("v3.0.0"));
    }

    #[test]
    fn selection_filtered_out_lands_on_the_row_now_at_its_position() {
        let mut list = releases(release_fixture());
        list.refresh(inputs("", None, None));
        list.next();
        assert_eq!(cursor_tag(&list), Some("v1.0.0"));

        list.refresh(inputs("widgets", None, None));
        assert_eq!(view_tags(&list), ["v2.0.0", "v3.0.0"]);
        assert_eq!(cursor_tag(&list), Some("v3.0.0"));

        list.refresh(inputs("no such release", None, None));
        assert_eq!(cursor_tag(&list), None);

        list.refresh(inputs("", None, None));
        assert_eq!(cursor_tag(&list), Some("v2.0.0"));
    }

    #[test]
    fn reset_cursor_selects_the_first_row_on_a_refresh_with_unchanged_inputs() {
        let mut list = releases(release_fixture());
        list.refresh(inputs("", None, None));
        list.last();
        assert_eq!(cursor_tag(&list), Some("v3.0.0"));

        list.reset_cursor();
        list.refresh(inputs("", None, None));

        assert_eq!(cursor_tag(&list), Some("v2.0.0"));
    }

    #[test]
    fn a_cleared_cursor_stays_empty_until_a_row_is_chosen() {
        let mut list = releases(release_fixture());
        list.refresh(inputs("", None, None));

        list.clear_cursor();
        list.refresh(inputs("", None, None));
        list.refresh(inputs("a", None, None));
        assert_eq!(cursor_tag(&list), None);

        list.next();
        assert!(cursor_tag(&list).is_some());
        list.clear_cursor();
        assert!(list.select(&"v1.0.0".to_string()));
        list.refresh(inputs("", None, None));
        assert_eq!(cursor_tag(&list), Some("v1.0.0"));
    }

    #[test]
    fn release_notes_column_is_searched_and_filtered_under_its_own_label() {
        let mut list = releases(release_fixture());
        let filters = HashMap::from([(
            "Release Notes".to_string(),
            HashSet::from(["first cut".to_string()]),
        )]);
        list.refresh(inputs("", Some(&filters), None));
        assert_eq!(view_tags(&list), ["v1.0.0"]);

        list.refresh(inputs("first cut", None, None));
        assert_eq!(view_tags(&list), ["v1.0.0"]);
        assert_eq!(
            list.distinct_filter_values("Release Notes", BackendKind::GitLab),
            ["adds widgets", "first cut", "removes widgets"]
        );
    }

    #[test]
    fn branch_flag_filters_offer_the_shown_text_and_keep_saved_raw_values() {
        let mut list: ListTab<BranchColumn> = ListTab::default();
        let rows: Vec<Branch> = serde_json::from_value(serde_json::json!([
            {"name": "main", "default": true, "protected": true, "web_url": ""},
            {"name": "feature", "default": false, "protected": false, "web_url": ""}
        ]))
        .expect("branch fixture");
        list.set_items(rows);
        assert_eq!(
            list.distinct_filter_values("Default", BackendKind::GitLab),
            ["NO", "YES"]
        );

        for saved in ["YES", "true"] {
            let filters =
                HashMap::from([("Default".to_string(), HashSet::from([saved.to_string()]))]);
            list.refresh(inputs("", Some(&filters), None));
            let names: Vec<&str> = list.view_rows().map(|b| b.name.as_str()).collect();
            assert_eq!(names, ["main"], "saved filter value {saved}");
        }
    }

    thread_local! {
        static TEXT_CALLS: CallCount<usize> = const { CallCount::new(0) };
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct CountingColumn;

    struct Numbered(u64);

    impl Row for Numbered {
        type Key = u64;

        fn key(&self) -> u64 {
            self.0
        }
    }

    impl ColumnDef for CountingColumn {
        type Row = Numbered;
        type Extra<'a> = ();

        const ALL: &'static [Self] = &[Self];

        fn label(self) -> &'static str {
            "N"
        }

        fn is_default(self) -> bool {
            true
        }

        fn width(self, _table_width: u16) -> Constraint {
            Constraint::Fill(1)
        }

        fn text(self, row: &Numbered, _kind: BackendKind) -> Cow<'_, str> {
            TEXT_CALLS.with(|calls| calls.set(calls.get() + 1));
            Cow::Owned(row.0.to_string())
        }

        fn cell(self, row: &Numbered, _ctx: &CellContext) -> Cell<'static> {
            Cell::from(row.0.to_string())
        }
    }

    #[test]
    fn view_is_rebuilt_only_when_its_inputs_or_rows_change() {
        let mut list: ListTab<CountingColumn> = ListTab::default();
        list.set_items(vec![Numbered(1), Numbered(2)]);
        let calls = || TEXT_CALLS.with(CallCount::get);

        list.refresh(inputs("1", None, None));
        assert_eq!(calls(), 2, "first build reads each row once");
        list.refresh(inputs("1", None, None));
        assert_eq!(calls(), 2, "unchanged inputs reuse the view");

        list.refresh(inputs("2", None, None));
        assert_eq!(calls(), 4, "a new query rebuilds the view");

        list.update(&2, |row| row.0 = 2);
        list.refresh(inputs("2", None, None));
        assert_eq!(calls(), 6, "a changed row rebuilds the view");
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum HostColumn {
        Both,
        GitLabOnly,
        GitHubOnly,
    }

    impl ColumnDef for HostColumn {
        type Row = Numbered;
        type Extra<'a> = ();

        const ALL: &'static [Self] = &[Self::Both, Self::GitLabOnly, Self::GitHubOnly];

        fn label(self) -> &'static str {
            match self {
                Self::Both => "Both",
                Self::GitLabOnly => "Lab",
                Self::GitHubOnly => "Hub",
            }
        }

        fn is_default(self) -> bool {
            true
        }

        fn only_on(self) -> Option<BackendKind> {
            match self {
                Self::Both => None,
                Self::GitLabOnly => Some(BackendKind::GitLab),
                Self::GitHubOnly => Some(BackendKind::GitHub),
            }
        }

        fn width(self, _table_width: u16) -> Constraint {
            Constraint::Fill(1)
        }

        fn text(self, row: &Numbered, _kind: BackendKind) -> Cow<'_, str> {
            let prefix = match self {
                Self::Both => "both",
                Self::GitLabOnly => "lab",
                Self::GitHubOnly => "hub",
            };
            Cow::Owned(format!("{prefix}{}", row.0))
        }

        fn cell(self, row: &Numbered, ctx: &CellContext) -> Cell<'static> {
            Cell::from(self.text(row, ctx.kind).into_owned()).style(ctx.row_style)
        }
    }

    /// The table `list` draws into a `width` x 4 screen, one string per line.
    fn drawn<C: ColumnDef>(list: &mut ListTab<C>, width: u16, extra: C::Extra<'_>) -> Vec<String> {
        drawn_with_cursor(list, width, 4, extra, true)
    }

    fn drawn_with_cursor<C: ColumnDef>(
        list: &mut ListTab<C>,
        width: u16,
        height: u16,
        extra: C::Extra<'_>,
        show_cursor: bool,
    ) -> Vec<String> {
        let ctx = crate::ui::render_ctx::RenderCtx::for_tests();
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height))
                .expect("terminal");
        terminal
            .draw(|f| {
                list.render(
                    f,
                    f.area(),
                    TableContext {
                        kind: BackendKind::GitLab,
                        block: Block::default(),
                        header_style: Style::default(),
                        highlight_style: Style::default(),
                        theme: &ctx.theme,
                        icons: ctx.icons,
                        query: "",
                        is_checked: None,
                        show_cursor,
                        extra,
                    },
                );
            })
            .expect("draw");
        let buffer = terminal.backend().buffer();
        (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect()
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct UnitColumn;

    impl ColumnDef for UnitColumn {
        type Row = Numbered;
        type Extra<'a> = &'a str;

        const ALL: &'static [Self] = &[Self];

        fn label(self) -> &'static str {
            "Size"
        }

        fn is_default(self) -> bool {
            true
        }

        fn width(self, _table_width: u16) -> Constraint {
            Constraint::Fill(1)
        }

        fn text(self, row: &Numbered, _kind: BackendKind) -> Cow<'_, str> {
            Cow::Owned(row.0.to_string())
        }

        fn cell(self, row: &Numbered, ctx: &CellContext<'_, &str>) -> Cell<'static> {
            Cell::from(format!("{} {}", row.0, ctx.extra))
        }
    }

    #[test]
    fn a_cell_reads_the_state_the_table_hands_it() {
        let mut list: ListTab<UnitColumn> = ListTab::default();
        list.set_items(vec![Numbered(7)]);
        list.refresh(inputs("", None, None));

        let lines = drawn(&mut list, 20, "MiB");

        assert!(lines[1].contains("7 MiB"), "{lines:?}");
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct RankColumn;

    impl ColumnDef for RankColumn {
        type Row = Numbered;
        type Extra<'a> = &'a HashMap<u64, u64>;

        const ALL: &'static [Self] = &[Self];

        fn label(self) -> &'static str {
            "Rank"
        }

        fn is_default(self) -> bool {
            true
        }

        fn width(self, _table_width: u16) -> Constraint {
            Constraint::Fill(1)
        }

        fn text(self, _row: &Numbered, _kind: BackendKind) -> Cow<'_, str> {
            Cow::Borrowed("")
        }

        fn extra_sort_key(self, row: &Numbered, ranks: &&HashMap<u64, u64>) -> Option<SortKey> {
            ranks.get(&row.0).copied().map(SortKey::Number)
        }

        fn cell(self, row: &Numbered, _ctx: &CellContext<'_, &HashMap<u64, u64>>) -> Cell<'static> {
            Cell::from(row.0.to_string())
        }
    }

    #[test]
    fn a_column_sorts_by_the_state_the_view_hands_it_and_again_when_its_key_changes() {
        let mut list: ListTab<RankColumn> = ListTab::default();
        list.set_items((1..=3).map(Numbered).collect());
        let shown = |list: &ListTab<RankColumn>| -> Vec<u64> {
            list.view_rows().map(|row| row.0).collect()
        };
        let by_rank = inputs("", None, Some(("Rank", true)));

        let ranks = HashMap::from([(1, 3), (2, 1), (3, 2)]);
        list.refresh_with_extra(by_rank, &&ranks, &1);
        assert_eq!(shown(&list), [2, 3, 1]);

        let reranked = HashMap::from([(1, 1), (2, 2), (3, 3)]);
        list.refresh_with_extra(by_rank, &&reranked, &1);
        assert_eq!(shown(&list), [2, 3, 1], "an unchanged key reuses the view");

        list.refresh_with_extra(by_rank, &&reranked, &2);
        assert_eq!(shown(&list), [1, 2, 3]);
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum TieredColumn {
        Name,
        Rest,
    }

    impl ColumnDef for TieredColumn {
        type Row = Numbered;
        type Extra<'a> = ();

        const ALL: &'static [Self] = &[Self::Name, Self::Rest];

        fn label(self) -> &'static str {
            match self {
                Self::Name => "Name",
                Self::Rest => "Rest",
            }
        }

        fn is_default(self) -> bool {
            true
        }

        fn width(self, table_width: u16) -> Constraint {
            match self {
                Self::Name if table_width >= 30 => Constraint::Length(12),
                Self::Name => Constraint::Length(6),
                Self::Rest => Constraint::Fill(1),
            }
        }

        fn text(self, _row: &Numbered, _kind: BackendKind) -> Cow<'_, str> {
            match self {
                Self::Name => Cow::Borrowed("abcdefghij"),
                Self::Rest => Cow::Borrowed("-"),
            }
        }

        fn cell(self, row: &Numbered, ctx: &CellContext) -> Cell<'static> {
            Cell::from(self.text(row, ctx.kind).into_owned())
        }
    }

    #[test]
    fn a_column_narrows_with_the_table() {
        let mut list: ListTab<TieredColumn> = ListTab::default();
        list.set_items(vec![Numbered(1)]);
        list.refresh(inputs("", None, None));

        assert!(drawn(&mut list, 40, ())[1].contains("abcdefghij"));
        let narrow = drawn(&mut list, 24, ());
        assert!(
            narrow[1].contains("abcdef") && !narrow[1].contains("abcdefg"),
            "{narrow:?}"
        );
    }

    #[test]
    fn a_table_drawn_without_its_cursor_keeps_the_cursor_and_the_scroll() {
        let mut list: ListTab<CountingColumn> = ListTab::default();
        list.set_items((1..=9).map(Numbered).collect());
        list.refresh(inputs("", None, None));
        list.last();
        let arrow = crate::ui::render_ctx::RenderCtx::for_tests()
            .icons
            .highlight_arrow
            .clone();
        let with_cursor = drawn(&mut list, 12, ());
        assert!(
            with_cursor[3].contains(&format!("{arrow} 9")),
            "{with_cursor:?}"
        );

        let without = drawn_with_cursor(&mut list, 12, 4, (), false);
        assert!(without[1].contains('1'), "{without:?}");
        assert!(!without.concat().contains(arrow.as_str()), "{without:?}");

        assert_eq!(list.cursor_row().map(|row| row.0), Some(9));
        assert_eq!(drawn(&mut list, 12, ()), with_cursor);
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct StepsColumn;

    /// Row `n` lists `n / 10` detail lines, `n.0`, `n.1` and so on.
    impl ColumnDef for StepsColumn {
        type Row = Numbered;
        type Extra<'a> = ();

        const ALL: &'static [Self] = &[Self];

        fn label(self) -> &'static str {
            "Steps"
        }

        fn is_default(self) -> bool {
            true
        }

        fn width(self, _table_width: u16) -> Constraint {
            Constraint::Fill(1)
        }

        fn text(self, row: &Numbered, _kind: BackendKind) -> Cow<'_, str> {
            Cow::Owned(row.0.to_string())
        }

        fn cell(self, row: &Numbered, _ctx: &CellContext) -> Cell<'static> {
            Cell::from(row.0.to_string())
        }

        fn detail_line_count(row: &Numbered) -> usize {
            (row.0 / 10) as usize
        }

        fn detail_cell(self, row: &Numbered, index: usize, _ctx: &CellContext) -> Cell<'static> {
            Cell::from(format!("{}.{index}", row.0))
        }

        fn detail_overflow_cell(self, hidden: usize, _ctx: &CellContext) -> Cell<'static> {
            Cell::from(format!("+{hidden}"))
        }
    }

    /// The last word of each line under the header of a `StepsColumn` table
    /// drawn 7 lines high, which leaves 6 for its rows.
    fn drawn_steps(list: &mut ListTab<StepsColumn>) -> Vec<String> {
        drawn_with_cursor(list, 16, 7, (), true)[1..]
            .iter()
            .map(|line| line.split_whitespace().last().unwrap_or("").to_string())
            .collect()
    }

    #[test]
    fn the_detail_lines_of_a_row_reached_at_the_bottom_are_scrolled_into_view() {
        let mut list: ListTab<StepsColumn> = ListTab::default();
        list.set_items((20..=29).map(Numbered).collect());
        list.refresh(inputs("", None, None));
        list.last();

        assert_eq!(
            drawn_steps(&mut list),
            ["26", "27", "28", "29", "29.0", "29.1"]
        );
    }

    #[test]
    fn detail_lines_taller_than_the_table_end_in_the_count_left_out() {
        let mut list: ListTab<StepsColumn> = ListTab::default();
        list.set_items(vec![Numbered(5), Numbered(100)]);
        list.refresh(inputs("", None, None));
        list.last();

        assert_eq!(
            drawn_steps(&mut list),
            ["100", "100.0", "100.1", "100.2", "100.3", "+6"]
        );
    }

    #[test]
    fn trailing_rows_are_drawn_under_the_view_out_of_the_cursors_reach() {
        let mut list: ListTab<CountingColumn> = ListTab::default();
        list.set_items(vec![Numbered(1), Numbered(2)]);
        list.refresh(inputs("", None, None));
        list.last();
        list.next();
        assert_eq!(list.cursor_row().map(|row| row.0), Some(1));
        list.previous();
        assert_eq!(list.cursor_row().map(|row| row.0), Some(2));

        let ctx = crate::ui::render_ctx::RenderCtx::for_tests();
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(12, 5)).expect("terminal");
        terminal
            .draw(|f| {
                list.render_with_trailing_rows(
                    f,
                    f.area(),
                    TableContext {
                        kind: BackendKind::GitLab,
                        block: Block::default(),
                        header_style: Style::default(),
                        highlight_style: Style::default(),
                        theme: &ctx.theme,
                        icons: ctx.icons,
                        query: "",
                        is_checked: None,
                        show_cursor: true,
                        extra: (),
                    },
                    &[Numbered(9)],
                );
            })
            .expect("draw");
        let lines: Vec<String> = (0..5)
            .map(|y| {
                (0..12)
                    .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                    .collect()
            })
            .collect();
        assert!(lines[3].contains('9'), "{lines:?}");
        assert_eq!(list.cursor_row().map(|row| row.0), Some(2));
    }

    #[test]
    fn a_row_filter_is_applied_again_only_when_its_key_changes() {
        let mut list: ListTab<CountingColumn> = ListTab::default();
        list.set_items((1..=6).map(Numbered).collect());
        let shown = |list: &ListTab<CountingColumn>| -> Vec<u64> {
            list.view_rows().map(|row| row.0).collect()
        };
        let at_most = |limit: u64| move |row: &Numbered| row.0 <= limit;

        list.refresh_filtered(
            inputs("", None, None),
            Some(RowFilter::new(&3, &at_most(3))),
        );
        assert_eq!(shown(&list), [1, 2, 3]);

        list.refresh_filtered(
            inputs("", None, None),
            Some(RowFilter::new(&3, &at_most(5))),
        );
        assert_eq!(shown(&list), [1, 2, 3], "an unchanged key reuses the view");

        list.refresh_filtered(
            inputs("", None, None),
            Some(RowFilter::new(&5, &at_most(5))),
        );
        assert_eq!(shown(&list), [1, 2, 3, 4, 5]);

        list.refresh(inputs("", None, None));
        assert_eq!(shown(&list), [1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn a_row_filter_keeping_the_cursor_leaves_it_on_a_row_the_filter_drops() {
        let mut list: ListTab<CountingColumn> = ListTab::default();
        list.set_items((1..=6).map(Numbered).collect());
        list.select(&5);
        list.refresh(inputs("", None, None));
        let at_most_3 = |row: &Numbered| row.0 <= 3;

        list.refresh_filtered(
            inputs("", None, None),
            Some(RowFilter::new(&3, &at_most_3).keeping_cursor()),
        );
        assert_eq!(list.cursor_row().map(|row| row.0), Some(5));
        assert_eq!(list.cursor_pos(), Some(2));

        list.refresh(inputs("", None, None));
        assert_eq!(list.cursor_row().map(|row| row.0), Some(5));
        assert_eq!(list.cursor_pos(), Some(4));

        list.refresh_filtered(inputs("", None, None), Some(RowFilter::new(&3, &at_most_3)));
        assert_eq!(
            list.cursor_row().map(|row| row.0),
            Some(3),
            "without keeping_cursor the cursor moves into the view"
        );
    }

    #[test]
    fn a_column_of_one_host_is_left_out_on_the_other() {
        let mut list: ListTab<HostColumn> = ListTab::default();
        list.set_items(vec![Numbered(1), Numbered(2)]);
        let on_github = |query, filters| ViewInputs {
            kind: BackendKind::GitHub,
            ..inputs(query, filters, None)
        };

        list.refresh(on_github("", None));
        assert_eq!(
            list.visible_columns(),
            [HostColumn::Both, HostColumn::GitHubOnly]
        );
        assert_eq!(
            column_labels::<HostColumn>(BackendKind::GitHub, false),
            ["Both", "Hub"]
        );
        assert_eq!(
            default_column_labels::<HostColumn>(BackendKind::GitLab, false),
            ["Both", "Lab"]
        );
        assert!(
            list.distinct_filter_values("Lab", BackendKind::GitHub)
                .is_empty()
        );
        assert_eq!(
            list.distinct_filter_values("Hub", BackendKind::GitHub),
            ["hub1", "hub2"]
        );

        list.refresh(on_github("lab1", None));
        assert_eq!(
            list.view_rows().count(),
            0,
            "search reached a GitLab-only column on GitHub"
        );

        let filters = HashMap::from([("Lab".to_string(), HashSet::from(["lab1".to_string()]))]);
        list.refresh(on_github("", Some(&filters)));
        assert_eq!(
            list.view_rows().count(),
            2,
            "a filter on a GitLab-only column applied on GitHub"
        );

        list.refresh(inputs("", Some(&filters), None));
        let shown: Vec<u64> = list.view_rows().map(|row| row.0).collect();
        assert_eq!(shown, [1], "the filter did not apply on GitLab");
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum ScopeColumn {
        Number,
        Project,
    }

    impl ColumnDef for ScopeColumn {
        type Row = Numbered;
        type Extra<'a> = ();

        const ALL: &'static [Self] = &[Self::Project, Self::Number];

        fn label(self) -> &'static str {
            match self {
                Self::Number => "Number",
                Self::Project => "Project",
            }
        }

        fn is_default(self) -> bool {
            true
        }

        fn only_in_group(self) -> bool {
            self == Self::Project
        }

        fn width(self, _table_width: u16) -> Constraint {
            Constraint::Fill(1)
        }

        fn text(self, row: &Numbered, _kind: BackendKind) -> Cow<'_, str> {
            match self {
                Self::Number => Cow::Owned(row.0.to_string()),
                Self::Project => Cow::Owned(format!("project{}", row.0)),
            }
        }

        fn cell(self, row: &Numbered, ctx: &CellContext) -> Cell<'static> {
            Cell::from(self.text(row, ctx.kind).into_owned())
        }
    }

    #[test]
    fn a_group_scope_column_is_left_out_in_a_repository() {
        let mut list: ListTab<ScopeColumn> = ListTab::default();
        list.set_items(vec![Numbered(1), Numbered(2)]);
        let in_group = |query, filters, is_group| ViewInputs {
            is_group,
            ..inputs(query, filters, None)
        };

        list.refresh(in_group("", None, false));
        assert_eq!(list.visible_columns(), [ScopeColumn::Number]);
        assert_eq!(
            column_labels::<ScopeColumn>(BackendKind::GitLab, false),
            ["Number"]
        );
        assert_eq!(
            default_column_labels::<ScopeColumn>(BackendKind::GitLab, true),
            ["Project", "Number"]
        );

        list.refresh(in_group("project1", None, false));
        assert_eq!(list.view_rows().count(), 0, "search reached Project");
        let filters = HashMap::from([(
            "Project".to_string(),
            HashSet::from(["project1".to_string()]),
        )]);
        list.refresh(in_group("", Some(&filters), false));
        assert_eq!(list.view_rows().count(), 2, "a Project filter applied");

        list.refresh(in_group("", Some(&filters), true));
        assert_eq!(
            list.visible_columns(),
            [ScopeColumn::Project, ScopeColumn::Number]
        );
        let shown: Vec<u64> = list.view_rows().map(|row| row.0).collect();
        assert_eq!(shown, [1], "the Project filter did not apply in a group");

        let excluding = |is_group| ViewInputs {
            is_group,
            column_exclusions: Some(&filters),
            ..inputs("", None, None)
        };
        list.refresh(excluding(false));
        assert_eq!(list.view_rows().count(), 2, "a Project exclusion applied");
        list.refresh(excluding(true));
        let shown: Vec<u64> = list.view_rows().map(|row| row.0).collect();
        assert_eq!(shown, [2], "the Project exclusion did not apply in a group");
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum LinkColumn {
        Mrs,
        Prs,
    }

    impl ColumnDef for LinkColumn {
        type Row = Numbered;
        type Extra<'a> = ();

        const ALL: &'static [Self] = &[Self::Mrs, Self::Prs];

        fn label(self) -> &'static str {
            match self {
                Self::Mrs => "MRs",
                Self::Prs => "PRs",
            }
        }

        fn is_default(self) -> bool {
            true
        }

        fn only_on(self) -> Option<BackendKind> {
            match self {
                Self::Mrs => Some(BackendKind::GitLab),
                Self::Prs => Some(BackendKind::GitHub),
            }
        }

        fn width(self, _table_width: u16) -> Constraint {
            Constraint::Fill(1)
        }

        fn text(self, row: &Numbered, _kind: BackendKind) -> Cow<'_, str> {
            Cow::Owned(format!("#{}", row.0))
        }

        fn cell(self, row: &Numbered, ctx: &CellContext) -> Cell<'static> {
            Cell::from(self.text(row, ctx.kind).into_owned())
        }
    }

    #[test]
    fn a_column_answers_to_the_other_hosts_name_for_it() {
        let mut list: ListTab<LinkColumn> = ListTab::default();
        list.set_items(vec![Numbered(1), Numbered(2)]);
        let enabled = HashSet::from(["Related MRs".to_string()]);
        let filters = HashMap::from([("MRs".to_string(), HashSet::from(["#2".to_string()]))]);
        let on_github = |filters, sort| ViewInputs {
            kind: BackendKind::GitHub,
            enabled_columns: Some(&enabled),
            ..inputs("", filters, sort)
        };

        list.refresh(on_github(None, Some(("MRs", false))));
        assert_eq!(list.visible_columns(), [LinkColumn::Prs]);
        let shown: Vec<u64> = list.view_rows().map(|row| row.0).collect();
        assert_eq!(shown, [2, 1], "the MRs sort did not apply to PRs");
        assert_eq!(
            list.distinct_filter_values("MRs", BackendKind::GitHub),
            ["#1", "#2"]
        );

        list.refresh(on_github(Some(&filters), None));
        let shown: Vec<u64> = list.view_rows().map(|row| row.0).collect();
        assert_eq!(shown, [2], "the MRs filter did not apply to PRs");

        list.refresh(ViewInputs {
            column_exclusions: Some(&filters),
            ..on_github(None, None)
        });
        let shown: Vec<u64> = list.view_rows().map(|row| row.0).collect();
        assert_eq!(shown, [1], "the MRs exclusion did not apply to PRs");
    }
}

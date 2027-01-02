//! The Projects tab's state: the loaded board, which of its two views is
//! shown and where the cursor stands in the board view.
//!
//! * The board view cursor is an item id plus the column and row it was last
//!   seen at. [`ProjectsTab::position`] finds the item again wherever a
//!   refresh, the search or a move put it, and falls back to the remembered
//!   spot (clamped) when the item is gone, so a refetch never leaves the
//!   cursor on nothing while some card exists.
//! * Column stepping skips empty columns, since the cursor lives on a card.
//! * The table view is the `ListTab` in `App::project_items`, which holds a
//!   copy of the board's items. `App::set_project_view` carries the
//!   highlighted item across when the view flips.
//! * Keys: `h`/`l` and the arrows cycle tabs everywhere, so the board steps
//!   between columns with `[` and `]` (`ProjectsPreviousColumn` and
//!   `ProjectsNextColumn`, the mockup's `[/] column`), and `j`/`k` (the
//!   list's own row keys) between cards.

use std::ops::Range;

use crate::domain::projects::{BoardColumn, ProjectBoard, ProjectItem};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ProjectView {
    #[default]
    Board,
    Table,
}

impl ProjectView {
    pub fn label(self) -> &'static str {
        match self {
            Self::Board => "Board",
            Self::Table => "Table",
        }
    }

    pub fn flipped(self) -> Self {
        match self {
            Self::Board => Self::Table,
            Self::Table => Self::Board,
        }
    }
}

#[derive(Debug, Default)]
pub struct ProjectsTab {
    pub board: Option<ProjectBoard>,
    pub view: ProjectView,
    selected: Option<String>,
    column: usize,
    row: usize,
}

impl ProjectsTab {
    /// Forgets the board and the cursor. The chosen view stays.
    pub fn clear(&mut self) {
        *self = Self {
            view: self.view,
            ..Self::default()
        };
    }

    /// Shows `board`. The cursor stays on its item when the same project is
    /// refetched and starts over on another project.
    pub fn set_board(&mut self, board: ProjectBoard) {
        let is_same_project = self
            .board
            .as_ref()
            .is_some_and(|shown| shown.project.id == board.project.id);
        if !is_same_project {
            self.selected = None;
            self.column = 0;
            self.row = 0;
        }
        self.board = Some(board);
    }

    pub fn selected_id(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    /// Puts the cursor on item `id` when the board view next finds it.
    pub fn select_item(&mut self, id: &str) {
        self.selected = Some(id.to_string());
    }

    /// The board's columns holding the items `keep` accepts.
    pub fn columns(&self, keep: impl Fn(&ProjectItem) -> bool) -> Vec<BoardColumn> {
        self.board
            .as_ref()
            .map(|board| board.columns(keep))
            .unwrap_or_default()
    }

    /// The column and row of the cursor in `columns`, `None` while every
    /// column is empty.
    pub fn position(&self, columns: &[BoardColumn]) -> Option<(usize, usize)> {
        let board = self.board.as_ref()?;
        if let Some(id) = &self.selected {
            for (column, shown) in columns.iter().enumerate() {
                if let Some(row) = shown
                    .items
                    .iter()
                    .position(|&index| board.items[index].id == *id)
                {
                    return Some((column, row));
                }
            }
        }
        let column = self.column.min(columns.len().checked_sub(1)?);
        if let Some(last_row) = columns[column].items.len().checked_sub(1) {
            return Some((column, self.row.min(last_row)));
        }
        columns
            .iter()
            .position(|shown| !shown.items.is_empty())
            .map(|column| (column, 0))
    }

    pub fn item_at<'a>(
        &'a self,
        columns: &[BoardColumn],
        column: usize,
        row: usize,
    ) -> Option<&'a ProjectItem> {
        let board = self.board.as_ref()?;
        let index = *columns.get(column)?.items.get(row)?;
        board.items.get(index)
    }

    /// The item under the cursor.
    pub fn selected_item(&self, columns: &[BoardColumn]) -> Option<&ProjectItem> {
        let (column, row) = self.position(columns)?;
        self.item_at(columns, column, row)
    }

    fn place(&mut self, columns: &[BoardColumn], column: usize, row: usize) {
        let id = self
            .item_at(columns, column, row)
            .map(|item| item.id.clone());
        if id.is_some() {
            self.column = column;
            self.row = row;
            self.selected = id;
        }
    }

    /// Moves the cursor by `rows` cards within its column, stopping at the
    /// ends.
    pub fn step_card(&mut self, columns: &[BoardColumn], rows: isize) {
        let Some((column, row)) = self.position(columns) else {
            return;
        };
        let last_row = columns[column].items.len().saturating_sub(1);
        let row = row.saturating_add_signed(rows).min(last_row);
        self.place(columns, column, row);
    }

    pub fn first_card(&mut self, columns: &[BoardColumn]) {
        if let Some((column, _)) = self.position(columns) {
            self.place(columns, column, 0);
        }
    }

    pub fn last_card(&mut self, columns: &[BoardColumn]) {
        if let Some((column, _)) = self.position(columns) {
            let last_row = columns[column].items.len().saturating_sub(1);
            self.place(columns, column, last_row);
        }
    }

    /// Moves the cursor to the next (`step` of 1) or previous (-1) column
    /// that has a card, on the row it stood at or the column's last.
    pub fn step_column(&mut self, columns: &[BoardColumn], step: isize) {
        let Some((column, row)) = self.position(columns) else {
            return;
        };
        let mut target = column;
        loop {
            let Some(next) = target
                .checked_add_signed(step)
                .filter(|&n| n < columns.len())
            else {
                return;
            };
            target = next;
            if let Some(last_row) = columns[target].items.len().checked_sub(1) {
                self.place(columns, target, row.min(last_row));
                return;
            }
        }
    }
}

/// The `capacity` entries of `len` that show while entry `selected` stays in
/// view: the start of the list, then scrolled just far enough.
pub fn window(len: usize, selected: usize, capacity: usize) -> Range<usize> {
    if len <= capacity {
        return 0..len;
    }
    let start = (selected + 1).saturating_sub(capacity).min(len - capacity);
    start..start + capacity
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab() -> ProjectsTab {
        let project = r#"{"id":"PVT_1","number":1,"title":"P","items":{"totalCount":5}}"#;
        let fields = r#"{"fields":[{"id":"F_s","name":"Status","type":"ProjectV2SingleSelectField","options":[{"id":"a","name":"Todo"},{"id":"b","name":"Doing"},{"id":"c","name":"Done"}]}]}"#;
        let items = r#"{"items":[
            {"id":"I1","content":{"type":"Issue","number":1,"title":"one"},"status":"Todo"},
            {"id":"I2","content":{"type":"Issue","number":2,"title":"two"},"status":"Todo"},
            {"id":"I3","content":{"type":"Issue","number":3,"title":"three"},"status":"Todo"},
            {"id":"I4","content":{"type":"Issue","number":4,"title":"four"},"status":"Done"},
            {"id":"I5","content":{"type":"Issue","number":5,"title":"five"},"status":"Done"}
        ]}"#;
        let mut tab = ProjectsTab::default();
        tab.set_board(ProjectBoard::parse(project, fields, items).unwrap());
        tab
    }

    fn selected_number(tab: &ProjectsTab, columns: &[BoardColumn]) -> Option<u64> {
        tab.selected_item(columns).and_then(|item| item.number)
    }

    #[test]
    fn cursor_starts_on_the_first_card() {
        let tab = tab();
        let columns = tab.columns(|_| true);
        assert_eq!(tab.position(&columns), Some((0, 0)));
        assert_eq!(selected_number(&tab, &columns), Some(1));
    }

    #[test]
    fn stepping_cards_stops_at_the_ends_of_the_column() {
        let mut tab = tab();
        let columns = tab.columns(|_| true);
        tab.step_card(&columns, 1);
        tab.step_card(&columns, 1);
        tab.step_card(&columns, 1);
        assert_eq!(selected_number(&tab, &columns), Some(3));
        tab.step_card(&columns, -1);
        assert_eq!(selected_number(&tab, &columns), Some(2));
        tab.last_card(&columns);
        assert_eq!(selected_number(&tab, &columns), Some(3));
        tab.first_card(&columns);
        assert_eq!(selected_number(&tab, &columns), Some(1));
    }

    #[test]
    fn stepping_columns_skips_empty_ones_and_keeps_the_row() {
        let mut tab = tab();
        let columns = tab.columns(|_| true);
        tab.step_card(&columns, 1);
        tab.step_column(&columns, 1);
        assert_eq!(tab.position(&columns), Some((2, 1)));
        assert_eq!(selected_number(&tab, &columns), Some(5));
        tab.step_column(&columns, 1);
        assert_eq!(tab.position(&columns), Some((2, 1)));
        tab.step_column(&columns, -1);
        assert_eq!(tab.position(&columns), Some((0, 1)));
    }

    #[test]
    fn stepping_to_a_shorter_column_lands_on_its_last_card() {
        let mut tab = tab();
        let columns = tab.columns(|_| true);
        tab.last_card(&columns);
        tab.step_column(&columns, 1);
        assert_eq!(selected_number(&tab, &columns), Some(5));
    }

    #[test]
    fn cursor_follows_its_item_when_the_search_hides_the_ones_above() {
        let mut tab = tab();
        let columns = tab.columns(|_| true);
        tab.step_card(&columns, 2);
        let narrowed = tab.columns(|item| item.number != Some(1));
        assert_eq!(tab.position(&narrowed), Some((0, 1)));
        assert_eq!(selected_number(&tab, &narrowed), Some(3));
    }

    #[test]
    fn cursor_falls_back_to_the_remembered_spot_when_its_item_is_hidden() {
        let mut tab = tab();
        let columns = tab.columns(|_| true);
        tab.step_card(&columns, 2);
        let narrowed = tab.columns(|item| item.number == Some(1));
        assert_eq!(tab.position(&narrowed), Some((0, 0)));
        let nothing = tab.columns(|_| false);
        assert_eq!(tab.position(&nothing), None);
    }

    #[test]
    fn refetching_the_same_project_keeps_the_cursor_item() {
        let mut tab = tab();
        let columns = tab.columns(|_| true);
        tab.step_card(&columns, 1);
        let board = tab.board.clone().unwrap();
        tab.set_board(board);
        assert_eq!(tab.selected_id(), Some("I2"));
    }

    #[test]
    fn another_project_resets_the_cursor() {
        let mut tab = tab();
        let columns = tab.columns(|_| true);
        tab.step_card(&columns, 1);
        let mut board = tab.board.clone().unwrap();
        board.project.id = "PVT_2".to_string();
        tab.set_board(board);
        assert_eq!(tab.selected_id(), None);
    }

    #[test]
    fn window_scrolls_just_far_enough_to_show_the_selection() {
        assert_eq!(window(3, 2, 5), 0..3);
        assert_eq!(window(10, 0, 4), 0..4);
        assert_eq!(window(10, 3, 4), 0..4);
        assert_eq!(window(10, 4, 4), 1..5);
        assert_eq!(window(10, 9, 4), 6..10);
    }
}

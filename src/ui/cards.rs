//! Reusable card-grid layout, card chrome, stat-line rendering, and embedded
//! tab-table wrapper shared by the Dashboard and drill-down card views.
//!
//! * **Compaction:** `card_grid` steps from 3 cards per line to 2, then 1
//!   while a card would get fewer than `CARD_MIN_WIDTH` columns, then drops the
//!   item list below the cards when fewer than `LIST_MIN_HEIGHT` rows remain.
//!   `visible_card_lines` scrolls cards by whole lines so the selected card is
//!   always drawn.

use std::ops::Range;

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders},
};

use super::compaction::compact;
use super::render_ctx::RenderCtx;
use crate::app::App;
use crate::config::{Icons, Theme};
use crate::domain::dashboard::{IssueQueue, MrQueue};

/// Rows of one card, borders included.
pub(crate) const CARD_HEIGHT: u16 = 9;
pub(crate) const CARD_BODY_LINES: usize = CARD_HEIGHT as usize - 2;
/// Below this many rows the item list is left out.
pub(crate) const LIST_MIN_HEIGHT: u16 = 3;
pub(crate) const COUNT_WIDTH: usize = 3;
/// One of the two longest fixed queue labels (with "opened by you,
/// unassigned"), which sets how narrow a card may get.
pub(crate) const BLOCKED_QUEUE_LABEL: &str = "conflict or rebase needed";
/// The marker, the count and the space-padded icon before a queue label.
pub(crate) const QUEUE_LABEL_INDENT: usize = 2 + COUNT_WIDTH + 4;
/// Columns a card needs to show `BLOCKED_QUEUE_LABEL`'s line inside its
/// borders.
pub(crate) const CARD_MIN_WIDTH: u16 = (QUEUE_LABEL_INDENT + BLOCKED_QUEUE_LABEL.len() + 2) as u16;

/// Shared 3-level drill-down focus for card-grid views (`Cards` -> `Rows` -> `List`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CardFocus {
    /// Moving between cards (`h`/`l` or `h`/`j`/`k`/`l`). `Enter` enters `Rows`.
    #[default]
    Cards,
    /// Picking a stat/queue row inside the focused card (`j`/`k`). `Enter` opens `List`, `Esc` returns to `Cards`.
    Rows,
    /// Working inside the bottom table (`Esc` returns to `Rows`).
    List,
}

impl CardFocus {
    pub const fn is_cards(self) -> bool {
        matches!(self, Self::Cards)
    }

    pub const fn is_rows(self) -> bool {
        matches!(self, Self::Rows)
    }

    pub const fn is_list(self) -> bool {
        matches!(self, Self::List)
    }

    /// Steps one level deeper (`Cards` -> `Rows` when `has_rows`, else `List`; `Rows` -> `List`).
    pub const fn enter(self, has_rows: bool) -> Self {
        match self {
            Self::Cards => {
                if has_rows {
                    Self::Rows
                } else {
                    Self::List
                }
            }
            Self::Rows | Self::List => Self::List,
        }
    }

    /// Steps one level back (`List` -> `Rows`, `Rows` -> `Cards`, `Cards` -> `None`).
    pub const fn back(self) -> Option<Self> {
        match self {
            Self::List => Some(Self::Rows),
            Self::Rows => Some(Self::Cards),
            Self::Cards => None,
        }
    }

    /// Background style for a selected row inside a card: only highlighted while
    /// `Rows` has the keys.
    pub fn row_background(self, selected: bool, theme: &Theme) -> Style {
        if selected && self.is_rows() {
            Style::default().bg(theme.highlight_bg)
        } else {
            Style::default()
        }
    }
}

/// How the cards share the tab: how many sit on a line, and whether the
/// item list keeps its rows below them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CardGrid {
    pub(crate) columns: usize,
    pub(crate) shows_list: bool,
}

#[derive(Clone, Copy)]
enum GridWidthRule {
    TwoColumns,
    OneColumn,
}

const GRID_WIDTH_RULES: &[GridWidthRule] = &[GridWidthRule::TwoColumns, GridWidthRule::OneColumn];

#[derive(Clone, Copy)]
enum GridHeightRule {
    DropList,
}

const GRID_HEIGHT_RULES: &[GridHeightRule] = &[GridHeightRule::DropList];

/// Three cards to a line while each keeps `CARD_MIN_WIDTH` columns, then two,
/// then one. The item list then keeps `LIST_MIN_HEIGHT` rows below the card
/// lines while they all fit, and is dropped otherwise. Fewer columns would
/// only add card lines, so the width alone picks them.
pub(crate) fn card_grid(inner: Rect, card_count: usize, card_height: u16) -> CardGrid {
    let columns = compact(
        3,
        GRID_WIDTH_RULES,
        |columns: usize| inner.width / columns as u16 >= CARD_MIN_WIDTH,
        |_, rule| match rule {
            GridWidthRule::TwoColumns => 2,
            GridWidthRule::OneColumn => 1,
        },
    );
    let cards_height = card_rows_for(card_count.div_ceil(columns), card_height);
    compact(
        CardGrid {
            columns,
            shows_list: true,
        },
        GRID_HEIGHT_RULES,
        |grid| {
            let list_height = if grid.shows_list { LIST_MIN_HEIGHT } else { 0 };
            cards_height.saturating_add(list_height) <= inner.height
        },
        |grid, GridHeightRule::DropList| CardGrid {
            shows_list: false,
            ..grid
        },
    )
}

/// Height in terminal rows for `card_lines` rows of height `card_height`.
pub(crate) fn card_rows_for(card_lines: usize, card_height: u16) -> u16 {
    u16::try_from(card_lines)
        .unwrap_or(u16::MAX)
        .saturating_mul(card_height)
}

/// Range of card rows visible in `height` terminal rows while keeping
/// `selected_line` in view.
pub(crate) fn visible_card_lines(
    total: usize,
    selected_line: usize,
    height: u16,
    card_height: u16,
) -> Range<usize> {
    if total == 0 {
        return 0..0;
    }
    let shown = usize::from(height / card_height.max(1)).max(1).min(total);
    let first = selected_line
        .saturating_sub(shown.saturating_sub(1))
        .min(total - shown);
    first..first + shown
}

/// Computed rectangles for a card-grid + bottom-pane view.
pub(crate) struct CardGridLayout {
    pub(crate) grid: CardGrid,
    pub(crate) card_areas: Vec<Option<Rect>>,
    pub(crate) list_area: Option<Rect>,
}

/// Splits `inner` into visible card slots (`card_areas`) and an optional bottom
/// pane (`list_area`), dropping the bottom pane when height is tight unless
/// `list_focused` is true (in which case the bottom pane takes all of `inner`).
pub(crate) fn layout_card_grid(
    inner: Rect,
    card_count: usize,
    selected_card: usize,
    card_height: u16,
    list_focused: bool,
) -> CardGridLayout {
    if card_count == 0 {
        let shows_list = inner.height >= LIST_MIN_HEIGHT;
        return CardGridLayout {
            grid: CardGrid {
                columns: 1,
                shows_list,
            },
            card_areas: Vec::new(),
            list_area: (shows_list || list_focused).then_some(inner),
        };
    }

    let grid = card_grid(inner, card_count, card_height);
    if list_focused && !grid.shows_list {
        return CardGridLayout {
            grid,
            card_areas: vec![None; card_count],
            list_area: Some(inner),
        };
    }

    let total_lines = card_count.div_ceil(grid.columns);
    let grid_height = if grid.shows_list {
        card_rows_for(total_lines, card_height)
    } else {
        inner.height
    };
    let [grid_area, list_area] =
        Layout::vertical([Constraint::Length(grid_height), Constraint::Min(0)]).areas(inner);
    let selected_line = selected_card.min(card_count - 1) / grid.columns;
    let shown = visible_card_lines(total_lines, selected_line, grid_area.height, card_height);
    let row_areas =
        Layout::vertical(vec![Constraint::Length(card_height); shown.len()]).split(grid_area);

    let mut card_areas = vec![None; card_count];
    for (line_offset, row_area) in shown.clone().zip(row_areas.iter()) {
        let column_areas = Layout::horizontal(vec![
            Constraint::Ratio(1, grid.columns as u32);
            grid.columns
        ])
        .split(*row_area);
        let start = line_offset * grid.columns;
        let end = (start + grid.columns).min(card_count);
        for (slot, area) in (start..end).zip(column_areas.iter()) {
            card_areas[slot] = Some(*area);
        }
    }

    CardGridLayout {
        grid,
        card_areas,
        list_area: grid.shows_list.then_some(list_area),
    }
}

/// Bold header title used across card borders and bottom-pane borders.
pub(crate) fn header_title(title: impl Into<String>, theme: &Theme) -> Span<'static> {
    Span::styled(
        title.into(),
        Style::default()
            .fg(theme.header_fg)
            .add_modifier(Modifier::BOLD),
    )
}

/// Bordered chrome for a bottom drill-down / item-list pane, with a bold
/// header title on the left and a muted key-hint on the right.
pub(crate) fn pane_block<'a>(
    title: impl Into<String>,
    hint: &'a str,
    focused: bool,
    theme: &Theme,
) -> Block<'a> {
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(if focused {
            theme.border_focused
        } else {
            theme.border
        }))
        .title(header_title(title, theme))
        .title(Line::styled(hint, Style::default().fg(theme.text_muted)).right_aligned())
}

/// Border treatment for a dashboard-style card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CardBorder {
    Unfocused,
    Focused,
    FocusedThick,
}

/// Bordered chrome for a dashboard-style card.
pub(crate) fn card_block<'a>(title: Line<'a>, border: CardBorder, theme: &Theme) -> Block<'a> {
    let (border_type, border_color) = match border {
        CardBorder::Unfocused => (BorderType::Rounded, theme.border),
        CardBorder::Focused => (BorderType::Rounded, theme.border_focused),
        CardBorder::FocusedThick => (BorderType::Thick, theme.border_focused),
    };
    Block::default()
        .borders(Borders::ALL)
        .border_type(border_type)
        .border_style(Style::default().fg(border_color))
        .title(title)
}

/// Single stat/queue line inside a card: selection marker, right-aligned count,
/// icon, and label.
pub(crate) fn stat_line(
    marker: Span<'static>,
    count: usize,
    icon: &str,
    label: impl Into<String>,
    color: Color,
    background: Style,
    theme: &Theme,
) -> Line<'static> {
    let count_style = if count > 0 {
        Style::default().fg(color).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme.text_muted)
    };
    let count_span = Span::styled(format!("{count:>COUNT_WIDTH$} {icon} "), count_style);
    let label_span = Span::styled(label.into(), Style::default().fg(theme.text_normal));
    Line::from(vec![marker, count_span, label_span]).style(background)
}

/// Icon and semantic color for an MR/PR queue row.
pub(crate) fn mr_queue_style<'a>(
    queue: MrQueue,
    icons: &'a Icons,
    theme: &Theme,
) -> (&'a str, Color) {
    match queue {
        MrQueue::Open => (&icons.state_open, theme.green),
        MrQueue::AwaitingReview => (&icons.workflow_review, theme.yellow),
        MrQueue::ChangesRequested => (&icons.workflow_returned, theme.yellow),
        MrQueue::ReadyToMerge => (&icons.approval_approved, theme.green),
        MrQueue::Blocked => (&icons.merge_conflict, theme.red),
        MrQueue::Idle => (&icons.clock, theme.yellow),
        MrQueue::Drafts => (&icons.status_draft, theme.text_normal),
    }
}

/// Icon and semantic color for an issue queue row.
pub(crate) fn issue_queue_style<'a>(
    queue: IssueQueue,
    icons: &'a Icons,
    theme: &Theme,
) -> (&'a str, Color) {
    match queue {
        IssueQueue::Open => (&icons.state_open, theme.green),
        IssueQueue::Overdue => (&icons.status_failed, theme.red),
        IssueQueue::DueSoon => (&icons.status_pending, theme.yellow),
        IssueQueue::Idle => (&icons.clock, theme.yellow),
        IssueQueue::Unassigned => (&icons.user, theme.yellow),
    }
}

/// Which existing tab table an embedded drill-down view renders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EmbeddedTableKind {
    MergeRequests,
    Issues,
}

/// Renders an existing tab's table and preview inside an embedded drill-down
/// area. `areas` holds `[list_area, detail_rect]`.
pub(crate) fn render_embedded_table(
    f: &mut Frame,
    render: &RenderCtx,
    app: &mut App,
    kind: EmbeddedTableKind,
    areas: [Rect; 2],
    list_block: Block<'_>,
) {
    let [list_area, detail_rect] = areas;
    match kind {
        EmbeddedTableKind::MergeRequests => super::tabs::render_tab_merge_requests(
            f,
            render,
            app,
            list_area,
            detail_rect,
            list_block,
        ),
        EmbeddedTableKind::Issues => {
            super::tabs::render_tab_issues(f, render, app, list_area, detail_rect, list_block)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cards_sit_three_to_a_line_while_each_keeps_its_minimum_width() {
        assert_eq!(
            card_grid(Rect::new(0, 0, 3 * CARD_MIN_WIDTH, 30), 6, CARD_HEIGHT),
            CardGrid {
                columns: 3,
                shows_list: true
            }
        );
        assert_eq!(
            card_grid(Rect::new(0, 0, 3 * CARD_MIN_WIDTH - 1, 30), 6, CARD_HEIGHT),
            CardGrid {
                columns: 2,
                shows_list: true
            }
        );
    }

    #[test]
    fn an_80_by_24_terminal_stacks_the_cards_one_to_a_line_without_the_list() {
        assert_eq!(
            card_grid(Rect::new(0, 0, 56, 14), 6, CARD_HEIGHT),
            CardGrid {
                columns: 1,
                shows_list: false
            }
        );
    }

    #[test]
    fn the_item_list_gives_way_when_the_card_lines_leave_it_too_few_rows() {
        let cards_height = 2 * CARD_HEIGHT;
        assert_eq!(
            card_grid(
                Rect::new(0, 0, 3 * CARD_MIN_WIDTH, cards_height + LIST_MIN_HEIGHT - 1),
                6,
                CARD_HEIGHT,
            ),
            CardGrid {
                columns: 3,
                shows_list: false
            }
        );
    }

    #[test]
    fn a_grid_taller_than_its_rows_scrolls_to_keep_the_selected_line_drawn() {
        assert_eq!(visible_card_lines(2, 1, 30, CARD_HEIGHT), 0..2);
        assert_eq!(visible_card_lines(6, 4, 14, CARD_HEIGHT), 4..5);
        assert_eq!(visible_card_lines(6, 5, 3 * CARD_HEIGHT, CARD_HEIGHT), 3..6);
        assert_eq!(visible_card_lines(6, 0, CARD_HEIGHT - 4, CARD_HEIGHT), 0..1);
    }

    #[test]
    fn card_focus_steps_between_cards_rows_and_list() {
        let focus = CardFocus::default();
        assert!(focus.is_cards());
        let rows = focus.enter(true);
        assert!(rows.is_rows());
        let list = rows.enter(true);
        assert!(list.is_list());
        assert_eq!(list.back(), Some(CardFocus::Rows));
        assert_eq!(rows.back(), Some(CardFocus::Cards));
        assert_eq!(CardFocus::Cards.back(), None);
        assert_eq!(CardFocus::Cards.enter(false), CardFocus::List);
    }
}

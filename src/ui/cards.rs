//! Reusable card-grid layout, card chrome, stat-line rendering, and embedded
//! tab-table wrapper shared by the Dashboard and drill-down card views.

use std::ops::Range;

use ratatui::{
    Frame,
    layout::Rect,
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
pub(crate) fn card_grid(inner: Rect, card_count: usize) -> CardGrid {
    let columns = compact(
        3,
        GRID_WIDTH_RULES,
        |columns: usize| inner.width / columns as u16 >= CARD_MIN_WIDTH,
        |_, rule| match rule {
            GridWidthRule::TwoColumns => 2,
            GridWidthRule::OneColumn => 1,
        },
    );
    let cards_height = card_rows(card_count.div_ceil(columns));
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

/// Height in terminal rows for `card_lines` rows of cards.
pub(crate) fn card_rows(card_lines: usize) -> u16 {
    u16::try_from(card_lines)
        .unwrap_or(u16::MAX)
        .saturating_mul(CARD_HEIGHT)
}

/// Range of card rows visible in `height` terminal rows while keeping
/// `selected_line` in view.
pub(crate) fn visible_card_lines(total: usize, selected_line: usize, height: u16) -> Range<usize> {
    let shown = usize::from(height / CARD_HEIGHT).max(1).min(total);
    let first = selected_line
        .saturating_sub(shown.saturating_sub(1))
        .min(total - shown);
    first..first + shown
}

/// Bordered chrome for a dashboard-style card.
pub(crate) fn card_block<'a>(
    title: Line<'a>,
    focused: bool,
    thick: bool,
    theme: &Theme,
) -> Block<'a> {
    let border_type = if thick {
        BorderType::Thick
    } else {
        BorderType::Rounded
    };
    let border_style = if focused {
        Style::default().fg(theme.border_focused)
    } else {
        Style::default().fg(theme.border)
    };
    Block::default()
        .borders(Borders::ALL)
        .border_type(border_type)
        .border_style(border_style)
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
/// area. When `!is_open`, the tab's selection state is temporarily taken so
/// hovering a card row does not draw an active table highlight.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_embedded_table(
    f: &mut Frame,
    render: &RenderCtx,
    app: &mut App,
    kind: EmbeddedTableKind,
    list_area: Rect,
    detail_rect: Rect,
    list_block: Block<'_>,
    is_open: bool,
) {
    let state = match kind {
        EmbeddedTableKind::MergeRequests => &mut app.mrs.state,
        EmbeddedTableKind::Issues => &mut app.issues.state,
    };
    let kept_state = (!is_open).then(|| std::mem::take(state));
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
    if let Some(kept_state) = kept_state {
        match kind {
            EmbeddedTableKind::MergeRequests => app.mrs.state = kept_state,
            EmbeddedTableKind::Issues => app.issues.state = kept_state,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cards_sit_three_to_a_line_while_each_keeps_its_minimum_width() {
        assert_eq!(
            card_grid(Rect::new(0, 0, 3 * CARD_MIN_WIDTH, 30), 6),
            CardGrid {
                columns: 3,
                shows_list: true
            }
        );
        assert_eq!(
            card_grid(Rect::new(0, 0, 3 * CARD_MIN_WIDTH - 1, 30), 6),
            CardGrid {
                columns: 2,
                shows_list: true
            }
        );
    }

    #[test]
    fn an_80_by_24_terminal_stacks_the_cards_one_to_a_line_without_the_list() {
        assert_eq!(
            card_grid(Rect::new(0, 0, 56, 14), 6),
            CardGrid {
                columns: 1,
                shows_list: false
            }
        );
    }

    #[test]
    fn visible_card_lines_scrolls_to_keep_the_selected_card_drawn() {
        assert_eq!(visible_card_lines(6, 0, 18), 0..2);
        assert_eq!(visible_card_lines(6, 1, 18), 0..2);
        assert_eq!(visible_card_lines(6, 2, 18), 1..3);
        assert_eq!(visible_card_lines(6, 5, 18), 4..6);
        assert_eq!(visible_card_lines(3, 2, 30), 0..3);
    }
}

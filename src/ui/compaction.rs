//! Ordered compaction: how a screen gives up layout when the terminal is too
//! small for its full form.
//!
//! A screen lists the steps it can take, most expendable first, and [`compact`]
//! applies them one at a time until the layout fits, so screens share one
//! algorithm instead of each inventing its own thresholds.

//! Ordered compaction: how a screen gives up layout when the terminal is too
//! small for its full form.
//!
//! A screen lists the steps it can take, most expendable first, and [`compact`]
//! applies them one at a time until the layout fits, so screens share one
//! algorithm instead of each inventing its own thresholds.
//!
//! - Workspace (`place_preview` for `preview = "auto"`): keeps preview beside
//!   the list at `preview_columns` while the list keeps `MIN_LIST_COLUMNS`,
//!   narrows to `MIN_PREVIEW_COLUMNS`, stacks below the list, drops the
//!   terminal log, then hides the preview below `MIN_STACKED_PANE_ROWS`.
//!   Measured on the width the configured sidebar leaves.
//! - Diff view (`fits_side_by_side_diff`): goes unified below two
//!   `MIN_SIDE_BY_SIDE_PANE_COLUMNS` panes plus `SIDE_BY_SIDE_DIVIDER_COLUMNS`.

use ratatui::layout::Rect;

/// Applies `rules` to `full` in order, stopping at the first layout that
/// `fits`. When none does, the layout after the last rule is returned: it is
/// the most compact one the screen has.
pub fn compact<L: Copy, R: Copy>(
    full: L,
    rules: &[R],
    fits: impl Fn(L) -> bool,
    apply: impl Fn(L, R) -> L,
) -> L {
    let mut layout = full;
    for &rule in rules {
        if fits(layout) {
            break;
        }
        layout = apply(layout, rule);
    }
    layout
}

/// Columns the list keeps when the preview sits beside it.
pub(crate) const MIN_LIST_COLUMNS: u16 = 38;

/// Rows each of the list and the preview keeps when they are stacked: borders,
/// a table header and a few rows.
pub(crate) const MIN_STACKED_PANE_ROWS: u16 = 6;

/// Columns the preview narrows to before it gives up its place beside the list.
pub(crate) const MIN_PREVIEW_COLUMNS: u16 = 30;

/// Where the detail/preview pane goes relative to the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewPlacement {
    Beside {
        columns: u16,
    },
    /// Stacked under the list, with the terminal log under both or given up.
    Below {
        terminal_log: bool,
    },
    Hidden,
}

#[derive(Debug, Clone, Copy)]
enum PreviewRule {
    Narrow,
    Stack,
    DropTerminalLog,
    Hide,
}

const PREVIEW_RULES: &[PreviewRule] = &[
    PreviewRule::Narrow,
    PreviewRule::Stack,
    PreviewRule::DropTerminalLog,
    PreviewRule::Hide,
];

/// Where the preview goes in `area`, the space shared by the list, the
/// preview and the `terminal_rows` high terminal log under the list, when the
/// preview wants `preview_columns` beside the list.
pub fn place_preview(area: Rect, preview_columns: u16, terminal_rows: u16) -> PreviewPlacement {
    place_preview_from(
        area,
        PreviewPlacement::Beside {
            columns: preview_columns,
        },
        PREVIEW_RULES,
        terminal_rows,
    )
}

/// Like [`place_preview`], for a preview that never leaves the side of the
/// list: it narrows, then hides.
pub fn place_preview_beside(
    area: Rect,
    preview_columns: u16,
    terminal_rows: u16,
) -> PreviewPlacement {
    place_preview_from(
        area,
        PreviewPlacement::Beside {
            columns: preview_columns,
        },
        &[PreviewRule::Narrow, PreviewRule::Hide],
        terminal_rows,
    )
}

/// Like [`place_preview`], for a preview stacked under the list from the
/// start: the terminal log gives way, then the preview hides.
pub fn place_preview_below(area: Rect, terminal_rows: u16) -> PreviewPlacement {
    place_preview_from(
        area,
        PreviewPlacement::Below { terminal_log: true },
        &[PreviewRule::DropTerminalLog, PreviewRule::Hide],
        terminal_rows,
    )
}

fn place_preview_from(
    area: Rect,
    full: PreviewPlacement,
    rules: &[PreviewRule],
    terminal_rows: u16,
) -> PreviewPlacement {
    compact(
        full,
        rules,
        |placement| match placement {
            PreviewPlacement::Beside { columns } => {
                area.width >= columns.saturating_add(MIN_LIST_COLUMNS)
            }
            PreviewPlacement::Below { terminal_log: true } => {
                area.height >= terminal_rows.saturating_add(2 * MIN_STACKED_PANE_ROWS)
            }
            PreviewPlacement::Below {
                terminal_log: false,
            } => area.height >= 2 * MIN_STACKED_PANE_ROWS,
            PreviewPlacement::Hidden => true,
        },
        |_, rule| match rule {
            PreviewRule::Narrow => PreviewPlacement::Beside {
                columns: MIN_PREVIEW_COLUMNS,
            },
            PreviewRule::Stack => PreviewPlacement::Below { terminal_log: true },
            PreviewRule::DropTerminalLog => PreviewPlacement::Below {
                terminal_log: false,
            },
            PreviewRule::Hide => PreviewPlacement::Hidden,
        },
    )
}

/// Columns each side of a side-by-side diff needs: the line-number gutter,
/// the diff marker and enough code to read without most lines being cut.
const MIN_SIDE_BY_SIDE_PANE_COLUMNS: u16 = 60;

/// Column the renderer draws between the two sides of a side-by-side diff.
const SIDE_BY_SIDE_DIVIDER_COLUMNS: u16 = 1;

#[derive(Debug, Clone, Copy)]
enum DiffRule {
    Unify,
}

const DIFF_RULES: &[DiffRule] = &[DiffRule::Unify];

/// Whether a diff pane `columns` wide (inside its borders) shows its rows side
/// by side rather than unified.
pub fn fits_side_by_side_diff(columns: u16) -> bool {
    compact(
        true,
        DIFF_RULES,
        |side_by_side| {
            !side_by_side
                || columns >= 2 * MIN_SIDE_BY_SIDE_PANE_COLUMNS + SIDE_BY_SIDE_DIVIDER_COLUMNS
        },
        |_, DiffRule::Unify| false,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compaction_stops_at_the_first_rule_that_makes_the_layout_fit() {
        let applied = compact(
            0,
            &[1, 2, 3],
            |layout| layout >= 3,
            |layout, rule| layout + rule,
        );

        assert_eq!(applied, 3);
    }

    #[test]
    fn compaction_returns_the_most_compact_layout_when_nothing_fits() {
        let applied = compact(0, &[1, 2], |_| false, |layout, rule| layout + rule);

        assert_eq!(applied, 3);
    }

    #[test]
    fn a_layout_that_already_fits_applies_no_rule() {
        let applied = compact(0, &[1], |_| true, |layout, rule| layout + rule);

        assert_eq!(applied, 0);
    }

    #[test]
    fn preview_stays_beside_the_list_at_its_preferred_width_while_the_list_keeps_its_minimum() {
        assert_eq!(
            place_preview(Rect::new(0, 0, 45 + MIN_LIST_COLUMNS, 20), 45, 6),
            PreviewPlacement::Beside { columns: 45 }
        );
    }

    #[test]
    fn preview_narrows_before_it_leaves_the_side_of_the_list() {
        assert_eq!(
            place_preview(Rect::new(0, 0, 45 + MIN_LIST_COLUMNS - 1, 20), 45, 6),
            PreviewPlacement::Beside {
                columns: MIN_PREVIEW_COLUMNS
            }
        );
    }

    #[test]
    fn preview_moves_below_the_list_one_column_short_of_the_narrowed_preview() {
        assert_eq!(
            place_preview(
                Rect::new(0, 0, MIN_PREVIEW_COLUMNS + MIN_LIST_COLUMNS - 1, 20),
                45,
                6
            ),
            PreviewPlacement::Below { terminal_log: true }
        );
    }

    #[test]
    fn terminal_log_gives_way_before_the_stacked_preview_does() {
        assert_eq!(
            place_preview(Rect::new(0, 0, 50, 6 + 2 * MIN_STACKED_PANE_ROWS), 30, 6),
            PreviewPlacement::Below { terminal_log: true }
        );
        assert_eq!(
            place_preview(
                Rect::new(0, 0, 50, 6 + 2 * MIN_STACKED_PANE_ROWS - 1),
                30,
                6
            ),
            PreviewPlacement::Below {
                terminal_log: false
            }
        );
    }

    #[test]
    fn preview_is_hidden_when_stacking_leaves_too_few_rows() {
        assert_eq!(
            place_preview(Rect::new(0, 0, 50, 2 * MIN_STACKED_PANE_ROWS - 1), 30, 6),
            PreviewPlacement::Hidden
        );
        assert_eq!(
            place_preview(Rect::new(0, 0, 50, 2 * MIN_STACKED_PANE_ROWS), 30, 6),
            PreviewPlacement::Below {
                terminal_log: false
            }
        );
    }

    #[test]
    fn diff_goes_unified_below_two_minimum_panes_and_the_divider() {
        let pair = 2 * MIN_SIDE_BY_SIDE_PANE_COLUMNS + SIDE_BY_SIDE_DIVIDER_COLUMNS;
        assert!(fits_side_by_side_diff(pair));
        assert!(!fits_side_by_side_diff(pair - 1));
    }
}

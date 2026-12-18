//! The Projects tab's board view: one column per `Status` option, two lines
//! per card (number and title, then a muted line with up to three fields),
//! a project line above and the keys below.
//!
//! Columns share the width evenly. Past what fits at `MIN_COLUMN_WIDTH` the
//! row scrolls sideways to keep the cursor's column in view, and a column
//! holding more cards than fit shows `N more` rows where it is cut. Every
//! color is a theme token, every glyph an `Icons` field.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};

use super::render_ctx::RenderCtx;
use crate::app::App;
use crate::domain::projects::{BoardColumn, ProjectItem};
use crate::keymap::Action;
use crate::project_board::window;
use crate::utils::format::truncate;

const MIN_COLUMN_WIDTH: u16 = 24;
const COLUMN_GAP: u16 = 2;
const CARD_ROWS: u16 = 2;
const HEADER_ROWS: u16 = 2;
const RULE: &str = "\u{2500}";
const SEPARATOR: &str = " \u{b7} ";

pub(crate) fn render_board(
    f: &mut Frame,
    ctx: &RenderCtx<'_>,
    app: &App,
    area: Rect,
    block: Block<'_>,
) {
    let inner = block.inner(area);
    f.render_widget(block, area);
    let [project_line, columns_area, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .areas(inner);
    f.render_widget(
        Paragraph::new(project_header(ctx, app, project_line.width)),
        project_line,
    );
    f.render_widget(Paragraph::new(key_footer(ctx, app)), footer);

    let columns = app.project_columns();
    if columns.is_empty() || columns_area.height <= HEADER_ROWS {
        return;
    }
    let cursor = app.projects.position(&columns);
    let selected_column = cursor.map_or(0, |(column, _)| column);
    let capacity = ((columns_area.width + COLUMN_GAP) / (MIN_COLUMN_WIDTH + COLUMN_GAP)).max(1);
    let shown = window(columns.len(), selected_column, usize::from(capacity));
    let slots = Layout::horizontal(std::iter::repeat_n(Constraint::Fill(1), shown.len()))
        .spacing(COLUMN_GAP)
        .split(columns_area);
    for (slot, index) in slots.iter().zip(shown) {
        let selected_row = cursor
            .filter(|(column, _)| *column == index)
            .map(|(_, row)| row);
        render_column(f, ctx, app, &columns[index], selected_row, *slot);
    }
}

fn project_header(ctx: &RenderCtx<'_>, app: &App, width: u16) -> Line<'static> {
    let theme = &ctx.theme;
    let muted = Style::default().fg(theme.text_muted);
    let pick_hint = format!(
        "{} pick project",
        first_key(app, Action::ProjectsPickProject)
    );
    let Some(board) = &app.projects.board else {
        return Line::from(Span::styled(pick_hint, muted)).right_aligned();
    };
    let title = truncate(&board.project.title, usize::from(width) / 2);
    let mut text = format!(
        "{SEPARATOR}project #{}{SEPARATOR}view: {}{SEPARATOR}{} items",
        board.project.number,
        app.projects.view.label(),
        board.project.item_count,
    );
    let used = title.chars().count() + text.chars().count() + pick_hint.chars().count();
    if used >= usize::from(width) {
        text.clear();
    }
    let gap = usize::from(width).saturating_sub(used.min(usize::from(width)));
    Line::from(vec![
        Span::styled(
            title,
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(text, muted),
        Span::raw(" ".repeat(gap)),
        Span::styled(pick_hint, muted),
    ])
}

fn render_column(
    f: &mut Frame,
    ctx: &RenderCtx<'_>,
    app: &App,
    column: &BoardColumn,
    selected_row: Option<usize>,
    area: Rect,
) {
    let theme = &ctx.theme;
    let is_current = selected_row.is_some();
    let [head, rule, cards] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(0),
    ])
    .areas(area);
    let name_style = Style::default()
        .fg(if is_current {
            theme.accent
        } else {
            theme.header_fg
        })
        .add_modifier(Modifier::BOLD);
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(truncate(&column.name, usize::from(area.width)), name_style),
            Span::styled(
                format!(" {}", column.items.len()),
                Style::default().fg(theme.text_muted),
            ),
        ])),
        head,
    );
    f.render_widget(
        Paragraph::new(Span::styled(
            RULE.repeat(usize::from(rule.width)),
            Style::default().fg(if is_current {
                theme.accent
            } else {
                theme.border
            }),
        )),
        rule,
    );
    let Some(board) = &app.projects.board else {
        return;
    };
    let (shown, above, below) = visible_cards(column.items.len(), selected_row, cards.height);
    let mut lines: Vec<Line> = Vec::new();
    let mut highlighted: Option<std::ops::Range<usize>> = None;
    if above > 0 {
        lines.push(more_line(ctx, &ctx.icons.more_above, above));
    }
    for row in shown {
        let item = &board.items[column.items[row]];
        let first = lines.len();
        let is_selected = selected_row == Some(row);
        lines.extend(card_lines(
            ctx,
            item,
            column.is_done(),
            is_selected,
            area.width,
        ));
        if is_selected {
            highlighted = Some(first..lines.len());
        }
    }
    if below > 0 {
        lines.push(more_line(ctx, &ctx.icons.more_below, below));
    }
    f.render_widget(Paragraph::new(lines), cards);
    if let Some(rows) = highlighted {
        let top = cards.y + u16::try_from(rows.start).unwrap_or(0);
        let height = u16::try_from(rows.len()).unwrap_or(0);
        let band = Rect::new(cards.x, top, cards.width, height).intersection(cards);
        f.buffer_mut().set_style(band, ctx.highlight_style());
    }
}

/// The cards of a column of `len` that show in `height` rows with the
/// cursor on `selected`, and how many hide above and below. The `N more`
/// rows take a row each from the cards.
fn visible_cards(
    len: usize,
    selected: Option<usize>,
    height: u16,
) -> (std::ops::Range<usize>, usize, usize) {
    let selected = selected.unwrap_or(0);
    let rows = usize::from(height);
    let per_card = usize::from(CARD_ROWS);
    if len * per_card <= rows {
        return (0..len, 0, 0);
    }
    let mut shown = window(len, selected, (rows.saturating_sub(1) / per_card).max(1));
    if shown.start > 0 {
        shown = window(len, selected, (rows.saturating_sub(2) / per_card).max(1));
    }
    // The `above` marker takes a row of its own and pushes every card
    // below it down by one; draw it only while the selected card's two
    // lines still land inside `rows` once it does. A viewport too short
    // for that shows the card's title instead of a marker that hides it.
    let above = if shown.start > 0 {
        let selected_top = 1 + (selected - shown.start) * per_card;
        if selected_top + per_card <= rows {
            shown.start
        } else {
            0
        }
    } else {
        0
    };
    let below = len.saturating_sub(shown.end);
    (shown, above, below)
}

fn more_line(ctx: &RenderCtx<'_>, arrow: &str, count: usize) -> Line<'static> {
    Line::from(Span::styled(
        format!("{arrow} {count} more"),
        Style::default().fg(ctx.theme.text_muted),
    ))
}

fn card_lines(
    ctx: &RenderCtx<'_>,
    item: &ProjectItem,
    is_done: bool,
    is_selected: bool,
    width: u16,
) -> [Line<'static>; 2] {
    let theme = &ctx.theme;
    let mut title_line = Vec::new();
    let mut indent = 0;
    if is_done {
        title_line.push(Span::styled(
            format!("{} ", ctx.icons.status_success),
            Style::default().fg(theme.green),
        ));
        indent += ctx.icons.status_success.chars().count() + 1;
    }
    let reference = item.reference();
    indent += reference.chars().count() + 1;
    let title_room = usize::from(width).saturating_sub(indent);
    title_line.push(Span::styled(
        reference,
        Style::default().fg(if is_selected {
            theme.purple
        } else {
            theme.text_normal
        }),
    ));
    title_line.push(Span::styled(
        format!(" {}", truncate(&item.title, title_room)),
        Style::default().fg(theme.text_normal),
    ));
    let subline = item
        .subline()
        .map(|text| truncate(&text, title_room))
        .unwrap_or_default();
    let subline = Line::from(vec![
        Span::raw(" ".repeat(indent)),
        Span::styled(subline, Style::default().fg(theme.text_muted)),
    ]);
    [Line::from(title_line), subline]
}

/// The first key bound to `action`, so a remapped key shows.
fn first_key(app: &App, action: Action) -> String {
    app.config
        .keybindings
        .bindings(action)
        .iter()
        .map(|key| key.trim())
        .find(|key| !key.is_empty())
        .unwrap_or_default()
        .to_string()
}

/// The keys the tab answers to.
fn key_footer(ctx: &RenderCtx<'_>, app: &App) -> Line<'static> {
    let hint = |action: Action, label: &str| -> [Span<'static>; 2] {
        [
            Span::styled(
                first_key(app, action),
                Style::default().fg(ctx.theme.key_hint),
            ),
            Span::styled(
                format!(" {label}  "),
                Style::default().fg(ctx.theme.text_muted),
            ),
        ]
    };
    let columns = format!(
        "{}/{}",
        first_key(app, Action::ProjectsPreviousColumn),
        first_key(app, Action::ProjectsNextColumn)
    );
    let cards = format!(
        "{}/{}",
        first_key(app, Action::ListNextRow),
        first_key(app, Action::ListPreviousRow)
    );
    let mut spans = vec![
        Span::styled(columns, Style::default().fg(ctx.theme.key_hint)),
        Span::styled(" column  ", Style::default().fg(ctx.theme.text_muted)),
        Span::styled(cards, Style::default().fg(ctx.theme.key_hint)),
        Span::styled(" card  ", Style::default().fg(ctx.theme.text_muted)),
    ];
    for (action, label) in [
        (Action::ProjectsMoveCard, "move"),
        (Action::ProjectsEditField, "field"),
        (Action::ProjectsFlipView, "table"),
        (Action::ListOpen, "open"),
    ] {
        spans.extend(hint(action, label));
    }
    Line::from(spans).right_aligned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_cards_show_when_their_rows_fit() {
        assert_eq!(visible_cards(3, Some(2), 6), (0..3, 0, 0));
    }

    #[test]
    fn a_cut_column_reserves_a_row_for_the_more_line() {
        assert_eq!(visible_cards(8, Some(0), 7), (0..3, 0, 5));
    }

    #[test]
    fn scrolling_reserves_a_row_above_too() {
        assert_eq!(visible_cards(8, Some(7), 7), (6..8, 6, 0));
        assert_eq!(visible_cards(8, Some(4), 8), (2..5, 2, 3));
    }
    #[test]
    fn a_one_row_column_omits_the_above_marker_so_the_title_stays_visible() {
        assert_eq!(visible_cards(3, Some(1), 1), (1..2, 0, 1));
    }

    #[test]
    fn the_above_marker_is_kept_once_the_selected_card_still_fits_under_it() {
        assert_eq!(visible_cards(5, Some(2), 3), (2..3, 2, 2));
    }
}

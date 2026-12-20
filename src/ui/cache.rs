//! The Cache tab's screen.
//!
//! On GitHub it is a list of the repository's Actions caches between two
//! one-row strips: the header names the count, the usage against the limit
//! as a bar (warning above 80%, danger above 95%) and the sort, and the
//! status row totals the selection beside the keys. There is no preview pane
//! (`ui::layout` leaves it out for this tab), so the table gets the width.
//!
//! GitLab has no caches to list, so the same tab draws one panel describing
//! the single action it offers, clearing the project's runner caches.
//!
//! Which of the two a host gets is decided by `Capabilities`, never by the
//! host, so a group or org scope (neither flag) draws the shared
//! "not available" placeholder.

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};

use crate::app::App;
use crate::backend::Capabilities;
use crate::config::Icons;
use crate::domain::ci_caches::{
    CacheQuota, QuotaLevel, UNUSED_DAYS, format_bytes, total_size_bytes,
};
use crate::keymap::Action;
use crate::tab::Tab;
use crate::ui::compaction::compact;
use crate::ui::list_tab::TableContext;
use crate::ui::render_ctx::RenderCtx;

/// Cells in the usage bar.
const QUOTA_BAR_CELLS: usize = 10;

/// Between a count and the size it takes.
const FIELD_SEPARATOR: &str = "·";

pub(crate) fn render_tab_cache(
    f: &mut Frame,
    ctx: &RenderCtx<'_>,
    app: &mut App,
    content_area: Rect,
    main_block: Block<'_>,
) {
    let capabilities = app.capabilities();
    if !Tab::Cache.is_listable_with(capabilities) {
        super::tabs::render_group_scope_unavailable(f, ctx, app, content_area, "Cache", main_block);
    } else if capabilities.contains(Capabilities::LIST_CACHES) {
        render_cache_list(f, ctx, app, content_area, main_block);
    } else {
        render_runner_cache_panel(f, ctx, app, content_area, main_block);
    }
}

/// The header row, the table and the status row of the list.
fn strips(area: Rect) -> [Rect; 3] {
    Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .areas(area)
}

/// Where the list's table is drawn within `content_area`, which mouse clicks
/// map rows from.
pub(crate) fn table_area(content_area: Rect) -> Rect {
    strips(content_area)[1]
}

fn render_runner_cache_panel(
    f: &mut Frame,
    ctx: &RenderCtx<'_>,
    app: &App,
    area: Rect,
    main_block: Block<'_>,
) {
    let theme = &ctx.theme;
    let clear = app
        .config
        .keybindings
        .display(Action::CacheClearRunnerCaches);
    let lines = vec![
        Line::from(""),
        Line::from(Span::styled(
            format!(" {} Runner caches", ctx.icons.tab_cache),
            Style::default().fg(theme.blue).add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(Span::styled(
            " GitLab keeps a project's runner caches together: it lists none and \
             deletes none one by one.",
            Style::default().fg(theme.text_normal),
        )),
        Line::from(""),
        Line::from(vec![
            Span::styled(
                format!(" {clear} "),
                Style::default()
                    .fg(theme.key_hint)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "Clear runner caches: the next job of every pipeline starts with an empty cache",
                Style::default().fg(theme.text_muted),
            ),
        ]),
    ];
    f.render_widget(
        Paragraph::new(lines)
            .block(main_block)
            .wrap(ratatui::widgets::Wrap { trim: false }),
        area,
    );
}

fn render_cache_list(
    f: &mut Frame,
    ctx: &RenderCtx<'_>,
    app: &mut App,
    area: Rect,
    main_block: Block<'_>,
) {
    let theme = &ctx.theme;
    let icons = ctx.icons;
    let [header, table, status] = strips(area);

    render_header(f, ctx, app, header);
    render_status(f, ctx, app, status);

    if app.ci_caches.items().is_empty() && app.tab_fetches.is_loading(Tab::Cache) {
        f.render_widget(
            Paragraph::new(format!("\n\n {} Loading caches...", icons.label_loading))
                .alignment(Alignment::Center)
                .block(main_block)
                .style(Style::default().fg(theme.text_muted)),
            table,
        );
        return;
    }
    let selected = &app.selected_caches;
    app.ci_caches.render(
        f,
        table,
        TableContext {
            block: main_block,
            kind: ctx.kind,
            header_style: ctx.header_style(),
            highlight_style: ctx.highlight_style(),
            theme,
            icons,
            query: &app.search_query,
            is_checked: Some(&|cache| selected.contains(&cache.id)),
            show_cursor: true,
            extra: (),
        },
    );
}

fn render_header(f: &mut Frame, ctx: &RenderCtx<'_>, app: &App, area: Rect) {
    let theme = &ctx.theme;
    let muted = Style::default().fg(theme.text_muted);
    let mut left = vec![Span::styled(
        " Actions caches",
        Style::default().fg(theme.blue).add_modifier(Modifier::BOLD),
    )];
    match app.cache_quota {
        Some(quota) => {
            left.push(Span::styled(
                format!(
                    " {} {FIELD_SEPARATOR} {} of {} ",
                    quota.count,
                    format_bytes(quota.used_bytes),
                    format_bytes(quota.limit_bytes)
                ),
                muted,
            ));
            let color = match quota.level() {
                QuotaLevel::Normal => theme.green,
                QuotaLevel::Warning => theme.yellow,
                QuotaLevel::Danger => theme.red,
            };
            left.push(Span::styled(
                quota_bar(&quota, ctx.icons),
                Style::default().fg(color),
            ));
            left.push(Span::styled(format!(" {}%", quota.percent()), muted));
        }
        None => left.push(Span::styled(
            format!(" {}", app.ci_caches.items().len()),
            muted,
        )),
    }
    let sort = match app.sort_for(Tab::Cache) {
        Some((column, _)) => format!(
            "{} sort: {} ",
            app.config.keybindings.display(Action::CacheCycleSort),
            column.to_lowercase()
        ),
        None => format!(
            "{} sort ",
            app.config.keybindings.display(Action::CacheCycleSort)
        ),
    };
    let sort_width = u16::try_from(sort.chars().count()).unwrap_or(u16::MAX);
    let [left_area, right_area] =
        Layout::horizontal([Constraint::Min(0), Constraint::Length(sort_width)]).areas(area);
    f.render_widget(Paragraph::new(Line::from(left)), left_area);
    f.render_widget(
        Paragraph::new(Span::styled(sort, muted)).alignment(Alignment::Right),
        right_area,
    );
}

/// The usage as `QUOTA_BAR_CELLS` cells, each filled once the usage reaches
/// its share of the limit.
fn quota_bar(quota: &CacheQuota, icons: &Icons) -> String {
    let cells = usize::try_from(quota.percent())
        .unwrap_or(QUOTA_BAR_CELLS)
        .saturating_mul(QUOTA_BAR_CELLS)
        .div_ceil(100)
        .min(QUOTA_BAR_CELLS);
    format!(
        "{}{}",
        icons.progress_filled.repeat(cells),
        icons.progress_empty.repeat(QUOTA_BAR_CELLS - cells)
    )
}

/// What the status row gives up when the selection total and every key hint
/// do not fit: the last hint, until they do.
#[derive(Debug, Clone, Copy)]
enum StatusRule {
    DropLastHint,
}

/// Columns between the selection total and the key hints.
const STATUS_GAP_COLUMNS: usize = 1;

/// What follows a key hint: a wider gap before the next one, a single column
/// at the row's right edge.
fn hint_suffix(index: usize, kept: usize) -> &'static str {
    if index + 1 == kept { " " } else { "  " }
}

fn render_status(f: &mut Frame, ctx: &RenderCtx<'_>, app: &App, area: Rect) {
    let theme = &ctx.theme;
    let keys = &app.config.keybindings;
    let summary = (!app.selected_caches.is_empty()).then(|| {
        let selected = app
            .ci_caches
            .items()
            .iter()
            .filter(|cache| app.selected_caches.contains(&cache.id));
        format!(
            " {} {FIELD_SEPARATOR} {}",
            app.selected_caches.len(),
            format_bytes(total_size_bytes(selected))
        )
    });
    let summary_width = summary
        .as_ref()
        .map_or(0, |summary| summary.chars().count() + STATUS_GAP_COLUMNS);
    let hints = [
        (Action::CacheSelectCache, "select".to_string()),
        (Action::CacheDeleteCaches, "delete".to_string()),
        (
            Action::CacheSelectUnused,
            format!("unused > {UNUSED_DAYS}d"),
        ),
        (Action::CacheCycleSort, "sort".to_string()),
        (Action::GlobalSearch, "filter".to_string()),
    ]
    .map(|(action, label)| (format!("{} ", keys.display(action)), label));
    let hints_width = |kept: usize| {
        hints[..kept]
            .iter()
            .enumerate()
            .map(|(index, (key, label))| {
                key.chars().count() + label.chars().count() + hint_suffix(index, kept).len()
            })
            .sum::<usize>()
    };
    let kept = compact(
        hints.len(),
        &hints.each_ref().map(|_| StatusRule::DropLastHint),
        |kept| summary_width + hints_width(kept) <= usize::from(area.width),
        |kept, StatusRule::DropLastHint| kept - 1,
    );

    let mut hint_spans = Vec::with_capacity(2 * kept);
    for (index, (key, label)) in hints[..kept].iter().enumerate() {
        hint_spans.push(Span::styled(
            key.as_str(),
            Style::default()
                .fg(theme.key_hint)
                .add_modifier(Modifier::BOLD),
        ));
        hint_spans.push(Span::styled(
            format!("{label}{}", hint_suffix(index, kept)),
            Style::default().fg(theme.text_muted),
        ));
    }
    let hint_width = u16::try_from(hints_width(kept)).unwrap_or(u16::MAX);
    let [left_area, right_area] =
        Layout::horizontal([Constraint::Min(0), Constraint::Length(hint_width)]).areas(area);
    if let Some(summary) = summary {
        f.render_widget(
            Paragraph::new(Span::styled(
                summary,
                Style::default()
                    .fg(theme.text_normal)
                    .add_modifier(Modifier::BOLD),
            )),
            left_area,
        );
    }
    f.render_widget(
        Paragraph::new(Line::from(hint_spans)).alignment(Alignment::Right),
        right_area,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::ci_caches::{CacheListing, DEFAULT_QUOTA_BYTES};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn github_app(caches: serde_json::Value, used_bytes: u64) -> App {
        let mut app = App::default();
        app.gitlab_client = Some(crate::domain::client::GitlabClient {
            is_github: true,
            backend: crate::backend::create_backend(true),
            tx: None,
            page_size: 30,
            api_per_page: 30,
            show_read_notifications: false,
            opened_pipeline: None,
        });
        app.active_tab = Tab::Cache;
        app.apply_config();
        app.scope = crate::scope::Scope::Repository("acme/app".to_string());
        app.apply_ci_caches(CacheListing {
            caches: serde_json::from_value(caches).expect("cache fixture"),
            quota: Some(CacheQuota {
                used_bytes,
                limit_bytes: DEFAULT_QUOTA_BYTES,
                count: 38,
            }),
        });
        app
    }

    fn screen(app: &mut App, width: u16, height: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let icons = std::sync::Arc::clone(&app.icons);
        let ctx = &RenderCtx::new(app, &icons);
        terminal
            .draw(|f| render_tab_cache(f, ctx, app, f.area(), Block::default()))
            .unwrap();
        let buffer = terminal.backend().buffer();
        (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect()
    }

    const TWO_CACHES: &str = r#"[
        {"id": 1, "key": "cargo-linux", "ref": "refs/heads/main", "sizeInBytes": 2040109465,
         "createdAt": "2020-03-01T00:00:00Z", "lastAccessedAt": "2020-03-05T00:00:00Z"},
        {"id": 2, "key": "node-modules", "ref": "refs/pull/42/merge", "sizeInBytes": 641728512,
         "createdAt": "2020-01-01T00:00:00Z", "lastAccessedAt": "2020-01-05T00:00:00Z"}
    ]"#;

    fn two_caches() -> serde_json::Value {
        serde_json::from_str(TWO_CACHES).unwrap()
    }

    #[test]
    fn the_header_shows_the_usage_and_the_sort() {
        let mut app = github_app(two_caches(), 9_019_431_321);
        let rows = screen(&mut app, 100, 12);
        let header = rows[0].trim_end();
        assert!(
            header.starts_with(" Actions caches 38 · 8.4 GB of 10 GB ")
                && header.contains(" 84%")
                && header.ends_with("s sort: size"),
            "{header:?}"
        );
    }

    #[test]
    fn the_status_row_totals_the_selected_caches() {
        let mut app = github_app(two_caches(), 9_019_431_321);
        app.selected_caches.extend([1, 2]);
        let rows = screen(&mut app, 100, 12);
        let status = rows[11].trim_end();
        assert!(status.starts_with(" 2 · 2.5 GB"), "{status:?}");
        assert!(status.ends_with("/ filter"), "{status:?}");
    }

    #[test]
    fn a_narrow_status_row_drops_key_hints_before_the_selection_total() {
        let mut app = github_app(two_caches(), 9_019_431_321);
        app.selected_caches.extend([1, 2]);
        let rows = screen(&mut app, 58, 12);
        assert_eq!(
            rows[11].trim_end(),
            " 2 · 2.5 GB Space select  d delete  D unused > 7d  s sort"
        );
    }

    #[test]
    fn a_checked_row_is_marked_in_its_leading_cell() {
        let mut app = github_app(two_caches(), 1);
        app.selected_caches.insert(2);
        let mut terminal = Terminal::new(TestBackend::new(100, 12)).unwrap();
        let icons = std::sync::Arc::clone(&app.icons);
        let ctx = &RenderCtx::new(&app, &icons);
        terminal
            .draw(|f| render_tab_cache(f, ctx, &mut app, f.area(), Block::default()))
            .unwrap();
        let checked_bg = app.theme.checked_bg;
        let buffer = terminal.backend().buffer();
        let marked = buffer
            .content()
            .iter()
            .filter(|cell| cell.bg == checked_bg)
            .count();
        assert_eq!(marked, 1);
    }

    #[test]
    fn the_table_sits_between_the_header_and_status_rows_and_clicks_map_from_it() {
        let content = Rect::new(2, 3, 100, 20);
        assert_eq!(table_area(content), Rect::new(2, 4, 100, 18));

        let mut app = github_app(two_caches(), 1);
        app.content_rect = Some(content);
        assert_eq!(app.table_area(), Some(Rect::new(2, 4, 100, 18)));
        app.active_tab = Tab::Issues;
        assert_eq!(app.table_area(), Some(content));
    }

    #[test]
    fn the_usage_bar_fills_cells_in_tenths_of_the_limit() {
        let icons = Icons::ascii();
        let bar = |percent_of_limit: u64| {
            quota_bar(
                &CacheQuota {
                    used_bytes: DEFAULT_QUOTA_BYTES / 100 * percent_of_limit,
                    limit_bytes: DEFAULT_QUOTA_BYTES,
                    count: 1,
                },
                &icons,
            )
        };
        assert_eq!(bar(0), "----------");
        assert_eq!(bar(84), "#########-");
        assert_eq!(bar(100), "##########");
    }

    #[test]
    fn gitlab_draws_the_single_clear_action_and_no_table() {
        let mut app = App::default();
        app.active_tab = Tab::Cache;
        app.scope = crate::scope::Scope::Repository("acme/app".to_string());
        let rows = screen(&mut app, 100, 12).join("\n");
        assert!(rows.contains("Runner caches"), "{rows}");
        assert!(rows.contains("C Clear runner caches"), "{rows}");
        assert!(!rows.contains("Actions caches"), "{rows}");
    }

    #[test]
    fn a_group_scope_draws_the_not_available_placeholder() {
        let mut app = github_app(two_caches(), 1);
        app.scope = crate::scope::Scope::Group("acme".to_string());
        let rows = screen(&mut app, 100, 12).join("\n");
        assert!(
            rows.contains("Cache tab is not available in group scope"),
            "{rows}"
        );
    }
}

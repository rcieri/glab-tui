use crate::app::App;
use crate::effect::Effects;
use crate::event::Event;
use tokio::sync::mpsc::UnboundedSender;

fn rect_contains(rect: ratatui::layout::Rect, row: u16, col: u16) -> bool {
    col >= rect.x && col < rect.x + rect.width && row >= rect.y && row < rect.y + rect.height
}

/// Inner area of a bordered block (Borders::ALL = 1 char per side).
fn border_inner(outer: ratatui::layout::Rect) -> ratatui::layout::Rect {
    ratatui::layout::Rect::new(
        outer.x + 1,
        outer.y + 1,
        outer.width.saturating_sub(2),
        outer.height.saturating_sub(2),
    )
}

pub fn handle_mouse_event(
    app: &mut App,
    mouse_event: &crossterm::event::MouseEvent,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) {
    use crate::app::OverlayKind;
    use crossterm::event::MouseEventKind;

    let row = mouse_event.row;
    let col = mouse_event.column;

    match mouse_event.kind {
        MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
            let scroll_down = mouse_event.kind == MouseEventKind::ScrollDown;

            // Check overlays in z-order (topmost first)
            for (kind, rect) in app.overlay_stack.iter().rev() {
                if !rect_contains(*rect, row, col) {
                    continue;
                }
                match kind {
                    OverlayKind::Selector => {
                        if let Some(sel) = app.selector_mut() {
                            let delta: i32 = if scroll_down { 1 } else { -1 };
                            let new_idx = (sel.cursor_idx as i32 + delta).max(0) as usize;
                            if new_idx < sel.get_filtered_items().len() {
                                sel.cursor_idx = new_idx;
                                sel.state.select(Some(new_idx));
                            }
                        }
                        return;
                    }
                    OverlayKind::EditMenu => {
                        if let Some(menu) = app.edit_menu_mut() {
                            let is_new = menu.is_new();
                            let max = if is_new {
                                menu.fields.len()
                            } else {
                                menu.fields.len().saturating_sub(1)
                            };
                            let mut new = if scroll_down {
                                (menu.selected_idx + 1).min(max)
                            } else {
                                menu.selected_idx.saturating_sub(1)
                            };
                            // Skip section headers
                            while new < menu.fields.len()
                                && menu.fields[new].kind == crate::app::FieldType::Section
                            {
                                if scroll_down {
                                    new = (new + 1).min(max);
                                } else {
                                    if new == 0 {
                                        break;
                                    }
                                    new = new.saturating_sub(1);
                                }
                            }
                            menu.selected_idx = new;
                            menu.state.select(Some(new));
                        }
                        return;
                    }
                    OverlayKind::Help => {
                        crate::handlers::overlays::move_help_selection(app, scroll_down, 1);
                        return;
                    }
                    OverlayKind::Configure => {
                        let last = crate::configure_view::configure_rows(app)
                            .len()
                            .saturating_sub(1);
                        if let Some(c) = app.configure_mut() {
                            c.focused_row = if scroll_down {
                                c.focused_row.saturating_add(1).min(last)
                            } else {
                                c.focused_row.saturating_sub(1)
                            };
                        }
                        return;
                    }
                    OverlayKind::DatePicker => {
                        if let Some(dp) = app.date_picker_mut() {
                            if scroll_down {
                                dp.day =
                                    (dp.day + 1).min(crate::app::days_in_month(dp.year, dp.month));
                            } else {
                                dp.day = if dp.day > 1 { dp.day - 1 } else { 1 };
                            }
                        }
                        return;
                    }
                    OverlayKind::ReviewThreads => {
                        if let Some(overview) = app.review_threads_mut() {
                            let over_list = overview
                                .list_rect
                                .is_some_and(|r| rect_contains(r, row, col));
                            match (over_list, scroll_down) {
                                (true, true) => overview.select(overview.cursor_idx + 1),
                                (true, false) => {
                                    overview.select(overview.cursor_idx.saturating_sub(1))
                                }
                                (false, true) => {
                                    overview.preview_scroll =
                                        overview.preview_scroll.saturating_add(1)
                                }
                                (false, false) => {
                                    overview.preview_scroll =
                                        overview.preview_scroll.saturating_sub(1)
                                }
                            }
                        }
                        return;
                    }
                    OverlayKind::TerminalInspector => {
                        if let Some(inspector) = &mut app.terminal_inspector {
                            inspector.scroll = if scroll_down {
                                inspector.scroll.saturating_add(1)
                            } else {
                                inspector.scroll.saturating_sub(1)
                            };
                        }
                        return;
                    }
                    // Consume scroll on non-scrollable modals
                    _ => return,
                }
            }

            // A modal without a recorded rect, like the diff, still owns the screen
            if app.has_modal() {
                return;
            }

            // Fallback: content area scrolling
            if let Some(drill) = app.milestone_drill.as_ref()
                && !drill.in_pane
            {
                if drill.on_milestone
                    && (drill
                        .milestone_area
                        .is_some_and(|r| rect_contains(r, row, col))
                        || drill.table_area.is_some_and(|r| rect_contains(r, row, col)))
                {
                    if scroll_down {
                        app.detail_scroll = app.detail_scroll.saturating_add(1);
                    } else {
                        app.detail_scroll = app.detail_scroll.saturating_sub(1);
                    }
                    return;
                }
                if !drill.on_milestone
                    && drill.table_area.is_some_and(|r| rect_contains(r, row, col))
                {
                    return;
                }
            }
            let table_rect = app.table_area();
            if let Some(table_rect) = table_rect
                && rect_contains(table_rect, row, col)
            {
                app.scroll_active_table(scroll_down);
                return;
            }
            let detail_rect = app.layout.and_then(|l| l.detail_rect_opt());
            if let Some(detail_rect) = detail_rect
                && rect_contains(detail_rect, row, col)
            {
                if scroll_down {
                    app.detail_scroll = app.detail_scroll.saturating_add(1);
                } else {
                    app.detail_scroll = app.detail_scroll.saturating_sub(1);
                }
            }
        }

        MouseEventKind::Down(_) => {
            // Check overlays in z-order (topmost first)
            for (kind, rect) in app.overlay_stack.iter().rev() {
                if !rect_contains(*rect, row, col) {
                    continue;
                }
                let inner = border_inner(*rect);
                match kind {
                    OverlayKind::ConfirmPopup => {
                        crate::handlers::overlays::submit_dialog::click_submit_dialog(
                            app, row, col, tx, fx,
                        );
                        return;
                    }
                    OverlayKind::SaveMenu => {
                        handle_save_menu_mouse(app, row, col);
                        return;
                    }
                    OverlayKind::Configure => {
                        handle_configure_mouse(app, row, col, tx, fx);
                        return;
                    }
                    OverlayKind::DatePicker => {
                        handle_date_picker_mouse(app, row, col);
                        return;
                    }
                    OverlayKind::Selector => {
                        handle_selector_mouse(app, row, col);
                        return;
                    }
                    OverlayKind::TextInput => {
                        return;
                    }
                    OverlayKind::ReviewSubmit => {
                        crate::handlers::review_submit::click(app, row, col, tx, fx);
                        return;
                    }
                    OverlayKind::EditMenu => {
                        handle_edit_menu_mouse(app, inner, row, col);
                        return;
                    }
                    OverlayKind::ReviewThreads => {
                        if let Some(overview) = app.review_threads_mut()
                            && let Some(list) =
                                overview.list_rect.filter(|r| rect_contains(*r, row, col))
                        {
                            let clicked = overview.state.offset() + (row - list.y) as usize;
                            overview.select(clicked);
                        }
                        return;
                    }
                    OverlayKind::Help => {
                        let over_search = app
                            .help_layout
                            .as_ref()
                            .is_some_and(|layout| rect_contains(layout.groups[0], row, col));
                        if over_search {
                            app.help_search_query.clear();
                        }
                        return;
                    }
                    OverlayKind::TerminalInspector => return,
                }
            }

            // A modal without a recorded rect, like the diff, still owns the screen
            if app.has_modal() {
                return;
            }

            // Top navigation clicks
            for &(rect, tab) in &app.top_nav_hits {
                if rect_contains(rect, row, col) {
                    if tab != app.shown_tab() {
                        app.switch_to_tab(tab);
                        crate::handlers::tabs::load_entered_tab(app, tx, fx);
                    }
                    return;
                }
            }

            // Fallback: sidebar / content clicks
            let sidebar_rect = app.layout.and_then(|l| l.sidebar_rect_opt());
            if let Some(sidebar_rect) = sidebar_rect
                && rect_contains(sidebar_rect, row, col)
            {
                let tabs = app.available_tabs();
                let inner = border_inner(sidebar_rect);
                let clicked = rect_contains(inner, row, col)
                    .then(|| tabs.get(usize::from(row - inner.y)).copied())
                    .flatten();
                if let Some(tab) = clicked.filter(|tab| *tab != app.shown_tab()) {
                    app.switch_to_tab(tab);
                    crate::handlers::tabs::load_entered_tab(app, tx, fx);
                }
                return;
            }

            if let Some(drill) = app.milestone_drill.as_ref() {
                if drill
                    .milestone_area
                    .is_some_and(|r| rect_contains(r, row, col))
                {
                    app.set_milestone_drill_on_milestone(true);
                    return;
                }
                let clicked_card =
                    if let Some(rect) = drill.issues_area.filter(|r| rect_contains(*r, row, col)) {
                        Some((crate::app::MilestoneItemsKind::Issues, rect))
                    } else {
                        drill
                            .mrs_area
                            .filter(|r| rect_contains(*r, row, col))
                            .map(|rect| (crate::app::MilestoneItemsKind::MergeRequests, rect))
                    };
                if let Some((kind, rect)) = clicked_card {
                    let was_in_pane = drill.in_pane;
                    let stat_idx = row.saturating_sub(rect.y + 1) as usize;
                    app.select_milestone_drill_stat(kind, stat_idx);
                    if was_in_pane {
                        app.set_milestone_drill_in_pane(false);
                    }
                    return;
                }
            }

            let table_rect = app.table_area();
            if let Some(table_rect) = table_rect
                && rect_contains(table_rect, row, col)
            {
                if let Some(drill) = app.milestone_drill.as_ref().filter(|d| !d.in_pane) {
                    if drill.on_milestone {
                        return;
                    }
                    app.set_milestone_drill_in_pane(true);
                }
                if row >= table_rect.y + 2 {
                    let row_idx = (row - table_rect.y - 2) as usize;
                    app.click_active_table_row(row_idx);
                }
                if app.milestone_drill.as_ref().is_some_and(|d| d.in_pane) {
                    match app.active_tab {
                        crate::tab::Tab::Issues => {
                            crate::handlers::tabs::maybe_fetch_related_mrs(app, tx);
                        }
                        crate::tab::Tab::MergeRequests => {
                            crate::handlers::tabs::maybe_fetch_mr_related_issues(app, tx);
                        }
                        _ => {}
                    }
                }
            }
        }
        _ => {}
    }
}

/// A click in the filter box starts filtering. A click on a row moves the
/// cursor there and toggles it, or picks it in a single-select list.
fn handle_selector_mouse(app: &mut App, row: u16, col: u16) {
    let Some(layout) = app.selector_layout.as_ref() else {
        return;
    };
    let Some(&first) = layout.groups.first() else {
        return;
    };
    let Some(&list) = layout.groups.last() else {
        return;
    };
    let Some(sel) = app.selector_mut() else {
        return;
    };
    if sel.purpose.has_filter_bar() && rect_contains(first, row, col) {
        sel.is_filtering = true;
        return;
    }
    if !rect_contains(list, row, col) {
        return;
    }
    let list_y = list.y;

    let offset = sel.state.offset();
    let item_idx = (row - list_y) as usize + offset;
    let items = sel.get_filtered_items();
    if item_idx >= items.len() {
        return;
    }

    sel.cursor_idx = item_idx;
    sel.state.select(Some(item_idx));

    // Toggle or select
    if matches!(sel.purpose, crate::app::SelectorPurpose::People(_)) {
        sel.toggle_person();
    } else if sel.multi_select {
        if let Some(value) = sel.value_of(&items[item_idx]) {
            sel.toggle_item(value);
        }
    } else if let Some(value) = sel.value_of(&items[item_idx]) {
        // For single-select: select + confirm
        sel.selected_items.clear();
        sel.selected_items.insert(value);
    }
}

/// Mouse click on edit menu field list area.
fn handle_edit_menu_mouse(app: &mut App, inner: ratatui::layout::Rect, row: u16, _col: u16) {
    let menu = match app.edit_menu_mut() {
        Some(m) => m,
        None => return,
    };
    let list_bot = inner.y + inner.height.saturating_sub(1);
    if row < inner.y || row >= list_bot {
        return;
    }
    let offset = menu.state.offset();
    let item_idx = (row - inner.y) as usize + offset;
    if item_idx >= menu.fields.len() {
        return;
    }
    if matches!(
        menu.fields[item_idx].kind,
        crate::app::FieldType::ReadOnly | crate::app::FieldType::Section
    ) {
        return;
    }
    menu.selected_idx = item_idx;
    menu.state.select(Some(item_idx));
}

/// A click on a save submenu choice selects it.
fn handle_save_menu_mouse(app: &mut App, row: u16, col: u16) {
    let Some(c) = app.configure_mut() else {
        return;
    };
    let Some(list) = c.save_menu_layout.as_ref().map(|layout| layout.groups[0]) else {
        return;
    };
    if !c.save_menu_open || !rect_contains(list, row, col) {
        return;
    }
    if let Some(&(choice, _)) = crate::ui::SAVE_MENU_CHOICES.get(usize::from(row - list.y)) {
        c.save_menu_selection = Some(choice);
    }
}

/// The arrows beside the month step it; a day in the grid is picked.
fn handle_date_picker_mouse(app: &mut App, row: u16, col: u16) {
    let Some(dp) = app.date_picker_mut() else {
        return;
    };
    let Some(calendar) = dp.layout.as_ref().map(|layout| layout.groups[0]) else {
        return;
    };
    let [prev, _, next] = crate::ui::date_picker_month_cells(calendar);
    if rect_contains(prev, row, col) {
        dp.move_month(-1);
    } else if rect_contains(next, row, col) {
        dp.move_month(1);
    } else if let Some((weekday, week)) = crate::ui::date_picker_day_at(calendar, col, row)
        && let Some(day) = dp.day_in_cell(weekday, week)
    {
        dp.day = day;
    }
}

/// Mouse click on a Configure View row: focus it and act on it like `Space`.
/// Ignored while the save menu is open or the page size is being typed, as
/// keys are.
fn handle_configure_mouse(
    app: &mut App,
    row: u16,
    col: u16,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) {
    let Some(c) = app.configure() else {
        return;
    };
    let Some(list) = c.layout.as_ref().map(|layout| layout.groups[0]) else {
        return;
    };
    if c.save_menu_open || c.editing_page_size || !rect_contains(list, row, col) {
        return;
    }
    let Some(Some(idx)) = c.visible_rows.get(usize::from(row - list.y)).copied() else {
        return;
    };
    let Some(clicked) = crate::configure_view::configure_rows(app).get(idx).copied() else {
        return;
    };
    crate::handlers::overlays::configure::focus(app, idx);
    crate::handlers::overlays::configure::activate_row(app, clicked, tx, fx);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::NavPosition;
    use crate::dashboard::DashboardFocus;
    use crate::tab::Tab;
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::layout::Rect;

    #[test]
    fn clicking_top_nav_hit_switches_to_that_tab() {
        let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
        let mut app = App::default();
        app.config.layout.nav_position = NavPosition::Top;
        app.active_tab = Tab::Issues;
        terminal.draw(|f| crate::ui::render(f, &mut app)).unwrap();

        let (target_rect, target_tab) = app
            .top_nav_hits
            .iter()
            .copied()
            .find(|(_, tab)| *tab == Tab::MergeRequests)
            .expect("MergeRequests hit rect rendered in top nav");

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut fx = Effects::default();
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: target_rect.x,
            row: target_rect.y,
            modifiers: KeyModifiers::NONE,
        };
        handle_mouse_event(&mut app, &click, &tx, &mut fx);

        assert_eq!(app.active_tab, target_tab);
    }

    fn click_sidebar_tab(app: &mut App, tab: Tab) -> Vec<crate::effect::Effect> {
        let sidebar = Rect::new(0, 0, 20, 30);
        app.layout = Some(crate::ui::layout::LayoutPlan {
            sidebar_rect: sidebar,
            ..Default::default()
        });
        let index = app
            .available_tabs()
            .iter()
            .position(|t| *t == tab)
            .expect("tab listed in the sidebar");
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 1,
            row: sidebar.y + 1 + index as u16,
            modifiers: KeyModifiers::NONE,
        };
        let mut fx = Effects::default();
        handle_mouse_event(app, &click, &tx, &mut fx);
        fx.into_vec()
    }

    #[test]
    fn clicking_another_tab_leaves_the_dashboard_like_the_tab_keys() {
        let mut app = App::default();
        app.config.dashboard.enabled = true;
        app.active_tab = Tab::Dashboard;
        app.dashboard.focus = DashboardFocus::List;

        click_sidebar_tab(&mut app, Tab::Issues);

        assert_eq!(app.active_tab, Tab::Issues);
        assert_eq!(app.dashboard.focus, DashboardFocus::Tab);
    }

    #[test]
    fn clicking_the_dashboard_fetches_what_it_has_not_read_like_the_tab_keys() {
        let mut app = App::default();
        app.config.dashboard.enabled = true;
        app.scope = crate::scope::Scope::Repository("group/project".to_string());
        app.gitlab_client = Some(crate::domain::client::GitlabClient {
            is_github: false,
            backend: crate::backend::create_backend(false),
            tx: None,
            page_size: 30,
            api_per_page: 30,
            show_read_notifications: false,
            opened_pipeline: None,
        });
        app.active_tab = Tab::Issues;

        let effects = click_sidebar_tab(&mut app, Tab::Dashboard);

        assert_eq!(app.active_tab, Tab::Dashboard);
        assert_eq!(
            effects
                .iter()
                .filter(|effect| matches!(effect, crate::effect::Effect::Spawn(_)))
                .count(),
            1
        );
        assert!(app.tab_fetches.is_loading(Tab::MergeRequests));
    }

    #[test]
    fn clicking_the_active_tab_keeps_its_preview_open() {
        let mut app = App::default();
        app.active_tab = Tab::Issues;
        app.detail_visible = true;

        click_sidebar_tab(&mut app, Tab::Issues);

        assert!(app.detail_visible);
    }

    fn issue(iid: u64, title: &str) -> crate::domain::issues::Issue {
        serde_json::from_value(serde_json::json!({
            "iid": iid,
            "title": title,
            "state": "opened",
            "updated_at": "2026-01-01T00:00:00Z",
            "author": {"username": "user"}
        }))
        .unwrap()
    }

    #[test]
    fn clicking_a_table_row_highlights_that_row() {
        let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
        let mut app = App::default();
        app.active_tab = Tab::Issues;
        app.issues.set_items(vec![
            issue(1, "first issue"),
            issue(2, "second issue"),
            issue(3, "third issue"),
        ]);
        app.refresh_list_view(Tab::Issues);
        terminal.draw(|f| crate::ui::render(f, &mut app)).unwrap();
        let buffer = terminal.backend().buffer();
        let row_of = |text: &str| {
            (0..buffer.area.height)
                .find(|&y| {
                    (0..buffer.area.width)
                        .map(|x| buffer[(x, y)].symbol())
                        .collect::<String>()
                        .contains(text)
                })
                .expect("issue drawn")
        };
        let clicked_row = row_of("second issue");

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut fx = Effects::default();
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 30,
            row: clicked_row,
            modifiers: KeyModifiers::NONE,
        };
        handle_mouse_event(&mut app, &click, &tx, &mut fx);

        assert_eq!(app.issues.cursor_pos(), Some(1));
    }

    /// Clicks the `+ Create` row a search for `nightly` appends, and returns
    /// what the selector then holds.
    fn click_create_row(
        purpose: crate::app::SelectorPurpose,
        multi_select: bool,
    ) -> std::collections::HashSet<String> {
        let mut app = App::default();
        app.push_modal(crate::app::Modal::Selector(Box::new(
            crate::app::Selector {
                title: "Values".to_string(),
                all_items: vec!["v1.0".to_string()],
                selected_items: Default::default(),
                cursor_idx: 0,
                search_query: "nightly".to_string(),
                is_filtering: false,
                is_loading: false,
                entity_iid: 0,
                entity_type: String::new(),
                purpose,
                multi_select,
                state: ratatui::widgets::ListState::default(),
                request: None,
            },
        )));
        let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
        terminal.draw(|f| crate::ui::render(f, &mut app)).unwrap();

        let layout = app.selector_layout.as_ref().expect("selector drawn");
        let list = *layout.groups.last().expect("item list drawn");
        let items = app.selector_mut().expect("open").get_filtered_items();
        let create = items
            .iter()
            .position(|item| item == "+ Create \"nightly\"")
            .expect("Create row listed");
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: list.x,
            row: list.y + create as u16,
            modifiers: KeyModifiers::NONE,
        };
        handle_mouse_event(&mut app, &click, &tx, &mut Effects::default());

        app.selector_mut()
            .expect("still open")
            .selected_items
            .clone()
    }

    #[test]
    fn clicking_the_create_row_selects_the_typed_text() {
        let purpose = crate::app::SelectorPurpose::ColumnFilter {
            tab: Tab::Issues,
            column: "Labels".to_string(),
            excluded: Default::default(),
        };

        let selected = click_create_row(purpose, true);

        assert_eq!(selected, ["nightly".to_string()].into());
    }

    #[test]
    fn clicking_the_create_row_of_a_single_choice_picks_the_typed_text() {
        let purpose = crate::app::SelectorPurpose::Field(crate::app::SelectorField::Tag);

        let selected = click_create_row(purpose, false);

        assert_eq!(selected, ["nightly".to_string()].into());
    }
}

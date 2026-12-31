use crate::app::{App, SaveMenu};
use crate::configure_view::{
    ConfigureRow, configure_rows, move_dashboard_card, move_tab, toggle_dashboard_card, toggle_tab,
};
use crate::effect::Effects;
use crate::event::Event;
use crate::fetch::spawn_refresh_shown_tab;
use crate::keybinding::KeyPress;
use crossterm::event::KeyCode;
use ratatui::widgets::ListState;
use tokio::sync::mpsc::UnboundedSender;

/// Keys while the Configure View is open.
pub fn handle_key(
    app: &mut App,
    key_event: &KeyPress,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) {
    let (save_menu_open, editing_page_size, focused_row) = match app.configure() {
        Some(c) => (c.save_menu_open, c.editing_page_size, c.focused_row),
        None => return,
    };

    if save_menu_open {
        match key_event.code {
            KeyCode::Esc | KeyCode::Char(',') => {
                if let Some(c) = app.configure_mut() {
                    c.save_menu_open = false;
                }
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if let Some(c) = app.configure_mut() {
                    c.save_menu_selection = match c.save_menu_selection {
                        Some(SaveMenu::Local) => Some(SaveMenu::Global),
                        Some(SaveMenu::Global) => Some(SaveMenu::Cancel),
                        Some(SaveMenu::Cancel) => Some(SaveMenu::Local),
                        None => Some(SaveMenu::Local),
                    };
                }
            }
            KeyCode::Up | KeyCode::Char('k') => {
                if let Some(c) = app.configure_mut() {
                    c.save_menu_selection = match c.save_menu_selection {
                        Some(SaveMenu::Local) => Some(SaveMenu::Cancel),
                        Some(SaveMenu::Global) => Some(SaveMenu::Local),
                        Some(SaveMenu::Cancel) => Some(SaveMenu::Global),
                        None => Some(SaveMenu::Local),
                    };
                }
            }
            KeyCode::Enter => {
                let selection = app.configure().and_then(|c| c.save_menu_selection);
                if let Some(sel) = selection {
                    match sel {
                        SaveMenu::Local | SaveMenu::Global => {
                            app.save_layout(sel);
                            app.close_configure();
                        }
                        SaveMenu::Cancel => {
                            if let Some(c) = app.configure_mut() {
                                c.save_menu_open = false;
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        return;
    }

    if editing_page_size {
        match key_event.code {
            KeyCode::Char(c) if c.is_ascii_digit() => {
                app.page_size_input.push(c);
            }
            KeyCode::Backspace => {
                app.page_size_input.pop();
            }
            KeyCode::Enter => {
                if let Ok(new_size) = app.page_size_input.trim().parse::<usize>()
                    && new_size > 0
                {
                    crate::handlers::refresh::change_page_size(app, new_size, tx, fx);
                }
                if let Some(c) = app.configure_mut() {
                    c.editing_page_size = false;
                }
            }
            KeyCode::Esc => {
                if let Some(c) = app.configure_mut() {
                    c.editing_page_size = false;
                }
            }
            _ => {}
        }
        return;
    }

    let rows = configure_rows(app);
    let cursor = focused_row.min(rows.len() - 1);
    let row = rows[cursor];

    match key_event.code {
        KeyCode::Char(c) if c.is_ascii_digit() && row == ConfigureRow::PageSize => {
            if let Some(c_cfg) = app.configure_mut() {
                c_cfg.editing_page_size = true;
            }
            app.page_size_input = c.to_string();
        }
        KeyCode::Esc | KeyCode::Char(',') => {
            app.close_configure();
        }
        KeyCode::Down | KeyCode::Char('j') => focus(app, (cursor + 1) % rows.len()),
        KeyCode::Up | KeyCode::Char('k') => focus(app, (cursor + rows.len() - 1) % rows.len()),
        KeyCode::Tab => focus(app, next_section_start(&rows, cursor)),
        KeyCode::BackTab => focus(app, previous_section_start(&rows, cursor)),
        KeyCode::Char(c @ ('J' | 'K')) => {
            let towards_end = c == 'J';
            let moved = match row {
                ConfigureRow::Column(column) => {
                    let tab = app.active_tab;
                    app.move_column(tab, column, towards_end)
                }
                ConfigureRow::Tab(tab) => {
                    let enabled = app.enabled_tabs();
                    move_tab(&mut app.config.layout, tab, towards_end, |t| {
                        enabled.contains(&t)
                    })
                }
                ConfigureRow::DashboardTile(card) => {
                    pin_dashboard_card(app);
                    move_dashboard_card(&mut app.config.dashboard, card, towards_end)
                }
                _ => false,
            };
            if moved {
                refocus(app, row);
            }
        }
        KeyCode::Left | KeyCode::Char('h') | KeyCode::Right | KeyCode::Char('l') => {
            if let ConfigureRow::Layout(setting) = row {
                let forward = matches!(key_event.code, KeyCode::Right | KeyCode::Char('l'));
                setting.step(&mut app.config.layout, forward);
            }
        }
        KeyCode::Enter => match row {
            ConfigureRow::Column(column) => open_column_filter(app, column),
            _ => activate_row(app, row, tx, fx),
        },
        KeyCode::Char(' ') => activate_row(app, row, tx, fx),
        _ => {}
    }
}

/// What `Space` (and a click) does to a row: toggle it, pick it, or open
/// what it edits.
pub(crate) fn activate_row(
    app: &mut App,
    row: ConfigureRow,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) {
    let tab = app.active_tab;
    match row {
        ConfigureRow::Column(column) => {
            if let Some(set) = app.enabled_columns.get_mut(&tab) {
                let enabled_before = set.len();
                set.retain(|name| !crate::column_order::same_column(name, column));
                if set.len() == enabled_before {
                    set.insert(column.to_string());
                }
                app.update_filter_selection();
            }
            refresh_active_tab(app, tx, fx);
        }
        ConfigureRow::GroupBy(column) => {
            let current_group = app.group_by_column.get(&tab).cloned().flatten();
            let next = (current_group.as_deref() != Some(column)).then(|| column.to_string());
            app.group_by_column.insert(tab, next);
            app.group_list_state.select(Some(0));
            app.update_filter_selection();
            refresh_active_tab(app, tx, fx);
        }
        ConfigureRow::Order { ascending } => {
            app.group_ascending.insert(tab, ascending);
            app.update_filter_selection();
            refresh_active_tab(app, tx, fx);
        }
        ConfigureRow::PageSize => {
            if let Some(c) = app.configure_mut() {
                c.editing_page_size = true;
            }
            app.page_size_input = app.page_size.to_string();
        }
        ConfigureRow::PrefetchTabs => {
            app.config.prefetch_tabs = !app.config.prefetch_tabs;
        }
        ConfigureRow::Theme => app.open_theme_picker(),
        ConfigureRow::Tab(toggled) => {
            pin_dashboard_card(app);
            let selected = (app.shown_tab() == crate::tab::Tab::Dashboard)
                .then(|| app.dashboard_selected_card(app.dashboard_now()))
                .flatten();
            if toggled == crate::tab::Tab::Dashboard && !app.config.dashboard.enabled {
                app.config.dashboard.enabled = true;
                if app
                    .config
                    .layout
                    .tab_order()
                    .contains(&(crate::tab::Tab::Dashboard, false))
                {
                    let enabled = app.enabled_tabs();
                    toggle_tab(&mut app.config.layout, toggled, |t| enabled.contains(&t));
                }
            } else {
                let enabled = app.enabled_tabs();
                if !toggle_tab(&mut app.config.layout, toggled, |t| enabled.contains(&t)) {
                    app.show_notice("The last shown tab cannot be hidden".to_string());
                    return;
                }
                if toggled == crate::tab::Tab::Dashboard {
                    app.config.dashboard.enabled = false;
                }
            }
            let left = app.shown_tab();
            let hides_queue_table = app
                .dashboard
                .queue_table
                .is_some_and(|table| table.tab() == toggled);
            if toggled == left || hides_queue_table {
                app.close_queue_table();
                app.land_on_available_tab();
                if app.shown_tab() != left {
                    crate::handlers::tabs::load_entered_tab(app, tx, fx);
                }
            }
            if app.shown_tab() == crate::tab::Tab::Dashboard {
                if app.dashboard_cards().is_empty() {
                    app.close_queue_table();
                    app.dashboard.leave();
                } else if matches!(
                    app.dashboard.focus,
                    crate::dashboard::DashboardFocus::Rows | crate::dashboard::DashboardFocus::List
                ) && selected.is_some_and(|card| !app.dashboard_cards().contains(&card))
                {
                    app.dashboard.focus = crate::dashboard::DashboardFocus::Cards;
                }
            }
            refocus(app, row);
        }
        ConfigureRow::Layout(setting) => setting.step(&mut app.config.layout, true),
        ConfigureRow::DashboardTile(card) => {
            pin_dashboard_card(app);
            let hid_selected_card = app.shown_tab() == crate::tab::Tab::Dashboard
                && app.dashboard_selected_card(app.dashboard_now()) == Some(card);
            toggle_dashboard_card(&mut app.config.dashboard, card);
            let shown = app.dashboard_cards();
            if app.shown_tab() == crate::tab::Tab::Dashboard {
                if let Some(table) = app.dashboard.queue_table
                    && table.tab() == card.tab().unwrap_or(crate::tab::Tab::Dashboard)
                    && !shown.contains(&card)
                {
                    app.close_queue_table();
                }
                if shown.is_empty() {
                    app.close_queue_table();
                    app.dashboard.leave();
                } else if hid_selected_card
                    && !shown.contains(&card)
                    && matches!(
                        app.dashboard.focus,
                        crate::dashboard::DashboardFocus::Rows
                            | crate::dashboard::DashboardFocus::List
                    )
                {
                    app.dashboard.focus = crate::dashboard::DashboardFocus::Cards;
                }
                if let Some(client) = app.gitlab_client.clone() {
                    spawn_refresh_shown_tab(
                        fx,
                        &client,
                        app,
                        crate::dashboard::DashboardRefresh::Missing,
                        tx,
                    );
                }
            } else if shown.contains(&card) {
                app.tab_fetches.invalidate(crate::tab::Tab::Dashboard);
            }
            refocus(app, row);
        }
        ConfigureRow::Save => {
            if let Some(c) = app.configure_mut() {
                c.save_menu_open = true;
                c.save_menu_selection = Some(SaveMenu::Local);
            }
        }
    }
}

pub(crate) fn focus(app: &mut App, idx: usize) {
    if let Some(c) = app.configure_mut() {
        c.focused_row = idx;
    }
}

/// Keeps the focus on `row` after a change moved it in the list.
fn refocus(app: &mut App, row: ConfigureRow) {
    if let Some(idx) = configure_rows(app).iter().position(|r| *r == row) {
        focus(app, idx);
    }
}

/// Pins `DashboardState::card` to the currently selected card so toggling or
/// reordering tiles does not silently jump to a newly earlier card.
fn pin_dashboard_card(app: &mut App) {
    if app.shown_tab() == crate::tab::Tab::Dashboard
        && app.dashboard.focus != crate::dashboard::DashboardFocus::Tab
    {
        let rows = app.dashboard_rows(app.dashboard_now());
        app.dashboard.pin_selected_card(&rows);
    }
}

fn section_starts(rows: &[ConfigureRow]) -> Vec<usize> {
    (0..rows.len())
        .filter(|&idx| idx == 0 || rows[idx].section() != rows[idx - 1].section())
        .collect()
}

fn next_section_start(rows: &[ConfigureRow], cursor: usize) -> usize {
    section_starts(rows)
        .into_iter()
        .find(|&start| start > cursor)
        .unwrap_or(0)
}

fn previous_section_start(rows: &[ConfigureRow], cursor: usize) -> usize {
    let starts = section_starts(rows);
    let current = starts
        .iter()
        .copied()
        .filter(|&start| start <= cursor)
        .max()
        .unwrap_or(0);
    starts
        .iter()
        .copied()
        .filter(|&start| start < current)
        .max()
        .or_else(|| starts.last().copied())
        .unwrap_or(0)
}

fn refresh_active_tab(app: &mut App, tx: &UnboundedSender<Event>, fx: &mut Effects) {
    if let Some(client) = app.gitlab_client.clone() {
        spawn_refresh_shown_tab(
            fx,
            &client,
            app,
            crate::dashboard::DashboardRefresh::Full,
            tx,
        );
    }
}

fn open_column_filter(app: &mut App, column: &str) {
    let mut all_values = app.collect_unique_column_values(app.active_tab, column);
    let excluded = app.get_column_exclusion(app.active_tab, column);
    // An excluded value no listed row has must stay offered, to lift it.
    let mut unlisted: Vec<String> = excluded
        .iter()
        .filter(|value| !all_values.contains(value))
        .cloned()
        .collect();
    unlisted.sort();
    all_values.extend(unlisted);
    let selected = app
        .column_filters
        .get(&app.active_tab)
        .and_then(|f| f.get(column))
        .cloned()
        .unwrap_or_default();
    app.open_selector(crate::app::Selector {
        title: format!("Filter by {column}"),
        all_items: all_values,
        selected_items: selected,
        cursor_idx: 0,
        search_query: String::new(),
        is_filtering: false,
        is_loading: false,
        entity_iid: 0,
        entity_type: String::new(),
        purpose: crate::app::SelectorPurpose::ColumnFilter {
            tab: app.active_tab,
            column: column.to_string(),
            excluded,
        },
        multi_select: true,
        state: {
            let mut s = ListState::default();
            s.select(Some(0));
            s
        },
        request: None,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::PreviewPlacement;
    use crate::configure_view::LayoutSetting;
    use crate::effect::Effect;
    use crate::tab::Tab;
    use crossterm::event::{KeyEvent, KeyModifiers};

    fn configure_open_on(tab: Tab) -> App {
        let mut app = App::default();
        app.active_tab = tab;
        app.open_configure();
        app
    }

    fn press(app: &mut App, code: KeyCode) {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let key = KeyPress::Key(KeyEvent::new(code, KeyModifiers::NONE));
        handle_key(app, &key, &tx, &mut Effects::default());
    }

    fn focus_row(app: &mut App, row: ConfigureRow) {
        let idx = configure_rows(app).iter().position(|r| *r == row).unwrap();
        focus(app, idx);
    }

    fn focused(app: &App) -> ConfigureRow {
        configure_rows(app)[app.configure().unwrap().focused_row]
    }

    fn selector_press(app: &mut App, code: KeyCode) {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let key = KeyPress::Key(KeyEvent::new(code, KeyModifiers::NONE));
        crate::handlers::overlays::selector::handle_key(app, &key, &tx, &mut Effects::default());
    }

    /// The Issues tab with one issue labelled `bug` and one `wontfix`, and
    /// the Labels value picker open on `bug`.
    fn labels_picker() -> App {
        let mut app = configure_open_on(Tab::Issues);
        let issues = ["bug", "wontfix"]
            .iter()
            .map(|label| {
                serde_json::from_value(serde_json::json!({
                    "iid": 1,
                    "title": "Issue",
                    "state": "opened",
                    "labels": [label],
                    "updated_at": "2026-01-01T00:00:00Z",
                    "author": {"username": "alice"},
                }))
                .unwrap()
            })
            .collect();
        app.issues.set_items(issues);
        focus_row(&mut app, ConfigureRow::Column("Labels"));
        press(&mut app, KeyCode::Enter);
        app
    }

    fn only(value: &str) -> std::collections::HashSet<String> {
        std::collections::HashSet::from([value.to_string()])
    }

    #[test]
    fn x_excludes_the_value_under_the_cursor() {
        let mut app = labels_picker();

        selector_press(&mut app, KeyCode::Char('x'));
        selector_press(&mut app, KeyCode::Enter);

        assert_eq!(app.get_column_exclusion(Tab::Issues, "Labels"), only("bug"));
        assert!(!app.has_column_filter(Tab::Issues, "Labels"));
    }

    #[test]
    fn a_value_is_either_included_or_excluded() {
        let mut app = labels_picker();

        selector_press(&mut app, KeyCode::Char('x'));
        selector_press(&mut app, KeyCode::Char(' '));
        selector_press(&mut app, KeyCode::Enter);

        assert_eq!(
            app.get_column_filter(Tab::Issues, "Labels"),
            Some(&only("bug"))
        );
        assert!(app.get_column_exclusion(Tab::Issues, "Labels").is_empty());

        press(&mut app, KeyCode::Enter);
        selector_press(&mut app, KeyCode::Char('x'));
        selector_press(&mut app, KeyCode::Enter);

        assert!(!app.has_column_filter(Tab::Issues, "Labels"));
        assert_eq!(app.get_column_exclusion(Tab::Issues, "Labels"), only("bug"));
    }

    #[test]
    fn x_again_lifts_the_exclusion() {
        let mut app = labels_picker();

        selector_press(&mut app, KeyCode::Char('x'));
        selector_press(&mut app, KeyCode::Char('x'));
        selector_press(&mut app, KeyCode::Enter);

        assert!(app.column_exclusions.is_empty());
    }

    #[test]
    fn an_excluded_value_no_row_has_is_still_offered() {
        let mut app = configure_open_on(Tab::Issues);
        app.set_column_exclusion(Tab::Issues, "Labels", only("gone"));
        focus_row(&mut app, ConfigureRow::Column("Labels"));

        press(&mut app, KeyCode::Enter);

        assert_eq!(app.selector().unwrap().all_items, ["gone"]);
    }

    #[test]
    fn shift_j_and_k_move_the_focused_column_and_the_focus_follows_it() {
        let mut app = configure_open_on(Tab::Issues);
        focus_row(&mut app, ConfigureRow::Column("ID"));

        press(&mut app, KeyCode::Char('J'));
        assert_eq!(&app.ordered_columns(Tab::Issues)[..2], ["State", "ID"]);
        assert_eq!(focused(&app), ConfigureRow::Column("ID"));

        press(&mut app, KeyCode::Char('K'));
        assert_eq!(&app.ordered_columns(Tab::Issues)[..2], ["ID", "State"]);
    }

    #[test]
    fn shift_j_moves_a_tab_later_in_the_tab_list() {
        let mut app = configure_open_on(Tab::Issues);
        focus_row(&mut app, ConfigureRow::Tab(Tab::Issues));

        press(&mut app, KeyCode::Char('J'));

        assert_eq!(
            &app.available_tabs()[..2],
            [Tab::MergeRequests, Tab::Issues]
        );
        assert_eq!(focused(&app), ConfigureRow::Tab(Tab::Issues));
    }

    #[test]
    fn space_hides_the_active_tab_and_lands_on_the_first_shown_one() {
        let mut app = configure_open_on(Tab::Issues);
        focus_row(&mut app, ConfigureRow::Tab(Tab::Issues));

        press(&mut app, KeyCode::Char(' '));

        assert!(!app.available_tabs().contains(&Tab::Issues));
        assert_eq!(app.active_tab, Tab::MergeRequests);
        assert_eq!(focused(&app), ConfigureRow::Tab(Tab::Issues));
    }

    #[test]
    fn hiding_another_tab_keeps_a_hidden_active_tab() {
        let mut app = configure_open_on(Tab::Jobs);
        app.config.layout.tabs = Some(vec![Tab::Issues, Tab::Pipelines, Tab::Todos]);
        focus_row(&mut app, ConfigureRow::Tab(Tab::Todos));

        press(&mut app, KeyCode::Char(' '));

        assert_eq!(app.available_tabs(), [Tab::Issues, Tab::Pipelines]);
        assert_eq!(app.active_tab, Tab::Jobs);
    }

    #[test]
    fn space_hides_a_column_enabled_under_its_other_host_name() {
        let mut app = configure_open_on(Tab::MergeRequests);
        app.enabled_columns.insert(
            Tab::MergeRequests,
            ["ID", "Action", "Title"]
                .map(String::from)
                .into_iter()
                .collect(),
        );
        focus_row(&mut app, ConfigureRow::Column("Pipeline"));

        press(&mut app, KeyCode::Char(' '));
        assert!(!app.is_column_visible(Tab::MergeRequests, "Pipeline"));

        press(&mut app, KeyCode::Char(' '));
        assert!(app.is_column_visible(Tab::MergeRequests, "Pipeline"));
    }

    #[test]
    fn l_and_h_step_the_focused_layout_setting() {
        let mut app = configure_open_on(Tab::Issues);
        focus_row(&mut app, ConfigureRow::Layout(LayoutSetting::Preview));

        press(&mut app, KeyCode::Char('l'));
        assert_eq!(app.config.layout.preview, PreviewPlacement::Right);
        press(&mut app, KeyCode::Char('h'));
        assert_eq!(app.config.layout.preview, PreviewPlacement::Auto);
    }

    #[test]
    fn tab_and_back_tab_jump_between_sections() {
        let mut app = configure_open_on(Tab::Issues);
        focus_row(&mut app, ConfigureRow::Column("State"));

        press(&mut app, KeyCode::Tab);
        assert_eq!(focused(&app), ConfigureRow::GroupBy("ID"));
        press(&mut app, KeyCode::BackTab);
        assert_eq!(focused(&app), ConfigureRow::Column("ID"));
        press(&mut app, KeyCode::BackTab);
        assert_eq!(focused(&app), ConfigureRow::Save);
    }

    fn client() -> crate::domain::client::GitlabClient {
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

    fn enter_page_size(app: &mut App, size: &str) -> Vec<Effect> {
        if let Some(c) = app.configure_mut() {
            c.editing_page_size = true;
        }
        app.page_size_input = size.to_string();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut fx = Effects::default();
        handle_key(
            app,
            &KeyPress::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            &tx,
            &mut fx,
        );
        fx.into_vec()
    }

    #[test]
    fn a_new_page_size_on_the_dashboard_refetches_every_list_it_shows() {
        let mut app = App::default();
        app.config.dashboard.enabled = true;
        app.scope = crate::scope::Scope::Repository("group/project".to_string());
        app.gitlab_client = Some(client());
        app.active_tab = Tab::Dashboard;
        app.open_configure();

        let effects = enter_page_size(&mut app, "200");

        assert_eq!(app.gitlab_client.map(|client| client.page_size), Some(200));
        assert_eq!(
            effects
                .iter()
                .filter(|effect| matches!(effect, Effect::Spawn(_)))
                .count(),
            1
        );
        assert!(app.tab_fetches.is_loading(Tab::MergeRequests));
        assert!(app.tab_fetches.is_loading(Tab::Issues));
    }

    #[test]
    fn a_new_page_size_makes_every_other_list_read_again_on_its_next_visit() {
        let mut app = configure_open_on(Tab::Issues);
        app.gitlab_client = Some(client());
        app.tab_fetches
            .mark_refreshed([Tab::Issues, Tab::MergeRequests, Tab::Dashboard]);

        enter_page_size(&mut app, "200");

        for tab in [Tab::Issues, Tab::MergeRequests, Tab::Dashboard] {
            assert!(!app.tab_fetches.is_refreshed(tab), "{tab:?} reads again");
        }
        assert!(app.tab_fetches.is_loading(Tab::Issues));
    }

    #[test]
    fn dashboard_can_be_toggled_and_reordered_in_configure_view() {
        let mut app = configure_open_on(Tab::Issues);
        assert!(!app.config.dashboard.enabled);
        assert!(configure_rows(&app).contains(&ConfigureRow::Tab(Tab::Dashboard)));
        assert!(!app.available_tabs().contains(&Tab::Dashboard));

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut fx = Effects::default();

        // Focus Dashboard row and toggle it ON.
        focus_row(&mut app, ConfigureRow::Tab(Tab::Dashboard));
        handle_key(
            &mut app,
            &KeyPress::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            &tx,
            &mut fx,
        );
        assert!(app.config.dashboard.enabled);
        assert!(app.available_tabs().contains(&Tab::Dashboard));

        // Reorder Dashboard down one slot with `J`.
        handle_key(
            &mut app,
            &KeyPress::Key(KeyEvent::new(KeyCode::Char('J'), KeyModifiers::SHIFT)),
            &tx,
            &mut fx,
        );
        assert_eq!(app.available_tabs()[1], Tab::Dashboard);

        // Toggle Dashboard back OFF.
        handle_key(
            &mut app,
            &KeyPress::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            &tx,
            &mut fx,
        );
        assert!(!app.config.dashboard.enabled);
        assert!(!app.available_tabs().contains(&Tab::Dashboard));
        assert!(configure_rows(&app).contains(&ConfigureRow::Tab(Tab::Dashboard)));
    }

    #[test]
    fn dashboard_tiles_can_be_toggled_and_reordered_in_configure_view() {
        use crate::dashboard::DashboardCard;

        let mut app = configure_open_on(Tab::Issues);
        app.config.dashboard.enabled = true;
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut fx = Effects::default();

        focus_row(&mut app, ConfigureRow::DashboardTile(DashboardCard::Issues));
        handle_key(
            &mut app,
            &KeyPress::Key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE)),
            &tx,
            &mut fx,
        );
        assert!(!app.dashboard_cards().contains(&DashboardCard::Issues));

        focus_row(
            &mut app,
            ConfigureRow::DashboardTile(DashboardCard::MergeRequests),
        );
        handle_key(
            &mut app,
            &KeyPress::Key(KeyEvent::new(KeyCode::Char('J'), KeyModifiers::SHIFT)),
            &tx,
            &mut fx,
        );
        assert_eq!(
            app.dashboard_cards()[..2],
            [DashboardCard::Contributors, DashboardCard::MergeRequests]
        );
    }

    #[test]
    fn hiding_last_dashboard_tile_leaves_list_focus_for_tab_level() {
        use crate::dashboard::{DashboardCard, DashboardFocus};

        let mut app = configure_open_on(Tab::Dashboard);
        app.config.dashboard.enabled = true;
        app.config.dashboard.cards = Some(vec![DashboardCard::Pipelines]);
        app.dashboard.focus = DashboardFocus::List;
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut fx = Effects::default();

        focus_row(
            &mut app,
            ConfigureRow::DashboardTile(DashboardCard::Pipelines),
        );
        handle_key(
            &mut app,
            &KeyPress::Key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE)),
            &tx,
            &mut fx,
        );

        assert!(app.dashboard_cards().is_empty());
        assert_eq!(app.dashboard.focus, DashboardFocus::Tab);
    }

    #[test]
    fn switching_on_a_dashboard_tile_from_another_tab_marks_dashboard_to_load_missing_source() {
        use crate::dashboard::DashboardCard;
        use crate::tab_fetches::Trigger;

        let mut app = configure_open_on(Tab::Issues);
        app.config.dashboard.enabled = true;
        app.config.dashboard.cards =
            Some(vec![DashboardCard::Issues, DashboardCard::MergeRequests]);
        app.gitlab_client = Some(client());
        app.tab_fetches
            .mark_refreshed([Tab::Issues, Tab::MergeRequests, Tab::Dashboard]);

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut fx = Effects::default();

        focus_row(
            &mut app,
            ConfigureRow::DashboardTile(DashboardCard::Pipelines),
        );
        handle_key(
            &mut app,
            &KeyPress::Key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE)),
            &tx,
            &mut fx,
        );

        assert!(app.dashboard_cards().contains(&DashboardCard::Pipelines));
        assert!(
            app.tab_fetches
                .is_due(Tab::Dashboard, app.last_tick, Trigger::Unrefreshed)
        );
        assert!(fx.into_vec().is_empty());

        app.close_configure();
        app.switch_to_tab(Tab::Dashboard);
        let mut fx = Effects::default();
        crate::handlers::tabs::load_entered_tab(&mut app, &tx, &mut fx);

        assert!(app.tab_fetches.is_loading(Tab::Pipelines));
        assert!(!app.tab_fetches.is_loading(Tab::Issues));
        assert!(!app.tab_fetches.is_loading(Tab::MergeRequests));
    }

    #[test]
    fn hiding_focused_non_queue_tile_returns_focus_to_cards() {
        use crate::dashboard::{DashboardCard, DashboardFocus, DashboardRow};

        let mut app = configure_open_on(Tab::Dashboard);
        app.config.dashboard.enabled = true;
        app.config.dashboard.cards =
            Some(vec![DashboardCard::MergeRequests, DashboardCard::Releases]);
        app.dashboard
            .select_row(Some(&DashboardRow::Card(DashboardCard::Releases)));
        app.dashboard.focus = DashboardFocus::List;

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut fx = Effects::default();

        focus_row(
            &mut app,
            ConfigureRow::DashboardTile(DashboardCard::Releases),
        );
        handle_key(
            &mut app,
            &KeyPress::Key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE)),
            &tx,
            &mut fx,
        );

        assert!(!app.dashboard_cards().contains(&DashboardCard::Releases));
        assert_eq!(app.dashboard.focus, DashboardFocus::Cards);
    }

    #[test]
    fn moving_first_tile_while_its_queue_table_is_open_keeps_it_selected() {
        use crate::dashboard::{DashboardCard, DashboardFocus};

        let mut app = App::default();
        app.config.dashboard.enabled = true;
        app.config.dashboard.cards =
            Some(vec![DashboardCard::MergeRequests, DashboardCard::Issues]);
        app.mrs.set_items(vec![
            serde_json::from_value(serde_json::json!({
                "iid": 1,
                "title": "Open MR",
                "state": "opened",
                "updated_at": "2026-01-01T00:00:00Z",
                "author": {"username": "alice"},
                "target_branch": "main",
                "draft": false,
            }))
            .unwrap(),
        ]);
        app.active_tab = Tab::Dashboard;
        app.dashboard.focus = DashboardFocus::Rows;
        app.enter_dashboard();
        assert!(app.dashboard.queue_table.is_some());
        assert_eq!(
            app.dashboard_selected_card(app.dashboard_now()),
            Some(DashboardCard::MergeRequests)
        );

        app.open_configure();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut fx = Effects::default();

        focus_row(
            &mut app,
            ConfigureRow::DashboardTile(DashboardCard::MergeRequests),
        );
        handle_key(
            &mut app,
            &KeyPress::Key(KeyEvent::new(KeyCode::Char('J'), KeyModifiers::SHIFT)),
            &tx,
            &mut fx,
        );

        assert_eq!(
            app.dashboard_cards(),
            vec![DashboardCard::Issues, DashboardCard::MergeRequests]
        );
        assert_eq!(
            app.dashboard_selected_card(app.dashboard_now()),
            Some(DashboardCard::MergeRequests)
        );
    }

    #[test]
    fn hiding_a_tile_fetches_nothing() {
        use crate::dashboard::DashboardCard;

        let mut app = configure_open_on(Tab::Dashboard);
        app.config.dashboard.enabled = true;
        app.config.dashboard.cards =
            Some(vec![DashboardCard::Issues, DashboardCard::MergeRequests]);
        app.gitlab_client = Some(client());
        app.tab_fetches
            .mark_refreshed([Tab::Issues, Tab::MergeRequests, Tab::Dashboard]);

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut fx = Effects::default();

        focus_row(&mut app, ConfigureRow::DashboardTile(DashboardCard::Issues));
        handle_key(
            &mut app,
            &KeyPress::Key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE)),
            &tx,
            &mut fx,
        );
        assert!(fx.into_vec().is_empty());
    }

    #[test]
    fn switching_on_a_tile_fetches_only_its_missing_source() {
        use crate::dashboard::DashboardCard;

        let mut app = configure_open_on(Tab::Dashboard);
        app.config.dashboard.enabled = true;
        app.config.dashboard.cards = Some(vec![DashboardCard::MergeRequests]);
        app.gitlab_client = Some(client());
        app.tab_fetches
            .mark_refreshed([Tab::MergeRequests, Tab::Dashboard]);

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut fx = Effects::default();

        focus_row(
            &mut app,
            ConfigureRow::DashboardTile(DashboardCard::Pipelines),
        );
        handle_key(
            &mut app,
            &KeyPress::Key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE)),
            &tx,
            &mut fx,
        );
        assert_eq!(fx.into_vec().len(), 1);
        assert!(app.tab_fetches.is_loading(Tab::Pipelines));
        assert!(!app.tab_fetches.is_loading(Tab::MergeRequests));
    }

    #[test]
    fn switching_a_tile_on_keeps_the_selected_card_pinned() {
        use crate::dashboard::{DashboardCard, DashboardFocus};

        let mut app = configure_open_on(Tab::Dashboard);
        app.config.dashboard.enabled = true;
        app.config.dashboard.cards = Some(vec![DashboardCard::Releases]);
        app.dashboard.focus = DashboardFocus::List;

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut fx = Effects::default();

        focus_row(
            &mut app,
            ConfigureRow::DashboardTile(DashboardCard::MergeRequests),
        );
        handle_key(
            &mut app,
            &KeyPress::Key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE)),
            &tx,
            &mut fx,
        );

        assert_eq!(
            app.dashboard_selected_card(app.dashboard_now()),
            Some(DashboardCard::Releases)
        );
    }

    #[test]
    fn hiding_a_focused_tile_via_tabs_returns_focus_to_cards() {
        use crate::dashboard::DashboardFocus;

        let mut app = configure_open_on(Tab::Dashboard);
        app.config.dashboard.enabled = true;
        app.dashboard.focus = DashboardFocus::List;

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut fx = Effects::default();

        // First card in default order is MergeRequests.
        focus_row(&mut app, ConfigureRow::Tab(Tab::MergeRequests));
        handle_key(
            &mut app,
            &KeyPress::Key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE)),
            &tx,
            &mut fx,
        );

        assert_eq!(app.dashboard.focus, DashboardFocus::Cards);
    }
}

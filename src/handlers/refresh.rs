use crate::app::App;
use crate::effect::Effects;
use crate::event::Event;
use crate::fetch::{spawn_fetch_repo_attributes, spawn_refresh_shown_tab};
use crate::keybinding::KeyPress;
use crate::keymap::Action;
use std::time::Instant;
use tokio::sync::mpsc::UnboundedSender;

pub fn handle_refresh(
    app: &mut App,
    key_event: &KeyPress,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) -> bool {
    let is_refresh = app
        .config
        .keybindings
        .matches(Action::GlobalRefresh, key_event);

    let can_refresh = match app.top_modal() {
        None => true,
        Some(crate::app::Modal::Diff(d)) => !d.search_active,
        Some(crate::app::Modal::ReviewThreads(_)) => true,
        Some(crate::app::Modal::Comments(panel)) => panel.compose.is_none(),
        Some(crate::app::Modal::Configure(c)) => !c.editing_page_size,
        _ => false,
    };

    if is_refresh && can_refresh && !app.is_typing_search && !app.job_trace_searching {
        app.last_list_refresh = Instant::now();
        app.last_attr_refresh = Instant::now();
        if let Some(client) = app.gitlab_client.clone() {
            let scoped = app.scoped_sender(tx.clone());
            let shown_tab = app.shown_tab();
            if !app.tab_fetches.is_loading(shown_tab) {
                if shown_tab == crate::app::Tab::Milestones {
                    app.milestone_prefetch = None;
                }
                spawn_refresh_shown_tab(
                    fx,
                    &client,
                    app,
                    crate::dashboard::DashboardRefresh::Full,
                    tx,
                );
            }
            if let Some(parent_id) = app.current_parent_id() {
                crate::fetch::spawn_refresh_child_level(
                    fx,
                    &client,
                    app.scope.as_str(),
                    parent_id,
                    scoped.clone(),
                );
            }
            if let Some(panel) = app.comments_panel() {
                crate::handlers::comments::spawn_fetch(
                    fx,
                    client.clone(),
                    panel.target.clone(),
                    scoped.clone(),
                );
            }
            spawn_fetch_repo_attributes(fx, &client.muted(), &app.scope, scoped);
        }
        return true;
    }
    false
}

/// Changes the page size to `size` and refetches the shown tab. A pipeline
/// opening in flight begins again with the new page size and stays the only
/// Jobs request, so a shown Jobs tab is not refetched beside it.
pub fn change_page_size(app: &mut App, size: usize, tx: &UnboundedSender<Event>, fx: &mut Effects) {
    let opening = app.change_page_size(size);
    let shown_tab = app.shown_tab();
    if let Some(client) = app.gitlab_client.clone()
        && !(opening.is_some() && shown_tab == crate::app::Tab::Jobs)
    {
        spawn_refresh_shown_tab(
            fx,
            &client,
            app,
            crate::dashboard::DashboardRefresh::Full,
            tx,
        );
    }
    if let Some(opening) = opening {
        crate::handlers::tabs::restart_pipeline_opening(app, tx, opening, fx);
    }
}

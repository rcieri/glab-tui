use crate::app::App;
use crate::effect::Effects;
use crate::event::Event;
use crate::fetch;
use crate::tab::Tab;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedSender;

const JOB_TRACE_POLL_INTERVAL: Duration = Duration::from_secs(5);
const ATTRIBUTE_REFRESH_INTERVAL: Duration = Duration::from_secs(300);

/// Work that waits for time to pass: key sequence timeouts, debounced
/// preview fetches, the followed job log, the watched pipelines and the
/// periodic list refresh.
pub(super) fn tick(app: &mut App, now: Instant, tx: &UnboundedSender<Event>, fx: &mut Effects) {
    app.last_tick = now;
    app.expire_typed_keys();
    app.tick();
    app.advance_dashboard_clock();
    dispatch_debounced_fetches(app, tx, fx);
    poll_followed_job_trace(app, tx, fx);
    crate::handlers::pipeline_watch::spawn_due_polls(app, tx, fx);
    refresh_periodically(app, now, tx, fx);
}

fn dispatch_debounced_fetches(app: &mut App, tx: &UnboundedSender<Event>, fx: &mut Effects) {
    let Some(client) = app.gitlab_client.clone() else {
        app.pending_related_mrs_iid = None;
        app.pending_related_mrs_since = None;
        app.pending_mr_related_issues_iid = None;
        app.pending_mr_related_issues_since = None;
        app.pr_stack_candidate = None;
        app.todo_detail_candidate = None;
        app.job_tail_candidate = None;
        return;
    };
    fetch::dispatch_pending_related_mrs_fetch(fx, &client, app, tx);
    fetch::dispatch_pending_mr_related_issues_fetch(fx, &client, app, tx);
    fetch::dispatch_inspected_pr_stack_fetch(fx, &client, app, tx);
    fetch::dispatch_inspected_todo_detail_fetch(fx, &client, app, tx);
    fetch::dispatch_highlighted_job_tail_fetch(fx, &client, app, tx);
}

fn poll_followed_job_trace(app: &mut App, tx: &UnboundedSender<Event>, fx: &mut Effects) {
    if app.active_tab != Tab::Jobs
        || !app.job_trace_follow
        || app.fetching_job_trace.is_some()
        || app.job_trace_poll_in_flight
        || app.job_trace_last_refresh.elapsed() < JOB_TRACE_POLL_INTERVAL
    {
        return;
    }
    let cursor = app
        .job_trace
        .as_ref()
        .filter(|view| !view.trace().is_truncated())
        .map(|view| view.trace().cursor().clone());
    let (Some(cursor), Some(job_id), Some(client)) =
        (cursor, app.trace_job_id(), app.gitlab_client.clone())
    else {
        return;
    };
    let project = app.project_path_for_jobs();
    let tx = app.scoped_sender(tx.clone());
    app.job_trace_poll_in_flight = true;
    app.job_trace_last_refresh = Instant::now();
    fx.spawn(async move {
        let result =
            crate::domain::pipelines::get_job_trace_since(&client, &project, job_id, &cursor).await;
        let _ = tx.send(Event::JobTraceFollowed(
            job_id,
            result.map_err(|e| e.to_string()),
        ));
    });
}

/// Refreshes a high-churn tab's list every `refresh_interval_seconds`
/// (unless that is zero), and the labels and members every five minutes,
/// while no form or picker is open. A tab whose last fetch failed is
/// refetched instead once its backoff (`TabFetches::is_due`) passed,
/// whether high-churn or not. Switching tabs restarts both timers.
fn refresh_periodically(
    app: &mut App,
    now: Instant,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) {
    let shown_tab = app.shown_tab();
    if shown_tab != app.refresh_timer_tab {
        app.refresh_timer_tab = shown_tab;
        app.last_list_refresh = now;
        app.last_attr_refresh = now;
        return;
    }
    let is_form_open =
        app.text_input().is_some() || app.edit_menu().is_some() || app.selector().is_some();
    let elapsed = shown_tab.is_high_churn()
        && app.config.list_refresh_interval().is_some_and(|interval| {
            now.saturating_duration_since(app.last_list_refresh) >= interval
        });
    // The tab's own fetch state is the top level's, so its failure backoff
    // does not apply to a child level.
    if app.shows_child_pipelines() {
        if elapsed {
            if !is_form_open
                && !app.pipeline_descent.is_refetching()
                && let Some(client) = app.gitlab_client.clone()
            {
                fetch::spawn_refresh_child_level(fx, &client.muted(), app, tx);
            }
            app.last_list_refresh = now;
        }
    } else if app.tab_fetches.is_due(
        shown_tab,
        now,
        crate::tab_fetches::Trigger::Timer { elapsed },
    ) {
        if !is_form_open
            && !app.tab_fetches.is_loading(shown_tab)
            && let Some(client) = app.gitlab_client.clone()
        {
            fetch::spawn_refresh_shown_tab(
                fx,
                &client.muted(),
                app,
                crate::dashboard::DashboardRefresh::Periodic,
                tx,
            );
        }
        app.last_list_refresh = now;
    }
    if now.saturating_duration_since(app.last_attr_refresh) >= ATTRIBUTE_REFRESH_INTERVAL
        && !is_form_open
    {
        if let Some(client) = app.gitlab_client.clone() {
            fetch::spawn_fetch_repo_attributes(
                fx,
                &client.muted(),
                &app.scope,
                app.scoped_sender(tx.clone()),
            );
        }
        app.last_attr_refresh = now;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app_due_for_a_refresh(refresh_interval_seconds: u64) -> App {
        let mut app = App::default();
        app.config.refresh_interval_seconds = refresh_interval_seconds;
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
        app.refresh_timer_tab = Tab::Issues;
        app.last_list_refresh = Instant::now() - Duration::from_secs(2);
        app
    }

    #[test]
    fn the_shown_tab_refreshes_once_the_configured_interval_passed() {
        let mut app = app_due_for_a_refresh(1);
        let tx = app.tx.clone();

        refresh_periodically(&mut app, Instant::now(), &tx, &mut Effects::default());

        assert!(app.tab_fetches.is_loading(Tab::Issues));
    }

    #[test]
    fn a_zero_interval_turns_the_periodic_refresh_off() {
        let mut app = app_due_for_a_refresh(0);
        let tx = app.tx.clone();

        refresh_periodically(&mut app, Instant::now(), &tx, &mut Effects::default());

        assert!(!app.tab_fetches.is_loading(Tab::Issues));
    }

    #[test]
    fn the_shown_tab_waits_out_a_longer_interval() {
        let mut app = app_due_for_a_refresh(60);
        let tx = app.tx.clone();

        refresh_periodically(&mut app, Instant::now(), &tx, &mut Effects::default());

        assert!(!app.tab_fetches.is_loading(Tab::Issues));
    }
}

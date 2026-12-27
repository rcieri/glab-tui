//! The `w` key on the Pipelines tab, the polls of the watched pipelines and
//! the announcement of one that stopped running. The watch state and its
//! rules live in `crate::pipeline_watch`.

use crate::app::App;
use crate::effect::Effects;
use crate::event::Event;
use crate::pipeline_jobs::StatusList;
use crate::pipeline_watch::{PollReply, PollVerdict, WatchTarget, is_running, watch_label};
use crate::tab::Tab;
use std::net::Ipv6Addr;
use std::time::Instant;
use tokio::sync::mpsc::UnboundedSender;

/// Watches the listed pipeline `pipeline_id`, or stops watching it.
pub fn toggle(app: &mut App, pipeline_id: u64) {
    if let Some(label) = app.pipeline_watches.unwatch(pipeline_id) {
        app.show_notice(format!("Stopped watching {label}"));
        return;
    }
    let Some(pipeline) = app.pipeline_descent.on_screen().get(&pipeline_id) else {
        return;
    };
    let label = watch_label(
        app.kind().term("pipeline"),
        pipeline_id,
        pipeline.ref_branch(),
    );
    if !is_running(pipeline.status()) {
        let status = crate::domain::pipelines::status_display(pipeline.status());
        app.show_notice(format!("{label} is not running ({status})"));
        return;
    }
    let Some(client) = app.gitlab_client.clone() else {
        return;
    };
    app.show_notice(format!("Watching {label}: notifies when it stops running"));
    let project = app.project_path_for_pipeline(pipeline_id);
    app.pipeline_watches.watch(
        pipeline_id,
        WatchTarget {
            project,
            label,
            client: client.muted(),
        },
    );
}

// Keep the interface identifier as written; only the IPv6 address has
// interchangeable compressed and expanded spellings.
fn scoped_ipv6(host: &str) -> Option<(Ipv6Addr, Option<&str>)> {
    let (address, zone) = host
        .split_once('%')
        .map_or((host, None), |(address, zone)| (address, Some(zone)));
    Some((address.parse().ok()?, zone))
}

/// Stops the GitLab watches when a repository switch moved the working
/// directory's remote from `previous_host` to `host`, since their polls
/// would reach `host` from then on.
pub fn stop_watches_after_host_change(
    app: &mut App,
    previous_host: Option<&str>,
    host: Option<&str>,
) {
    if previous_host == host
        || previous_host
            .and_then(scoped_ipv6)
            .zip(host.and_then(scoped_ipv6))
            .is_some_and(|(previous, current)| previous == current)
    {
        return;
    }
    let labels = app.pipeline_watches.stop_gitlab_watches();
    if !labels.is_empty() {
        app.raise_error_toast(format!(
            "Stopped watching {}: this repository is on another host",
            labels.join(", ")
        ));
    }
}

/// Starts the polls of the watched pipelines that are due.
pub fn spawn_due_polls(app: &mut App, tx: &UnboundedSender<Event>, fx: &mut Effects) {
    let interval = app.config.watch_interval();
    for poll in app
        .pipeline_watches
        .take_due_polls(Instant::now(), interval)
    {
        let tx = tx.clone();
        fx.spawn(async move {
            let result = crate::domain::pipelines::get_pipeline_status(
                &poll.client,
                &poll.project,
                poll.pipeline_id,
            )
            .await;
            let _ = tx.send(Event::WatchedPipelinePolled(PollReply {
                pipeline_id: poll.pipeline_id,
                poll: poll.number,
                result: result.map_err(|e| e.to_string()),
            }));
        });
    }
}

/// Applies an `Event::WatchedPipelinePolled` reply.
pub fn apply_poll(app: &mut App, reply: PollReply, tx: &UnboundedSender<Event>, fx: &mut Effects) {
    let pipeline_id = reply.pipeline_id;
    match app.pipeline_watches.settle(reply) {
        PollVerdict::KeepWatching | PollVerdict::NotWatched => {}
        PollVerdict::GaveUp { message } => app.raise_error_toast(message),
        PollVerdict::Finished(finished) => {
            let scope = app.scope.as_str();
            let mut is_listed = false;
            let mut finish = |listed: &mut crate::domain::pipelines::Pipeline| {
                let project = if listed.project_path.is_empty() {
                    scope
                } else {
                    listed.project_path.as_str()
                };
                if project == finished.project {
                    listed.status = finished.status.clone();
                    is_listed = true;
                }
            };
            app.pipeline_descent.on_screen_mut().update_all(|rows| {
                rows.iter_mut()
                    .filter(|p| p.id() == pipeline_id)
                    .for_each(&mut finish);
            });
            app.pipeline_descent
                .saved_rows_mut()
                .filter(|p| p.id() == pipeline_id)
                .for_each(&mut finish);
            // A list request in flight, of the child level on screen or of
            // the top level, may have read the pipeline before it stopped
            // running. A new request supersedes it, so its reply is dropped
            // instead of putting the old status back.
            if is_listed && app.nav_depth() > 0 {
                crate::fetch::spawn_refresh_pipelines_level(fx, app, tx);
            }
            if is_listed
                && app.tab_fetches.is_loading(Tab::Pipelines)
                && let Some(client) = app.gitlab_client.clone()
            {
                crate::fetch::spawn_tab_refresh(fx, &client.muted(), app, Tab::Pipelines, tx);
            }
            // `see` misses a rerun that ended like the run the list knows while
            // its jobs are on their way, and an MR's head pipeline that is not
            // listed here.
            app.pipeline_jobs.forget(pipeline_id);
            if is_listed {
                let finished_rows = app.pipeline_descent.all_rows();
                app.pipeline_jobs.see(
                    StatusList::Pipelines,
                    finished_rows.filter(|p| p.id() == pipeline_id),
                );
            }
            app.sync_cached_jobs();
            app.update_filter_selection();
            let notification = app.config.watch_notification;
            if notification.rings_bell() {
                fx.ring_bell();
            }
            if notification.shows_desktop_notification()
                && let Some(command) =
                    crate::desktop_notification::command(&finished.message, &finished.project)
            {
                // Without a notifier installed the spawn fails, and the
                // notice below still announces it.
                fx.spawn(crate::desktop_notification::show(command));
            }
            app.show_notice(finished.message);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::WatchNotification;
    use crate::domain::pipelines::Pipeline;
    use crate::effect::Effect;
    use crate::pipeline_watch::PollNumber;

    fn client(is_github: bool) -> crate::domain::client::GitlabClient {
        crate::domain::client::GitlabClient {
            is_github,
            backend: crate::backend::create_backend(is_github),
            tx: None,
            page_size: 30,
            api_per_page: 30,
            show_read_notifications: false,
            opened_pipeline: None,
            project_pick: None,
        }
    }

    fn pipeline(id: u64, status: &str) -> Pipeline {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "status": status,
            "ref": "main",
            "updated_at": "2026-07-06T12:00:00Z",
            "project_path": "group/project",
        }))
        .expect("a valid pipeline")
    }

    fn app_listing(pipelines: Vec<Pipeline>) -> App {
        let mut app = App::default();
        app.gitlab_client = Some(client(false));
        app.active_tab = Tab::Pipelines;
        app.pipeline_descent.on_screen_mut().set_items(pipelines);
        app
    }

    fn notice(app: &App) -> Option<&str> {
        app.header_notice().map(crate::notice::Notice::text)
    }

    #[test]
    fn w_watches_a_running_pipeline_and_again_stops_watching_it() {
        let mut app = app_listing(vec![pipeline(7, "running")]);

        toggle(&mut app, 7);
        assert!(app.pipeline_watches.is_watched(7));
        assert_eq!(
            notice(&app),
            Some("Watching Pipeline #7 on main: notifies when it stops running")
        );

        toggle(&mut app, 7);
        assert!(!app.pipeline_watches.is_watched(7));
        assert_eq!(notice(&app), Some("Stopped watching Pipeline #7 on main"));
    }

    #[test]
    fn a_finished_pipeline_is_not_watched() {
        let mut app = app_listing(vec![pipeline(7, "success")]);

        toggle(&mut app, 7);

        assert!(!app.pipeline_watches.is_watched(7));
        assert_eq!(
            notice(&app),
            Some("Pipeline #7 on main is not running (SUCCESS)")
        );
    }

    #[test]
    fn only_a_watch_due_for_its_poll_spawns_one() {
        let mut app = app_listing(vec![pipeline(7, "running")]);
        toggle(&mut app, 7);
        let tx = app.tx.clone();
        let mut fx = Effects::default();

        spawn_due_polls(&mut app, &tx, &mut fx);
        spawn_due_polls(&mut app, &tx, &mut fx);

        let spawned = fx
            .into_vec()
            .iter()
            .filter(|effect| matches!(effect, Effect::Spawn(_)))
            .count();
        assert_eq!(spawned, 1);
    }

    fn start_poll(app: &mut App, now: Instant) -> PollNumber {
        let interval = app.config.watch_interval();
        let polls: Vec<PollNumber> = app
            .pipeline_watches
            .take_due_polls(now, interval)
            .map(|poll| poll.number)
            .collect();
        let [poll] = polls[..] else {
            panic!("expected one due poll, got {polls:?}");
        };
        poll
    }

    fn reply(poll: PollNumber, result: Result<&str, &str>) -> PollReply {
        PollReply {
            pipeline_id: 7,
            poll,
            result: result.map(str::to_string).map_err(str::to_string),
        }
    }

    fn finish(app: &mut App, notification: WatchNotification) -> Vec<Effect> {
        app.config.watch_notification = notification;
        toggle(app, 7);
        let poll = start_poll(app, Instant::now());
        let tx = app.tx.clone();
        let mut fx = Effects::default();
        apply_poll(app, reply(poll, Ok("failed")), &tx, &mut fx);
        fx.into_vec()
    }

    #[test]
    fn a_watched_pipeline_that_failed_is_announced_and_its_row_updated() {
        let mut app = app_listing(vec![pipeline(7, "running")]);
        app.pipeline_jobs.hold(7, Vec::new());

        let effects = finish(&mut app, WatchNotification::Both);

        if cfg!(unix) {
            assert!(matches!(
                effects.as_slice(),
                [Effect::RingBell, Effect::Spawn(_)]
            ));
        } else {
            assert!(matches!(effects.as_slice(), [Effect::RingBell]));
        }
        assert_eq!(notice(&app), Some("Pipeline #7 on main failed"));
        assert_eq!(app.pipeline_descent.on_screen().items()[0].status, "failed");
        assert!(app.pipeline_jobs.get(7).is_none());
        assert!(!app.pipeline_watches.is_watched(7));
    }

    #[test]
    fn a_list_reply_read_before_the_watch_finished_does_not_put_the_old_status_back() {
        let mut app = app_listing(vec![pipeline(7, "running")]);
        toggle(&mut app, 7);
        let stale = app
            .start_tab_fetch(Tab::Pipelines, app.tx.clone())
            .request();
        let poll = start_poll(&mut app, Instant::now());
        let tx = app.tx.clone();
        apply_poll(
            &mut app,
            reply(poll, Ok("failed")),
            &tx,
            &mut Effects::default(),
        );

        crate::update::update(
            &mut app,
            Event::TabReply {
                tab: Tab::Pipelines,
                request: stale,
                reply: Box::new(Event::PipelinesFetched(vec![pipeline(7, "running")])),
            },
        );

        assert_eq!(app.pipeline_descent.on_screen().items()[0].status, "failed");
        assert!(app.tab_fetches.is_loading(Tab::Pipelines));
    }

    #[test]
    fn a_watched_pipeline_leaving_the_status_filter_moves_the_highlight_onto_a_listed_row() {
        let mut app = app_listing(vec![pipeline(8, "running"), pipeline(7, "running")]);
        assert_eq!(app.cycle_pipeline_status_filter(), Some("RUNNING"));
        app.refresh_list_view(Tab::Pipelines);
        app.pipeline_descent.on_screen_mut().select(&7);

        finish(&mut app, WatchNotification::Bell);

        app.refresh_list_view(Tab::Pipelines);
        assert_eq!(app.pipeline_descent.on_screen().view_rows().count(), 1);
        assert_eq!(app.pipeline_descent.on_screen().cursor_pos(), Some(0));
    }

    #[test]
    fn a_watched_pipeline_left_behind_by_a_descent_shows_its_outcome_after_ascending() {
        let mut app = app_listing(vec![pipeline(7, "running")]);
        app.pipeline_jobs.hold(7, Vec::new());
        toggle(&mut app, 7);
        app.descend_into(
            7,
            crate::domain::pipelines::ChildLevel {
                children: vec![pipeline(8, "running")],
                pending: Vec::new(),
            },
        );
        let poll = start_poll(&mut app, Instant::now());

        let tx = app.tx.clone();
        apply_poll(
            &mut app,
            reply(poll, Ok("failed")),
            &tx,
            &mut Effects::default(),
        );

        assert_eq!(
            app.pipeline_descent.on_screen().items()[0].status,
            "running"
        );
        assert!(app.pipeline_jobs.get(7).is_none());
        assert!(app.ascend());
        assert_eq!(app.pipeline_descent.on_screen().items()[0].status, "failed");
    }

    #[test]
    fn a_watched_child_that_finished_refetches_the_level_on_screen() {
        let mut app = app_listing(vec![pipeline(9, "running")]);
        app.pipeline_descent.on_screen_mut().select(&9);
        app.descend_into(
            9,
            crate::domain::pipelines::ChildLevel {
                children: vec![pipeline(7, "running")],
                pending: Vec::new(),
            },
        );
        toggle(&mut app, 7);
        let before = app
            .pipeline_descent
            .begin_refetch()
            .expect("inside a descent");
        let poll = start_poll(&mut app, Instant::now());

        let tx = app.tx.clone();
        apply_poll(
            &mut app,
            reply(poll, Ok("failed")),
            &tx,
            &mut Effects::default(),
        );

        assert_eq!(app.pipeline_descent.on_screen().items()[0].status, "failed");
        assert!(
            !app.pipeline_descent.accepts(before),
            "a refetch that may have read the child running is superseded"
        );
    }

    #[test]
    fn a_watched_parent_that_finished_inside_its_descent_supersedes_a_top_level_fetch() {
        let mut app = app_listing(vec![pipeline(7, "running")]);
        app.pipeline_descent.on_screen_mut().select(&7);
        toggle(&mut app, 7);
        let before = app.tab_fetches.begin(Tab::Pipelines);
        app.tab_fetches.start(Tab::Pipelines);
        app.descend_into(
            7,
            crate::domain::pipelines::ChildLevel {
                children: vec![pipeline(9, "running")],
                pending: Vec::new(),
            },
        );
        let poll = start_poll(&mut app, Instant::now());

        let tx = app.tx.clone();
        apply_poll(
            &mut app,
            reply(poll, Ok("failed")),
            &tx,
            &mut Effects::default(),
        );

        assert_eq!(app.root_pipelines()[0].status, "failed");
        assert!(
            !app.tab_fetches.is_current(Tab::Pipelines, before),
            "a top-level fetch that may have read the parent running is superseded"
        );
    }

    #[test]
    fn esc_out_of_a_descent_keeps_the_highlight_on_a_row_the_status_filter_still_lists() {
        let mut app = app_listing(vec![pipeline(8, "running"), pipeline(7, "running")]);
        app.detail_visible = false;
        assert_eq!(app.cycle_pipeline_status_filter(), Some("RUNNING"));
        app.refresh_list_view(Tab::Pipelines);
        app.pipeline_descent.on_screen_mut().select(&7);
        toggle(&mut app, 7);
        app.descend_into(
            7,
            crate::domain::pipelines::ChildLevel {
                children: vec![pipeline(9, "running")],
                pending: Vec::new(),
            },
        );
        let poll = start_poll(&mut app, Instant::now());
        let tx = app.tx.clone();
        apply_poll(
            &mut app,
            reply(poll, Ok("failed")),
            &tx,
            &mut Effects::default(),
        );

        crate::handlers::tabs::tests::dispatch(
            &mut app,
            &crossterm::event::KeyEvent::from(crossterm::event::KeyCode::Esc),
        );

        assert_eq!(app.nav_depth(), 0);
        app.refresh_list_view(Tab::Pipelines);
        assert_eq!(app.pipeline_descent.on_screen().view_rows().count(), 1);
        assert_eq!(app.pipeline_descent.on_screen().cursor_pos(), Some(0));
    }

    #[test]
    fn the_configured_notification_decides_between_bell_and_desktop() {
        let mut app = app_listing(vec![pipeline(7, "running")]);
        let effects = finish(&mut app, WatchNotification::Bell);
        assert!(matches!(effects.as_slice(), [Effect::RingBell]));

        let mut app = app_listing(vec![pipeline(7, "running")]);
        let effects = finish(&mut app, WatchNotification::Desktop);
        if cfg!(unix) {
            assert!(matches!(effects.as_slice(), [Effect::Spawn(_)]));
        } else {
            assert!(effects.is_empty());
        }
    }

    #[test]
    fn a_watch_that_keeps_failing_raises_one_error() {
        let mut app = app_listing(vec![pipeline(7, "running")]);
        toggle(&mut app, 7);
        let start = Instant::now();
        let interval = app.config.watch_interval();
        for attempt in 0..3 {
            let poll = start_poll(&mut app, start + interval * attempt);
            let tx = app.tx.clone();
            apply_poll(
                &mut app,
                reply(poll, Err("HTTP 404")),
                &tx,
                &mut Effects::default(),
            );
        }

        assert_eq!(
            app.toast_notice().map(crate::notice::Notice::text),
            Some("Stopped watching Pipeline #7 on main: HTTP 404")
        );
        assert!(!app.pipeline_watches.is_watched(7));
    }

    fn watch_on_each_host(app: &mut App) {
        toggle(app, 7);
        app.gitlab_client = Some(client(true));
        toggle(app, 8);
    }

    #[test]
    fn a_repository_switch_to_another_host_stops_the_gitlab_watches_only() {
        let mut app = app_listing(vec![pipeline(7, "running"), pipeline(8, "running")]);
        watch_on_each_host(&mut app);

        stop_watches_after_host_change(
            &mut app,
            Some("gitlab.one.example"),
            Some("gitlab.two.example"),
        );

        assert!(!app.pipeline_watches.is_watched(7));
        assert!(app.pipeline_watches.is_watched(8));
        assert_eq!(
            app.toast_notice().map(crate::notice::Notice::text),
            Some("Stopped watching Pipeline #7 on main: this repository is on another host")
        );
    }

    #[test]
    fn ipv6_repository_switches_compare_addresses_and_respect_scope_ids() {
        let cases = [
            ("2001:0DB8:0:0:0:0:0:1", "2001:db8::1", true),
            ("2001:0DB8:0:0:0:0:0:1", "2001:db8::2", false),
            ("fe80:0:0:0:0:0:0:1%eth0", "fe80::1%eth0", true),
            ("fe80::1%eth0", "fe80::1%ETH0", false),
        ];
        for (from, to, same_host) in cases {
            let from = crate::git_helpers::parse_remote_host(&format!("git@[{from}]:a/b.git"));
            let to = crate::git_helpers::parse_remote_host(&format!("git@[{to}]:other/repo.git"));
            let mut app = app_listing(vec![pipeline(7, "running"), pipeline(8, "running")]);
            watch_on_each_host(&mut app);

            stop_watches_after_host_change(&mut app, from.as_deref(), to.as_deref());
            assert_eq!(
                app.pipeline_watches.is_watched(7),
                same_host,
                "{from:?} -> {to:?}"
            );
            assert!(app.pipeline_watches.is_watched(8));
        }
    }

    #[test]
    fn a_repository_switch_on_the_same_host_keeps_every_watch() {
        let mut app = app_listing(vec![pipeline(7, "running"), pipeline(8, "running")]);
        watch_on_each_host(&mut app);

        stop_watches_after_host_change(
            &mut app,
            Some("gitlab.one.example"),
            Some("gitlab.one.example"),
        );

        assert!(app.pipeline_watches.is_watched(7));
        assert!(app.pipeline_watches.is_watched(8));
        assert!(app.toast_notice().is_none());
    }
}

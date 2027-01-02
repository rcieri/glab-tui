//! The state transition at the heart of the event loop: `update` applies one
//! event to `App` and returns what the loop has to do about it.
//!
//! `keys` routes a resolved keypress, `events` applies background results and
//! mouse events, and `tick` runs what waits for time to pass, such as the
//! debounced preview fetches (related MRs and issues, PR stack, todo detail).
//! After every event that can move the highlight or change what is cached for it,
//! `fetch::prefetch_highlighted` fetches the missing jobs of a pipeline or of an
//! MR's head pipeline, or the issues of a milestone.

mod events;
mod keys;
mod tick;

use crate::app::App;
use crate::effect::{Effect, Effects};
use crate::event::Event;

pub fn update(app: &mut App, event: Event) -> Vec<Effect> {
    let event = match event {
        Event::TabReply {
            tab,
            request,
            reply,
        } => {
            if !app.tab_fetches.is_current(tab, request) {
                return Vec::new();
            }
            *reply
        }
        event => event,
    };
    let mut fx = Effects::default();
    let tx = app.tx.clone();
    let may_move_highlight = may_move_highlight(&event);
    match event {
        Event::Tick(now) => tick::tick(app, now, &tx, &mut fx),
        Event::KeyPress(key_event) => keys::handle_key(app, &key_event, &tx, &mut fx),
        event => events::apply(app, event, &tx, &mut fx),
    }
    app.close_job_trace_of_another_job();
    if may_move_highlight {
        crate::fetch::prefetch_highlighted(app, &tx, &mut fx);
    }
    crate::fetch::dispatch_state_query_refetch(app, &tx, &mut fx);
    crate::fetch::fetch_missing_merge_methods(app, &tx, &mut fx);
    fx.into_vec()
}

/// Whether `event` can change which row is highlighted, or what is cached
/// for it. The rest only log, notify or start fetches whose results arrive
/// as events of their own, so the preview's prefetch skips them.
fn may_move_highlight(event: &Event) -> bool {
    !matches!(
        event,
        Event::Tick(_)
            | Event::Resize(..)
            | Event::CommandStarted(_)
            | Event::Notice(_)
            | Event::MrWorktreeCheckedOut { .. }
            | Event::TerminalCommandLogged(_)
            | Event::CommandRerun { .. }
            | Event::ViewerFailed(_)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{TextInput, TextInputAction};
    use crate::effect::{EditPurpose, ForegroundJob};
    use crate::event::CommandOutcome;
    use crate::keybinding::KeyPress;
    use crate::tab::Tab;
    use crate::tab_fetches::minutes;
    use crate::ui::list_tab::ListNavigation;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use rstest::rstest;

    fn app_with_client() -> App {
        let mut app = App::default();
        app.gitlab_client = Some(crate::domain::client::GitlabClient {
            is_github: false,
            backend: crate::backend::create_backend(false),
            tx: None,
            page_size: 30,
            api_per_page: 30,
            show_read_notifications: false,
            opened_pipeline: None,
        });
        app
    }

    fn with_open_diff(mut app: App) -> App {
        app.open_diff_view(crate::app::DiffView::new(
            4,
            "group/project".to_string(),
            String::new(),
        ));
        app
    }

    fn spawned(effects: &[Effect]) -> usize {
        effects
            .iter()
            .filter(|effect| matches!(effect, Effect::Spawn(_)))
            .count()
    }

    fn press(code: KeyCode, modifiers: KeyModifiers) -> Event {
        Event::KeyPress(KeyPress::from(KeyEvent::new(code, modifiers)))
    }

    const README_DIFF: &str = "diff --git a/README.md b/README.md\n--- a/README.md\n\
                               +++ b/README.md\n@@ -1,1 +1,1 @@\n-old\n+new\n";

    fn readme_diff() -> crate::app::DiffView {
        crate::app::DiffView::new(42, "org/project".to_string(), README_DIFF.to_string())
    }

    fn diff_fetched(
        viewed_files: Option<Result<Box<crate::domain::viewed_files::PrViewedFiles>, String>>,
    ) -> Event {
        Event::DiffFetched {
            diff_view: Box::new(readme_diff()),
            comments: Ok(vec![]),
            viewed_files,
            fetched_at: crate::domain::viewed_files::SettleCount::default(),
        }
    }

    fn github_diff_fetched(pull_request_id: &str) -> Event {
        diff_fetched_with(README_DIFF, pull_request_id)
    }

    fn diff_fetched_with(raw_diff: &str, pull_request_id: &str) -> Event {
        Event::DiffFetched {
            diff_view: Box::new(crate::app::DiffView::new(
                42,
                "org/project".to_string(),
                raw_diff.to_string(),
            )),
            comments: Ok(vec![]),
            viewed_files: Some(Ok(Box::new(crate::domain::viewed_files::PrViewedFiles {
                pull_request_id: pull_request_id.to_string(),
                files: std::collections::HashMap::new(),
            }))),
            fetched_at: crate::domain::viewed_files::SettleCount::default(),
        }
    }

    #[test]
    fn a_failed_viewed_state_fetch_raises_one_error_and_keeps_the_local_marks() {
        let _guard = crate::config::lock_test_env();
        let home = tempfile::tempdir().unwrap();
        let _env = crate::config::EnvGuard::isolate_home(home.path());
        let mut app = App::default();
        let marks = readme_diff().marks_on_this_diff(&["README.md"]);
        app.store_review_marks("org/project", 42, marks);

        update(&mut app, diff_fetched(Some(Err("HTTP 403".to_string()))));

        let diff_view = app.diff_view().expect("diff opens");
        assert!(diff_view.reviewed_files.contains("README.md"));
        assert_eq!(diff_view.pull_request_id, None);
        assert!(app.viewed_syncs.is_empty());
        assert_eq!(
            app.toast_notice().map(crate::notice::Notice::text),
            Some(
                "Failed to load GitHub viewed state, so marks stay local until the next open \
                 replaces them with GitHub's (sync_viewed_files = false keeps them local): \
                 HTTP 403"
            )
        );
    }

    fn app_with_a_draft_off_the_readme_diff() -> App {
        let mut app = App::default();
        app.draft_comments = vec![crate::domain::review::DraftComment {
            file_path: "README.md".to_string(),
            line_num: Some(9),
            old_line_num: None,
            end_line_num: None,
            end_old_line_num: None,
            body: "nit".to_string(),
        }];
        app.persist_draft_comments("org/project", 42);
        app
    }

    #[test]
    fn a_failed_viewed_state_fetch_keeps_the_held_back_drafts_in_its_toast() {
        let _guard = crate::config::lock_test_env();
        let home = tempfile::tempdir().unwrap();
        let _env = crate::config::EnvGuard::isolate_home(home.path());
        let mut app = app_with_a_draft_off_the_readme_diff();

        update(&mut app, diff_fetched(Some(Err("HTTP 403".to_string()))));

        let toast = app.toast_notice().expect("an error toast");
        assert_eq!(
            toast.text(),
            "1 draft comment no longer matches the diff and was set aside. Failed to load \
             GitHub viewed state, so marks stay local until the next open replaces them with \
             GitHub's (sync_viewed_files = false keeps them local): HTTP 403"
        );
        assert_eq!(toast.detail(), Some(crate::notice::CLI_LOG_HINT));
    }

    #[test]
    fn held_back_drafts_alone_do_not_point_at_the_terminal_log() {
        let _guard = crate::config::lock_test_env();
        let home = tempfile::tempdir().unwrap();
        let _env = crate::config::EnvGuard::isolate_home(home.path());
        let mut app = app_with_a_draft_off_the_readme_diff();

        update(&mut app, diff_fetched(None));

        let toast = app.toast_notice().expect("an error toast");
        assert_eq!(
            toast.text(),
            "1 draft comment no longer matches the diff and was set aside"
        );
        assert_eq!(toast.detail(), None);
    }

    fn flush(app: &mut App, pull_request_id: &str) -> usize {
        spawned(&update(
            app,
            Event::ViewedSyncFlush(pull_request_id.to_string()),
        ))
    }

    #[test]
    fn a_viewed_mark_queued_just_before_closing_the_diff_still_reaches_github() {
        let _guard = crate::config::lock_test_env();
        let home = tempfile::tempdir().unwrap();
        let _env = crate::config::EnvGuard::isolate_home(home.path());
        let mut app = app_with_client();
        update(&mut app, github_diff_fetched("PR_1"));
        assert!(app.queue_viewed_sync("PR_1", &["README.md".to_string()], true));

        app.close_diff_view();

        assert_eq!(flush(&mut app, "PR_1"), 1);
    }

    #[test]
    fn a_request_sent_before_closing_the_diff_still_holds_back_the_reopened_ones() {
        let _guard = crate::config::lock_test_env();
        let home = tempfile::tempdir().unwrap();
        let _env = crate::config::EnvGuard::isolate_home(home.path());
        let mut app = app_with_client();
        update(&mut app, github_diff_fetched("PR_1"));
        app.queue_viewed_sync("PR_1", &["README.md".to_string()], true);
        assert_eq!(flush(&mut app, "PR_1"), 1);
        app.close_diff_view();

        update(&mut app, github_diff_fetched("PR_1"));
        assert!(
            app.diff_view()
                .unwrap()
                .reviewed_files
                .contains("README.md"),
            "the mark in flight shows on the reopened diff"
        );
        app.queue_viewed_sync("PR_1", &["README.md".to_string()], false);
        assert_eq!(flush(&mut app, "PR_1"), 0, "the first request is in flight");

        let effects = update(
            &mut app,
            Event::ViewedFilesSynced {
                pull_request_id: "PR_1".to_string(),
                changes: vec![("README.md".to_string(), true)],
                result: Ok(vec![]),
            },
        );
        assert_eq!(spawned(&effects), 1, "the follow-up flush");
        assert_eq!(flush(&mut app, "PR_1"), 1);
    }

    #[test]
    fn a_diff_fetched_before_a_viewed_request_settled_keeps_the_mark_it_left() {
        let _guard = crate::config::lock_test_env();
        let home = tempfile::tempdir().unwrap();
        let _env = crate::config::EnvGuard::isolate_home(home.path());
        let mut app = app_with_client();
        update(&mut app, github_diff_fetched("PR_1"));
        app.queue_viewed_sync("PR_1", &["README.md".to_string()], true);
        assert_eq!(flush(&mut app, "PR_1"), 1);
        // A refetch reads GitHub before the mark lands and arrives after it.
        let fetched_before_the_mark = github_diff_fetched("PR_1");
        update(
            &mut app,
            Event::ViewedFilesSynced {
                pull_request_id: "PR_1".to_string(),
                changes: vec![("README.md".to_string(), true)],
                result: Ok(vec![]),
            },
        );

        update(&mut app, fetched_before_the_mark);

        assert_eq!(
            app.diff_view().expect("diff stays open").reviewed_files,
            std::collections::HashSet::from(["README.md".to_string()])
        );
        assert_eq!(
            app.review_marks_for_mr("org/project", 42),
            readme_diff().marks_on_this_diff(&["README.md"])
        );
    }

    #[test]
    fn viewed_marks_queued_before_a_scope_switch_still_reach_github() {
        let _guard = crate::config::lock_test_env();
        let home = tempfile::tempdir().unwrap();
        let _env = crate::config::EnvGuard::isolate_home(home.path());
        let mut app = app_with_client();
        update(&mut app, github_diff_fetched("PR_1"));
        let paths: Vec<String> = (0..=crate::domain::viewed_files::VIEWED_SYNC_BATCH)
            .map(|i| format!("f{i:03}.rs"))
            .collect();
        app.queue_viewed_sync("PR_1", &paths, true);
        assert_eq!(flush(&mut app, "PR_1"), 1, "the first batch");
        app.close_diff_view();

        app.drill_into("org/other".to_string());
        // The new scope's client is still being built.
        app.gitlab_client = None;

        let first_batch = paths[..crate::domain::viewed_files::VIEWED_SYNC_BATCH]
            .iter()
            .map(|path| (path.clone(), true))
            .collect();
        let effects = update(
            &mut app,
            Event::ViewedFilesSynced {
                pull_request_id: "PR_1".to_string(),
                changes: first_batch,
                result: Ok(vec![]),
            },
        );
        assert_eq!(spawned(&effects), 1, "the follow-up flush");
        assert_eq!(flush(&mut app, "PR_1"), 1, "the batch left over");
    }

    fn app_with_a_readme_mark_on_its_way_and_the_diff_closed() -> App {
        let mut app = app_with_client();
        update(&mut app, github_diff_fetched("PR_1"));
        let marks = readme_diff().marks_on_this_diff(&["README.md"]);
        app.store_review_marks("org/project", 42, marks);
        app.queue_viewed_sync("PR_1", &["README.md".to_string()], true);
        assert_eq!(flush(&mut app, "PR_1"), 1);
        app.close_diff_view();
        app
    }

    fn readme_mark_failed() -> Event {
        Event::ViewedFilesSynced {
            pull_request_id: "PR_1".to_string(),
            changes: vec![("README.md".to_string(), true)],
            result: Err("HTTP 502".to_string()),
        }
    }

    #[test]
    fn a_viewed_mark_that_failed_after_its_diff_closed_drops_its_saved_mark() {
        let _guard = crate::config::lock_test_env();
        let home = tempfile::tempdir().unwrap();
        let _env = crate::config::EnvGuard::isolate_home(home.path());
        let mut app = app_with_a_readme_mark_on_its_way_and_the_diff_closed();

        update(&mut app, readme_mark_failed());

        assert_eq!(
            app.review_marks_for_mr("org/project", 42),
            std::collections::HashMap::new()
        );
    }

    #[test]
    fn a_viewed_mark_that_failed_after_a_scope_switch_drops_it_from_the_scope_it_was_saved_in() {
        let _guard = crate::config::lock_test_env();
        let home = tempfile::tempdir().unwrap();
        let _env = crate::config::EnvGuard::isolate_home(home.path());
        let mut app = app_with_a_readme_mark_on_its_way_and_the_diff_closed();
        let saved_in = app.scope.clone();
        app.drill_into("org/other".to_string());
        app.project_cache = crate::utils::cache::load_cache(app.scope.as_str());

        update(&mut app, readme_mark_failed());

        let saved = crate::utils::cache::load_cache(saved_in.as_str());
        assert_eq!(saved.prefs.review_marks, std::collections::HashMap::new());
    }

    #[test]
    fn a_viewed_mark_that_failed_drops_it_from_the_scope_its_reopened_diff_saved_it_in() {
        let _guard = crate::config::lock_test_env();
        let home = tempfile::tempdir().unwrap();
        let _env = crate::config::EnvGuard::isolate_home(home.path());
        let mut app = app_with_client();
        update(&mut app, github_diff_fetched("PR_1"));
        app.close_diff_view();
        app.drill_into("org/project".to_string());
        app.project_cache = crate::utils::cache::load_cache(app.scope.as_str());
        let reopened_in = app.scope.clone();
        update(&mut app, github_diff_fetched("PR_1"));
        let marks = readme_diff().marks_on_this_diff(&["README.md"]);
        app.store_review_marks("org/project", 42, marks);
        app.queue_viewed_sync("PR_1", &["README.md".to_string()], true);
        assert_eq!(flush(&mut app, "PR_1"), 1);
        app.close_diff_view();
        app.drill_into("org/other".to_string());
        app.project_cache = crate::utils::cache::load_cache(app.scope.as_str());

        update(&mut app, readme_mark_failed());

        let saved = crate::utils::cache::load_cache(reopened_in.as_str());
        assert_eq!(saved.prefs.review_marks, std::collections::HashMap::new());
    }

    #[test]
    fn a_viewed_mark_that_failed_reverts_on_a_diff_reopened_without_github_state() {
        let _guard = crate::config::lock_test_env();
        let home = tempfile::tempdir().unwrap();
        let _env = crate::config::EnvGuard::isolate_home(home.path());
        let mut app = app_with_a_readme_mark_on_its_way_and_the_diff_closed();
        update(&mut app, diff_fetched(Some(Err("HTTP 403".to_string()))));
        let reopened = app.diff_view().expect("diff opens");
        assert_eq!(reopened.pull_request_id, None);
        assert!(reopened.reviewed_files.contains("README.md"));

        update(&mut app, readme_mark_failed());

        let diff_view = app.diff_view().expect("diff stays open");
        assert_eq!(diff_view.reviewed_files, std::collections::HashSet::new());
        assert_eq!(
            app.review_marks_for_mr("org/project", 42),
            std::collections::HashMap::new()
        );
    }

    #[test]
    fn a_partly_refused_viewed_sync_reverts_only_the_refused_marks() {
        let _guard = crate::config::lock_test_env();
        let home = tempfile::tempdir().unwrap();
        let _env = crate::config::EnvGuard::isolate_home(home.path());
        let mut app = app_with_client();
        update(
            &mut app,
            diff_fetched_with(
                "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1,1 +1,1 @@\n-old\n+new\n\
                 diff --git a/b.rs b/b.rs\n--- a/b.rs\n+++ b/b.rs\n@@ -1,1 +1,1 @@\n-old\n+new\n",
                "PR_1",
            ),
        );
        let both = vec!["a.rs".to_string(), "b.rs".to_string()];
        app.queue_viewed_sync("PR_1", &both, true);
        app.diff_view_mut()
            .expect("diff opens")
            .apply_review_corrections(&[("a.rs".to_string(), true), ("b.rs".to_string(), true)]);
        assert_eq!(flush(&mut app, "PR_1"), 1);

        update(
            &mut app,
            Event::ViewedFilesSynced {
                pull_request_id: "PR_1".to_string(),
                changes: vec![("a.rs".to_string(), true), ("b.rs".to_string(), true)],
                result: Ok(vec![crate::domain::viewed_files::RejectedViewedPath {
                    path: "b.rs".to_string(),
                    reason: "Path is not part of the pull request".to_string(),
                }]),
            },
        );

        let diff_view = app.diff_view().expect("diff stays open");
        assert_eq!(
            diff_view.reviewed_files,
            std::collections::HashSet::from(["a.rs".to_string()])
        );
        assert_eq!(
            app.toast_notice().map(crate::notice::Notice::text),
            Some(
                "GitHub refused the viewed state of 1 of 2 file(s), reverted: b.rs: Path is not \
                 part of the pull request"
            )
        );
    }

    #[test]
    fn opening_a_page_in_the_browser_refetches_neither_the_tab_nor_the_diff() {
        let mut app = with_open_diff(app_with_client());

        let effects = update(
            &mut app,
            Event::CommandCompleted(Tab::Issues, Ok(CommandOutcome::ReadOnly)),
        );

        assert_eq!(spawned(&effects), 0);
        assert!(!app.tab_fetches.is_loading(Tab::Issues));
    }

    #[test]
    fn a_mutation_refetches_its_tab_and_the_open_diff() {
        let mut app = with_open_diff(app_with_client());

        let effects = update(
            &mut app,
            Event::CommandCompleted(Tab::Issues, Ok(CommandOutcome::Mutated)),
        );

        assert_eq!(spawned(&effects), 2);
        assert!(app.tab_fetches.is_loading(Tab::Issues));
    }

    #[test]
    fn a_viewed_sync_result_for_another_projects_pull_request_with_the_same_number_is_dropped() {
        let _guard = crate::config::lock_test_env();
        let home = tempfile::tempdir().unwrap();
        let _env = crate::config::EnvGuard::isolate_home(home.path());
        let mut app = app_with_client();
        let mut diff_view = crate::app::DiffView::new(
            42,
            "org/project-b".to_string(),
            "diff --git a/README.md b/README.md\n--- a/README.md\n+++ b/README.md\n\
             @@ -1,1 +1,1 @@\n-old\n+new\n"
                .to_string(),
        );
        diff_view.restore_review_state(
            &std::collections::HashMap::new(),
            Some(crate::domain::viewed_files::PrViewedFiles {
                pull_request_id: "PR_B".to_string(),
                files: std::collections::HashMap::new(),
            }),
            false,
        );
        app.reload_viewed_sync(
            &mut diff_view,
            crate::domain::viewed_files::SettleCount::default(),
        );
        app.open_diff_view(diff_view);

        // Project A's #42 marked README.md and was closed before it landed.
        update(
            &mut app,
            Event::ViewedFilesSynced {
                pull_request_id: "PR_A".to_string(),
                changes: vec![("README.md".to_string(), true)],
                result: Ok(vec![]),
            },
        );

        let diff_view = app.diff_view().expect("diff stays open");
        assert!(diff_view.reviewed_files.is_empty());
        let entry = app.viewed_syncs.get_mut("PR_B").expect("GitHub sync");
        entry.sync.queue(&["README.md".to_string()], true);
        assert_eq!(
            entry.sync.take_changes(),
            vec![("README.md".to_string(), true)],
            "project B's own mark still reaches GitHub"
        );
    }

    #[test]
    fn opening_another_projects_pull_request_with_the_same_number_leaves_its_marks_alone() {
        let _guard = crate::config::lock_test_env();
        let home = tempfile::tempdir().unwrap();
        let _env = crate::config::EnvGuard::isolate_home(home.path());
        let mut app = App::default();
        let diff = |added: &str| {
            format!(
                "diff --git a/README.md b/README.md\n--- a/README.md\n+++ b/README.md\n\
                 @@ -1,1 +1,1 @@\n-old\n+{added}\n"
            )
        };
        let reviewed = crate::app::DiffView::new(42, "org/project-a".to_string(), diff("new"));
        let marks = reviewed.marks_on_this_diff(&["README.md"]);
        app.store_review_marks("org/project-a", 42, marks.clone());

        update(
            &mut app,
            Event::DiffFetched {
                diff_view: Box::new(crate::app::DiffView::new(
                    42,
                    "org/project-b".to_string(),
                    diff("other"),
                )),
                comments: Ok(vec![]),
                viewed_files: None,
                fetched_at: crate::domain::viewed_files::SettleCount::default(),
            },
        );

        assert_eq!(app.review_marks_for_mr("org/project-a", 42), marks);
        let diff_view = app.diff_view().expect("diff opens");
        assert!(diff_view.reviewed_files.is_empty());
        assert!(diff_view.changed_since_review.is_empty());
    }

    #[test]
    fn since_review_marks_come_back_when_the_same_range_is_reopened() {
        let mut app = App::default();
        let since_review_fetched = || {
            let mut diff_view = readme_diff();
            diff_view.since_review = Some(crate::domain::review::ReviewedRange {
                reviewed_sha: "a".repeat(40),
                head_sha: "b".repeat(40),
                base_sha: "c".repeat(40),
            });
            Event::DiffFetched {
                diff_view: Box::new(diff_view),
                comments: Ok(vec![]),
                viewed_files: None,
                fetched_at: crate::domain::viewed_files::SettleCount::default(),
            }
        };
        update(&mut app, since_review_fetched());
        update(&mut app, press(KeyCode::Char('m'), KeyModifiers::NONE));
        let diff_view = app.diff_view_mut().expect("diff opens");
        diff_view.focus_on_files = false;
        diff_view.cursor_idx = diff_view
            .lines
            .iter()
            .position(|line| line.content == "+new")
            .expect("added line");
        update(&mut app, press(KeyCode::Char('H'), KeyModifiers::SHIFT));
        app.close_diff_view();

        update(&mut app, since_review_fetched());

        let diff_view = app.diff_view().expect("diff reopens");
        assert_eq!(
            diff_view.reviewed_files,
            std::collections::HashSet::from(["README.md".to_string()])
        );
        assert_eq!(diff_view.hunk_marks().len(), 1);
        assert!(app.project_cache.prefs.review_marks.is_empty());
        assert!(app.project_cache.prefs.hunk_marks.is_empty());
    }

    #[test]
    fn since_review_marks_stay_with_their_project_when_another_projects_range_replaces_it() {
        let mut app = App::default();
        let since_review_fetched = |project: &str| {
            let mut diff_view =
                crate::app::DiffView::new(42, project.to_string(), README_DIFF.to_string());
            diff_view.since_review = Some(crate::domain::review::ReviewedRange {
                reviewed_sha: "a".repeat(40),
                head_sha: "b".repeat(40),
                base_sha: "c".repeat(40),
            });
            Event::DiffFetched {
                diff_view: Box::new(diff_view),
                comments: Ok(vec![]),
                viewed_files: None,
                fetched_at: crate::domain::viewed_files::SettleCount::default(),
            }
        };
        update(&mut app, since_review_fetched("org/project-b"));
        update(&mut app, press(KeyCode::Char('m'), KeyModifiers::NONE));
        let diff_view = app.diff_view_mut().expect("diff opens");
        diff_view.focus_on_files = false;
        diff_view.cursor_idx = diff_view
            .lines
            .iter()
            .position(|line| line.content == "+new")
            .expect("added line");
        update(&mut app, press(KeyCode::Char('H'), KeyModifiers::SHIFT));

        update(&mut app, since_review_fetched("org/project-a"));

        let diff_view = app.diff_view().expect("project A's diff opens");
        assert_eq!(diff_view.project_path, "org/project-a");
        assert!(diff_view.reviewed_files.is_empty());
        assert!(diff_view.hunk_marks().is_empty());
    }

    #[test]
    fn diff_fetched_updates_diff_in_place_without_lifting_it_above_review_threads() {
        let mut app = with_open_diff(app_with_client());
        let overview = crate::app::ReviewThreadsOverview::new(&[], app.diff_view().unwrap());
        app.open_review_threads(overview);
        assert!(matches!(
            app.top_modal(),
            Some(crate::app::Modal::ReviewThreads(_))
        ));

        let updated_diff = crate::app::DiffView::new(
            4,
            "group/project".to_string(),
            "diff --git a/a b/b\n--- a/a\n+++ b/b\n@@ -1 +1 @@\n-old\n+new\n".to_string(),
        );
        update(
            &mut app,
            Event::DiffFetched {
                diff_view: Box::new(updated_diff),
                comments: Ok(vec![]),
                viewed_files: None,
                fetched_at: crate::domain::viewed_files::SettleCount::default(),
            },
        );

        assert!(
            matches!(app.top_modal(), Some(crate::app::Modal::ReviewThreads(_))),
            "top modal must remain ReviewThreads, not Diff"
        );
        assert_eq!(
            app.diff_view().map(|d| d.lines.len()),
            Some(6),
            "diff view content was updated in place"
        );
    }

    #[test]
    fn diff_fetched_when_help_open_inserts_diff_at_bottom_preserving_help_on_top() {
        let mut app = App::default();
        app.open_help();
        assert!(matches!(app.top_modal(), Some(crate::app::Modal::Help)));

        let diff = crate::app::DiffView::new(
            4,
            "group/project".to_string(),
            "diff --git a/a b/b\n--- a/a\n+++ b/b\n@@ -1 +1 @@\n-old\n+new\n".to_string(),
        );
        update(
            &mut app,
            Event::DiffFetched {
                diff_view: Box::new(diff),
                comments: Ok(vec![]),
                viewed_files: None,
                fetched_at: crate::domain::viewed_files::SettleCount::default(),
            },
        );

        assert!(
            matches!(app.top_modal(), Some(crate::app::Modal::Help)),
            "top modal must remain Help after a newly fetched diff arrives"
        );
        assert!(app.diff_view().is_some());
    }

    #[test]
    fn pr_stack_fetched_does_not_open_dialog_when_modal_open() {
        let mut app = App::default();
        let pr = ("group/project".to_string(), 42);
        app.pending_stack_action = Some((pr.clone(), crate::app::StackAction::Merge));
        app.open_help();
        assert!(matches!(app.top_modal(), Some(crate::app::Modal::Help)));

        update(
            &mut app,
            Event::PrStackFetched {
                project_path: pr.0,
                pr_number: pr.1,
                result: Ok(None),
            },
        );

        assert!(
            matches!(app.top_modal(), Some(crate::app::Modal::Help)),
            "Help must remain on top without merge dialog being pushed"
        );
        assert!(app.submit_dialog().is_none());
    }

    #[test]
    fn diff_search_enter_keeps_query_and_clears_active() {
        let mut app = App::default();
        let mut view = crate::app::DiffView::new(
            1,
            "owner/repo".to_string(),
            "diff --git a/b b/b\n--- a/b\n+++ b/b\n@@ -1 +1,2 @@\n-old\n+new\n".to_string(),
        );
        view.focus_on_files = false;
        view.search_active = true;
        app.open_diff_view(view);

        update(&mut app, press(KeyCode::Char('n'), KeyModifiers::NONE));
        assert_eq!(app.diff_view().unwrap().search_query, "n");
        assert!(app.diff_view().unwrap().search_active);

        update(&mut app, press(KeyCode::Enter, KeyModifiers::NONE));
        let diff = app.diff_view().expect("diff view open");
        assert_eq!(diff.search_query, "n");
        assert!(!diff.search_active);
    }

    #[test]
    fn diff_search_ctrl_key_does_not_append_to_query() {
        let mut app = App::default();
        let mut view = crate::app::DiffView::new(
            1,
            "owner/repo".to_string(),
            "diff --git a/b b/b\n--- a/b\n+++ b/b\n@@ -1 +1,2 @@\n-old\n+new\n".to_string(),
        );
        view.focus_on_files = false;
        view.search_active = true;
        app.open_diff_view(view);

        update(&mut app, press(KeyCode::Char('n'), KeyModifiers::NONE));
        assert_eq!(app.diff_view().unwrap().search_query, "n");

        update(&mut app, press(KeyCode::Char('x'), KeyModifiers::CONTROL));
        assert_eq!(app.diff_view().unwrap().search_query, "n");
    }

    #[test]
    fn a_tick_does_not_fetch_the_highlighted_pipelines_jobs_but_a_new_list_does() {
        let _guard = crate::config::lock_test_env();
        let home = tempfile::tempdir().unwrap();
        let _env = crate::config::EnvGuard::isolate_home(home.path());
        let mut app = app_with_client();
        app.active_tab = Tab::Pipelines;
        app.pipeline_descent.on_screen_mut().set_items(vec![
            serde_json::from_str(
                r#"{"id": 7, "status": "failed", "ref": "main", "updated_at": "2026-01-01T00:00:00Z"}"#,
            )
            .expect("pipeline fixture"),
        ]);
        let id = app.pipeline_descent.on_screen().items()[0].id();
        app.pipeline_descent.on_screen_mut().select(&id);

        let effects = update(&mut app, Event::Tick(std::time::Instant::now()));

        assert_eq!(spawned(&effects), 0);
        assert!(!app.pipeline_jobs.is_requested(7));

        let pipelines = app.pipeline_descent.on_screen().items().to_vec();
        update(&mut app, Event::PipelinesFetched(pipelines));

        assert!(app.pipeline_jobs.is_requested(7));
    }

    #[test]
    fn a_top_level_refresh_inside_a_descent_keeps_the_jobs_above_and_caches_the_top_level() {
        let _guard = crate::config::lock_test_env();
        let home = tempfile::tempdir().unwrap();
        let _env = crate::config::EnvGuard::isolate_home(home.path());
        let mut app = app_with_client();
        app.scope = crate::scope::Scope::Repository("descent/cache-test".to_string());
        app.active_tab = Tab::Pipelines;
        app.pipeline_descent
            .on_screen_mut()
            .set_items(vec![pipeline(1001, "success"), pipeline(1002, "running")]);
        app.pipeline_descent.on_screen_mut().select(&1002);
        app.descend_into(
            1002,
            crate::domain::pipelines::ChildLevel {
                children: vec![pipeline(2001, "running")],
                pending: Vec::new(),
            },
        );
        for id in [1001, 1002] {
            app.pipeline_jobs
                .hold(id, jobs_with_status("success", &[id * 10]));
        }
        app.pipeline_jobs.request_missing(2001);

        update(
            &mut app,
            Event::PipelinesFetched(vec![pipeline(1001, "success"), pipeline(1002, "running")]),
        );

        assert!(app.pipeline_jobs.get(1001).is_some());
        assert!(app.pipeline_jobs.get(1002).is_some());
        assert!(app.pipeline_jobs.is_requested(2001));
        let saved: Vec<u64> = crate::utils::cache::load_cache(app.scope.as_str())
            .data
            .pipelines
            .iter()
            .map(|p| p.id())
            .collect();
        assert_eq!(saved, vec![1001, 1002]);
    }

    fn descended_app() -> App {
        let mut app = app_with_client();
        app.active_tab = Tab::Pipelines;
        app.refresh_timer_tab = Tab::Pipelines;
        app.pipeline_descent
            .on_screen_mut()
            .set_items(vec![pipeline(1002, "running")]);
        app.pipeline_descent.on_screen_mut().select(&1002);
        app.descend_into(
            1002,
            crate::domain::pipelines::ChildLevel {
                children: vec![pipeline(2001, "running")],
                pending: Vec::new(),
            },
        );
        app
    }

    fn child_level(status: &str) -> crate::domain::pipelines::ChildLevel {
        crate::domain::pipelines::ChildLevel {
            children: vec![pipeline(2001, status)],
            pending: Vec::new(),
        }
    }

    fn shown_status(app: &App) -> &str {
        &app.pipeline_descent.on_screen().items()[0].status
    }

    #[test]
    fn a_periodic_refresh_inside_a_descent_refetches_only_the_level_on_screen() {
        let mut app = descended_app();
        app.config.refresh_interval_seconds = 1;
        let now = std::time::Instant::now();
        app.last_list_refresh = now - std::time::Duration::from_secs(2);

        update(&mut app, Event::Tick(now));

        assert!(app.pipeline_descent.is_refetching());
        assert!(!app.tab_fetches.is_loading(Tab::Pipelines));
    }

    #[test]
    fn a_periodic_refresh_waits_for_the_refetch_of_the_level_on_screen() {
        let mut app = descended_app();
        app.config.refresh_interval_seconds = 1;
        let now = std::time::Instant::now();
        app.last_list_refresh = now - std::time::Duration::from_secs(2);
        let before = app
            .pipeline_descent
            .begin_refetch()
            .expect("inside a descent");

        update(&mut app, Event::Tick(now));
        update(
            &mut app,
            Event::ChildLevelFetched(before, Some(child_level("failed"))),
        );

        assert_eq!(
            shown_status(&app),
            "failed",
            "the tick began no later refetch"
        );
    }

    #[test]
    fn a_failed_refetch_of_the_level_on_screen_lets_the_next_tick_refetch_it() {
        let mut app = descended_app();
        app.config.refresh_interval_seconds = 1;
        let now = std::time::Instant::now();
        app.last_list_refresh = now - std::time::Duration::from_secs(2);
        let before = app
            .pipeline_descent
            .begin_refetch()
            .expect("inside a descent");

        update(&mut app, Event::ChildLevelFetched(before, None));
        update(&mut app, Event::Tick(now));

        assert_eq!(
            shown_status(&app),
            "running",
            "a failed refetch keeps the rows"
        );
        assert!(
            !app.pipeline_descent.accepts(before),
            "the tick began a later refetch"
        );
    }

    fn answer_child_refetch(app: &mut App, level: Option<crate::domain::pipelines::ChildLevel>) {
        let request = app
            .pipeline_descent
            .begin_refetch()
            .expect("inside a descent");
        update(app, Event::ChildLevelFetched(request, level));
    }

    #[test]
    fn a_failed_refetch_marks_the_child_list() {
        let mut app = descended_app();

        answer_child_refetch(&mut app, None);

        assert_eq!(
            app.shown_stale(),
            Some(crate::app::StaleData::RefreshFailed)
        );
    }

    #[test]
    fn a_later_successful_refetch_clears_the_mark_of_the_child_list() {
        let mut app = descended_app();
        answer_child_refetch(&mut app, None);

        answer_child_refetch(&mut app, Some(child_level("running")));

        assert_eq!(app.shown_stale(), None);
    }

    #[test]
    fn a_failed_top_level_fetch_leaves_the_child_list_unmarked() {
        let mut app = descended_app();

        update(
            &mut app,
            Event::FetchFailed(Tab::Pipelines, "HTTP 502".to_string()),
        );

        assert_eq!(app.shown_stale(), None);
        app.ascend();
        assert_eq!(
            app.shown_stale(),
            Some(crate::app::StaleData::RefreshFailed),
            "the top-level list keeps its own mark"
        );
    }

    #[test]
    fn a_marked_child_list_leaves_other_tabs_unmarked() {
        let mut app = descended_app();
        answer_child_refetch(&mut app, None);

        app.active_tab = Tab::Issues;

        assert_eq!(app.shown_stale(), None);
    }

    #[test]
    fn a_child_list_esc_puts_back_starts_unmarked() {
        let _home = crate::config::isolate_home();
        let mut app = descended_app();
        app.detail_visible = false;
        answer_child_refetch(&mut app, None);
        app.descend_into(2001, child_level("running"));

        update(&mut app, press(KeyCode::Esc, KeyModifiers::NONE));

        assert_eq!(app.nav_depth(), 1);
        assert!(app.pipeline_descent.is_refetching());
        assert_eq!(app.shown_stale(), None);
    }

    #[test]
    fn a_failed_mutation_inside_a_descent_reverts_the_saved_top_level_row() {
        let mut app = descended_app();

        update(
            &mut app,
            Event::PipelineStatusRevert {
                pipeline_id: 1002,
                status: "failed".to_string(),
            },
        );

        assert_eq!(app.root_pipelines()[0].status, "failed");
    }

    #[test]
    fn a_page_size_change_inside_a_descent_refetches_only_the_level_on_screen() {
        let mut app = descended_app();
        let before = app
            .pipeline_descent
            .begin_refetch()
            .expect("inside a descent");
        let tx = app.tx.clone();

        crate::handlers::refresh::change_page_size(&mut app, 50, &tx, &mut Effects::default());

        assert!(
            !app.pipeline_descent.accepts(before),
            "a refetch with the old page size is superseded"
        );
        assert!(!app.tab_fetches.is_loading(Tab::Pipelines));
    }

    #[test]
    fn a_failed_top_level_fetch_does_not_refetch_the_level_on_screen_every_tick() {
        let mut app = descended_app();
        app.config.refresh_interval_seconds = 60;
        let failed_at = std::time::Instant::now();
        let now = failed_at + std::time::Duration::from_secs(3600);
        app.last_list_refresh = now;
        app.last_attr_refresh = now;
        app.tab_fetches
            .fail(Tab::Pipelines, crate::tab_fetches::Kept::Rows, failed_at);

        let effects = update(&mut app, Event::Tick(now));

        assert_eq!(spawned(&effects), 0);
    }

    #[test]
    fn refresh_inside_a_descent_refetches_only_the_level_on_screen() {
        let mut app = descended_app();
        let before = app
            .pipeline_descent
            .begin_refetch()
            .expect("inside a descent");

        update(&mut app, press(KeyCode::F(5), KeyModifiers::NONE));
        update(
            &mut app,
            Event::ChildLevelFetched(before, Some(child_level("failed"))),
        );

        assert!(!app.tab_fetches.is_loading(Tab::Pipelines));
        assert_eq!(
            shown_status(&app),
            "running",
            "the refresh began a later refetch"
        );
    }

    #[test]
    fn a_refetched_level_shows_the_status_of_its_latest_refetch() {
        let mut app = descended_app();
        let earlier = app
            .pipeline_descent
            .begin_refetch()
            .expect("inside a descent");
        let latest = app
            .pipeline_descent
            .begin_refetch()
            .expect("inside a descent");

        update(
            &mut app,
            Event::ChildLevelFetched(latest, Some(child_level("failed"))),
        );
        update(
            &mut app,
            Event::ChildLevelFetched(earlier, Some(child_level("running"))),
        );

        assert_eq!(shown_status(&app), "failed");
    }

    #[test]
    fn a_level_reply_is_dropped_once_the_user_left_the_level() {
        let mut app = descended_app();
        let request = app
            .pipeline_descent
            .begin_refetch()
            .expect("inside a descent");
        app.ascend();
        app.descend_into(1002, child_level("running"));

        update(
            &mut app,
            Event::ChildLevelFetched(request, Some(child_level("failed"))),
        );

        assert_eq!(shown_status(&app), "running");
    }

    #[test]
    fn esc_shows_the_level_above_at_once_and_refetches_it_with_the_cursor_kept() {
        let _home = crate::config::isolate_home();
        let mut app = descended_app();
        app.detail_visible = false;

        update(&mut app, press(KeyCode::Esc, KeyModifiers::NONE));

        assert_eq!(app.nav_depth(), 0);
        assert_eq!(
            app.pipeline_descent
                .on_screen()
                .cursor_row()
                .map(|p| p.id()),
            Some(1002)
        );
        assert!(app.tab_fetches.is_loading(Tab::Pipelines));

        update(
            &mut app,
            Event::PipelinesFetched(vec![pipeline(1001, "success"), pipeline(1002, "failed")]),
        );

        let cursor = app
            .pipeline_descent
            .on_screen()
            .cursor_row()
            .expect("a highlighted pipeline");
        assert_eq!((cursor.id(), cursor.status.as_str()), (1002, "failed"));
    }

    #[test]
    fn a_top_level_reply_inside_a_descent_waits_for_esc_and_leaves_the_child_level_on_screen() {
        let _home = crate::config::isolate_home();
        let mut app = descended_app();
        app.detail_visible = false;

        update(
            &mut app,
            Event::PipelinesFetched(vec![pipeline(1002, "failed")]),
        );

        assert_eq!(app.pipeline_descent.on_screen().items()[0].id(), 2001);
        update(&mut app, press(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(shown_status(&app), "failed");
    }

    #[test]
    fn the_jobs_of_a_child_pipeline_refresh_on_the_list_interval() {
        let mut app = descended_app();
        app.pipeline_descent.on_screen_mut().select(&2001);
        app.open_pipeline_in_jobs_tab(2001);
        app.active_tab = Tab::Jobs;
        app.refresh_timer_tab = Tab::Jobs;
        app.config.refresh_interval_seconds = 1;
        let now = std::time::Instant::now();
        app.last_list_refresh = now - std::time::Duration::from_secs(2);

        update(&mut app, Event::Tick(now));

        assert!(app.tab_fetches.is_loading(Tab::Jobs));
        let opened = app
            .gitlab_client
            .as_ref()
            .and_then(|client| client.opened_pipeline.as_ref())
            .expect("an opened pipeline");
        assert_eq!((opened.id, opened.parents.clone()), (2001, vec![1002]));
    }

    #[test]
    fn a_child_from_another_project_is_acted_on_and_refetched_in_that_project() {
        let mut app = app_with_client();
        app.active_tab = Tab::Pipelines;
        app.pipeline_descent
            .on_screen_mut()
            .set_items(vec![pipeline(1002, "running")]);
        app.pipeline_descent.on_screen_mut().select(&1002);
        let bridges: Vec<crate::domain::pipelines::Bridge> =
            serde_json::from_value(serde_json::json!([{
                "id": 91, "status": "success", "name": "trigger:deploy",
                "downstream_pipeline": {
                    "id": 2001, "status": "running", "ref": "main", "sha": "f62a4b2",
                    "created_at": null, "updated_at": "2026-09-05T10:05:00.000Z",
                    "web_url": "https://gitlab.example.com/ops/deploy/-/pipelines/2001"
                }
            }]))
            .expect("bridges fixture");
        let opened = |pipeline_id, level| Event::PipelineOpened {
            pipeline_id,
            opening: crate::handlers::tabs::PipelineOpening::Descend,
            result: Ok(crate::handlers::tabs::PipelineContents::Downstream(level)),
        };

        update(
            &mut app,
            opened(1002, crate::domain::pipelines::bridges_to_level(bridges)),
        );
        app.pipeline_descent.on_screen_mut().select(&2001);
        assert_eq!(app.project_path_for_pipeline(2001), "ops/deploy");
        update(
            &mut app,
            opened(2001, crate::domain::pipelines::ChildLevel::default()),
        );

        assert_eq!(app.pipeline_descent.project(), Some("ops/deploy"));
    }

    #[test]
    fn a_mutation_inside_a_descent_refetches_the_level_on_screen_and_the_top_level() {
        let mut app = descended_app();
        let before = app
            .pipeline_descent
            .begin_refetch()
            .expect("inside a descent");

        update(
            &mut app,
            Event::CommandCompleted(Tab::Pipelines, Ok(CommandOutcome::Mutated)),
        );
        update(
            &mut app,
            Event::ChildLevelFetched(before, Some(child_level("failed"))),
        );

        assert!(
            app.tab_fetches.is_loading(Tab::Pipelines),
            "a pipeline the mutation started is in the top-level list"
        );
        assert_eq!(
            shown_status(&app),
            "running",
            "the mutation began a later refetch"
        );
    }

    #[test]
    fn a_top_level_reply_read_before_a_mutation_inside_a_descent_is_dropped() {
        let _guard = crate::config::lock_test_env();
        let home = tempfile::tempdir().unwrap();
        let _env = crate::config::EnvGuard::isolate_home(home.path());
        let mut app = descended_app();
        app.scope = crate::scope::Scope::Repository("descent/stale-reply".to_string());
        let stale = app
            .start_tab_fetch(Tab::Pipelines, app.tx.clone())
            .request();

        update(
            &mut app,
            Event::CommandCompleted(Tab::Pipelines, Ok(CommandOutcome::Mutated)),
        );
        update(
            &mut app,
            reply(
                Tab::Pipelines,
                stale,
                Event::PipelinesFetched(vec![pipeline(1002, "failed")]),
            ),
        );

        let saved: Vec<&str> = app
            .pipeline_descent
            .top()
            .iter()
            .map(|p| p.status.as_str())
            .collect();
        assert_eq!(saved, vec!["running"], "the mutation began a later request");
        assert!(
            crate::utils::cache::load_cache(app.scope.as_str())
                .data
                .pipelines
                .is_empty()
        );
        assert!(app.tab_fetches.is_loading(Tab::Pipelines));
    }

    #[test]
    fn esc_to_a_child_level_refetches_that_level() {
        let mut app = descended_app();
        app.detail_visible = false;
        let before_descending = app
            .pipeline_descent
            .begin_refetch()
            .expect("inside a descent");
        app.pipeline_descent.on_screen_mut().select(&2001);
        app.descend_into(
            2001,
            crate::domain::pipelines::ChildLevel {
                children: vec![pipeline(3001, "running")],
                pending: Vec::new(),
            },
        );

        update(&mut app, press(KeyCode::Esc, KeyModifiers::NONE));

        assert_eq!(app.nav_depth(), 1);
        assert_eq!(
            app.pipeline_descent
                .on_screen()
                .cursor_row()
                .map(|p| p.id()),
            Some(2001)
        );
        assert!(!app.tab_fetches.is_loading(Tab::Pipelines));
        update(
            &mut app,
            Event::ChildLevelFetched(before_descending, Some(child_level("failed"))),
        );
        assert_eq!(shown_status(&app), "running", "Esc began a later refetch");
    }

    fn finish_highlighted_watch(app: &mut App) {
        crate::handlers::pipeline_watch::toggle(app, 7);
        let interval = app.config.watch_interval();
        let polls: Vec<_> = app
            .pipeline_watches
            .take_due_polls(std::time::Instant::now(), interval)
            .map(|poll| poll.number)
            .collect();
        let [poll] = polls[..] else {
            panic!("expected one due poll, got {} polls", polls.len());
        };
        update(
            app,
            Event::WatchedPipelinePolled(crate::pipeline_watch::PollReply {
                pipeline_id: 7,
                poll,
                result: Ok("success".to_string()),
            }),
        );
    }

    fn mr_with_head(iid: u64, head: Option<(u64, &str)>) -> crate::domain::mr::MergeRequest {
        let head = head.map(|(id, status)| {
            serde_json::json!({ "id": id, "status": status, "ref": "main", "updated_at": "" })
        });
        serde_json::from_value(serde_json::json!({
            "iid": iid, "title": "alpha", "state": "opened", "updated_at": "",
            "author": { "username": "u" }, "target_branch": "main", "draft": false,
            "head_pipeline": head
        }))
        .expect("merge request fixture")
    }

    /// The Pipelines tab after a fetch that lists pipeline 7, highlighted.
    fn pipelines_tab_listing_7(status: &str) -> App {
        let mut app = app_with_client();
        app.active_tab = Tab::Pipelines;
        list_pipeline_7(&mut app, status);
        app
    }

    /// The Pipelines tab with pipeline 7 highlighted as the child of 1002.
    fn child_level_listing_7(status: &str) -> App {
        let mut app = app_with_client();
        app.active_tab = Tab::Pipelines;
        update(
            &mut app,
            Event::PipelinesFetched(vec![pipeline(1002, "running")]),
        );
        update(&mut app, opened_children(status));
        app
    }

    /// The MR list after a fetch in which pipeline 7 is the head pipeline of
    /// the highlighted MR.
    fn mr_list_with_head_7(status: &str) -> App {
        let mut app = app_with_client();
        app.active_tab = Tab::MergeRequests;
        list_mr_with_head_7(&mut app, status);
        app
    }

    fn level_with_7(status: &str) -> crate::domain::pipelines::ChildLevel {
        crate::domain::pipelines::ChildLevel {
            children: vec![pipeline(7, status)],
            pending: Vec::new(),
        }
    }

    fn opened_children(status: &str) -> Event {
        Event::PipelineOpened {
            pipeline_id: 1002,
            opening: crate::handlers::tabs::PipelineOpening::Descend,
            result: Ok(crate::handlers::tabs::PipelineContents::Downstream(
                level_with_7(status),
            )),
        }
    }

    fn list_pipeline_7(app: &mut App, status: &str) -> Vec<Effect> {
        update(app, Event::PipelinesFetched(vec![pipeline(7, status)]))
    }

    fn refetch_child_level(app: &mut App, status: &str) -> Vec<Effect> {
        let request = app
            .pipeline_descent
            .begin_refetch()
            .expect("inside a descent");
        update(
            app,
            Event::ChildLevelFetched(request, Some(level_with_7(status))),
        )
    }

    fn list_mr_with_head_7(app: &mut App, status: &str) -> Vec<Effect> {
        update(
            app,
            Event::MrsFetched(
                crate::domain::state_query::StateQuery::Open,
                vec![mr_with_head(1, Some((7, status)))],
            ),
        )
    }

    /// The request for the jobs of pipeline 7 that is in flight.
    fn request_for_7(app: &App) -> crate::pipeline_jobs::JobsRequest {
        app.pipeline_jobs
            .current_request(7)
            .expect("the jobs of pipeline 7 are on their way")
    }

    fn jobs_with_status(status: &str, ids: &[u64]) -> Vec<crate::domain::pipelines::Job> {
        let mut jobs = jobs(ids);
        for job in &mut jobs {
            job.status = status.to_string();
        }
        jobs
    }

    /// Answers the request in flight for the jobs of pipeline 7 with finished
    /// jobs.
    fn answer_jobs_of_7(app: &mut App, ids: &[u64]) -> Vec<Effect> {
        answer_jobs_of_7_with(app, "failed", ids)
    }

    fn answer_jobs_of_7_with(app: &mut App, status: &str, ids: &[u64]) -> Vec<Effect> {
        let request = request_for_7(app);
        let jobs = jobs_with_status(status, ids);
        update(app, Event::PipelineJobs(request, Some(jobs)))
    }

    fn fail_jobs_of_7(app: &mut App) -> Vec<Effect> {
        let request = request_for_7(app);
        update(app, Event::PipelineJobs(request, None))
    }

    fn jobs_of_7(app: &App) -> Option<Vec<u64>> {
        let jobs = app.pipeline_jobs.get(7)?;
        Some(jobs.iter().map(|job| job.id).collect())
    }

    /// An event that changes nothing and lets the preview prefetch run.
    fn any_key() -> Event {
        press(KeyCode::Null, KeyModifiers::NONE)
    }

    type Listing = fn(&str) -> App;
    type Refetch = fn(&mut App, &str) -> Vec<Effect>;

    #[rstest]
    #[case::pipelines(pipelines_tab_listing_7, list_pipeline_7)]
    #[case::child_level(child_level_listing_7, refetch_child_level)]
    #[case::merge_requests(mr_list_with_head_7, list_mr_with_head_7)]
    fn a_rerun_that_ends_like_the_run_before_it_shows_its_own_jobs(
        #[case] listing: Listing,
        #[case] refetch: Refetch,
    ) {
        let _home = crate::config::isolate_home();
        let mut app = listing("failed");
        let of_the_first_run = request_for_7(&app);
        refetch(&mut app, "running");
        let during_the_rerun = request_for_7(&app);

        assert_eq!(spawned(&refetch(&mut app, "failed")), 1);
        assert_eq!(jobs_of_7(&app), None);
        assert_eq!(spawned(&answer_jobs_of_7(&mut app, &[72])), 0);

        for late in [of_the_first_run, during_the_rerun] {
            let effects = update(&mut app, Event::PipelineJobs(late, Some(jobs(&[70]))));
            assert_eq!(spawned(&effects), 0);
            assert_eq!(jobs_of_7(&app), Some(vec![72]));
        }
    }

    #[rstest]
    #[case::pipelines(pipelines_tab_listing_7, list_pipeline_7)]
    #[case::child_level(child_level_listing_7, refetch_child_level)]
    #[case::merge_requests(mr_list_with_head_7, list_mr_with_head_7)]
    fn a_late_reply_of_the_earlier_run_does_not_stand_in_for_the_new_one(
        #[case] listing: Listing,
        #[case] refetch: Refetch,
    ) {
        let _home = crate::config::isolate_home();
        let mut app = listing("failed");
        let of_the_first_run = request_for_7(&app);
        refetch(&mut app, "running");
        refetch(&mut app, "failed");

        update(
            &mut app,
            Event::PipelineJobs(of_the_first_run, Some(jobs(&[70]))),
        );

        assert_eq!(jobs_of_7(&app), None);
        assert!(app.pipeline_jobs.is_requested(7));
    }

    #[rstest]
    #[case::pipelines(list_pipeline_7)]
    #[case::merge_requests(list_mr_with_head_7)]
    fn a_rerun_only_one_list_sees_while_no_row_is_highlighted_drops_the_earlier_runs_jobs(
        #[case] refetch: Refetch,
        #[values(Tab::Pipelines, Tab::MergeRequests)] shown_later: Tab,
    ) {
        let _home = crate::config::isolate_home();
        let mut app = pipelines_tab_listing_7("failed");
        list_mr_with_head_7(&mut app, "failed");
        answer_jobs_of_7(&mut app, &[70]);
        app.active_tab = Tab::Dashboard;

        refetch(&mut app, "running");
        refetch(&mut app, "failed");
        assert_eq!(jobs_of_7(&app), None);

        app.active_tab = shown_later;
        update(&mut app, any_key());
        answer_jobs_of_7(&mut app, &[71]);
        assert_eq!(jobs_of_7(&app), Some(vec![71]));
    }

    #[test]
    fn a_rerun_above_the_children_on_screen_drops_the_earlier_runs_jobs() {
        let _home = crate::config::isolate_home();
        let mut app = pipelines_tab_listing_7("failed");
        answer_jobs_of_7(&mut app, &[70]);
        app.descend_into(7, child_level("success"));

        list_pipeline_7(&mut app, "running");
        list_pipeline_7(&mut app, "failed");
        update(&mut app, press(KeyCode::Esc, KeyModifiers::NONE));

        assert_eq!(app.nav_depth(), 0);
        assert_eq!(jobs_of_7(&app), None);
        assert!(app.pipeline_jobs.is_requested(7));
    }

    #[test]
    fn lists_that_disagree_about_a_pipeline_set_off_no_further_fetches() {
        let _home = crate::config::isolate_home();
        let mut app = pipelines_tab_listing_7("failed");
        answer_jobs_of_7(&mut app, &[70]);
        list_mr_with_head_7(&mut app, "running");
        answer_jobs_of_7(&mut app, &[71]);

        for _ in 0..3 {
            for (tab, refetch, status) in [
                (Tab::Pipelines, list_pipeline_7 as Refetch, "failed"),
                (Tab::MergeRequests, list_mr_with_head_7, "running"),
            ] {
                app.active_tab = tab;
                assert_eq!(spawned(&update(&mut app, any_key())), 0);
                assert_eq!(spawned(&refetch(&mut app, status)), 0);
            }
        }
        assert_eq!(jobs_of_7(&app), Some(vec![71]));
    }

    #[rstest]
    #[case::mr_list_sees_the_rerun(
        (Tab::MergeRequests, list_mr_with_head_7 as Refetch),
        (Tab::Pipelines, list_pipeline_7 as Refetch)
    )]
    #[case::pipelines_tab_sees_the_rerun(
        (Tab::Pipelines, list_pipeline_7 as Refetch),
        (Tab::MergeRequests, list_mr_with_head_7 as Refetch)
    )]
    fn jobs_read_during_a_rerun_one_list_saw_do_not_stay_once_the_other_shows_it_failed(
        #[case] (seeing_tab, seeing): (Tab, Refetch),
        #[case] (other_tab, other): (Tab, Refetch),
    ) {
        let _home = crate::config::isolate_home();
        let mut app = pipelines_tab_listing_7("failed");
        list_mr_with_head_7(&mut app, "failed");
        answer_jobs_of_7(&mut app, &[70]);
        app.active_tab = seeing_tab;
        seeing(&mut app, "running");
        answer_jobs_of_7_with(&mut app, "running", &[71]);

        app.active_tab = other_tab;
        let effects = other(&mut app, "failed");

        assert_eq!((jobs_of_7(&app), spawned(&effects)), (None, 1));
        answer_jobs_of_7(&mut app, &[71]);
        assert_eq!(spawned(&other(&mut app, "failed")), 0);
        assert_eq!(jobs_of_7(&app), Some(vec![71]));
    }

    #[test]
    fn jobs_read_after_a_job_retry_and_esc_do_not_stay_once_the_rerun_failed() {
        let _home = crate::config::isolate_home();
        let mut app = pipelines_tab_listing_7("failed");
        let opened = open_pipeline_7(&mut app);
        update(&mut app, opened);
        assert_eq!(app.active_tab, Tab::Jobs);
        update(
            &mut app,
            Event::JobsChanged {
                pipeline_ids: vec![7],
            },
        );
        update(&mut app, press(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(app.active_tab, Tab::Pipelines);
        answer_jobs_of_7_with(&mut app, "running", &[71]);

        let effects = list_pipeline_7(&mut app, "failed");

        assert_eq!((jobs_of_7(&app), spawned(&effects)), (None, 1));
    }

    #[rstest]
    #[case::stuck("failed", &["running"], 1)]
    #[case::manual("success", &["manual"], 0)]
    #[case::skipped("failed", &["skipped"], 0)]
    #[case::behind_a_manual_job("manual", &["success", "manual", "created"], 0)]
    #[case::beside_a_manual_job("manual", &["manual", "scheduled"], 0)]
    #[case::read_before_the_first_job_began("manual", &["created", "created"], 1)]
    #[case::still_running("running", &["running"], 0)]
    fn a_list_refresh_asks_at_most_once_for_jobs_that_never_finish(
        #[case] pipeline_status: &str,
        #[case] job_statuses: &[&str],
        #[case] per_refresh: usize,
    ) {
        let _home = crate::config::isolate_home();
        let mut app = pipelines_tab_listing_7(pipeline_status);
        let answer = |app: &mut App| {
            let jobs = (70..)
                .zip(job_statuses)
                .flat_map(|(id, status)| jobs_with_status(status, &[id]))
                .collect();
            let request = request_for_7(app);
            update(app, Event::PipelineJobs(request, Some(jobs)))
        };
        answer(&mut app);

        for _ in 0..3 {
            let refreshed = list_pipeline_7(&mut app, pipeline_status);
            assert_eq!(spawned(&refreshed), per_refresh);
            if per_refresh > 0 {
                assert_eq!(spawned(&answer(&mut app)), 0);
            }
            assert_eq!(spawned(&update(&mut app, any_key())), 0);
        }
        assert!(jobs_of_7(&app).is_some());
    }

    #[rstest]
    #[case::pipelines(pipelines_tab_listing_7, list_pipeline_7)]
    #[case::child_level(child_level_listing_7, refetch_child_level)]
    #[case::merge_requests(mr_list_with_head_7, list_mr_with_head_7)]
    fn a_failed_prefetch_is_asked_again_only_after_a_list_refresh(
        #[case] listing: Listing,
        #[case] refetch: Refetch,
    ) {
        let _home = crate::config::isolate_home();
        let mut app = listing("failed");

        let after_the_failure = fail_jobs_of_7(&mut app);
        assert_eq!(spawned(&after_the_failure), 0, "the failed reply");
        assert_eq!(spawned(&update(&mut app, any_key())), 0);
        assert!(app.pipeline_jobs.has_failed(7));
        assert_eq!(jobs_of_7(&app), None, "not an empty job list");

        let after_the_refresh = refetch(&mut app, "failed");
        assert_eq!(spawned(&after_the_refresh), 1);
        answer_jobs_of_7(&mut app, &[70]);
        assert_eq!(jobs_of_7(&app), Some(vec![70]));
    }

    #[test]
    fn a_refresh_of_a_list_without_the_pipeline_does_not_ask_for_failed_jobs_again() {
        let _home = crate::config::isolate_home();
        let mut app = pipelines_tab_listing_7("failed");
        fail_jobs_of_7(&mut app);

        let effects = update(
            &mut app,
            Event::MrsFetched(
                crate::domain::state_query::StateQuery::Open,
                vec![mr_with_head(1, None)],
            ),
        );

        assert_eq!(spawned(&effects), 0);
        assert!(app.pipeline_jobs.has_failed(7));
    }

    #[test]
    fn a_failed_prefetch_leaves_the_disk_cache_and_the_jobs_tab_alone() {
        let _home = crate::config::isolate_home();
        let mut app = pipelines_tab_listing_7("failed");
        app.scope = crate::scope::Scope::Repository("failed/cache-test".to_string());
        app.active_pipeline_id = Some(7);
        app.jobs.set_items(jobs(&[70, 71]));
        app.active_tab = Tab::Jobs;

        fail_jobs_of_7(&mut app);
        list_mr_with_head_7(&mut app, "failed");

        let saved = crate::utils::cache::load_cache(app.scope.as_str());
        assert!(saved.data.pipeline_jobs.is_empty());
        let shown: Vec<u64> = app.jobs.items().iter().map(|job| job.id).collect();
        assert_eq!(shown, [70, 71]);
        assert!(!app.tab_fetches.is_loading(Tab::Jobs));
    }

    #[rstest]
    #[case::retry('r', KeyModifiers::NONE)]
    #[case::retry_failed_jobs('R', KeyModifiers::SHIFT)]
    fn retrying_a_running_pipeline_fetches_its_jobs_again(
        #[case] key: char,
        #[case] modifiers: KeyModifiers,
    ) {
        let _home = crate::config::isolate_home();
        let mut app = pipelines_tab_listing_7("running");
        answer_jobs_of_7(&mut app, &[70]);

        let pressed = update(&mut app, press(KeyCode::Char(key), modifiers));
        assert_eq!(spawned(&pressed), 1, "only the retry");
        let landed = update(
            &mut app,
            Event::JobsChanged {
                pipeline_ids: vec![7],
            },
        );

        assert_eq!((jobs_of_7(&app), spawned(&landed)), (None, 1));
        answer_jobs_of_7(&mut app, &[71]);
        list_pipeline_7(&mut app, "running");
        assert_eq!(jobs_of_7(&app), Some(vec![71]));
    }

    #[test]
    fn jobs_read_before_a_retry_landed_do_not_stay() {
        let _home = crate::config::isolate_home();
        let mut app = pipelines_tab_listing_7("running");
        let before_it_landed = request_for_7(&app);
        update(&mut app, press(KeyCode::Char('r'), KeyModifiers::NONE));

        update(
            &mut app,
            Event::JobsChanged {
                pipeline_ids: vec![7],
            },
        );
        update(
            &mut app,
            Event::PipelineJobs(before_it_landed, Some(jobs(&[70]))),
        );
        list_pipeline_7(&mut app, "running");

        assert_eq!(jobs_of_7(&app), None);
        assert!(app.pipeline_jobs.is_requested(7));
    }

    #[test]
    fn a_status_the_list_confirms_after_a_cancel_drops_the_jobs_read_before_it() {
        let _home = crate::config::isolate_home();
        let mut app = pipelines_tab_listing_7("running");
        answer_jobs_of_7(&mut app, &[70]);
        crate::handlers::tabs::flip_pipeline_statuses(&mut app, &[7], "canceled");

        list_pipeline_7(&mut app, "canceled");

        assert_eq!(jobs_of_7(&app), None);
        assert!(app.pipeline_jobs.is_requested(7));
    }

    #[rstest]
    fn entering_a_parent_again_fetches_the_jobs_of_an_unchanged_child_again(
        #[values(false, true)] is_fetch_in_flight: bool,
    ) {
        let _home = crate::config::isolate_home();
        let mut app = child_level_listing_7("failed");
        let before = request_for_7(&app);
        if !is_fetch_in_flight {
            answer_jobs_of_7(&mut app, &[70]);
        }
        assert!(app.ascend());

        update(&mut app, opened_children("failed"));
        update(&mut app, Event::PipelineJobs(before, Some(jobs(&[70]))));

        assert_eq!(jobs_of_7(&app), None);
        assert!(app.pipeline_jobs.is_requested(7));
    }

    #[test]
    fn a_highlighted_watched_pipeline_that_finished_refetches_its_jobs_at_once() {
        let _home = crate::config::isolate_home();
        let mut app = pipelines_tab_listing_7("running");
        let before_it_finished = request_for_7(&app);

        finish_highlighted_watch(&mut app);
        update(
            &mut app,
            Event::PipelineJobs(before_it_finished, Some(jobs(&[70]))),
        );

        assert_eq!(jobs_of_7(&app), None);
        assert!(app.pipeline_jobs.is_requested(7));
        answer_jobs_of_7(&mut app, &[71]);
        list_pipeline_7(&mut app, "success");
        assert_eq!(jobs_of_7(&app), Some(vec![71]), "the list says the same");
    }

    /// The list saw `success` before and after the rerun, so only the watch
    /// knows that a request in flight may have read the jobs during it.
    #[test]
    fn a_watched_rerun_that_ends_like_the_run_before_it_outdates_the_request_in_flight() {
        let _home = crate::config::isolate_home();
        let mut app = pipelines_tab_listing_7("success");
        crate::handlers::tabs::flip_pipeline_statuses(&mut app, &[7], "running");
        let during_the_rerun = request_for_7(&app);

        finish_highlighted_watch(&mut app);
        let read_mid_run = jobs_with_status("running", &[70]);
        update(
            &mut app,
            Event::PipelineJobs(during_the_rerun, Some(read_mid_run)),
        );

        assert_eq!(jobs_of_7(&app), None);
        assert!(app.pipeline_jobs.is_requested(7));
    }

    #[test]
    fn a_pipelines_refresh_keeps_the_jobs_of_an_mr_head_it_does_not_list() {
        let _home = crate::config::isolate_home();
        let mut app = mr_list_with_head_7("failed");
        answer_jobs_of_7(&mut app, &[70]);

        update(
            &mut app,
            Event::PipelinesFetched(vec![pipeline(8, "success")]),
        );
        assert_eq!(jobs_of_7(&app), Some(vec![70]));

        update(
            &mut app,
            Event::MrsFetched(
                crate::domain::state_query::StateQuery::Open,
                vec![mr_with_head(1, None)],
            ),
        );
        assert_eq!(jobs_of_7(&app), None);
    }

    /// glab-tui started again on the disk cache `app` left.
    fn restarted(app: &App) -> App {
        let mut restarted = app_with_client();
        restarted.active_tab = app.active_tab;
        restarted.scope = app.scope.clone();
        restarted.restore_cache(crate::utils::cache::load_cache(app.scope.as_str()));
        restarted
    }

    fn with_saved_jobs(listing: Listing) -> App {
        let mut app = listing("failed");
        app.scope = crate::scope::Scope::Repository("restart/cache-test".to_string());
        answer_jobs_of_7(&mut app, &[70]);
        app
    }

    #[rstest]
    #[case::same_status("failed", Some(vec![70]))]
    #[case::other_status("success", None)]
    fn saved_jobs_are_kept_while_the_list_shows_the_saved_status(
        #[values(pipelines_tab_listing_7 as Listing, mr_list_with_head_7 as Listing)]
        listing: Listing,
        #[values(list_pipeline_7 as Refetch, list_mr_with_head_7 as Refetch)]
        first_fetched: Refetch,
        #[case] status: &str,
        #[case] expected: Option<Vec<u64>>,
    ) {
        let _home = crate::config::isolate_home();
        let app = with_saved_jobs(listing);
        let mut restarted = restarted(&app);
        assert_eq!(jobs_of_7(&restarted), Some(vec![70]), "shown offline");

        first_fetched(&mut restarted, status);

        assert_eq!(jobs_of_7(&restarted), expected);
    }

    #[rstest]
    #[case::pipelines(pipelines_tab_listing_7, list_pipeline_7)]
    #[case::merge_requests(mr_list_with_head_7, list_mr_with_head_7)]
    fn a_rerun_that_ended_after_quitting_does_not_show_the_earlier_runs_jobs(
        #[case] listing: Listing,
        #[case] refetch: Refetch,
    ) {
        let _home = crate::config::isolate_home();
        let mut app = with_saved_jobs(listing);
        refetch(&mut app, "running");

        let mut restarted = restarted(&app);
        refetch(&mut restarted, "failed");

        assert_eq!(jobs_of_7(&restarted), None);
    }

    /// Opens pipeline 7 on its own jobs and returns the reply to it.
    fn open_pipeline_7(app: &mut App) -> Event {
        update(app, press(KeyCode::Enter, KeyModifiers::NONE));
        let request = app
            .tab_fetches
            .current_request(Tab::Jobs)
            .expect("opening the pipeline is a request");
        reply(
            Tab::Jobs,
            request,
            Event::PipelineOpened {
                pipeline_id: 7,
                opening: crate::handlers::tabs::PipelineOpening::Descend,
                result: Ok(crate::handlers::tabs::PipelineContents::Jobs(jobs(&[70]))),
            },
        )
    }

    #[test]
    fn opening_a_pipeline_caches_its_jobs_also_after_leaving_the_pipelines_tab() {
        let _home = crate::config::isolate_home();
        let mut app = pipelines_tab_listing_7("failed");
        let opened = open_pipeline_7(&mut app);
        app.active_tab = Tab::Issues;

        update(&mut app, opened);

        assert_eq!(app.active_tab, Tab::Issues);
        assert!(app.jobs.items().is_empty());
        assert_eq!(jobs_of_7(&app), Some(vec![70]));
    }

    #[test]
    fn an_opening_begun_before_the_status_changed_caches_no_jobs() {
        let _home = crate::config::isolate_home();
        let mut app = pipelines_tab_listing_7("failed");
        let opened = open_pipeline_7(&mut app);
        list_pipeline_7(&mut app, "running");
        list_pipeline_7(&mut app, "failed");

        update(&mut app, opened);

        assert_eq!(jobs_of_7(&app), None);
        assert!(app.pipeline_jobs.is_requested(7));
    }

    #[test]
    fn ctrl_e_in_a_text_input_hands_its_value_to_the_editor_and_takes_the_result_back() {
        let mut app = App::default();
        app.open_text_input(TextInput::new(
            " Page Size ",
            "30".to_string(),
            TextInputAction::EditPageSize,
        ));

        let effects = update(&mut app, press(KeyCode::Char('e'), KeyModifiers::CONTROL));

        let [Effect::Suspend(job)] = effects.as_slice() else {
            panic!("expected one editor handoff, got {effects:?}");
        };
        assert!(matches!(
            job.as_ref(),
            ForegroundJob::Edit { text, purpose: EditPurpose::TextInput, .. } if text == "30"
        ));

        update(
            &mut app,
            Event::EditorClosed {
                purpose: EditPurpose::TextInput,
                text: Some("50".to_string()),
            },
        );

        assert_eq!(app.text_input().map(|ti| ti.value()), Some("50"));
    }

    #[test]
    fn the_quit_key_asks_the_loop_to_stop() {
        let mut app = App::default();

        let effects = update(&mut app, press(KeyCode::Char('q'), KeyModifiers::NONE));

        assert!(matches!(effects.as_slice(), [Effect::Quit]));
    }

    #[test]
    fn keys_typed_into_a_dialog_field_reach_the_field_not_quit_or_help() {
        use crate::form::{Button, ButtonRow, ButtonTone, Form, Group, GroupKind, LineInput};
        let mut app = App::default();
        let mut dialog =
            crate::app::SubmitDialog::build(crate::app::ConfirmAction::RebaseMr(12), &app);
        dialog.form = Form::new(
            "Rebase",
            vec![Group::new(GroupKind::LineInput(LineInput::new(
                String::new(),
                None,
            )))],
            ButtonRow::new(
                Button::new("Rebase", ButtonTone::Positive),
                [],
                Button::new("Cancel", ButtonTone::Neutral),
            ),
        );
        app.open_submit_dialog(dialog);
        update(&mut app, press(KeyCode::Tab, KeyModifiers::NONE));
        assert!(app.is_capturing_text());

        let quit = update(&mut app, press(KeyCode::Char('q'), KeyModifiers::NONE));
        update(&mut app, press(KeyCode::Char('?'), KeyModifiers::NONE));

        assert!(quit.is_empty(), "{quit:?}");
        assert!(!app.show_help());
        let typed = app.submit_dialog().and_then(|dialog| {
            dialog
                .form
                .groups()
                .iter()
                .find_map(|group| match &group.kind {
                    GroupKind::LineInput(input) => Some(input.buffer.value().to_string()),
                    _ => None,
                })
        });
        assert_eq!(typed.as_deref(), Some("q?"));
    }

    #[test]
    fn q_in_the_diff_view_closes_the_diff_instead_of_quitting() {
        let mut app = with_open_diff(App::default());

        let effects = update(&mut app, press(KeyCode::Char('q'), KeyModifiers::NONE));

        assert!(!effects.iter().any(|effect| matches!(effect, Effect::Quit)));
        assert!(app.diff_view().is_none());
    }

    #[test]
    fn q_on_a_confirmation_dialog_keeps_it_open_instead_of_quitting() {
        let mut app = App::default();
        app.open_submit_dialog(crate::app::SubmitDialog::build(
            crate::app::ConfirmAction::MarkAllTodosRead,
            &app,
        ));

        let effects = update(&mut app, press(KeyCode::Char('q'), KeyModifiers::NONE));

        assert!(!effects.iter().any(|effect| matches!(effect, Effect::Quit)));
        assert!(app.submit_dialog().is_some());
    }

    #[test]
    fn only_esc_returns_from_a_project_narrowed_from_its_group_and_reloads_it() {
        let _home = crate::config::isolate_home();
        let group = crate::scope::Scope::Group("group".to_string());
        let project = crate::scope::Scope::Repository("group/project".to_string());
        let mut app = App::default();
        app.scope = group.clone();
        app.drill_into("group/project".to_string());

        update(&mut app, press(KeyCode::Backspace, KeyModifiers::NONE));
        assert_eq!(app.scope, project);

        let effects = update(&mut app, press(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(app.scope, group);
        assert!(app.tab_fetches.is_loading(app.active_tab));
        assert_eq!(spawned(&effects), 1, "the group's client is built again");
    }

    #[test]
    fn jumping_to_an_mrs_pipeline_drops_the_restored_filters_that_would_hide_it() {
        let _home = crate::config::isolate_home();
        let mut app = App::default();
        app.config.pipelines.column_filters =
            [("Status".to_string(), vec!["FAILED".to_string()])].into();
        app.reset_on_scope_change();
        app.active_tab = Tab::MergeRequests;
        app.mrs.set_items(vec![crate::domain::mr::MergeRequest {
            head_pipeline: Some(pipeline(7, "success")),
            ..merge_request(1)
        }]);
        app.sync_list_views();

        update(&mut app, press(KeyCode::Char('P'), KeyModifiers::SHIFT));
        update(
            &mut app,
            Event::PipelinesFetched(vec![pipeline(8, "failed"), pipeline(7, "success")]),
        );
        app.sync_list_views();

        assert_eq!(app.active_tab, Tab::Pipelines);
        let selected = app.pipeline_descent.on_screen().cursor_row();
        assert_eq!(selected.map(|pipeline| pipeline.id()), Some(7));
    }

    #[test]
    fn jumping_to_an_mrs_pipeline_leaves_a_child_pipeline_level() {
        let _home = crate::config::isolate_home();
        let mut app = App::default();
        app.pipeline_descent
            .on_screen_mut()
            .set_items(vec![pipeline(8, "failed")]);
        app.pipeline_descent.on_screen_mut().select(&8);
        app.descend_into(
            8,
            crate::domain::pipelines::ChildLevel {
                children: vec![pipeline(9, "failed")],
                pending: Vec::new(),
            },
        );
        assert_eq!(app.nav_depth(), 1);
        app.active_tab = Tab::MergeRequests;
        app.mrs.set_items(vec![crate::domain::mr::MergeRequest {
            head_pipeline: Some(pipeline(7, "success")),
            ..merge_request(1)
        }]);
        app.sync_list_views();

        update(&mut app, press(KeyCode::Char('P'), KeyModifiers::SHIFT));
        update(
            &mut app,
            Event::PipelinesFetched(vec![pipeline(8, "failed"), pipeline(7, "success")]),
        );
        app.sync_list_views();

        assert_eq!(app.nav_depth(), 0);
        let selected = app.pipeline_descent.on_screen().cursor_row();
        assert_eq!(selected.map(|pipeline| pipeline.id()), Some(7));
    }

    /// `P` on an MR whose head pipeline is 7, with `listed` in the root list
    /// and the cursor on pipeline 8.
    fn jump_to_pipeline_7(listed: &[u64]) -> App {
        let mut app = app_with_client();
        app.pipeline_descent
            .on_screen_mut()
            .set_items(listed.iter().map(|id| pipeline(*id, "failed")).collect());
        app.pipeline_descent.on_screen_mut().select(&8);
        app.active_tab = Tab::MergeRequests;
        app.mrs.set_items(vec![crate::domain::mr::MergeRequest {
            head_pipeline: Some(pipeline(7, "failed")),
            ..merge_request(1)
        }]);
        app.sync_list_views();

        update(&mut app, press(KeyCode::Char('P'), KeyModifiers::SHIFT));
        app
    }

    fn highlighted_pipeline(app: &App) -> Option<u64> {
        app.pipeline_descent
            .on_screen()
            .cursor_row()
            .map(|p| p.id())
    }

    #[test]
    fn jumping_to_a_listed_pipeline_highlights_it_before_the_refresh() {
        let _home = crate::config::isolate_home();
        let app = jump_to_pipeline_7(&[8, 7]);

        assert_eq!(highlighted_pipeline(&app), Some(7));
        assert_eq!(app.pipeline_descent.on_screen().cursor_pos(), Some(1));
        assert!(app.pipeline_jobs.is_requested(7), "its jobs are fetched");
    }

    #[test]
    fn a_failed_refresh_keeps_a_listed_jump_target_highlighted() {
        let _home = crate::config::isolate_home();
        let mut app = jump_to_pipeline_7(&[8, 7]);

        update(
            &mut app,
            Event::FetchFailed(Tab::Pipelines, "HTTP 502".to_string()),
        );

        assert_eq!(highlighted_pipeline(&app), Some(7));
    }

    #[test]
    fn a_refresh_leaves_the_cursor_where_the_user_moved_it_after_a_listed_jump() {
        let _home = crate::config::isolate_home();
        let mut app = jump_to_pipeline_7(&[8, 7]);

        update(&mut app, press(KeyCode::Char('k'), KeyModifiers::NONE));
        update(
            &mut app,
            Event::PipelinesFetched(vec![pipeline(8, "failed"), pipeline(7, "failed")]),
        );

        assert_eq!(highlighted_pipeline(&app), Some(8));
    }

    #[test]
    fn a_failed_refresh_drops_the_jump_to_an_unlisted_pipeline() {
        let _home = crate::config::isolate_home();
        let mut app = jump_to_pipeline_7(&[8]);

        update(
            &mut app,
            Event::FetchFailed(Tab::Pipelines, "HTTP 502".to_string()),
        );
        update(
            &mut app,
            Event::PipelinesFetched(vec![pipeline(8, "failed"), pipeline(7, "failed")]),
        );

        assert_eq!(highlighted_pipeline(&app), Some(8));
    }

    fn pipeline_on(id: u64, branch: &str) -> crate::domain::pipelines::Pipeline {
        serde_json::from_value(serde_json::json!({
            "id": id, "status": "failed", "ref": branch, "updated_at": "2026-01-01T00:00:00Z"
        }))
        .expect("pipeline fixture")
    }

    /// Jumps from an MR on branch `feature` that lists no head pipeline, with
    /// pipeline 7 of that branch in the root list and the child 9 of pipeline
    /// 8, on `child_branch`, on screen.
    fn jump_by_branch_from_a_child_level(child_branch: &str) -> App {
        let root = || vec![pipeline_on(8, "main"), pipeline_on(7, "feature")];
        let mut app = App::default();
        app.pipeline_descent.on_screen_mut().set_items(root());
        app.pipeline_descent.on_screen_mut().select(&8);
        app.descend_into(
            8,
            crate::domain::pipelines::ChildLevel {
                children: vec![pipeline_on(9, child_branch)],
                pending: Vec::new(),
            },
        );
        assert_eq!(app.nav_depth(), 1);
        app.active_tab = Tab::MergeRequests;
        app.mrs.set_items(vec![crate::domain::mr::MergeRequest {
            source_branch: "feature".to_string(),
            head_pipeline: None,
            ..merge_request(1)
        }]);
        app.sync_list_views();

        update(&mut app, press(KeyCode::Char('P'), KeyModifiers::SHIFT));
        update(&mut app, Event::PipelinesFetched(root()));
        app.sync_list_views();
        app
    }

    #[test]
    fn jumping_by_branch_finds_a_root_pipeline_from_a_child_level() {
        let _home = crate::config::isolate_home();
        let app = jump_by_branch_from_a_child_level("main");

        assert_eq!(app.nav_depth(), 0);
        let selected = app.pipeline_descent.on_screen().cursor_row();
        assert_eq!(selected.map(|pipeline| pipeline.id()), Some(7));
    }

    #[test]
    fn jumping_by_branch_ignores_a_child_pipeline_on_that_branch() {
        let _home = crate::config::isolate_home();
        let app = jump_by_branch_from_a_child_level("feature");

        assert_eq!(app.nav_depth(), 0);
        let selected = app.pipeline_descent.on_screen().cursor_row();
        assert_eq!(selected.map(|pipeline| pipeline.id()), Some(7));
    }

    fn app_with_searched_job_trace() -> App {
        let mut app = App::default();
        app.active_tab = Tab::Jobs;
        app.jobs.set_items(jobs(&[1]));
        app.jobs.select(&1);
        app.job_trace = Some(crate::ui::job_trace::JobTraceView::new(
            1,
            crate::domain::job_trace::JobTrace::from_read(b"error: boom\n", false),
        ));
        app.job_trace_search_query = "boom".to_string();
        app
    }

    #[test]
    fn esc_clears_the_job_trace_search_and_keeps_the_trace() {
        let mut app = app_with_searched_job_trace();

        update(&mut app, press(KeyCode::Esc, KeyModifiers::NONE));

        assert!(app.job_trace.is_some());
        assert_eq!(app.job_trace_search_query, "");
    }

    #[test]
    fn backspace_closes_the_job_trace_without_leaving_its_search_behind() {
        let mut app = app_with_searched_job_trace();

        update(&mut app, press(KeyCode::Backspace, KeyModifiers::NONE));

        assert!(app.job_trace.is_none());
        assert_eq!(app.job_trace_search_query, "");
    }

    fn pipeline(id: u64, status: &str) -> crate::domain::pipelines::Pipeline {
        serde_json::from_value(serde_json::json!({
            "id": id, "status": status, "ref": "main", "updated_at": "2026-01-01T00:00:00Z"
        }))
        .expect("pipeline fixture")
    }

    fn job(id: u64) -> crate::domain::pipelines::Job {
        serde_json::from_value(serde_json::json!({
            "id": id, "status": "running", "stage": "test", "name": format!("job-{id}")
        }))
        .expect("job fixture")
    }

    fn jobs(ids: &[u64]) -> Vec<crate::domain::pipelines::Job> {
        ids.iter().copied().map(job).collect()
    }

    fn open_log(job_id: u64) -> crate::ui::job_trace::JobTraceView {
        crate::ui::job_trace::JobTraceView::new(
            job_id,
            crate::domain::job_trace::JobTrace::from_read(b"line 1\n", false),
        )
    }

    /// The Jobs tab showing pipeline 7 with job 71 selected and its log open.
    fn jobs_tab_showing_pipeline_7() -> App {
        let mut app = app_with_client();
        app.active_tab = Tab::Jobs;
        app.active_pipeline_id = Some(7);
        app.jobs.set_items(jobs(&[70, 71]));
        app.jobs.select(&71);
        app.job_trace = Some(open_log(71));
        app
    }

    #[test]
    fn folding_a_stage_onto_another_job_closes_the_log_and_ends_follow_mode() {
        let mut app = jobs_tab_showing_pipeline_7();
        app.job_trace_follow = true;
        app.sync_list_views();

        update(&mut app, press(KeyCode::Char('z'), KeyModifiers::NONE));

        assert_eq!(app.selected_job().map(|job| job.id), Some(70));
        assert!(
            app.job_trace.is_none(),
            "job 71's log is not shown under job 70"
        );
        assert!(!app.job_trace_follow);
    }

    #[test]
    fn folding_every_stage_from_the_first_job_of_one_keeps_its_log() {
        let mut app = jobs_tab_showing_pipeline_7();
        app.jobs.select(&70);
        app.job_trace = Some(open_log(70));
        app.sync_list_views();

        update(&mut app, press(KeyCode::Char('Z'), KeyModifiers::SHIFT));

        assert_eq!(app.selected_job().map(|job| job.id), Some(70));
        assert!(app.job_trace.is_some());
    }

    #[test]
    fn the_preview_toggle_hides_the_jobs_preview_with_its_log_and_shows_it_again() {
        let mut app = jobs_tab_showing_pipeline_7();
        app.detail_visible = true;
        app.details_zoomed = true;
        app.job_trace_follow = true;

        update(&mut app, press(KeyCode::Char('i'), KeyModifiers::NONE));

        assert!(!app.detail_visible);
        assert!(!app.details_zoomed);
        assert!(app.job_trace.is_none(), "the log lives in the preview");
        assert!(!app.job_trace_follow);

        update(&mut app, press(KeyCode::Char('i'), KeyModifiers::NONE));

        assert!(app.detail_visible);
        assert_eq!(app.active_tab, Tab::Jobs);
    }

    #[test]
    fn a_refresh_of_the_shown_pipeline_keeps_the_selected_job_and_its_log() {
        let mut app = jobs_tab_showing_pipeline_7();

        update(&mut app, Event::JobsTabFetched(7, jobs(&[69, 70, 71])));

        assert_eq!(app.selected_job().map(|job| job.id), Some(71));
        assert!(app.job_trace.is_some());
    }

    #[test]
    fn a_refresh_after_which_a_filter_hides_the_selected_job_closes_its_log() {
        let mut app = jobs_tab_showing_pipeline_7();
        app.job_trace_follow = true;
        app.column_filters.insert(
            Tab::Jobs,
            std::collections::HashMap::from([(
                "Status".to_string(),
                std::collections::HashSet::from(["RUNNING".to_string()]),
            )]),
        );
        let mut finished = job(71);
        finished.status = "success".to_string();

        update(&mut app, Event::JobsTabFetched(7, vec![job(70), finished]));

        app.sync_list_views();
        assert_eq!(app.selected_job().map(|job| job.id), Some(70));
        assert!(app.job_trace.is_none());
        assert!(!app.job_trace_follow);
    }

    #[test]
    fn a_refresh_that_no_longer_lists_the_selected_job_closes_its_log() {
        let mut app = jobs_tab_showing_pipeline_7();

        update(&mut app, Event::JobsTabFetched(7, jobs(&[70])));

        app.sync_list_views();
        assert_eq!(app.selected_job().map(|job| job.id), Some(70));
        assert!(app.job_trace.is_none());
    }

    #[test]
    fn a_filter_preset_that_hides_the_selected_job_closes_its_log() {
        let mut app = jobs_tab_showing_pipeline_7();
        app.job_trace_follow = true;
        app.config.filter_presets.upsert(
            Tab::Jobs,
            crate::config::filter_presets::FilterPreset {
                name: "first".to_string(),
                search: "job-70".to_string(),
                ..Default::default()
            },
        );

        app.switch_to_filter_preset(Tab::Jobs, "first");

        assert_eq!(app.selected_job().map(|job| job.id), Some(70));
        assert!(app.job_trace.is_none());
        assert!(!app.job_trace_follow);
    }

    #[test]
    fn a_retried_job_stays_selected_under_its_new_id_and_its_old_log_closes() {
        let mut app = jobs_tab_showing_pipeline_7();
        let mut retry = job(72);
        retry.name = "job-71".to_string();

        update(&mut app, Event::JobsTabFetched(7, vec![job(70), retry]));

        assert_eq!(app.selected_job().map(|job| job.id), Some(72));
        assert!(app.job_trace.is_none());
    }

    fn receive_the_log_while_typing_a_search(app: &mut App) {
        app.job_trace = None;
        app.fetching_job_trace = Some(71);
        type_text(app, "/job-7");
        update(app, fetched_log(71, 0));
        assert!(app.job_trace.is_some());
        type_text(app, "0");
    }

    fn keep_only(app: &mut App, column: &str, value: &str) {
        app.open_selector(crate::app::Selector {
            title: String::new(),
            all_items: vec![value.to_string()],
            selected_items: [value.to_string()].into(),
            cursor_idx: 0,
            search_query: String::new(),
            is_filtering: false,
            is_loading: false,
            entity_iid: 0,
            entity_type: String::new(),
            purpose: crate::app::SelectorPurpose::ColumnFilter {
                tab: Tab::Jobs,
                column: column.to_string(),
                excluded: Default::default(),
            },
            multi_select: true,
            state: ratatui::widgets::ListState::default(),
            request: None,
        });
        update(app, press(KeyCode::Enter, KeyModifiers::NONE));
    }

    fn pick_a_column_filter(app: &mut App) {
        keep_only(app, "Name", "job-70");
    }

    fn retry_under_a_status_filter(app: &mut App) {
        let failed = |id| {
            let mut job = job(id);
            job.status = "failed".to_string();
            job
        };
        app.jobs.set_items(vec![failed(70), failed(71)]);
        app.jobs.select(&71);
        keep_only(app, "Status", "FAILED");
        assert!(app.job_trace.is_some());
        type_text(app, "r");
    }

    fn search_on_another_tab(app: &mut App) {
        app.switch_to_tab(Tab::Issues);
        type_text(app, "/job-70");
        update(app, press(KeyCode::Enter, KeyModifiers::NONE));
        app.switch_to_tab(Tab::Jobs);
        update(app, Event::Resize(80, 24));
    }

    fn search_from_a_github_log(app: &mut App) {
        app.gitlab_client = Some(crate::domain::client::GitlabClient {
            is_github: true,
            backend: crate::backend::create_backend(true),
            ..app_with_client().gitlab_client.unwrap()
        });
        type_text(app, "fjob-70");
    }

    #[rstest]
    #[case::search_from_a_github_log(search_from_a_github_log)]
    #[case::log_received_while_typing(receive_the_log_while_typing_a_search)]
    #[case::column_filter(pick_a_column_filter)]
    #[case::retry_under_a_status_filter(retry_under_a_status_filter)]
    #[case::search_on_another_tab(search_on_another_tab)]
    fn a_log_closes_once_another_job_is_highlighted(#[case] move_highlight: fn(&mut App)) {
        let mut app = jobs_tab_showing_pipeline_7();
        app.job_trace_follow = true;
        app.sync_list_views();

        move_highlight(&mut app);

        assert!(app.job_trace.is_none());
        assert!(!app.job_trace_follow);
        app.sync_list_views();
        assert_eq!(app.selected_job().map(|job| job.id), Some(70));
    }

    #[test]
    fn a_search_that_matches_no_job_closes_the_log_and_ends_follow_mode() {
        let mut app = jobs_tab_showing_pipeline_7();
        app.job_trace_follow = true;
        app.is_typing_search = true;

        type_text(&mut app, "nothing");

        assert!(app.selected_job().is_none());
        assert!(app.job_trace.is_none());
        assert!(!app.job_trace_follow);
    }

    #[test]
    fn a_refresh_after_which_a_filter_hides_every_job_closes_the_followed_log() {
        let mut app = jobs_tab_showing_pipeline_7();
        app.job_trace_follow = true;
        app.jobs.set_items(jobs(&[71]));
        keep_only(&mut app, "Status", "RUNNING");
        assert!(app.job_trace.is_some());
        let mut finished = job(71);
        finished.status = "success".to_string();

        update(&mut app, Event::JobsTabFetched(7, vec![finished]));

        assert!(app.selected_job().is_none());
        assert!(app.job_trace.is_none());
        assert!(!app.job_trace_follow);
    }

    #[test]
    fn moving_to_another_job_ends_a_follow_whose_log_is_not_open_yet() {
        let mut app = jobs_tab_showing_pipeline_7();
        app.job_trace = None;
        app.job_trace_follow = true;

        type_text(&mut app, "k");

        assert_eq!(app.selected_job().map(|job| job.id), Some(70));
        assert!(!app.job_trace_follow);
    }

    #[test]
    fn a_new_branch_pipeline_replaces_the_shown_one() {
        let mut app = jobs_tab_showing_pipeline_7();

        update(&mut app, Event::JobsTabFetched(8, jobs(&[80, 81])));

        assert_eq!(app.active_pipeline_id, Some(8));
        app.sync_list_views();
        assert_eq!(app.selected_job().map(|job| job.id), Some(80));
        assert!(app.job_trace.is_none());
    }

    #[test]
    fn the_jobs_header_shows_a_listed_pipeline_as_a_later_branch_lookup_read_it() {
        let mut app = jobs_tab_showing_pipeline_7();
        app.pipeline_descent
            .on_screen_mut()
            .set_items(vec![pipeline(7, "running")]);
        let mut looked_up = pipeline(7, "success");
        looked_up.updated_at = "2026-01-01T00:05:00Z".to_string();
        looked_up.duration_seconds = Some(300);

        update(&mut app, Event::JobsPipelineFetched(Box::new(looked_up)));

        let shown = app.active_pipeline().expect("pipeline 7 is known");
        assert_eq!(shown.status(), "success");
        assert_eq!(shown.duration_seconds(), Some(300));
    }

    #[test]
    fn the_jobs_header_completes_a_listed_pipeline_from_an_equally_recent_read() {
        let mut app = jobs_tab_showing_pipeline_7();
        app.pipeline_descent
            .on_screen_mut()
            .set_items(vec![pipeline(7, "success")]);
        let mut read = pipeline(7, "success");
        read.actor_login = "ana".to_string();
        read.duration_seconds = Some(252);

        update(&mut app, Event::JobsPipelineFetched(Box::new(read)));

        let shown = app.active_pipeline().expect("pipeline 7 is known");
        assert_eq!(shown.actor_login(), "ana");
        assert_eq!(shown.duration_seconds(), Some(252));
    }

    #[test]
    fn the_jobs_header_leaves_out_the_duration_an_equally_recent_read_had_in_another_status() {
        let mut app = jobs_tab_showing_pipeline_7();
        app.pipeline_descent
            .on_screen_mut()
            .set_items(vec![pipeline(7, "running")]);
        let mut read = pipeline(7, "success");
        read.duration_seconds = Some(252);

        update(&mut app, Event::JobsPipelineFetched(Box::new(read)));

        let shown = app.active_pipeline().expect("pipeline 7 is known");
        assert_eq!(shown.status(), "running");
        assert_eq!(shown.duration_seconds(), None);
    }

    #[test]
    fn the_jobs_header_keeps_a_listed_pipeline_newer_than_the_branch_lookup() {
        let mut app = jobs_tab_showing_pipeline_7();
        let mut listed = pipeline(7, "success");
        listed.updated_at = "2026-01-01T00:05:00Z".to_string();
        listed.duration_seconds = Some(300);
        app.pipeline_descent.on_screen_mut().set_items(vec![listed]);
        app.jobs_pipeline = Some(pipeline(7, "running"));

        let shown = app.active_pipeline().expect("pipeline 7 is known");
        assert_eq!(shown.status(), "success");
        assert_eq!(shown.duration_seconds(), Some(300));
    }

    fn failed(id: u64) -> crate::domain::pipelines::Job {
        let mut job = job(id);
        job.status = "failed".to_string();
        job
    }

    #[test]
    fn a_pipeline_with_failures_opens_on_its_first_failed_job() {
        let mut app = jobs_tab_showing_pipeline_7();

        update(
            &mut app,
            Event::JobsTabFetched(8, vec![job(80), failed(81), failed(82), job(83)]),
        );

        app.sync_list_views();
        assert_eq!(app.selected_job().map(|job| job.id), Some(81));
    }

    #[test]
    fn a_pipeline_opens_on_the_first_failed_job_the_search_leaves() {
        let mut app = jobs_tab_showing_pipeline_7();
        app.search_query = "deploy".to_string();
        let named = |id: u64, name: &str, status: &str| -> crate::domain::pipelines::Job {
            serde_json::from_value(serde_json::json!({
                "id": id, "status": status, "stage": "test", "name": name
            }))
            .expect("job fixture")
        };

        update(
            &mut app,
            Event::JobsTabFetched(
                8,
                vec![
                    named(80, "deploy-docs", "success"),
                    named(81, "lint", "failed"),
                    named(82, "deploy-app", "failed"),
                ],
            ),
        );

        app.sync_list_views();
        assert_eq!(app.selected_job().map(|job| job.id), Some(82));
    }

    #[test]
    fn a_pipeline_without_failures_opens_on_its_first_job() {
        let mut app = jobs_tab_showing_pipeline_7();

        update(&mut app, Event::JobsTabFetched(8, jobs(&[80, 81])));

        app.sync_list_views();
        assert_eq!(app.selected_job().map(|job| job.id), Some(80));
    }

    #[test]
    fn refreshing_the_shown_pipeline_does_not_move_the_cursor_to_a_failed_job() {
        let mut app = jobs_tab_showing_pipeline_7();

        update(
            &mut app,
            Event::JobsTabFetched(7, vec![failed(70), job(71)]),
        );

        app.sync_list_views();
        assert_eq!(app.selected_job().map(|job| job.id), Some(71));
    }

    #[test]
    fn opening_the_pipeline_already_listed_starts_the_tab_over_on_its_first_failed_job() {
        let mut app = jobs_tab_showing_pipeline_7();
        app.job_trace = None;

        app.open_pipeline_in_jobs_tab(7);
        update(
            &mut app,
            Event::JobsTabFetched(7, vec![job(70), failed(71)]),
        );
        app.sync_list_views();

        assert_eq!(app.selected_job().map(|job| job.id), Some(71));
        assert!(!app.jobs_opened_afresh);
    }

    #[test]
    fn a_refresh_after_opening_a_listed_pipeline_keeps_the_job_and_log_chosen_since() {
        let mut app = jobs_tab_showing_pipeline_7();
        app.active_tab = Tab::Pipelines;
        app.pipeline_descent
            .on_screen_mut()
            .set_items(vec![pipeline(9, "failed")]);
        update(
            &mut app,
            Event::PipelineOpened {
                pipeline_id: 9,
                opening: crate::handlers::tabs::PipelineOpening::OwnJobs,
                result: Ok(crate::handlers::tabs::PipelineContents::Jobs(vec![
                    failed(90),
                    job(91),
                ])),
            },
        );
        app.sync_list_views();
        app.jobs.select(&91);
        app.job_trace = Some(open_log(91));

        update(
            &mut app,
            Event::JobsTabFetched(9, vec![failed(90), job(91)]),
        );
        app.sync_list_views();

        assert_eq!(app.selected_job().map(|job| job.id), Some(91));
        assert!(app.job_trace.is_some());
    }

    #[test]
    fn a_new_pipeline_opens_with_every_stage_unfolded() {
        let mut app = jobs_tab_showing_pipeline_7();
        app.sync_list_views();
        app.jobs.toggle_all_groups();

        update(&mut app, Event::JobsTabFetched(8, jobs(&[80, 81])));

        app.sync_list_views();
        let listed: Vec<u64> = (0..2)
            .filter_map(|row| {
                app.jobs.select_visible_row(row);
                app.selected_job().map(|job| job.id)
            })
            .collect();
        assert_eq!(listed, [80, 81]);
    }

    #[test]
    fn a_fetched_log_tail_is_kept_only_for_the_highlighted_job() {
        let mut app = jobs_tab_showing_pipeline_7();
        app.job_trace = None;
        let tail = |job_id, request| Event::JobTailFetched {
            job_id,
            request,
            status: "running".to_string(),
            result: Ok(Box::new(
                crate::domain::job_trace::JobTrace::from_read(b"a\nb\n", false).tail(1),
            )),
        };
        app.fetching_job_tail = Some(70);
        app.job_tail_request = 1;

        update(&mut app, tail(70, 1));
        assert!(app.job_tail.is_none(), "job 70 is not the highlighted one");
        assert_eq!(app.fetching_job_tail, None);

        app.fetching_job_tail = Some(71);
        app.job_tail_request = 2;
        update(&mut app, tail(71, 2));
        let shown = app.job_tail.as_ref().expect("the highlighted job's tail");
        assert_eq!(shown.job_id, 71);
        assert_eq!(shown.outcome.as_ref().unwrap().total_lines, 2);
        assert_eq!(app.fetching_job_tail, None);
    }

    /// The Jobs tab previewing running job 71's tail `a`, `b`, read as tail
    /// read 1, with no log open.
    fn jobs_tab_previewing_job_71s_tail() -> (App, crate::domain::job_trace::JobTrace) {
        let mut app = jobs_tab_showing_pipeline_7();
        app.job_trace = None;
        app.job_tail_request = 1;
        let log = crate::domain::job_trace::JobTrace::from_read(b"a\nb\n", false);
        update(
            &mut app,
            Event::JobTailFetched {
                job_id: 71,
                request: 1,
                status: "running".to_string(),
                result: Ok(Box::new(log.tail(crate::fetch::JOB_TAIL_LINES))),
            },
        );
        (app, log)
    }

    fn shown_tail(app: &App) -> &str {
        app.job_tail
            .as_ref()
            .expect("the highlighted job's tail")
            .outcome
            .as_ref()
            .expect("a tail, not an error")
            .view
            .trace()
            .text()
    }

    #[test]
    fn what_a_running_jobs_log_gained_is_appended_to_its_tail() {
        let (mut app, log) = jobs_tab_previewing_job_71s_tail();
        app.fetching_job_tail = Some(71);
        app.job_tail_request = 2;

        update(
            &mut app,
            Event::JobTailFollowed {
                job_id: 71,
                request: 2,
                result: Ok(log.cursor().append_update(b"c\n".to_vec(), false)),
            },
        );

        assert_eq!(shown_tail(&app), "a\nb\nc\n");
        let shown = app.job_tail.as_ref().unwrap().outcome.as_ref().unwrap();
        assert_eq!(shown.total_lines, 3);
        assert_eq!(app.fetching_job_tail, None);
    }

    #[test]
    fn an_older_tail_read_that_failed_never_replaces_the_newer_one() {
        for stale_first in [true, false] {
            let (mut app, log) = jobs_tab_previewing_job_71s_tail();
            app.fetching_job_tail = Some(71);
            app.job_tail_request = 4;
            let stale = Event::JobTailFollowed {
                job_id: 71,
                request: 2,
                result: Err("HTTP 502".to_string()),
            };
            let current = Event::JobTailFollowed {
                job_id: 71,
                request: 4,
                result: Ok(log.cursor().append_update(b"c\n".to_vec(), false)),
            };

            if stale_first {
                update(&mut app, stale);
                assert_eq!(app.fetching_job_tail, Some(71), "read 4 is in flight");
                update(&mut app, current);
            } else {
                update(&mut app, current);
                update(&mut app, stale);
            }

            assert_eq!(
                shown_tail(&app),
                "a\nb\nc\n",
                "stale reply first: {stale_first}"
            );
            assert_eq!(app.fetching_job_tail, None);
        }
    }

    #[test]
    fn a_pipeline_picked_on_the_jobs_tab_replaces_the_opened_one() {
        let mut app = jobs_tab_showing_pipeline_7();
        if let Some(client) = app.gitlab_client.as_mut() {
            client.opened_pipeline = Some(Box::new(crate::domain::client::OpenedPipeline {
                id: 7,
                project: "group/project".to_string(),
                parents: Vec::new(),
            }));
        }
        update(&mut app, press(KeyCode::F(5), KeyModifiers::NONE));
        let refresh = app
            .tab_fetches
            .current_request(Tab::Jobs)
            .expect("the refresh is a request");
        app.open_selector(crate::app::Selector {
            title: " Select Pipeline ".to_string(),
            all_items: vec!["#9 — main".to_string()],
            selected_items: Default::default(),
            cursor_idx: 0,
            search_query: String::new(),
            is_filtering: false,
            is_loading: false,
            entity_iid: 0,
            entity_type: String::new(),
            purpose: crate::app::SelectorPurpose::PipelineSelect,
            multi_select: false,
            state: ratatui::widgets::ListState::default(),
            request: None,
        });

        update(&mut app, press(KeyCode::Enter, KeyModifiers::NONE));
        let pick = app
            .tab_fetches
            .current_request(Tab::Jobs)
            .expect("the pick is a request");
        update(
            &mut app,
            reply(Tab::Jobs, refresh, Event::JobsTabFetched(7, jobs(&[72]))),
        );
        update(
            &mut app,
            reply(Tab::Jobs, pick, Event::JobsTabFetched(9, jobs(&[90]))),
        );

        let opened = app
            .gitlab_client
            .as_ref()
            .and_then(|client| client.opened_pipeline.as_ref())
            .map(|pipeline| pipeline.id);
        assert_eq!(opened, Some(9));
        assert_eq!(app.active_pipeline_id, Some(9));
        app.sync_list_views();
        assert_eq!(app.selected_job().map(|job| job.id), Some(90));
    }

    #[test]
    fn a_retried_job_is_found_in_its_own_stage() {
        let mut app = jobs_tab_showing_pipeline_7();
        let in_stage = |id, name: &str, stage: &str| {
            let mut job = job(id);
            job.name = name.to_string();
            job.stage = stage.to_string();
            job
        };
        app.jobs.set_items(vec![
            in_stage(70, "deploy", "staging"),
            in_stage(71, "deploy", "production"),
        ]);
        app.jobs.select(&71);

        update(
            &mut app,
            Event::JobsTabFetched(
                7,
                vec![
                    in_stage(70, "deploy", "staging"),
                    in_stage(72, "deploy", "production"),
                ],
            ),
        );

        assert_eq!(app.selected_job().map(|job| job.id), Some(72));
    }

    #[test]
    fn opening_a_pipeline_without_jobs_of_its_own_leaves_the_jobs_tab_alone() {
        let mut app = jobs_tab_showing_pipeline_7();
        app.active_tab = Tab::Pipelines;
        app.pipeline_descent.on_screen_mut().set_items(vec![
            serde_json::from_str(
                r#"{"id": 9, "status": "running", "ref": "main", "updated_at": "2026-01-01T00:00:00Z"}"#,
            )
            .expect("pipeline fixture"),
        ]);

        update(
            &mut app,
            Event::PipelineOpened {
                pipeline_id: 9,
                opening: crate::handlers::tabs::PipelineOpening::OwnJobs,
                result: Ok(crate::handlers::tabs::PipelineContents::Jobs(Vec::new())),
            },
        );

        let opened = app
            .gitlab_client
            .as_ref()
            .and_then(|client| client.opened_pipeline.as_ref());
        assert!(opened.is_none());
        assert_eq!(app.active_pipeline_id, Some(7));
        assert_eq!(app.selected_job().map(|job| job.id), Some(71));
    }

    #[test]
    fn jumping_from_an_mr_to_its_pipelines_ends_select_mode() {
        let mut app = app_with_client();
        app.active_tab = Tab::Pipelines;
        app.pipeline_descent
            .on_screen_mut()
            .set_items((1..=4).map(|id| pipeline(id, "failed")).collect::<Vec<_>>());
        app.mrs.set_items(vec![
            serde_json::from_value(serde_json::json!({
                "iid": 3, "title": "MR 3", "state": "opened",
                "updated_at": "2026-01-01T00:00:00Z", "author": { "username": "alice" },
                "target_branch": "main", "draft": false, "project_path": "acme/app",
            }))
            .expect("merge request fixture"),
        ]);
        app.sync_list_views();
        update(&mut app, press(KeyCode::Char('v'), KeyModifiers::NONE));
        assert_eq!(app.selected_pipelines.len(), 1);
        app.switch_to_tab(Tab::MergeRequests);

        update(&mut app, press(KeyCode::Char('v'), KeyModifiers::NONE));
        assert_eq!(app.selected_mrs.len(), 1);
        update(&mut app, press(KeyCode::Char('P'), KeyModifiers::SHIFT));
        update(&mut app, press(KeyCode::Char('j'), KeyModifiers::NONE));

        assert_eq!(app.active_tab, Tab::Pipelines);
        assert!(!app.select_mode);
        assert!(app.selected_mrs.is_empty());
        assert!(app.selected_pipelines.is_empty());
    }

    fn opened_pipeline_id(app: &App) -> Option<u64> {
        app.gitlab_client
            .as_ref()
            .and_then(|client| client.opened_pipeline.as_ref())
            .map(|pipeline| pipeline.id)
    }

    #[test]
    fn esc_back_to_the_pipelines_tab_ends_the_opened_pipeline() {
        let mut app = jobs_tab_showing_pipeline_7();
        app.open_pipeline_in_jobs_tab(7);
        app.tab_fetches.succeed(Tab::Jobs);
        app.job_trace = None;
        app.detail_visible = false;
        app.details_zoomed = false;

        update(&mut app, press(KeyCode::Esc, KeyModifiers::NONE));

        assert_eq!(app.active_tab, Tab::Pipelines);
        assert_eq!(opened_pipeline_id(&app), None);
        assert!(
            !app.tab_fetches.is_refreshed(Tab::Jobs),
            "the jobs still listed belong to the pipeline that was open"
        );
    }

    /// The Jobs tab showing opened pipeline 7, left with `Esc` while a
    /// refresh of it is in flight. Returns the refresh's request.
    fn pipeline_7_closed_while_its_refresh_runs() -> (App, crate::tab_fetches::RequestId) {
        let mut app = jobs_tab_showing_pipeline_7();
        app.open_pipeline_in_jobs_tab(7);
        app.tab_fetches.succeed(Tab::Jobs);
        app.job_trace = None;
        app.detail_visible = false;
        app.details_zoomed = false;
        update(&mut app, press(KeyCode::F(5), KeyModifiers::NONE));
        let refresh = app
            .tab_fetches
            .current_request(Tab::Jobs)
            .expect("the refresh is a request");
        update(&mut app, press(KeyCode::Esc, KeyModifiers::NONE));
        (app, refresh)
    }

    #[test]
    fn a_reply_for_a_pipeline_closed_meanwhile_changes_nothing() {
        let (mut app, refresh) = pipeline_7_closed_while_its_refresh_runs();

        update(
            &mut app,
            reply(Tab::Jobs, refresh, Event::JobsTabFetched(7, jobs(&[72]))),
        );

        assert!(
            !app.tab_fetches.is_loaded(Tab::Jobs),
            "the next visit fetches the branch pipeline"
        );
        assert!(!app.tab_fetches.is_refreshed(Tab::Jobs));
        let shown: Vec<u64> = app.jobs.items().iter().map(|job| job.id).collect();
        assert_eq!(shown, vec![70, 71]);
    }

    #[test]
    fn returning_to_the_jobs_tab_after_esc_fetches_the_branch_pipeline() {
        let (mut app, _) = pipeline_7_closed_while_its_refresh_runs();
        assert!(!app.tab_fetches.is_loading(Tab::Jobs));

        app.active_tab = Tab::Jobs;
        let effects = update(&mut app, press(KeyCode::F(5), KeyModifiers::NONE));

        assert!(app.tab_fetches.is_loading(Tab::Jobs));
        assert!(
            effects
                .iter()
                .any(|effect| matches!(effect, Effect::Spawn(_)))
        );
    }

    #[test]
    fn refreshing_a_tab_the_scope_cannot_list_leaves_no_loading_mark() {
        let mut app = app_with_client();
        app.scope = crate::scope::Scope::Group("grp".to_string());
        app.active_tab = Tab::Branches;

        update(&mut app, press(KeyCode::F(5), KeyModifiers::NONE));

        assert!(!app.tab_fetches.is_loading(Tab::Branches));
    }

    #[test]
    fn a_branch_reply_dropped_after_opening_a_pipeline_leaves_the_tab_refreshable() {
        let (mut app, branch) = pipelines_tab_while_a_branch_jobs_fetch_runs();
        update(&mut app, press(KeyCode::Enter, KeyModifiers::NONE));
        let opening = app
            .tab_fetches
            .current_request(Tab::Jobs)
            .expect("opening the pipeline is a request");
        update(
            &mut app,
            reply(
                Tab::Jobs,
                opening,
                Event::PipelineOpened {
                    pipeline_id: 7,
                    opening: crate::handlers::tabs::PipelineOpening::Descend,
                    result: Ok(crate::handlers::tabs::PipelineContents::Jobs(jobs(&[70]))),
                },
            ),
        );

        update(
            &mut app,
            reply(Tab::Jobs, branch, Event::JobsTabFetched(3, jobs(&[30]))),
        );
        assert!(!app.tab_fetches.is_loading(Tab::Jobs));
        let effects = update(&mut app, press(KeyCode::F(5), KeyModifiers::NONE));

        assert!(
            effects
                .iter()
                .any(|effect| matches!(effect, Effect::Spawn(_)))
        );
        app.sync_list_views();
        assert_eq!(app.selected_job().map(|job| job.id), Some(70));
    }

    #[test]
    fn the_jobs_tab_title_names_the_opened_pipeline_and_its_descent() {
        let mut app = app_with_client();
        app.pipeline_descent
            .on_screen_mut()
            .set_items(vec![pipeline(1002, "running")]);
        assert_eq!(
            app.jobs_breadcrumb(),
            "",
            "the branch pipeline needs no path"
        );

        app.descend_into(
            1002,
            crate::domain::pipelines::ChildLevel {
                children: vec![pipeline(2001, "running")],
                pending: Vec::new(),
            },
        );
        app.open_pipeline_in_jobs_tab(2001);

        assert_eq!(app.jobs_breadcrumb(), "#1002 › #2001");
    }

    #[test]
    fn a_pipelines_tab_preview_leaves_the_jobs_tab_rows_alone() {
        let _home = crate::config::isolate_home();
        let mut app = jobs_tab_showing_pipeline_7();
        app.open_pipeline_in_jobs_tab(7);
        app.active_tab = Tab::Pipelines;
        app.pipeline_descent.on_screen_mut().set_items(vec![
            serde_json::from_str(
                r#"{"id": 9, "status": "running", "ref": "main", "updated_at": "2026-01-01T00:00:00Z"}"#,
            )
            .expect("pipeline fixture"),
        ]);
        let id = app.pipeline_descent.on_screen().items()[0].id();
        app.pipeline_descent.on_screen_mut().select(&id);

        let request = app.pipeline_jobs.request_missing(9).expect("not loaded");
        update(&mut app, Event::PipelineJobs(request, Some(jobs(&[90]))));

        let shown: Vec<u64> = app.jobs.items().iter().map(|job| job.id).collect();
        assert_eq!(shown, vec![70, 71]);
        assert!(app.pipeline_jobs.get(9).is_some());
    }

    #[test]
    fn a_preview_of_the_opened_pipeline_leaves_the_jobs_tab_rows_alone() {
        let _home = crate::config::isolate_home();
        let mut app = jobs_tab_showing_pipeline_7();
        list_pipeline_7(&mut app, "running");
        app.pipeline_jobs.request_missing(7);

        answer_jobs_of_7(&mut app, &[]);

        let shown: Vec<u64> = app.jobs.items().iter().map(|job| job.id).collect();
        assert_eq!(shown, vec![70, 71]);
    }

    #[test]
    fn a_job_action_makes_a_jobs_reply_read_before_it_outdated() {
        let _home = crate::config::isolate_home();
        let mut app = jobs_tab_showing_pipeline_7();
        list_pipeline_7(&mut app, "running");
        app.pipeline_jobs.request_missing(7);
        let before_the_action = request_for_7(&app);

        update(
            &mut app,
            Event::JobsChanged {
                pipeline_ids: vec![7],
            },
        );
        update(
            &mut app,
            Event::PipelineJobs(before_the_action, Some(jobs(&[70]))),
        );

        assert_eq!(jobs_of_7(&app), None);
    }

    #[test]
    fn esc_on_the_pipelines_tab_leaves_the_jobs_tab_rows_and_log_alone() {
        let mut app = jobs_tab_showing_pipeline_7();
        app.active_tab = Tab::Pipelines;
        app.detail_visible = true;
        app.details_zoomed = true;

        update(&mut app, press(KeyCode::Esc, KeyModifiers::NONE));
        update(&mut app, press(KeyCode::Esc, KeyModifiers::NONE));
        update(&mut app, press(KeyCode::Esc, KeyModifiers::NONE));

        let shown: Vec<u64> = app.jobs.items().iter().map(|job| job.id).collect();
        assert_eq!(shown, vec![70, 71]);
        assert_eq!(app.selected_job().map(|job| job.id), Some(71));
        assert!(app.job_trace.is_some());
    }

    #[test]
    fn a_job_log_arriving_on_the_pipelines_tab_is_not_shown_there() {
        let mut app = jobs_tab_showing_pipeline_7();
        app.job_trace = None;
        app.fetching_job_trace = Some(71);
        app.active_tab = Tab::Pipelines;

        update(&mut app, fetched_log(71, 0));

        assert!(app.job_trace.is_none());
        assert!(!app.details_zoomed);
        assert_eq!(app.fetching_job_trace, None);
    }

    fn fetched_log(job_id: u64, request: u64) -> Event {
        Event::JobTraceFetched {
            job_id,
            request,
            result: Ok(crate::domain::job_trace::JobTrace::from_read(
                b"line 1\n",
                false,
            )),
        }
    }

    #[test]
    fn a_job_log_hidden_while_loading_stays_hidden_and_opens_when_asked_again() {
        let mut app = jobs_tab_showing_pipeline_7();
        app.job_trace = None;
        app.detail_visible = true;

        update(&mut app, press(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.fetching_job_trace, Some(71));
        update(&mut app, press(KeyCode::Char('i'), KeyModifiers::NONE));
        update(&mut app, fetched_log(71, 1));

        assert!(!app.detail_visible);
        assert!(!app.details_zoomed);
        assert!(app.job_trace.is_none());

        update(&mut app, press(KeyCode::Char('i'), KeyModifiers::NONE));
        update(&mut app, press(KeyCode::Enter, KeyModifiers::NONE));
        update(&mut app, fetched_log(71, 2));

        assert!(app.job_trace.is_some(), "a later open still shows the log");
    }

    #[test]
    fn a_job_log_cancelled_with_esc_while_loading_stays_closed() {
        let mut app = jobs_tab_showing_pipeline_7();
        app.job_trace = None;
        app.detail_visible = true;

        update(&mut app, press(KeyCode::Enter, KeyModifiers::NONE));
        update(&mut app, press(KeyCode::Esc, KeyModifiers::NONE));
        update(&mut app, fetched_log(71, 1));

        assert_eq!(app.active_tab, Tab::Jobs);
        assert!(app.job_trace.is_none());
        assert!(!app.details_zoomed);
    }

    #[test]
    fn only_the_log_of_the_job_asked_last_opens() {
        let mut app = jobs_tab_showing_pipeline_7();
        app.job_trace = None;
        app.detail_visible = true;
        app.sync_list_views();

        update(&mut app, press(KeyCode::Enter, KeyModifiers::NONE));
        update(&mut app, press(KeyCode::Char('k'), KeyModifiers::NONE));
        assert_eq!(app.selected_job().map(|job| job.id), Some(70));
        update(&mut app, press(KeyCode::Enter, KeyModifiers::NONE));
        update(&mut app, fetched_log(71, 1));

        assert!(
            app.job_trace.is_none(),
            "job 71's log is not shown under job 70"
        );
        assert_eq!(app.fetching_job_trace, Some(70));

        update(&mut app, fetched_log(70, 2));

        assert!(app.job_trace.is_some());
    }

    #[test]
    fn a_log_reply_from_before_esc_does_not_replace_the_log_asked_again() {
        let mut app = jobs_tab_showing_pipeline_7();
        app.job_trace = None;
        app.detail_visible = true;

        update(&mut app, press(KeyCode::Enter, KeyModifiers::NONE));
        update(&mut app, press(KeyCode::Esc, KeyModifiers::NONE));
        update(&mut app, press(KeyCode::Enter, KeyModifiers::NONE));
        update(
            &mut app,
            Event::JobTraceFetched {
                job_id: 71,
                request: 1,
                result: Err("first request failed".to_string()),
            },
        );
        update(&mut app, fetched_log(71, 2));

        assert!(app.job_trace.is_some());
    }

    /// The Jobs tab with job 71's log open and followed, shown beside the
    /// job list.
    fn jobs_tab_following_job_71() -> App {
        let mut app = jobs_tab_showing_pipeline_7();
        app.job_trace_follow = true;
        app.detail_visible = true;
        app.details_zoomed = false;
        app
    }

    #[test]
    fn esc_on_the_zoomed_job_log_closes_it_and_ends_follow_mode() {
        let mut app = jobs_tab_following_job_71();
        app.details_zoomed = true;

        update(&mut app, press(KeyCode::Esc, KeyModifiers::NONE));

        assert!(app.job_trace.is_none());
        assert!(!app.job_trace_follow, "the next log opens unfollowed");
    }

    #[test]
    fn esc_on_the_jobs_tab_with_the_detail_pane_hidden_closes_the_log_and_ends_follow_mode() {
        let mut app = jobs_tab_following_job_71();
        app.detail_visible = false;
        app.detail_scroll_to_bottom = true;
        app.job_trace_scroll_to_line = Some(3);

        update(&mut app, press(KeyCode::Esc, KeyModifiers::NONE));

        assert!(app.job_trace.is_none());
        assert!(!app.job_trace_follow, "the next log opens unfollowed");
        assert!(
            !app.detail_scroll_to_bottom,
            "the next pane opens at its top"
        );
        assert_eq!(
            app.job_trace_scroll_to_line, None,
            "the next log does not jump to a line of this one"
        );
    }

    #[test]
    fn a_refresh_that_retried_the_followed_job_ends_follow_mode() {
        let mut app = jobs_tab_following_job_71();
        let mut retry = job(72);
        retry.name = "job-71".to_string();

        update(&mut app, Event::JobsTabFetched(7, vec![job(70), retry]));

        assert!(app.job_trace.is_none());
        assert!(!app.job_trace_follow, "the next log opens unfollowed");
    }

    #[test]
    fn a_new_branch_pipeline_ends_follow_mode_of_the_replaced_log() {
        let mut app = jobs_tab_following_job_71();

        update(&mut app, Event::JobsTabFetched(8, jobs(&[80, 81])));

        assert!(app.job_trace.is_none());
        assert!(!app.job_trace_follow, "the next log opens unfollowed");
    }

    #[test]
    fn opening_a_pipeline_ends_follow_mode_of_the_replaced_log() {
        let mut app = jobs_tab_following_job_71();
        app.active_tab = Tab::Pipelines;
        app.pipeline_descent.on_screen_mut().set_items(vec![
            serde_json::from_str(
                r#"{"id": 9, "status": "running", "ref": "main", "updated_at": "2026-01-01T00:00:00Z"}"#,
            )
            .expect("pipeline fixture"),
        ]);
        let id = app.pipeline_descent.on_screen().items()[0].id();
        app.pipeline_descent.on_screen_mut().select(&id);

        update(
            &mut app,
            Event::PipelineOpened {
                pipeline_id: 9,
                opening: crate::handlers::tabs::PipelineOpening::Descend,
                result: Ok(crate::handlers::tabs::PipelineContents::Jobs(jobs(&[90]))),
            },
        );

        assert!(app.job_trace.is_none());
        assert!(!app.job_trace_follow, "the next log opens unfollowed");
    }

    fn dashboard_with_failing_issues() -> App {
        let mut app = app_with_client();
        app.config.dashboard.enabled = true;
        app.scope = crate::scope::Scope::Repository("group/project".to_string());
        app.active_tab = Tab::Dashboard;
        update(
            &mut app,
            Event::FetchFailed(Tab::Issues, "issues are disabled".to_string()),
        );
        app.show_error("newer error".to_string());
        app
    }

    #[test]
    fn a_dashboard_card_counts_rows_a_later_failed_refresh_kept() {
        let mut app = dashboard_with_failing_issues();
        update(&mut app, Event::IssueFetched(1, Ok(Box::new(issue(1)))));

        update(
            &mut app,
            Event::FetchFailed(Tab::Issues, "HTTP 502".to_string()),
        );

        assert_eq!(app.tab_fetches.failure_reason(Tab::Issues), None);
        assert_eq!(
            app.tab_fetches.stale(Tab::Issues),
            Some(crate::app::StaleData::RefreshFailed)
        );
    }

    fn toast_text(app: &App) -> Option<&str> {
        app.toast_notice().map(|notice| notice.text())
    }

    fn issue(iid: u64) -> crate::domain::issues::Issue {
        serde_json::from_value(serde_json::json!({
            "iid": iid,
            "title": format!("Issue {iid}"),
            "state": "opened",
            "updated_at": "2026-01-01T00:00:00Z",
            "author": {"username": "alice"},
        }))
        .expect("issue fixture")
    }

    fn reply(tab: Tab, request: crate::tab_fetches::RequestId, event: Event) -> Event {
        Event::TabReply {
            tab,
            request,
            reply: Box::new(event),
        }
    }

    /// The Issues tab with a refresh in flight, superseded by the refetch
    /// that follows a mutation. Returns both requests, oldest first.
    fn issues_refresh_superseded_by_a_refetch() -> (
        App,
        crate::tab_fetches::RequestId,
        crate::tab_fetches::RequestId,
    ) {
        let mut app = app_with_client();
        app.active_tab = Tab::Issues;
        update(&mut app, press(KeyCode::F(5), KeyModifiers::NONE));
        let refresh = app
            .tab_fetches
            .current_request(Tab::Issues)
            .expect("the refresh is a request");
        update(
            &mut app,
            Event::CommandCompleted(Tab::Issues, Ok(CommandOutcome::Mutated)),
        );
        let refetch = app
            .tab_fetches
            .current_request(Tab::Issues)
            .expect("the refetch is a request");
        assert_ne!(refresh, refetch);
        (app, refresh, refetch)
    }

    #[test]
    fn issues_listed_for_a_superseded_request_are_dropped() {
        let (mut app, refresh, refetch) = issues_refresh_superseded_by_a_refetch();
        let listed = app.requested_state_queries().issues;

        update(
            &mut app,
            reply(
                Tab::Issues,
                refresh,
                Event::IssuesFetched(listed, vec![issue(1)]),
            ),
        );

        assert!(app.issues.items().is_empty());
        assert!(app.project_cache.data.issues.is_empty());
        assert!(app.tab_fetches.is_loading(Tab::Issues));
        assert!(!app.tab_fetches.is_refreshed(Tab::Issues));

        update(
            &mut app,
            reply(
                Tab::Issues,
                refetch,
                Event::IssuesFetched(listed, vec![issue(2)]),
            ),
        );

        let shown: Vec<u64> = app.issues.items().iter().map(|issue| issue.iid).collect();
        assert_eq!(shown, vec![2]);
        assert!(!app.tab_fetches.is_loading(Tab::Issues));
    }

    #[test]
    fn a_superseded_issues_request_that_fails_reports_nothing() {
        let (mut app, refresh, _) = issues_refresh_superseded_by_a_refetch();

        update(
            &mut app,
            reply(
                Tab::Issues,
                refresh,
                Event::FetchFailed(Tab::Issues, "HTTP 502".to_string()),
            ),
        );

        assert_eq!(toast_text(&app), None);
        assert_eq!(app.tab_fetches.failure_reason(Tab::Issues), None);
        assert_eq!(app.tab_fetches.stale(Tab::Issues), None);
        assert!(app.tab_fetches.is_loading(Tab::Issues));
    }

    #[test]
    fn a_list_fetched_with_the_old_page_size_is_dropped_and_read_again_on_the_next_visit() {
        let mut app = app_with_client();
        app.active_tab = Tab::MergeRequests;
        let prefetch = app.start_tab_fetch(Tab::Issues, app.tx.clone()).request();
        let listed = app.requested_state_queries().issues;
        app.open_configure();
        if let Some(configure) = app.configure_mut() {
            configure.editing_page_size = true;
        }
        app.page_size_input = "200".to_string();
        update(&mut app, press(KeyCode::Enter, KeyModifiers::NONE));

        update(
            &mut app,
            reply(
                Tab::Issues,
                prefetch,
                Event::IssuesFetched(listed, vec![issue(1)]),
            ),
        );

        assert!(app.issues.items().is_empty());
        assert!(!app.tab_fetches.is_loading(Tab::Issues));
        assert!(!app.tab_fetches.is_refreshed(Tab::Issues));
        assert!(app.tab_fetches.is_due(
            Tab::Issues,
            app.last_tick,
            crate::tab_fetches::Trigger::Unrefreshed
        ));
        assert!(app.tab_fetches.is_loading(Tab::MergeRequests));
    }

    /// Refreshes the shown Issues tab with F5 and fails the refresh.
    fn fail_issues_refresh(app: &mut App) {
        update(app, press(KeyCode::F(5), KeyModifiers::NONE));
        let refresh = app
            .tab_fetches
            .current_request(Tab::Issues)
            .expect("the refresh is a request");
        update(
            app,
            reply(
                Tab::Issues,
                refresh,
                Event::FetchFailed(Tab::Issues, "HTTP 502".to_string()),
            ),
        );
    }

    /// The Issues tab showing one cached issue, whose F5 refresh failed at
    /// the returned time.
    fn issues_tab_whose_refresh_failed_over_cached_rows() -> (App, std::time::Instant) {
        let mut app = app_with_client();
        app.active_tab = Tab::Issues;
        app.issues.set_items(vec![issue(1)]);
        app.mark_cached_tabs_restored();
        let base = std::time::Instant::now();
        update(&mut app, Event::Tick(base));
        fail_issues_refresh(&mut app);
        (app, base)
    }

    #[test]
    fn a_failed_refresh_keeps_the_cached_rows_stale_and_the_tab_unrefreshed() {
        let (app, _) = issues_tab_whose_refresh_failed_over_cached_rows();

        assert_eq!(app.issues.items().len(), 1);
        assert_eq!(
            app.tab_fetches.stale(Tab::Issues),
            Some(crate::app::StaleData::RefreshFailed)
        );
        assert!(!app.tab_fetches.is_loading(Tab::Issues));
        assert!(!app.tab_fetches.is_refreshed(Tab::Issues));
        assert_eq!(toast_text(&app), None);
    }

    #[test]
    fn entering_a_failed_tab_retries_only_once_its_backoff_passed() {
        let (mut app, base) = issues_tab_whose_refresh_failed_over_cached_rows();
        let failed = app.tab_fetches.current_request(Tab::Issues);
        let next_tab = press(KeyCode::Char('l'), KeyModifiers::NONE);
        let prev_tab = press(KeyCode::Char('h'), KeyModifiers::NONE);

        update(&mut app, Event::Tick(base + minutes(1) / 2));
        update(&mut app, next_tab.clone());
        update(&mut app, prev_tab.clone());
        assert_eq!(app.active_tab, Tab::Issues);
        assert_eq!(app.tab_fetches.current_request(Tab::Issues), failed);

        update(&mut app, next_tab);
        update(&mut app, Event::Tick(base + minutes(1)));
        update(&mut app, prev_tab);
        assert_ne!(app.tab_fetches.current_request(Tab::Issues), failed);
    }

    #[test]
    fn the_tick_leaves_the_retry_that_entering_a_failed_tab_started() {
        let (mut app, base) = issues_tab_whose_refresh_failed_over_cached_rows();
        update(&mut app, press(KeyCode::Char('l'), KeyModifiers::NONE));
        update(&mut app, Event::Tick(base + minutes(1)));
        update(&mut app, press(KeyCode::Char('h'), KeyModifiers::NONE));
        let retry = app.tab_fetches.current_request(Tab::Issues);

        update(&mut app, Event::Tick(base + minutes(1)));
        update(
            &mut app,
            Event::Tick(base + minutes(1) + std::time::Duration::from_millis(250)),
        );

        assert!(app.tab_fetches.is_loading(Tab::Issues));
        assert_eq!(app.tab_fetches.current_request(Tab::Issues), retry);
    }

    #[test]
    fn entering_a_failed_tab_after_a_page_size_change_refetches_it_at_once() {
        let (mut app, base) = issues_tab_whose_refresh_failed_over_cached_rows();
        let failed = app.tab_fetches.current_request(Tab::Issues);
        update(&mut app, press(KeyCode::Char('l'), KeyModifiers::NONE));
        app.open_text_input(TextInput::new(
            " Page Size ",
            "50".to_string(),
            TextInputAction::EditPageSize,
        ));
        update(&mut app, press(KeyCode::Enter, KeyModifiers::NONE));

        update(&mut app, Event::Tick(base + minutes(1) / 2));
        update(&mut app, press(KeyCode::Char('h'), KeyModifiers::NONE));

        assert_eq!(app.active_tab, Tab::Issues);
        assert_ne!(app.tab_fetches.current_request(Tab::Issues), failed);
    }

    #[test]
    fn the_tick_retries_a_failed_tab_once_its_backoff_passed() {
        let (mut app, base) = issues_tab_whose_refresh_failed_over_cached_rows();
        let failed = app.tab_fetches.current_request(Tab::Issues);

        update(&mut app, Event::Tick(base + minutes(1) / 2));
        assert_eq!(app.tab_fetches.current_request(Tab::Issues), failed);

        update(&mut app, Event::Tick(base + minutes(1)));
        assert_ne!(app.tab_fetches.current_request(Tab::Issues), failed);
        assert!(app.tab_fetches.is_loading(Tab::Issues));
    }

    #[test]
    fn a_second_failure_in_a_row_doubles_the_wait() {
        let (mut app, base) = issues_tab_whose_refresh_failed_over_cached_rows();
        update(&mut app, Event::Tick(base + minutes(1)));
        let retry = app
            .tab_fetches
            .current_request(Tab::Issues)
            .expect("the tick retried");
        update(
            &mut app,
            reply(
                Tab::Issues,
                retry,
                Event::FetchFailed(Tab::Issues, "HTTP 502".to_string()),
            ),
        );

        update(&mut app, Event::Tick(base + minutes(2)));
        assert_eq!(app.tab_fetches.current_request(Tab::Issues), Some(retry));

        update(&mut app, Event::Tick(base + minutes(3)));
        assert_ne!(app.tab_fetches.current_request(Tab::Issues), Some(retry));
    }

    #[test]
    fn f5_retries_a_failed_tab_at_once() {
        let (mut app, _) = issues_tab_whose_refresh_failed_over_cached_rows();
        let failed = app.tab_fetches.current_request(Tab::Issues);

        update(&mut app, press(KeyCode::F(5), KeyModifiers::NONE));

        assert_ne!(app.tab_fetches.current_request(Tab::Issues), failed);
        assert!(app.tab_fetches.is_loading(Tab::Issues));
    }

    #[test]
    fn a_success_resets_the_backoff() {
        let (mut app, base) = issues_tab_whose_refresh_failed_over_cached_rows();
        update(&mut app, press(KeyCode::F(5), KeyModifiers::NONE));
        let refresh = app
            .tab_fetches
            .current_request(Tab::Issues)
            .expect("the refresh is a request");
        let listed = app.requested_state_queries().issues;
        update(
            &mut app,
            reply(
                Tab::Issues,
                refresh,
                Event::IssuesFetched(listed, vec![issue(1)]),
            ),
        );
        fail_issues_refresh(&mut app);
        let failed = app.tab_fetches.current_request(Tab::Issues);

        update(&mut app, Event::Tick(base + minutes(1)));

        assert_ne!(app.tab_fetches.current_request(Tab::Issues), failed);
    }

    #[test]
    fn the_dashboard_refetches_a_failed_source_only_once_its_backoff_passed() {
        let mut app = dashboard_with_failing_issues();
        let failed_at = app.last_tick;
        let missing = crate::dashboard::DashboardRefresh::Missing;
        assert!(
            !app.dashboard_fetch_plan(missing)
                .sources
                .contains(&Tab::Issues)
        );

        update(&mut app, Event::Tick(failed_at + minutes(1)));

        assert!(
            app.dashboard_fetch_plan(missing)
                .sources
                .contains(&Tab::Issues)
        );
        assert!(
            app.dashboard_fetch_plan(crate::dashboard::DashboardRefresh::Full)
                .sources
                .contains(&Tab::Issues)
        );
    }

    #[test]
    fn only_the_newest_jobs_request_is_applied() {
        let mut app = jobs_tab_showing_pipeline_7();
        update(
            &mut app,
            Event::CommandCompleted(Tab::Jobs, Ok(CommandOutcome::Mutated)),
        );
        let first = app
            .tab_fetches
            .current_request(Tab::Jobs)
            .expect("the first refetch is a request");
        update(
            &mut app,
            Event::CommandCompleted(Tab::Jobs, Ok(CommandOutcome::Mutated)),
        );
        let second = app
            .tab_fetches
            .current_request(Tab::Jobs)
            .expect("the second refetch is a request");

        update(
            &mut app,
            reply(Tab::Jobs, first, Event::JobsTabFetched(7, jobs(&[99]))),
        );
        let shown: Vec<u64> = app.jobs.items().iter().map(|job| job.id).collect();
        assert_eq!(shown, vec![70, 71]);

        update(
            &mut app,
            reply(Tab::Jobs, second, Event::JobsTabFetched(7, jobs(&[72]))),
        );
        let shown: Vec<u64> = app.jobs.items().iter().map(|job| job.id).collect();
        assert_eq!(shown, vec![72]);
    }

    #[test]
    fn the_refresh_after_a_mutation_supersedes_one_the_tick_started_during_it() {
        let mut app = app_with_client();
        app.active_tab = Tab::Pipelines;
        app.refresh_timer_tab = Tab::Pipelines;
        let base = std::time::Instant::now();
        update(&mut app, Event::Tick(base + minutes(10)));
        let periodic = app
            .tab_fetches
            .current_request(Tab::Pipelines)
            .expect("the tick began a refresh");

        update(&mut app, Event::RefreshAfterMutation(Tab::Pipelines));

        let after_mutation = app.tab_fetches.current_request(Tab::Pipelines);
        assert!(after_mutation.is_some());
        assert_ne!(after_mutation, Some(periodic));
    }

    /// The Pipelines tab listing pipeline 7, highlighted, while a fetch of
    /// the Jobs tab's branch pipeline runs. Returns that fetch's request.
    fn pipelines_tab_while_a_branch_jobs_fetch_runs() -> (App, crate::tab_fetches::RequestId) {
        let mut app = app_with_client();
        app.active_tab = Tab::Pipelines;
        app.pipeline_descent
            .on_screen_mut()
            .set_items(vec![pipeline(7, "running")]);
        let id = app.pipeline_descent.on_screen().items()[0].id();
        app.pipeline_descent.on_screen_mut().select(&id);
        app.start_loading_tab(Tab::Jobs);
        let branch = app.tab_sender(Tab::Jobs, app.tx.clone()).request();
        (app, branch)
    }

    #[test]
    fn opening_a_pipeline_supersedes_the_branch_jobs_fetch_in_flight() {
        let (mut app, branch) = pipelines_tab_while_a_branch_jobs_fetch_runs();

        update(&mut app, press(KeyCode::Enter, KeyModifiers::NONE));
        let opening = app
            .tab_fetches
            .current_request(Tab::Jobs)
            .expect("opening the pipeline is a request");
        assert_ne!(opening, branch);

        update(
            &mut app,
            reply(
                Tab::Jobs,
                opening,
                Event::PipelineOpened {
                    pipeline_id: 7,
                    opening: crate::handlers::tabs::PipelineOpening::Descend,
                    result: Ok(crate::handlers::tabs::PipelineContents::Jobs(jobs(&[70]))),
                },
            ),
        );
        update(
            &mut app,
            reply(Tab::Jobs, branch, Event::JobsTabFetched(3, jobs(&[30]))),
        );

        assert_eq!(opened_pipeline_id(&app), Some(7));
        assert_eq!(app.active_pipeline_id, Some(7));
        app.sync_list_views();
        assert_eq!(app.selected_job().map(|job| job.id), Some(70));
    }

    #[rstest]
    #[case::command_completed(Event::CommandCompleted(Tab::Jobs, Ok(CommandOutcome::Mutated)))]
    #[case::refresh_after_mutation(Event::RefreshAfterMutation(Tab::Jobs))]
    fn a_mutation_refetch_of_jobs_leaves_a_pipeline_opening_in_flight_alone(
        #[case] refetch: Event,
    ) {
        let (mut app, _) = pipelines_tab_while_a_branch_jobs_fetch_runs();
        update(&mut app, press(KeyCode::Enter, KeyModifiers::NONE));
        let opening = app
            .tab_fetches
            .current_request(Tab::Jobs)
            .expect("opening the pipeline is a request");

        update(&mut app, refetch.clone());
        update(
            &mut app,
            reply(
                Tab::Jobs,
                opening,
                Event::PipelineOpened {
                    pipeline_id: 7,
                    opening: crate::handlers::tabs::PipelineOpening::Descend,
                    result: Ok(crate::handlers::tabs::PipelineContents::Jobs(jobs(&[70]))),
                },
            ),
        );

        assert_eq!(opened_pipeline_id(&app), Some(7));
        app.sync_list_views();
        assert_eq!(app.selected_job().map(|job| job.id), Some(70));

        update(&mut app, refetch);
        assert_ne!(
            app.tab_fetches.current_request(Tab::Jobs),
            Some(opening),
            "a mutation refetch after the opening landed begins a request"
        );
    }

    #[rstest]
    #[case::the_top_level(false)]
    #[case::a_child_level(true)]
    fn esc_from_the_jobs_tab_refetches_the_pipelines_on_screen(#[case] in_descent: bool) {
        let mut app = descended_app();
        if !in_descent {
            app.ascend();
        }
        app.tab_fetches.succeed(Tab::Pipelines);
        app.active_tab = Tab::Jobs;

        update(&mut app, press(KeyCode::Esc, KeyModifiers::NONE));

        assert_eq!(app.active_tab, Tab::Pipelines);
        assert_eq!(app.pipeline_descent.is_refetching(), in_descent);
        assert_eq!(app.tab_fetches.is_loading(Tab::Pipelines), !in_descent);
    }

    /// A job action changes the status of its pipeline and of the parent, so
    /// both levels are read again wherever the user is by then. Replies to
    /// requests from before it landed are dropped.
    #[rstest]
    fn a_job_action_refetches_the_pipelines_of_every_level(
        #[values(Tab::Jobs, Tab::Pipelines, Tab::Issues)] active: Tab,
    ) {
        let _home = crate::config::isolate_home();
        let mut app = descended_app();
        app.active_tab = active;
        let top_before = app
            .start_tab_fetch(Tab::Pipelines, app.tx.clone())
            .request();
        let child_before = app
            .pipeline_descent
            .begin_refetch()
            .expect("inside a descent");

        update(&mut app, Event::RefreshAfterMutation(Tab::Jobs));
        update(
            &mut app,
            Event::ChildLevelFetched(child_before, Some(child_level("failed"))),
        );

        assert_eq!(shown_status(&app), "running", "read before the action");
        assert!(app.pipeline_descent.is_refetching());
        assert!(app.tab_fetches.is_loading(Tab::Pipelines));
        assert_ne!(
            app.tab_fetches.current_request(Tab::Pipelines),
            Some(top_before)
        );
    }

    /// A failed fetch of a list without rows raises a toast, which would be
    /// about a tab the user never opened.
    #[test]
    fn a_job_action_leaves_pipelines_never_loaded_to_the_next_visit() {
        let mut app = jobs_tab_showing_pipeline_7();

        update(&mut app, Event::RefreshAfterMutation(Tab::Jobs));

        assert!(app.tab_fetches.is_loading(Tab::Jobs));
        assert!(!app.tab_fetches.is_loading(Tab::Pipelines));
    }

    /// The opening's reply can still be dropped, and the refetch with it.
    #[test]
    fn a_job_action_refetches_the_pipelines_while_a_pipeline_is_opening() {
        let _home = crate::config::isolate_home();
        let (mut app, _) = pipelines_tab_while_a_branch_jobs_fetch_runs();
        update(&mut app, press(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.opening_pipeline.is_some());

        update(&mut app, Event::RefreshAfterMutation(Tab::Jobs));

        assert!(app.tab_fetches.is_loading(Tab::Pipelines));
    }

    #[rstest]
    #[case::command_completed(Event::CommandCompleted(Tab::Jobs, Ok(CommandOutcome::Mutated)))]
    #[case::refresh_after_mutation(Event::RefreshAfterMutation(Tab::Jobs))]
    fn a_mutation_refetch_of_jobs_after_esc_waits_until_the_jobs_tab_is_entered(
        #[case] refetch: Event,
    ) {
        let _home = crate::config::isolate_home();
        let mut app = jobs_tab_showing_pipeline_7();
        app.job_trace = None;
        app.open_pipeline_in_jobs_tab(7);
        app.tab_fetches.succeed(Tab::Jobs);
        update(&mut app, press(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(app.active_tab, Tab::Pipelines);
        // The branch's pipeline the tab fetched in between, before the action
        // landed.
        app.start_tab_fetch(Tab::Jobs, app.tx.clone());

        update(&mut app, refetch);

        assert_eq!(app.tab_fetches.current_request(Tab::Jobs), None);
        assert!(!app.tab_fetches.is_loading(Tab::Jobs));
        assert!(app.toast_notice().is_none());

        app.active_tab = Tab::Jobs;
        let mut fx = Effects::default();
        let tx = app.tx.clone();
        crate::handlers::tabs::load_entered_tab(&mut app, &tx, &mut fx);
        assert!(app.tab_fetches.is_loading(Tab::Jobs), "entering loads it");
    }

    #[rstest]
    #[case::command_completed(Event::CommandCompleted(Tab::Jobs, Ok(CommandOutcome::Mutated)))]
    #[case::refresh_after_mutation(Event::RefreshAfterMutation(Tab::Jobs))]
    fn a_mutation_refetch_of_jobs_skipped_for_an_opening_follows_the_tab_it_leaves_active(
        #[case] refetch: Event,
        #[values(
            (Ok(crate::handlers::tabs::PipelineContents::Jobs(jobs(&[70]))), true),
            (Ok(crate::handlers::tabs::PipelineContents::Downstream(child_level("running"))), false),
            (Err("Failed to fetch jobs".to_string()), false)
        )]
        opened: (
            Result<crate::handlers::tabs::PipelineContents, String>,
            bool,
        ),
    ) {
        let _home = crate::config::isolate_home();
        let (result, lands_on_jobs) = opened;
        let (mut app, _) = pipelines_tab_while_a_branch_jobs_fetch_runs();
        update(&mut app, press(KeyCode::Enter, KeyModifiers::NONE));
        let opening = app
            .tab_fetches
            .current_request(Tab::Jobs)
            .expect("opening the pipeline is a request");

        update(&mut app, refetch);
        assert_eq!(app.tab_fetches.current_request(Tab::Jobs), Some(opening));
        update(
            &mut app,
            reply(
                Tab::Jobs,
                opening,
                Event::PipelineOpened {
                    pipeline_id: 7,
                    opening: crate::handlers::tabs::PipelineOpening::Descend,
                    result,
                },
            ),
        );

        assert_eq!(app.active_tab == Tab::Jobs, lands_on_jobs);
        let after = app.tab_fetches.current_request(Tab::Jobs);
        assert_ne!(after, Some(opening));
        assert_eq!(after.is_some(), lands_on_jobs, "a refetch only on Jobs");
        assert_eq!(app.tab_fetches.is_loading(Tab::Jobs), lands_on_jobs);
        assert_eq!(app.tab_fetches.is_refreshed(Tab::Jobs), lands_on_jobs);
        assert!(app.opening_pipeline.is_none());
    }

    /// A Jobs refetch that a pipeline opening supersedes begins again once
    /// the opening's reply is applied, so the Jobs tab does not keep the rows
    /// read before the mutation.
    #[test]
    fn a_jobs_refetch_superseded_by_a_pipeline_opening_begins_again() {
        let mut app = jobs_tab_showing_pipeline_7();
        app.tab_fetches.complete(Tab::Jobs);
        update(
            &mut app,
            Event::CommandCompleted(Tab::Jobs, Ok(CommandOutcome::Mutated)),
        );
        let refetch = app
            .tab_fetches
            .current_request(Tab::Jobs)
            .expect("the mutation refetches Jobs");
        app.active_tab = Tab::Pipelines;
        app.pipeline_descent
            .on_screen_mut()
            .set_items(vec![pipeline(9, "running")]);
        let id = app.pipeline_descent.on_screen().items()[0].id();
        app.pipeline_descent.on_screen_mut().select(&id);
        update(&mut app, press(KeyCode::Enter, KeyModifiers::NONE));
        assert!(
            app.opening_pipeline
                .as_ref()
                .is_some_and(|opening| opening.superseded_jobs_fetch)
        );
        update(&mut app, press(KeyCode::Enter, KeyModifiers::NONE));
        let opening = app
            .tab_fetches
            .current_request(Tab::Jobs)
            .expect("opening the pipeline again is a request");
        assert!(
            app.opening_pipeline
                .as_ref()
                .is_some_and(|waiting| waiting.request == opening && waiting.superseded_jobs_fetch),
            "an opening carries the superseded fetch of the opening it replaces"
        );

        update(
            &mut app,
            reply(
                Tab::Jobs,
                refetch,
                Event::JobsTabFetched(7, jobs(&[70, 72])),
            ),
        );
        update(
            &mut app,
            reply(
                Tab::Jobs,
                opening,
                Event::PipelineOpened {
                    pipeline_id: 9,
                    opening: crate::handlers::tabs::PipelineOpening::Descend,
                    result: Err("boom".to_string()),
                },
            ),
        );
        let again = app
            .tab_fetches
            .current_request(Tab::Jobs)
            .expect("the superseded refetch begins again");
        assert_ne!(again, opening);
        update(
            &mut app,
            reply(Tab::Jobs, again, Event::JobsTabFetched(7, jobs(&[70, 72]))),
        );

        let ids: Vec<u64> = app.jobs.items().iter().map(|job| job.id).collect();
        assert_eq!(ids, vec![70, 72]);
    }

    #[test]
    fn a_page_size_change_begins_a_pipeline_opening_in_flight_again() {
        let (mut app, _) = pipelines_tab_while_a_branch_jobs_fetch_runs();
        update(&mut app, press(KeyCode::Enter, KeyModifiers::NONE));
        let old = app
            .tab_fetches
            .current_request(Tab::Jobs)
            .expect("opening the pipeline is a request");
        update(
            &mut app,
            Event::CommandCompleted(Tab::Jobs, Ok(CommandOutcome::Mutated)),
        );

        app.open_configure();
        if let Some(configure) = app.configure_mut() {
            configure.editing_page_size = true;
        }
        app.page_size_input = "200".to_string();
        update(&mut app, press(KeyCode::Enter, KeyModifiers::NONE));

        let restarted = app
            .tab_fetches
            .current_request(Tab::Jobs)
            .expect("the opening begins again");
        assert_ne!(restarted, old);
        assert_eq!(
            app.opening_pipeline.as_ref().map(|opening| opening.request),
            Some(restarted)
        );
        assert!(
            app.opening_pipeline
                .as_ref()
                .is_some_and(|opening| opening.refetch_jobs)
        );
        assert!(
            app.opening_pipeline
                .as_ref()
                .is_some_and(|opening| opening.superseded_jobs_fetch),
            "the restarted opening keeps the branch fetch it superseded"
        );
        let opened = || Event::PipelineOpened {
            pipeline_id: 7,
            opening: crate::handlers::tabs::PipelineOpening::Descend,
            result: Ok(crate::handlers::tabs::PipelineContents::Jobs(jobs(&[70]))),
        };

        update(&mut app, reply(Tab::Jobs, old, opened()));
        assert_eq!(app.active_tab, Tab::Pipelines);
        assert!(app.opening_pipeline.is_some());

        update(&mut app, reply(Tab::Jobs, restarted, opened()));
        assert_eq!(opened_pipeline_id(&app), Some(7));
        assert_eq!(app.active_tab, Tab::Jobs);
        app.sync_list_views();
        assert_eq!(app.selected_job().map(|job| job.id), Some(70));
    }

    #[test]
    fn a_deleted_issue_is_refetched_once() {
        let mut app = app_with_client();
        app.active_tab = Tab::Issues;
        app.issues.set_items(vec![issue(1), issue(2)]);
        let refetch = update(
            &mut app,
            Event::CommandCompleted(Tab::Issues, Ok(CommandOutcome::Mutated)),
        );
        let request = app.tab_fetches.current_request(Tab::Issues);

        let deleted = update(&mut app, Event::IssueDeleted);

        assert_eq!(spawned(&refetch), 1);
        assert_eq!(spawned(&deleted), 0);
        assert_eq!(app.tab_fetches.current_request(Tab::Issues), request);
        assert!(app.tab_fetches.is_loading(Tab::Issues));
        assert!(app.issues.items().is_empty());
    }

    #[test]
    fn a_deleted_mr_is_refetched_once() {
        let mut app = app_with_client();
        app.active_tab = Tab::MergeRequests;
        let refetch = update(
            &mut app,
            Event::CommandCompleted(Tab::MergeRequests, Ok(CommandOutcome::Mutated)),
        );
        let request = app.tab_fetches.current_request(Tab::MergeRequests);

        let deleted = update(&mut app, Event::MrDeleted);

        assert_eq!(spawned(&refetch), 1);
        assert_eq!(spawned(&deleted), 0);
        assert_eq!(app.tab_fetches.current_request(Tab::MergeRequests), request);
        assert!(app.tab_fetches.is_loading(Tab::MergeRequests));
    }

    #[test]
    fn a_new_page_size_supersedes_the_fetch_of_the_shown_tab_in_flight() {
        let mut app = app_with_client();
        app.active_tab = Tab::Issues;
        update(&mut app, press(KeyCode::F(5), KeyModifiers::NONE));
        let in_flight = app.tab_fetches.current_request(Tab::Issues);
        app.open_configure();
        if let Some(configure) = app.configure_mut() {
            configure.editing_page_size = true;
        }
        app.page_size_input = "200".to_string();

        update(&mut app, press(KeyCode::Enter, KeyModifiers::NONE));

        assert_eq!(app.page_size, 200);
        let current = app.tab_fetches.current_request(Tab::Issues);
        assert!(current.is_some());
        assert_ne!(current, in_flight);
    }

    #[test]
    fn todos_listed_before_toggling_read_ones_are_dropped() {
        let mut app = app_with_client();
        app.active_tab = Tab::Todos;
        update(&mut app, press(KeyCode::F(5), KeyModifiers::NONE));
        let unread_only = app
            .tab_fetches
            .current_request(Tab::Todos)
            .expect("the refresh is a request");

        update(&mut app, press(KeyCode::Char('r'), KeyModifiers::NONE));
        assert!(app.shows_read_todos());
        let with_read = app
            .tab_fetches
            .current_request(Tab::Todos)
            .expect("the toggle refetches");
        update(
            &mut app,
            reply(
                Tab::Todos,
                unread_only,
                Event::TodosFetched {
                    notifications: Vec::new(),
                },
            ),
        );

        assert!(app.tab_fetches.is_loading(Tab::Todos));
        assert!(!app.tab_fetches.is_refreshed(Tab::Todos));

        update(
            &mut app,
            reply(
                Tab::Todos,
                with_read,
                Event::TodosFetched {
                    notifications: Vec::new(),
                },
            ),
        );

        assert!(app.tab_fetches.is_refreshed(Tab::Todos));
    }

    #[test]
    fn issues_listed_for_a_narrower_state_filter_are_dropped_once_it_widens() {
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
        app.scope = crate::scope::Scope::Repository("org/repo".to_string());
        app.active_tab = Tab::Issues;
        app.set_column_filter(
            Tab::Issues,
            "State",
            std::collections::HashSet::from(["CLOSED".to_string()]),
        );
        update(&mut app, press(KeyCode::F(5), KeyModifiers::NONE));
        let closed_only = app
            .tab_fetches
            .current_request(Tab::Issues)
            .expect("the refresh is a request");
        app.open_selector(crate::app::Selector {
            title: "Filter by State".to_string(),
            all_items: vec!["CLOSED".to_string(), "OPEN".to_string()],
            selected_items: Default::default(),
            cursor_idx: 0,
            search_query: String::new(),
            is_filtering: false,
            is_loading: false,
            entity_iid: 0,
            entity_type: String::new(),
            purpose: crate::app::SelectorPurpose::ColumnFilter {
                tab: Tab::Issues,
                column: "State".to_string(),
                excluded: Default::default(),
            },
            multi_select: true,
            state: ratatui::widgets::ListState::default(),
            request: None,
        });

        update(&mut app, press(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(
            app.state_filter_query(Tab::Issues),
            crate::domain::state_query::StateQuery::All
        );
        let every_state = app
            .tab_fetches
            .current_request(Tab::Issues)
            .expect("the widened filter refetches");
        assert_ne!(every_state, closed_only);
        update(
            &mut app,
            reply(
                Tab::Issues,
                closed_only,
                Event::IssuesFetched(
                    crate::domain::state_query::StateQuery::Closed,
                    vec![issue(1)],
                ),
            ),
        );

        assert!(app.issues.items().is_empty());
        assert!(app.tab_fetches.is_loading(Tab::Issues));
    }

    #[test]
    fn mrs_listed_for_a_narrower_state_filter_are_dropped_once_it_widens() {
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
        app.scope = crate::scope::Scope::Repository("org/repo".to_string());
        app.active_tab = Tab::MergeRequests;
        app.set_column_filter(
            Tab::MergeRequests,
            "State",
            std::collections::HashSet::from(["CLOSED".to_string()]),
        );
        update(&mut app, press(KeyCode::F(5), KeyModifiers::NONE));
        let closed_only = app
            .tab_fetches
            .current_request(Tab::MergeRequests)
            .expect("the refresh is a request");
        app.open_selector(crate::app::Selector {
            title: "Filter by State".to_string(),
            all_items: vec!["CLOSED".to_string(), "OPEN".to_string()],
            selected_items: Default::default(),
            cursor_idx: 0,
            search_query: String::new(),
            is_filtering: false,
            is_loading: false,
            entity_iid: 0,
            entity_type: String::new(),
            purpose: crate::app::SelectorPurpose::ColumnFilter {
                tab: Tab::MergeRequests,
                column: "State".to_string(),
                excluded: Default::default(),
            },
            multi_select: true,
            state: ratatui::widgets::ListState::default(),
            request: None,
        });

        update(&mut app, press(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(
            app.state_filter_query(Tab::MergeRequests),
            crate::domain::state_query::StateQuery::All
        );
        let every_state = app
            .tab_fetches
            .current_request(Tab::MergeRequests)
            .expect("the widened filter refetches");
        assert_ne!(every_state, closed_only);
        update(
            &mut app,
            reply(
                Tab::MergeRequests,
                closed_only,
                Event::MrsFetched(
                    crate::domain::state_query::StateQuery::Closed,
                    vec![merge_request(1)],
                ),
            ),
        );

        assert!(app.mrs.items().is_empty());
        assert!(app.tab_fetches.is_loading(Tab::MergeRequests));
    }

    fn merge_request(iid: u64) -> crate::domain::mr::MergeRequest {
        serde_json::from_value(serde_json::json!({
            "iid": iid,
            "title": format!("MR {iid}"),
            "state": "closed",
            "updated_at": "2026-01-01T00:00:00Z",
            "author": {"username": "alice"},
            "target_branch": "main",
            "source_branch": "feature",
            "draft": false,
        }))
        .expect("merge request fixture")
    }

    #[test]
    fn the_tick_starts_no_refresh_while_one_runs() {
        let mut app = app_with_client();
        app.active_tab = Tab::Pipelines;
        update(&mut app, press(KeyCode::F(5), KeyModifiers::NONE));
        let in_flight = app.tab_fetches.current_request(Tab::Pipelines);
        assert!(in_flight.is_some());
        app.refresh_timer_tab = Tab::Pipelines;
        let base = std::time::Instant::now();

        let effects = update(&mut app, Event::Tick(base + minutes(2)));

        assert_eq!(spawned(&effects), 0);
        assert_eq!(app.tab_fetches.current_request(Tab::Pipelines), in_flight);
    }

    #[test]
    fn the_prefetcher_skips_a_tab_whose_fetch_runs() {
        let mut app = app_with_client();
        app.active_tab = Tab::Issues;
        app.start_loading_tab(Tab::MergeRequests);
        let in_flight = app.tab_sender(Tab::MergeRequests, app.tx.clone()).request();
        let client = app.gitlab_client.clone().expect("a client");
        let tx = app.tx.clone();

        crate::fetch::spawn_refresh_all_tabs(
            &mut crate::effect::Effects::default(),
            &client,
            &mut app,
            &tx,
        );

        assert_eq!(
            app.tab_fetches.current_request(Tab::MergeRequests),
            Some(in_flight)
        );
        assert!(app.tab_fetches.current_request(Tab::Pipelines).is_some());
    }

    #[test]
    fn a_failed_refresh_of_a_pipeline_closed_meanwhile_leaves_the_jobs_tab_unloaded() {
        let mut app = jobs_tab_showing_pipeline_7();
        app.open_pipeline_in_jobs_tab(7);
        app.tab_fetches.succeed(Tab::Jobs);
        app.job_trace = None;
        app.detail_visible = false;
        app.details_zoomed = false;
        update(&mut app, press(KeyCode::F(5), KeyModifiers::NONE));
        let refresh = app
            .tab_fetches
            .current_request(Tab::Jobs)
            .expect("the refresh is a request");
        update(&mut app, press(KeyCode::Esc, KeyModifiers::NONE));

        update(
            &mut app,
            reply(
                Tab::Jobs,
                refresh,
                Event::FetchFailed(Tab::Jobs, "Failed to fetch jobs for pipeline 7".to_string()),
            ),
        );

        assert!(
            !app.tab_fetches.is_loaded(Tab::Jobs),
            "the next visit fetches the branch pipeline"
        );
        assert!(!app.tab_fetches.is_refreshed(Tab::Jobs));
        assert_eq!(toast_text(&app), None);
    }

    #[test]
    fn a_failure_the_dashboard_card_already_shows_raises_no_second_toast() {
        let mut app = dashboard_with_failing_issues();

        update(
            &mut app,
            Event::FetchFailed(Tab::Issues, "issues are disabled".to_string()),
        );
        assert_eq!(toast_text(&app), Some("newer error"));

        update(
            &mut app,
            Event::FetchFailed(Tab::Issues, "HTTP 500".to_string()),
        );
        assert_eq!(toast_text(&app), Some("HTTP 500"));
    }

    #[test]
    fn a_full_dashboard_refresh_reports_an_unchanged_failure_again() {
        let mut app = dashboard_with_failing_issues();
        let client = app.gitlab_client.clone().expect("a client");
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        crate::fetch::spawn_refresh_dashboard(
            &mut crate::effect::Effects::default(),
            &client,
            &mut app,
            crate::dashboard::DashboardRefresh::Full,
            &tx,
        );

        update(
            &mut app,
            Event::FetchFailed(Tab::Issues, "issues are disabled".to_string()),
        );
        assert_eq!(toast_text(&app), Some("issues are disabled"));
    }

    #[test]
    fn an_unchanged_failure_of_the_list_on_screen_is_still_raised() {
        let mut app = dashboard_with_failing_issues();
        app.active_tab = Tab::Issues;

        update(
            &mut app,
            Event::FetchFailed(Tab::Issues, "issues are disabled".to_string()),
        );
        assert_eq!(toast_text(&app), Some("issues are disabled"));
    }

    #[test]
    fn ctrl_s_while_review_threads_is_open_does_not_open_repo_switcher() {
        let mut app = app_with_client();
        app.open_review_threads(crate::app::ReviewThreadsOverview::new(
            &[],
            &crate::app::DiffView::new(1, "p".to_string(), String::new()),
        ));
        assert!(app.review_threads().is_some());

        let effects = update(&mut app, press(KeyCode::Char('s'), KeyModifiers::CONTROL));

        assert!(effects.is_empty());
        assert!(app.selector().is_none());
        assert!(app.review_threads().is_some());
    }

    #[test]
    fn mouse_click_outside_modal_rect_does_not_fall_through_to_table() {
        use crossterm::event::MouseEventKind;
        let mut app = app_with_client();
        app.active_tab = Tab::Issues;
        app.issues.set_items(vec![
            serde_json::from_str(r#"{"iid": 1, "title": "Test Issue", "state": "opened", "updated_at": "2026-01-01T00:00:00Z", "author": {"username": "user"}}"#).unwrap(),
        ]);
        app.refresh_list_view(Tab::Issues);
        let content_area = ratatui::layout::Rect::new(0, 5, 80, 20);
        app.content_rect = Some(content_area);
        app.layout = Some(crate::ui::layout::LayoutPlan {
            content_area,
            ..Default::default()
        });

        app.open_configure();
        assert!(app.has_modal());

        let click_event = Event::Mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: 10,
            row: 10,
            modifiers: KeyModifiers::NONE,
        });

        update(&mut app, click_event);

        assert_eq!(app.issues.cursor_pos(), Some(0));
    }

    #[test]
    fn sidebar_clicks_switch_tabs_inside_the_border_only() {
        use crossterm::event::MouseEventKind;
        let click = |row: u16, column: u16| {
            Event::Mouse(crossterm::event::MouseEvent {
                kind: MouseEventKind::Down(crossterm::event::MouseButton::Left),
                column,
                row,
                modifiers: KeyModifiers::NONE,
            })
        };
        let mut app = app_with_client();
        app.active_tab = Tab::Issues;
        let sidebar_rect = ratatui::layout::Rect::new(0, 0, 22, 12);
        app.layout = Some(crate::ui::layout::LayoutPlan {
            sidebar_rect,
            ..Default::default()
        });

        update(&mut app, click(0, 5));
        assert_eq!(app.active_tab, Tab::Issues, "top border row");
        update(&mut app, click(11, 5));
        assert_eq!(app.active_tab, Tab::Issues, "bottom border row");
        update(&mut app, click(2, 0));
        assert_eq!(app.active_tab, Tab::Issues, "left border column");

        update(&mut app, click(2, 5));
        assert_eq!(app.active_tab, Tab::MergeRequests);
    }

    fn mouse(kind: crossterm::event::MouseEventKind, row: u16) -> Event {
        Event::Mouse(crossterm::event::MouseEvent {
            kind,
            column: 5,
            row,
            modifiers: KeyModifiers::NONE,
        })
    }

    /// `jobs_tab_following_job_71` with the job list drawn at the top left
    /// and the log beside it.
    fn jobs_list_drawn_beside_the_followed_log() -> App {
        let mut app = jobs_tab_following_job_71();
        app.layout = Some(crate::ui::layout::LayoutPlan {
            content_area: ratatui::layout::Rect::new(0, 0, 40, 20),
            detail_rect: ratatui::layout::Rect::new(40, 0, 60, 20),
            ..Default::default()
        });
        app
    }

    #[test]
    fn scrolling_the_job_list_with_the_mouse_closes_the_log_and_ends_follow_mode() {
        let mut app = jobs_list_drawn_beside_the_followed_log();

        update(
            &mut app,
            mouse(crossterm::event::MouseEventKind::ScrollUp, 5),
        );

        assert_eq!(app.selected_job().map(|job| job.id), Some(70));
        assert!(app.job_trace.is_none(), "the log shown is job 71's");
        assert!(!app.job_trace_follow, "the next log opens unfollowed");
    }

    #[test]
    fn clicking_another_job_closes_the_log_and_ends_follow_mode() {
        let mut app = jobs_list_drawn_beside_the_followed_log();

        // The first job row is drawn two rows below the top of the content area.
        update(
            &mut app,
            mouse(
                crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
                2,
            ),
        );

        assert_eq!(app.selected_job().map(|job| job.id), Some(70));
        assert!(app.job_trace.is_none(), "the log shown is job 71's");
        assert!(!app.job_trace_follow, "the next log opens unfollowed");
    }

    fn search_for_job_70(app: &mut App) {
        app.is_typing_search = true;
        type_text(app, "job-70");
    }

    fn scroll_up_with_the_mouse(app: &mut App) {
        update(app, mouse(crossterm::event::MouseEventKind::ScrollUp, 5));
    }

    fn press_esc(app: &mut App) {
        app.details_zoomed = true;
        update(app, press(KeyCode::Esc, KeyModifiers::NONE));
    }

    #[rstest]
    #[case::search(search_for_job_70)]
    #[case::mouse(scroll_up_with_the_mouse)]
    #[case::esc(press_esc)]
    fn closing_a_log_scrolls_the_detail_pane_back_to_the_top(#[case] close: fn(&mut App)) {
        let mut app = jobs_list_drawn_beside_the_followed_log();
        app.detail_scroll = 500;

        close(&mut app);

        assert!(app.job_trace.is_none());
        assert_eq!(app.detail_scroll, 0);
    }

    #[test]
    fn clicking_the_highlighted_job_keeps_its_log_followed() {
        let mut app = jobs_list_drawn_beside_the_followed_log();

        // Job 71 is the second job row, one below the first.
        update(
            &mut app,
            mouse(
                crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
                4,
            ),
        );

        assert_eq!(app.selected_job().map(|job| job.id), Some(71));
        assert!(app.job_trace.is_some());
        assert!(app.job_trace_follow);
    }

    fn type_text(app: &mut App, text: &str) {
        for c in text.chars() {
            update(app, press(KeyCode::Char(c), KeyModifiers::NONE));
        }
    }

    fn issues_view(app: &App) -> (String, Option<Vec<String>>, Option<String>, bool) {
        let mut states: Option<Vec<String>> = app
            .get_column_filter(Tab::Issues, "State")
            .map(|values| values.iter().cloned().collect());
        if let Some(states) = states.as_mut() {
            states.sort();
        }
        (
            app.search_query.clone(),
            states,
            app.group_by_column.get(&Tab::Issues).cloned().flatten(),
            app.group_ascending
                .get(&Tab::Issues)
                .copied()
                .unwrap_or(true),
        )
    }

    #[test]
    fn a_view_saved_as_a_filter_preset_is_switched_back_to_after_a_restart() {
        let _config = crate::config::isolate_config();
        let mut app = App::default();
        app.active_tab = Tab::Issues;
        app.search_query = "crash".to_string();
        app.set_column_filter(
            Tab::Issues,
            "State",
            ["OPEN".to_string(), "CLOSED".to_string()].into(),
        );
        app.group_by_column
            .insert(Tab::Issues, Some("Labels".to_string()));
        app.group_ascending.insert(Tab::Issues, false);
        let saved_view = issues_view(&app);

        update(&mut app, press(KeyCode::Char('F'), KeyModifiers::SHIFT));
        update(&mut app, press(KeyCode::Enter, KeyModifiers::NONE));
        type_text(&mut app, "my bugs");
        update(&mut app, press(KeyCode::Enter, KeyModifiers::NONE));
        assert!(!app.has_modal());

        let mut restarted = App::default();
        restarted.config = crate::config::Config::load();
        restarted.apply_config();
        restarted.active_tab = Tab::Issues;
        assert_eq!(issues_view(&restarted), (String::new(), None, None, true));

        update(
            &mut restarted,
            press(KeyCode::Char('F'), KeyModifiers::SHIFT),
        );
        assert_eq!(
            restarted.selector().map(|s| s.all_items.clone()),
            Some(vec![
                crate::app::SAVE_FILTER_PRESET_ITEM.to_string(),
                "my bugs".to_string()
            ])
        );
        update(&mut restarted, press(KeyCode::Down, KeyModifiers::NONE));
        update(&mut restarted, press(KeyCode::Enter, KeyModifiers::NONE));

        assert!(!restarted.has_modal());
        assert_eq!(issues_view(&restarted), saved_view);
    }

    #[test]
    fn a_name_typed_into_the_preset_filter_saves_the_view_under_it() {
        let _config = crate::config::isolate_config();
        let mut app = App::default();
        app.active_tab = Tab::Issues;
        app.search_query = "old".to_string();
        app.save_filter_preset(Tab::Issues, "mine");
        app.search_query = "new".to_string();

        update(&mut app, press(KeyCode::Char('F'), KeyModifiers::SHIFT));
        update(&mut app, press(KeyCode::Char('/'), KeyModifiers::NONE));
        type_text(&mut app, "fresh");
        update(&mut app, press(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(
            app.selector().map(|s| s.get_filtered_items()),
            Some(vec!["+ Create \"fresh\"".to_string()])
        );
        update(&mut app, press(KeyCode::Enter, KeyModifiers::NONE));

        let saved: Vec<(String, String)> = crate::config::Config::load()
            .filter_presets
            .for_tab(Tab::Issues)
            .iter()
            .map(|preset| (preset.name.clone(), preset.search.clone()))
            .collect();
        assert_eq!(
            saved,
            vec![
                ("mine".to_string(), "old".to_string()),
                ("fresh".to_string(), "new".to_string())
            ]
        );
    }

    fn saved_issue_presets() -> Vec<(String, String)> {
        crate::config::Config::load()
            .filter_presets
            .for_tab(Tab::Issues)
            .iter()
            .map(|preset| (preset.name.clone(), preset.search.clone()))
            .collect()
    }

    #[test]
    fn a_preset_is_renamed_and_deleted_from_the_picker() {
        let _config = crate::config::isolate_config();
        let mut app = App::default();
        app.active_tab = Tab::Issues;
        app.search_query = "crash".to_string();
        app.save_filter_preset(Tab::Issues, "a");
        app.save_filter_preset(Tab::Issues, "b");

        update(&mut app, press(KeyCode::Char('F'), KeyModifiers::SHIFT));
        update(&mut app, press(KeyCode::Down, KeyModifiers::NONE));
        update(&mut app, press(KeyCode::Char('r'), KeyModifiers::NONE));
        update(&mut app, press(KeyCode::Backspace, KeyModifiers::NONE));
        type_text(&mut app, "b");
        update(&mut app, press(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(
            app.toast_notice().map(crate::notice::Notice::text),
            Some("A filter preset named \"b\" already exists")
        );

        update(&mut app, press(KeyCode::Char('F'), KeyModifiers::SHIFT));
        update(&mut app, press(KeyCode::Down, KeyModifiers::NONE));
        update(&mut app, press(KeyCode::Char('r'), KeyModifiers::NONE));
        update(&mut app, press(KeyCode::Backspace, KeyModifiers::NONE));
        type_text(&mut app, "open bugs");
        update(&mut app, press(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(
            saved_issue_presets(),
            vec![
                ("open bugs".to_string(), "crash".to_string()),
                ("b".to_string(), "crash".to_string())
            ]
        );

        update(&mut app, press(KeyCode::Char('F'), KeyModifiers::SHIFT));
        update(&mut app, press(KeyCode::Down, KeyModifiers::NONE));
        update(&mut app, press(KeyCode::Char('d'), KeyModifiers::NONE));
        update(&mut app, press(KeyCode::Enter, KeyModifiers::NONE));
        assert!(!app.has_modal());
        assert_eq!(
            saved_issue_presets(),
            vec![
                ("open bugs".to_string(), "crash".to_string()),
                ("b".to_string(), "crash".to_string())
            ]
        );

        update(&mut app, press(KeyCode::Char('F'), KeyModifiers::SHIFT));
        update(&mut app, press(KeyCode::Down, KeyModifiers::NONE));
        update(&mut app, press(KeyCode::Char('d'), KeyModifiers::NONE));
        update(&mut app, press(KeyCode::Char('h'), KeyModifiers::NONE));
        update(&mut app, press(KeyCode::Enter, KeyModifiers::NONE));
        assert!(!app.has_modal());
        assert_eq!(
            saved_issue_presets(),
            vec![("b".to_string(), "crash".to_string())]
        );
    }

    #[test]
    fn the_preset_pickers_own_rows_cannot_be_renamed_or_deleted() {
        let _config = crate::config::isolate_config();
        let mut app = App::default();
        app.active_tab = Tab::Issues;
        app.save_filter_preset(Tab::Issues, "a");

        update(&mut app, press(KeyCode::Char('F'), KeyModifiers::SHIFT));
        update(&mut app, press(KeyCode::Char('d'), KeyModifiers::NONE));
        update(&mut app, press(KeyCode::Char('r'), KeyModifiers::NONE));

        assert!(app.submit_dialog().is_none());
        assert_eq!(
            app.selector().map(|s| s.all_items.clone()),
            Some(vec![
                crate::app::SAVE_FILTER_PRESET_ITEM.to_string(),
                "a".to_string()
            ])
        );
    }

    #[test]
    fn a_preset_name_starting_like_the_pickers_own_rows_is_refused_and_not_listed() {
        let _config = crate::config::isolate_config();
        let mut app = App::default();
        app.active_tab = Tab::Issues;
        app.config.filter_presets.upsert(
            Tab::Issues,
            crate::config::FilterPreset {
                name: crate::app::SAVE_FILTER_PRESET_ITEM.to_string(),
                ..Default::default()
            },
        );

        update(&mut app, press(KeyCode::Char('F'), KeyModifiers::SHIFT));
        assert_eq!(
            app.selector().map(|s| s.all_items.clone()),
            Some(vec![crate::app::SAVE_FILTER_PRESET_ITEM.to_string()])
        );
        update(&mut app, press(KeyCode::Enter, KeyModifiers::NONE));
        type_text(&mut app, "+ Create \"x\"");
        update(&mut app, press(KeyCode::Enter, KeyModifiers::NONE));

        assert_eq!(
            app.toast_notice().map(crate::notice::Notice::text),
            Some(
                "Filter preset \"+ Create \"x\"\" starts with \"+\", which the picker keeps for \
                 its own rows"
            )
        );
        assert_eq!(
            crate::config::Config::load()
                .filter_presets
                .for_tab(Tab::Issues),
            []
        );
    }

    #[test]
    fn the_filter_preset_key_on_a_tab_without_filters_opens_nothing() {
        let mut app = App::default();
        app.active_tab = Tab::Terminal;

        update(&mut app, press(KeyCode::Char('F'), KeyModifiers::SHIFT));

        assert!(!app.has_modal());
        assert_eq!(
            app.header_notice().map(crate::notice::Notice::text),
            Some("This tab has no filters to save as a preset")
        );
    }
}

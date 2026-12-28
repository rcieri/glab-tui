//! The thread keys of the diff view: resolve, reopen, reply, collapse and the
//! jumps between threads. Each acts on the thread anchored on the cursor's
//! row (`DiffView::focused_thread`). Resolving is optimistic: the thread
//! flips in `App::current_comments` at once, and a failed call puts it back
//! through `Event::ThreadResolutionFinished`. A thread takes one resolve or
//! reopen at a time, and `App::thread_resolutions` keeps its state over a
//! refetch that read the forge before the request landed.

use crate::app::{App, DiffView, TextInput, TextInputAction};
use crate::domain::diff_threads::{Direction, set_resolved};
use crate::domain::review_threads::{ResolutionState, ReviewThread};
use crate::effect::Effects;
use crate::event::Event;
use crate::handlers::diff_view::{keep_reviewed_files_shown, show_focus_hint};
use crate::keymap::Action;
use tokio::sync::mpsc::UnboundedSender;

/// The thread the thread keys act on, or a toast saying why there is none.
fn focused_thread(app: &mut App, diff_view: &DiffView, action: Action) -> Option<ReviewThread> {
    if diff_view.focus_on_files {
        show_focus_hint(app, action);
        return None;
    }
    let thread = diff_view.focused_thread().cloned();
    if thread.is_none() {
        app.show_error("No thread on this line.".to_string());
    }
    thread
}

/// Resolves (`resolved`) or reopens the focused thread.
pub(crate) fn set_focused_resolved(
    app: &mut App,
    diff_view: &mut DiffView,
    resolved: bool,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) {
    let action = if resolved {
        Action::DiffResolveThread
    } else {
        Action::DiffReopenThread
    };
    let Some(thread) = focused_thread(app, diff_view, action) else {
        return;
    };
    match (thread.resolution_state(), resolved) {
        (ResolutionState::NotResolvable, _) => {
            app.show_error("This comment is not a thread that can be resolved.".to_string());
            return;
        }
        (ResolutionState::Resolved, true) => {
            app.show_notice("Thread is already resolved.");
            return;
        }
        (ResolutionState::Unresolved, false) => {
            app.show_notice("Thread is not resolved.");
            return;
        }
        _ => {}
    }
    let request = ResolutionRequest {
        project: diff_view.project_path.clone(),
        mr_iid: diff_view.mr_iid,
        discussion_id: thread.id.clone(),
        resolution_id: thread.resolution_id().to_string(),
        resolved,
    };
    request_resolution(app, request, tx, fx);
    diff_view.refresh_threads(&app.current_comments);
}

/// A thread to resolve or reopen, with the ids the forge and the notes know
/// it by.
pub(crate) struct ResolutionRequest {
    pub project: String,
    pub mr_iid: u64,
    /// What the thread's notes carry as their `discussion_id`.
    pub discussion_id: String,
    /// What `Backend::set_thread_resolved` takes.
    pub resolution_id: String,
    pub resolved: bool,
}

/// Flips the thread in `App::current_comments` right away, then asks the
/// forge. A failed call puts the thread back; an accepted one refetches the
/// diff and its comments. Refused with a notice while the thread's previous
/// request is in flight, and when the thread already is in the asked state,
/// since a failure then puts back the state it never had.
pub(crate) fn request_resolution(
    app: &mut App,
    request: ResolutionRequest,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) {
    let Some(client) = app.gitlab_client.clone() else {
        return;
    };
    let ResolutionRequest {
        project,
        mr_iid,
        discussion_id,
        resolution_id,
        resolved,
    } = request;
    if app.thread_resolutions.is_in_flight(&discussion_id) {
        app.show_notice("Thread is still being updated.");
        return;
    }
    if !set_resolved(&mut app.current_comments, &discussion_id, resolved) {
        app.show_notice(if resolved {
            "Thread is already resolved."
        } else {
            "Thread is not resolved."
        });
        return;
    }
    app.thread_resolutions
        .start(discussion_id.clone(), resolved);
    app.refresh_diff_threads();
    let verb = if resolved { "Resolving" } else { "Reopening" };
    let _ = tx.send(Event::CommandStarted(format!("{verb} thread MR #{mr_iid}")));
    let tx = tx.clone();
    fx.spawn(async move {
        let outcome = client
            .set_thread_resolved(&project, mr_iid, &resolution_id, resolved)
            .await;
        let _ = tx.send(Event::ThreadResolutionFinished {
            thread_id: discussion_id,
            was_resolved: !resolved,
            result: outcome.map_err(|error| format!("{error:#}")),
        });
    });
}

/// The reply box for the focused thread, to open once the diff is back on
/// the modal stack.
pub(crate) fn reply_input(app: &mut App, diff_view: &DiffView) -> Option<TextInput> {
    let thread = focused_thread(app, diff_view, Action::DiffReplyThread)?;
    let root = thread.root();
    let (Some(comment_id), true) = (root.id, root.kind.accepts_replies()) else {
        app.show_error("This comment cannot be replied to from glab-tui.".to_string());
        return None;
    };
    Some(TextInput::new(
        format!(" Reply to @{} ", root.author.username),
        String::new(),
        TextInputAction::ReplyToComment {
            mr_iid: diff_view.mr_iid,
            comment_id,
            discussion_id: thread.id.clone(),
        },
    ))
}

/// Collapses the focused thread, or expands it again.
pub(crate) fn toggle_focused(app: &mut App, diff_view: &mut DiffView) {
    if let Some(thread) = focused_thread(app, diff_view, Action::DiffToggleThread) {
        diff_view.toggle_thread(&thread);
    }
}

/// Moves the cursor to the next or previous thread of the diff, whichever
/// file it is in.
pub(crate) fn step(app: &mut App, diff_view: &mut DiffView, direction: Direction) {
    let Some(thread) = diff_view.adjacent_thread(direction).cloned() else {
        let end = match direction {
            Direction::Next => "No thread below the cursor.",
            Direction::Previous => "No thread above the cursor.",
        };
        app.show_notice(end);
        return;
    };
    let was_hiding_reviewed = diff_view.hide_reviewed;
    if let Some(opened_file) = diff_view.jump_to_thread(&thread) {
        app.remember_fold_choice(
            &diff_view.project_path,
            diff_view.mr_iid,
            &[opened_file],
            false,
        );
        keep_reviewed_files_shown(app, was_hiding_reviewed, diff_view.hide_reviewed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::mr::DiscussionNote;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    const DIFF: &str = "\
diff --git a/a.rs b/a.rs
--- a/a.rs
+++ b/a.rs
@@ -1,3 +1,3 @@
 one
-two
+deux
 three
diff --git a/b.rs b/b.rs
--- a/b.rs
+++ b/b.rs
@@ -1,2 +1,2 @@
 first
-second
+zweite
";

    fn note(id: u64, discussion: &str, path: &str, line: u64, resolved: bool) -> DiscussionNote {
        serde_json::from_str(&format!(
            r#"{{"id":{id},"body":"note {id}","author":{{"username":"sam"}},
            "created_at":"2026-01-0{id}T00:00:00Z","system":false,"discussion_id":"{discussion}",
            "resolved":{resolved},"resolvable":true,
            "position":{{"new_path":"{path}","old_path":"{path}","new_line":{line}}}}}"#
        ))
        .unwrap()
    }

    /// Open diff with threads: `a` on a.rs:2 (unresolved), `b` on a.rs:3
    /// (resolved) and `c` on b.rs:2 (unresolved).
    fn app_with_threads() -> App {
        let mut app = App::default();
        let mut view = DiffView::new(7, "acme/widget".to_string(), DIFF.to_string());
        view.focus_on_files = false;
        app.open_diff_view(view);
        app.current_comments = vec![
            note(1, "a", "a.rs", 2, false),
            note(2, "b", "a.rs", 3, true),
            note(3, "c", "b.rs", 2, false),
        ];
        app.refresh_diff_threads();
        app
    }

    fn press(app: &mut App, ch: char) {
        let tx = app.tx.clone();
        crate::handlers::diff_view::handle_key(
            app,
            &KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE).into(),
            &tx,
            &mut Effects::default(),
        );
    }

    fn cursor_line(app: &App) -> Option<(String, Option<u32>)> {
        let view = app.diff_view()?;
        let line = view.lines.get(view.cursor_idx)?;
        Some((line.file_path.clone(), line.new_line_num))
    }

    #[test]
    fn the_thread_keys_walk_every_thread_of_the_diff_across_files() {
        let mut app = app_with_threads();
        app.diff_view_mut().unwrap().cursor_idx = 0;
        app.diff_view_mut().unwrap().update_active_lines();

        let mut seen = Vec::new();
        for _ in 0..3 {
            press(&mut app, '}');
            seen.push(cursor_line(&app));
        }

        assert_eq!(
            seen,
            [
                Some(("a.rs".to_string(), Some(2))),
                Some(("a.rs".to_string(), Some(3))),
                Some(("b.rs".to_string(), Some(2))),
            ]
        );

        press(&mut app, '}');
        assert_eq!(cursor_line(&app), Some(("b.rs".to_string(), Some(2))));
        assert_eq!(
            app.toast_notice().map(|n| n.text().to_string()),
            None,
            "running out of threads is a notice, not an error"
        );

        press(&mut app, '{');
        assert_eq!(cursor_line(&app), Some(("a.rs".to_string(), Some(3))));
    }

    #[test]
    fn threads_sharing_a_line_are_stepped_through_one_by_one() {
        let mut app = app_with_threads();
        app.current_comments = vec![
            note(1, "first", "a.rs", 2, false),
            note(2, "second", "a.rs", 2, false),
        ];
        app.refresh_diff_threads();
        app.diff_view_mut().unwrap().cursor_idx = 0;
        app.diff_view_mut().unwrap().update_active_lines();
        let focused = |app: &App| {
            app.diff_view()
                .unwrap()
                .focused_thread()
                .map(|thread| thread.id.clone())
        };

        press(&mut app, '}');
        let first = (focused(&app), cursor_line(&app));
        press(&mut app, '}');
        let second = (focused(&app), cursor_line(&app));

        let line = Some(("a.rs".to_string(), Some(2)));
        assert_eq!(first, (Some("first".to_string()), line.clone()));
        assert_eq!(second, (Some("second".to_string()), line));
    }

    const PAIRED_LINES_DIFF: &str = "\
diff --git a/a.rs b/a.rs
--- a/a.rs
+++ b/a.rs
@@ -1,2 +1,2 @@
-old1
-old2
+new1
+new2
";

    fn removed_line_note(id: u64, discussion: &str, old_line: u64) -> DiscussionNote {
        let mut note = note(id, discussion, "a.rs", old_line, false);
        let position = note.position.as_mut().unwrap();
        position.new_line = None;
        position.old_line = Some(old_line);
        note
    }

    fn side_by_side_app(notes: Vec<DiscussionNote>, cursor_idx: usize) -> App {
        let mut app = App::default();
        let mut view = DiffView::new(7, "acme/widget".to_string(), PAIRED_LINES_DIFF.to_string());
        view.focus_on_files = false;
        view.set_side_by_side(true);
        view.cursor_idx = cursor_idx;
        app.open_diff_view(view);
        app.current_comments = notes;
        app.refresh_diff_threads();
        app
    }

    fn focused_row(app: &App) -> (usize, Option<&str>) {
        let view = app.diff_view().unwrap();
        let focused = view.focused_thread().map(|thread| thread.id.as_str());
        (view.cursor_idx, focused)
    }

    #[test]
    fn side_by_side_a_thread_on_the_row_below_is_next_and_never_previous() {
        let first_pair = 4;
        let mut app = side_by_side_app(vec![removed_line_note(1, "old2", 2)], first_pair);

        press(&mut app, '{');
        assert_eq!(focused_row(&app), (first_pair, None));

        press(&mut app, '}');
        assert_eq!(focused_row(&app), (first_pair + 1, Some("old2")));
    }

    #[test]
    fn side_by_side_the_thread_keys_visit_both_sides_of_a_row_before_the_next_row() {
        let hunk_header = 3;
        let mut app = side_by_side_app(
            vec![
                removed_line_note(1, "old1", 1),
                removed_line_note(2, "old2", 2),
                note(3, "new1", "a.rs", 1, false),
            ],
            hunk_header,
        );

        for expected in [(4, Some("old1")), (4, Some("new1")), (5, Some("old2"))] {
            press(&mut app, '}');
            assert_eq!(focused_row(&app), expected);
        }
        for expected in [(4, Some("new1")), (4, Some("old1"))] {
            press(&mut app, '{');
            assert_eq!(focused_row(&app), expected);
        }
    }

    #[test]
    fn a_resolved_thread_stays_collapsed_until_toggled_and_forgets_the_toggle_once_its_state_changes()
     {
        let mut app = app_with_threads();
        let mut view = app.diff_view().unwrap().clone();
        let thread_named = |view: &DiffView, id: &str| {
            view.threads
                .iter()
                .find(|thread| thread.id == id)
                .cloned()
                .unwrap()
        };

        let resolved = thread_named(&view, "b");
        assert!(!view.is_thread_expanded(&resolved));
        view.toggle_thread(&resolved);
        assert!(view.is_thread_expanded(&resolved));

        set_resolved(&mut app.current_comments, "b", false);
        view.refresh_threads(&app.current_comments);
        let reopened = thread_named(&view, "b");
        assert!(
            view.is_thread_expanded(&reopened),
            "open threads show their notes"
        );

        set_resolved(&mut app.current_comments, "b", true);
        view.refresh_threads(&app.current_comments);
        let resolved_again = thread_named(&view, "b");
        assert!(
            !view.is_thread_expanded(&resolved_again),
            "a thread resolved again collapses, whatever it was toggled to before"
        );

        let open = thread_named(&view, "a");
        view.toggle_thread(&open);
        assert!(
            !view.is_thread_expanded(&open),
            "an open thread can be collapsed"
        );
    }

    #[test]
    fn a_refetched_diff_resumes_the_cursor_and_focus_unless_the_diff_changed() {
        let mut app = app_with_threads();
        press(&mut app, '}');
        press(&mut app, '}');
        let before = app.diff_view().unwrap().clone();
        assert_eq!(before.focused_thread_id.as_deref(), Some("b"));

        let mut refetched = DiffView::new(7, "acme/widget".to_string(), DIFF.to_string());
        refetched.resume_from(&before);
        let mut changed = DiffView::new(7, "acme/widget".to_string(), format!("{DIFF}+\n"));
        changed.resume_from(&before);

        let position = |view: &DiffView| {
            (
                view.cursor_idx,
                view.focus_on_files,
                view.focused_thread_id.clone(),
                view.selected_visible_idx,
            )
        };
        assert_eq!(position(&refetched), position(&before));
        assert_ne!(position(&changed), position(&before));
    }

    fn app_with_threads_and_client() -> App {
        let mut app = app_with_threads();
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

    #[test]
    fn a_request_for_the_state_the_thread_already_has_is_refused_so_no_failure_can_flip_it() {
        let mut app = app_with_threads_and_client();
        let tx = app.tx.clone();
        let mut fx = Effects::default();

        request_resolution(
            &mut app,
            ResolutionRequest {
                project: "acme/widget".to_string(),
                mr_iid: 7,
                discussion_id: "b".to_string(),
                resolution_id: "b".to_string(),
                resolved: true,
            },
            &tx,
            &mut fx,
        );

        assert!(fx.into_vec().is_empty(), "no call goes to the forge");
        assert!(!app.thread_resolutions.is_in_flight("b"));
        assert_eq!(
            app.header_notice().map(|n| n.text().to_string()).as_deref(),
            Some("Thread is already resolved.")
        );
    }

    fn resolve_thread_a(app: &mut App) {
        let tx = app.tx.clone();
        request_resolution(
            app,
            ResolutionRequest {
                project: "acme/widget".to_string(),
                mr_iid: 7,
                discussion_id: "a".to_string(),
                resolution_id: "a".to_string(),
                resolved: true,
            },
            &tx,
            &mut Effects::default(),
        );
    }

    fn accept_thread_a(app: &mut App) {
        crate::update::update(
            app,
            Event::ThreadResolutionFinished {
                thread_id: "a".to_string(),
                was_resolved: false,
                result: Ok(()),
            },
        );
    }

    fn fetch_with_thread_a_unresolved(app: &App) -> Event {
        Event::DiffFetched {
            diff_view: Box::new(DiffView::new(
                7,
                "acme/widget".to_string(),
                DIFF.to_string(),
            )),
            comments: Ok(vec![note(1, "a", "a.rs", 2, false)]),
            viewed_files: None,
            fetched_at: app.settles,
        }
    }

    fn state_of_thread_a(app: &App) -> Option<ResolutionState> {
        app.diff_view()?
            .threads
            .iter()
            .find(|thread| thread.id == "a")
            .map(ReviewThread::resolution_state)
    }

    #[test]
    fn a_refetch_keeps_a_thread_resolved_while_its_request_is_in_flight() {
        let _home = crate::config::isolate_home();
        let mut app = app_with_threads_and_client();
        resolve_thread_a(&mut app);

        let fetched = fetch_with_thread_a_unresolved(&app);
        crate::update::update(&mut app, fetched);

        assert_eq!(state_of_thread_a(&app), Some(ResolutionState::Resolved));
    }

    #[test]
    fn a_refetch_started_before_a_resolve_settled_does_not_reopen_the_thread() {
        let _home = crate::config::isolate_home();
        let mut app = app_with_threads_and_client();
        resolve_thread_a(&mut app);
        let fetched_before_the_resolve = fetch_with_thread_a_unresolved(&app);
        accept_thread_a(&mut app);

        crate::update::update(&mut app, fetched_before_the_resolve);

        assert_eq!(state_of_thread_a(&app), Some(ResolutionState::Resolved));
    }

    #[test]
    fn a_refetch_started_after_a_resolve_settled_shows_a_thread_reopened_since() {
        let _home = crate::config::isolate_home();
        let mut app = app_with_threads_and_client();
        resolve_thread_a(&mut app);
        accept_thread_a(&mut app);

        let fetched = fetch_with_thread_a_unresolved(&app);
        crate::update::update(&mut app, fetched);

        assert_eq!(state_of_thread_a(&app), Some(ResolutionState::Unresolved));
    }

    #[test]
    fn the_open_threads_overview_follows_the_optimistic_flip_and_its_rollback() {
        let mut app = app_with_threads();
        let overview =
            crate::app::ReviewThreadsOverview::new(&app.current_comments, app.diff_view().unwrap());
        app.open_review_threads(overview);
        let state_in_overview = |app: &App| {
            app.review_threads()
                .and_then(|overview| overview.threads.iter().find(|thread| thread.id == "a"))
                .map(|thread| thread.resolution_state())
        };

        set_resolved(&mut app.current_comments, "a", true);
        app.refresh_diff_threads();
        assert_eq!(state_in_overview(&app), Some(ResolutionState::Resolved));

        crate::update::update(
            &mut app,
            Event::ThreadResolutionFinished {
                thread_id: "a".to_string(),
                was_resolved: false,
                result: Err("refused".to_string()),
            },
        );
        assert_eq!(state_in_overview(&app), Some(ResolutionState::Unresolved));
    }
}

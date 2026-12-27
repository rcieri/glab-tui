//! Opening, keys and background work of the comments panel
//! (`Modal::Comments`, state in `comments_panel`).
//!
//! The panel never awaits: opening and every refresh queue a fetch whose
//! `Event::CommentsFetched` goes through the scoped sender, so a reply that
//! outlives a scope switch is dropped. Each fetch stores a new request tag
//! on the panel and only the reply carrying the latest one is listed, so an
//! older read finishing last cannot bring back notes a newer one replaced.
//! A resolve runs as one task that
//! reports `Event::CommandCompleted`. A post reports `Event::CommentPosted`
//! for its conversation instead, and the input row keeps the text, taking
//! no keys, until then: an accepted post clears it, a failed one leaves it
//! to retry. `update::events` refetches the open panel after every
//! successful mutation, so what the forge accepted is what the panel then
//! lists.

use crate::app::{App, Modal};
use crate::comments_panel::{CommentsPanel, DiffHandoff};
use crate::domain::client::GitlabClient;
use crate::domain::comments::{self, CommentEntity, CommentTarget, Posting, is_settled};
use crate::effect::{EditPurpose, Effects, ForegroundJob};
use crate::event::{CommandOutcome, Event};
use crate::keybinding::{KeyPress, is_shortcut};
use crate::keymap::{Action, KeyContext};
use crate::notice::RequestTag;
use crate::tab::Tab;
use crossterm::event::{KeyCode, KeyModifiers};
use tokio::sync::mpsc::UnboundedSender;

/// What a key did to the open panel.
enum Outcome {
    Keep,
    Close,
}

const NO_THREAD_SELECTED: &str = "No thread selected. Press n to start a new comment.";
const NO_CLIENT_TO_POST: &str = "No backend client available to post the comment";

pub fn open_for_selected_issue(app: &mut App, tx: &UnboundedSender<Event>, fx: &mut Effects) {
    let Some(issue) = app.issues.cursor_row() else {
        return;
    };
    let target = CommentTarget {
        entity: CommentEntity::Issue,
        project: app.scope.project_of(&issue.project_path).to_string(),
        iid: issue.iid,
    };
    open(app, target, tx, fx);
}

pub fn open_for_selected_mr(app: &mut App, tx: &UnboundedSender<Event>, fx: &mut Effects) {
    let Some((project, iid)) = app.selected_mr_ref() else {
        return;
    };
    let target = CommentTarget {
        entity: CommentEntity::MergeRequest,
        project,
        iid,
    };
    open(app, target, tx, fx);
}

fn open(app: &mut App, target: CommentTarget, tx: &UnboundedSender<Event>, fx: &mut Effects) {
    if app.gitlab_client.is_none() {
        app.show_error("No backend client available to fetch comments".to_string());
        return;
    }
    app.open_comments_panel(CommentsPanel::new(target));
    refetch_open_panel(app, fx, tx);
}

pub fn refetch_open_panel(app: &mut App, fx: &mut Effects, tx: &UnboundedSender<Event>) {
    let Some(client) = app.gitlab_client.clone() else {
        return;
    };
    if app.comments_panel().is_none() {
        return;
    }
    let request = app.next_request_tag();
    let scoped = app.scoped_sender(tx.clone());
    let Some(panel) = app.comments_panel_mut() else {
        return;
    };
    panel.request = Some(request);
    let target = panel.target.clone();
    fx.spawn(async move {
        let result = comments::list_notes(&client, &target)
            .await
            .map_err(|error| format!("{error:#}"));
        let _ = scoped.send(Event::CommentsFetched { request, result });
    });
}

/// Lists the fetched notes when they answer the open panel's latest read. A
/// reply for a panel that has since closed, moved to another conversation or
/// started a newer read is dropped.
pub fn apply_fetched(
    app: &mut App,
    request: RequestTag,
    result: Result<Vec<crate::domain::mr::DiscussionNote>, String>,
) {
    let Some(panel) = app
        .comments_panel_mut()
        .filter(|panel| panel.request == Some(request))
    else {
        return;
    };
    match result {
        Ok(notes) => panel.apply_notes(&notes),
        Err(error) => {
            panel.fail(error.clone());
            app.show_cli_error(format!("Failed to load comments: {error}"));
        }
    }
}

/// Moves the diff cursor onto the thread the panel was opened at and closes
/// the panel, once the diff it asked for is on screen. A panel holding an
/// answer, or whose thread's file left the diff, stays open above the diff.
/// A diff the panel did not ask for leaves it, and every overlay above it,
/// where it was.
pub fn land_in_diff(app: &mut App, project: &str, mr_iid: u64) {
    let Some(panel) = app.comments_panel_mut() else {
        return;
    };
    let Some(handoff) = panel.take_diff_handoff(project, mr_iid) else {
        return;
    };
    let is_composing = panel.compose.is_some();
    let has_landed = crate::handlers::diff_view::jump_to_anchor(app, &handoff.position);
    if has_landed && !is_composing {
        app.close_comments_panel();
    }
}

/// Keys while the comments panel is the top overlay.
pub fn handle_key(
    app: &mut App,
    key_event: &KeyPress,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) {
    let Some(mut panel) = app.pop_comments_panel() else {
        return;
    };
    let outcome = if panel.compose.is_some() {
        handle_compose_key(app, &mut panel, key_event, tx, fx);
        Outcome::Keep
    } else {
        match app
            .config
            .keybindings
            .resolve(KeyContext::Comments, key_event)
        {
            Some(action) => run_action(app, &mut panel, action, tx, fx),
            None => Outcome::Keep,
        }
    };
    if matches!(outcome, Outcome::Keep) {
        app.push_modal(Modal::Comments(panel));
    }
}

fn run_action(
    app: &mut App,
    panel: &mut CommentsPanel,
    action: Action,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) -> Outcome {
    match action {
        Action::CommentsNextThread => panel.next(),
        Action::CommentsPreviousThread => panel.previous(),
        Action::CommentsFirstThread => panel.first(),
        Action::CommentsLastThread => panel.last(),
        Action::CommentsScrollDown => panel.scroll_by(1),
        Action::CommentsScrollUp => panel.scroll_by(-1),
        Action::CommentsReply => {
            if panel.begin_reply().is_none() {
                app.show_error(NO_THREAD_SELECTED.to_string());
            }
        }
        Action::CommentsReplyInEditor => match panel.selected_thread() {
            Some(thread) => fx.suspend(ForegroundJob::Edit {
                text: String::new(),
                file_suffix: ".md".to_string(),
                purpose: EditPurpose::PanelComment {
                    posting: Posting::for_reply(thread),
                },
            }),
            None => app.show_error(NO_THREAD_SELECTED.to_string()),
        },
        Action::CommentsNewComment => panel.begin_new_comment(),
        Action::CommentsToggleResolved => toggle_resolved(app, panel, tx, fx),
        Action::CommentsOpenDiff => open_diff(app, panel, tx, fx),
        Action::CommentsToggleResolvedVisible => panel.toggle_hide_resolved(),
        Action::CommentsClose => return Outcome::Close,
        _ => {}
    }
    Outcome::Keep
}

fn handle_compose_key(
    app: &mut App,
    panel: &mut CommentsPanel,
    key_event: &KeyPress,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) {
    let Some(compose) = panel.compose.as_mut() else {
        return;
    };
    if compose.sending {
        return;
    }
    if key_event.modifiers.contains(KeyModifiers::CONTROL) && key_event.code == KeyCode::Char('e') {
        fx.suspend(ForegroundJob::Edit {
            text: compose.buffer.value().to_string(),
            file_suffix: ".md".to_string(),
            purpose: EditPurpose::PanelComment {
                posting: compose.posting.clone(),
            },
        });
        return;
    }
    match key_event.code {
        KeyCode::Esc => panel.compose = None,
        KeyCode::Enter => {
            let body = compose.buffer.value().trim().to_string();
            if body.is_empty() {
                return;
            }
            let Some(client) = app.gitlab_client.clone() else {
                app.show_error(NO_CLIENT_TO_POST.to_string());
                return;
            };
            compose.sending = true;
            let posting = compose.posting.clone();
            spawn_post(app, client, panel.target.clone(), posting, body, tx, fx);
        }
        KeyCode::Char(_) if is_shortcut(key_event.code, key_event.modifiers) => {}
        KeyCode::Char(_)
        | KeyCode::Backspace
        | KeyCode::Delete
        | KeyCode::Left
        | KeyCode::Right => compose.buffer.apply_edit_key(key_event.code),
        _ => {}
    }
}

/// Posts what the editor saved for the open panel, holding it in the input
/// row until the forge answers. Saving nothing, or the input row's text
/// unchanged, leaves the panel and that row as they were.
pub fn post_from_editor(
    app: &mut App,
    posting: Posting,
    text: String,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) {
    if text.trim().is_empty() {
        return;
    }
    let client = app.gitlab_client.clone();
    let Some(panel) = app.comments_panel_mut() else {
        return;
    };
    let is_unchanged = panel
        .compose
        .as_ref()
        .is_some_and(|compose| compose.buffer.value().trim() == text);
    if is_unchanged {
        return;
    }
    panel.hold_post(posting.clone(), text.clone());
    let Some(client) = client else {
        app.show_error(NO_CLIENT_TO_POST.to_string());
        return;
    };
    if let Some(compose) = panel.compose.as_mut() {
        compose.sending = true;
    }
    let target = panel.target.clone();
    spawn_post(app, client, target, posting, text, tx, fx);
}

/// Posts `body` in the background. Its outcome comes back as
/// `Event::CommentPosted` for `target`, since `CommandCompleted` names only a
/// tab and could not tell this post from the panel's other mutations.
fn spawn_post(
    app: &App,
    client: GitlabClient,
    target: CommentTarget,
    posting: Posting,
    body: String,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) {
    let label = entity_label(app, &target);
    let description = match posting {
        Posting::Reply { .. } => format!("Replying to a thread on {label}"),
        Posting::NewComment => format!("Commenting on {label}"),
    };
    let tx = tx.clone();
    let _ = tx.send(Event::CommandStarted(description));
    fx.spawn(async move {
        let result = comments::post(&client, &target, &posting, &body)
            .await
            .map_err(|error| format!("{error:#}"));
        let _ = tx.send(Event::CommentPosted { target, result });
    });
}

/// Ends the post in flight in the panel it was sent from: an accepted post
/// clears the input row, a failed one leaves the text there to retry. A reply
/// for a panel that has since closed or moved to another conversation changes
/// nothing.
pub fn settle_post(app: &mut App, target: &CommentTarget, result: &Result<(), String>) {
    let Some(panel) = app.comments_panel_mut().filter(|panel| {
        panel.target == *target && panel.compose.as_ref().is_some_and(|c| c.sending)
    }) else {
        return;
    };
    match result {
        Ok(()) => panel.compose = None,
        Err(_) => {
            if let Some(compose) = panel.compose.as_mut() {
                compose.sending = false;
            }
        }
    }
}

fn toggle_resolved(
    app: &mut App,
    panel: &CommentsPanel,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) {
    let Some(thread) = panel.selected_thread() else {
        app.show_error(NO_THREAD_SELECTED.to_string());
        return;
    };
    if !thread.is_resolvable() {
        app.show_error("This thread is a plain comment and cannot be resolved.".to_string());
        return;
    }
    let Some(client) = app.gitlab_client.clone() else {
        return;
    };
    let thread_id = thread.id.clone();
    let target = panel.target.clone();
    let resolve = !is_settled(thread);
    let verb = if resolve { "Resolving" } else { "Reopening" };
    let description = format!("{verb} a thread on {}", entity_label(app, &target));
    spawn_mutation(target.entity, description, tx, fx, async move {
        comments::set_resolved(&client, &target, &thread_id, resolve).await
    });
}

fn open_diff(
    app: &mut App,
    panel: &mut CommentsPanel,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) {
    if panel.target.entity == CommentEntity::Issue {
        app.show_error("An issue has no diff to open.".to_string());
        return;
    }
    let Some(position) = panel.selected_diff_position().cloned() else {
        app.show_error("General comments are not attached to a line in the diff.".to_string());
        return;
    };
    if app.diff_loading {
        return;
    }
    panel.awaiting_diff = Some(DiffHandoff {
        project: panel.target.project.clone(),
        mr_iid: panel.target.iid,
        position,
    });
    crate::handlers::tabs::spawn_open_diff(
        app,
        tx,
        panel.target.iid,
        panel.target.project.clone(),
        crate::fetch::DiffScope::Whole,
        fx,
    );
}

/// Runs `task` in the background and reports its outcome on the tab of the
/// conversation, which refetches that tab and the open panel.
fn spawn_mutation(
    entity: CommentEntity,
    description: String,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
    task: impl Future<Output = anyhow::Result<()>> + Send + 'static,
) {
    let tab = tab_of(entity);
    let tx = tx.clone();
    let _ = tx.send(Event::CommandStarted(description));
    fx.spawn(async move {
        let result = task
            .await
            .map(|()| CommandOutcome::Mutated)
            .map_err(|error| format!("{error:#}"));
        let _ = tx.send(Event::CommandCompleted(tab, result));
    });
}

pub fn tab_of(entity: CommentEntity) -> Tab {
    match entity {
        CommentEntity::Issue => Tab::Issues,
        CommentEntity::MergeRequest => Tab::MergeRequests,
    }
}

fn entity_label(app: &App, target: &CommentTarget) -> String {
    let name = match target.entity {
        CommentEntity::Issue => "Issue",
        CommentEntity::MergeRequest => app.kind().term("mr_short"),
    };
    format!("{name} #{}", target.iid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::DiffView;
    use crate::domain::mr::DiscussionNote;
    use crossterm::event::KeyEvent;

    const NOTES: &str = r#"[
        {"id": 1, "body": "inline question", "author": {"username": "sam"},
         "created_at": "2026-01-01T00:00:00Z", "system": false, "discussion_id": "d1",
         "resolvable": true, "resolved": false,
         "position": {"new_path": "src/auth.rs", "old_path": "src/auth.rs", "new_line": 41}},
        {"id": 2, "body": "plain remark", "author": {"username": "li"},
         "created_at": "2026-01-02T00:00:00Z", "system": false, "discussion_id": "d2"}
    ]"#;

    fn app_with_panel(entity: CommentEntity) -> App {
        let mut app = App::default();
        let mut panel = CommentsPanel::new(CommentTarget {
            entity,
            project: "group/repo".to_string(),
            iid: 42,
        });
        let notes: Vec<DiscussionNote> = serde_json::from_str(NOTES).expect("notes parse");
        panel.apply_notes(&notes);
        app.open_comments_panel(panel);
        app
    }

    fn press(app: &mut App, code: KeyCode) -> Effects {
        let tx = app.tx.clone();
        let mut fx = Effects::default();
        handle_key(app, &KeyPress::from(KeyEvent::from(code)), &tx, &mut fx);
        fx
    }

    fn toast(app: &App) -> Option<&str> {
        app.toast_notice().map(crate::notice::Notice::text)
    }

    #[tokio::test]
    async fn typing_a_reply_fills_the_input_row_and_esc_discards_it() {
        let mut app = app_with_panel(CommentEntity::MergeRequest);

        press(&mut app, KeyCode::Char('r'));
        press(&mut app, KeyCode::Char('h'));
        press(&mut app, KeyCode::Char('i'));
        let typed = app
            .comments_panel()
            .and_then(|panel| panel.compose.as_ref())
            .map(|compose| compose.buffer.value().to_string());
        press(&mut app, KeyCode::Esc);

        assert_eq!(typed.as_deref(), Some("hi"));
        assert!(app.comments_panel().is_some_and(|p| p.compose.is_none()));
    }

    #[tokio::test]
    async fn a_reply_key_typed_into_the_input_row_is_text_not_a_command() {
        let mut app = app_with_panel(CommentEntity::MergeRequest);
        press(&mut app, KeyCode::Char('n'));

        press(&mut app, KeyCode::Char('c'));
        press(&mut app, KeyCode::Char('x'));

        let panel = app
            .comments_panel()
            .expect("typing does not close the panel");
        assert_eq!(panel.compose.as_ref().map(|c| c.buffer.value()), Some("cx"));
    }

    #[tokio::test]
    async fn an_empty_reply_posts_nothing_and_stays_open() {
        let mut app = app_with_panel(CommentEntity::MergeRequest);
        press(&mut app, KeyCode::Char('r'));

        let fx = press(&mut app, KeyCode::Enter);

        assert!(fx.into_vec().is_empty());
        assert!(app.comments_panel().is_some_and(|p| p.compose.is_some()));
    }

    #[tokio::test]
    async fn resolving_a_plain_comment_is_refused_without_a_call() {
        let mut app = app_with_panel(CommentEntity::MergeRequest);
        press(&mut app, KeyCode::Char('j'));

        let fx = press(&mut app, KeyCode::Char('x'));

        assert!(fx.into_vec().is_empty());
        assert_eq!(
            toast(&app),
            Some("This thread is a plain comment and cannot be resolved.")
        );
    }

    #[tokio::test]
    async fn enter_on_an_issue_says_it_has_no_diff() {
        let mut app = app_with_panel(CommentEntity::Issue);

        press(&mut app, KeyCode::Enter);

        assert_eq!(toast(&app), Some("An issue has no diff to open."));
    }

    #[tokio::test]
    async fn enter_on_a_general_comment_keeps_the_panel_open() {
        let mut app = app_with_panel(CommentEntity::MergeRequest);
        press(&mut app, KeyCode::Char('j'));

        press(&mut app, KeyCode::Enter);

        assert_eq!(
            toast(&app),
            Some("General comments are not attached to a line in the diff.")
        );
        assert!(app.comments_panel().is_some());
    }

    #[tokio::test]
    async fn the_close_keys_close_the_panel() {
        let mut app = app_with_panel(CommentEntity::MergeRequest);
        press(&mut app, KeyCode::Char('c'));
        assert!(app.comments_panel().is_none());

        let mut app = app_with_panel(CommentEntity::MergeRequest);
        press(&mut app, KeyCode::Esc);
        assert!(app.comments_panel().is_none());
    }

    #[tokio::test]
    async fn a_remapped_reply_key_replaces_the_default() {
        let mut app = app_with_panel(CommentEntity::MergeRequest);
        app.config.keybindings.set(Action::CommentsReply, &["m"]);

        press(&mut app, KeyCode::Char('r'));
        assert!(app.comments_panel().is_some_and(|p| p.compose.is_none()));
        press(&mut app, KeyCode::Char('m'));

        assert!(app.comments_panel().is_some_and(|p| p.compose.is_some()));
    }

    #[tokio::test]
    async fn a_reply_the_panel_did_not_ask_for_is_dropped() {
        let mut app = app_with_panel(CommentEntity::MergeRequest);
        let unrequested = app.next_request_tag();

        apply_fetched(&mut app, unrequested, Err("boom".to_string()));

        assert_eq!(toast(&app), None);
        assert_eq!(
            app.comments_panel().map(|p| p.load.clone()),
            Some(crate::comments_panel::LoadState::Loaded)
        );
    }

    #[tokio::test]
    async fn an_older_read_finishing_last_keeps_the_newer_notes() {
        let mut app = app_with_panel(CommentEntity::MergeRequest);
        let older = app.next_request_tag();
        let latest = app.next_request_tag();
        if let Some(panel) = app.comments_panel_mut() {
            panel.request = Some(latest);
        }
        let notes: Vec<DiscussionNote> = serde_json::from_str(NOTES).expect("notes parse");

        apply_fetched(&mut app, latest, Ok(Vec::new()));
        apply_fetched(&mut app, older, Ok(notes));

        assert_eq!(
            app.comments_panel().map(|p| p.visible_threads().count()),
            Some(0)
        );
    }

    #[tokio::test]
    async fn a_diff_the_panel_did_not_ask_for_keeps_the_overlays_above_it() {
        let mut app = app_with_panel(CommentEntity::MergeRequest);
        app.open_help();

        land_in_diff(&mut app, "group/repo", 1);

        assert!(matches!(app.top_modal(), Some(Modal::Help)));
        assert!(app.comments_panel().is_some());
    }

    fn await_diff(app: &mut App) {
        let position = serde_json::from_str(
            r#"{"new_path": "src/auth.rs", "old_path": "src/auth.rs", "new_line": 41}"#,
        )
        .expect("position parses");
        if let Some(panel) = app.comments_panel_mut() {
            panel.awaiting_diff = Some(DiffHandoff {
                project: "group/repo".to_string(),
                mr_iid: 42,
                position,
            });
        }
    }

    const AUTH_DIFF: &str = "\
diff --git a/src/auth.rs b/src/auth.rs
--- a/src/auth.rs
+++ b/src/auth.rs
@@ -40,2 +40,3 @@
 fn check() {
+    validate();
 }
";

    #[tokio::test]
    async fn the_diff_the_panel_asked_for_closes_it() {
        let mut app = app_with_panel(CommentEntity::MergeRequest);
        await_diff(&mut app);
        app.open_diff_view(DiffView::new(
            42,
            "group/repo".to_string(),
            AUTH_DIFF.to_string(),
        ));

        land_in_diff(&mut app, "group/repo", 42);

        assert!(app.comments_panel().is_none());
    }

    #[tokio::test]
    async fn a_diff_without_the_thread_file_keeps_the_panel_open() {
        let mut app = app_with_panel(CommentEntity::MergeRequest);
        await_diff(&mut app);
        let other_file = AUTH_DIFF.replace("src/auth.rs", "src/other.rs");
        app.open_diff_view(DiffView::new(42, "group/repo".to_string(), other_file));

        land_in_diff(&mut app, "group/repo", 42);

        assert!(
            app.comments_panel()
                .is_some_and(|p| p.awaiting_diff.is_none())
        );
        assert_eq!(
            toast(&app),
            Some("src/auth.rs is no longer part of this diff.")
        );
    }

    #[tokio::test]
    async fn an_answer_typed_while_the_diff_loads_keeps_the_panel_open() {
        let mut app = app_with_panel(CommentEntity::MergeRequest);
        await_diff(&mut app);
        press(&mut app, KeyCode::Char('n'));
        press(&mut app, KeyCode::Char('o'));
        press(&mut app, KeyCode::Char('k'));
        app.open_diff_view(DiffView::new(
            42,
            "group/repo".to_string(),
            AUTH_DIFF.to_string(),
        ));

        land_in_diff(&mut app, "group/repo", 42);

        assert_eq!(typed_text(&app).as_deref(), Some("ok"));
        assert_eq!(
            app.diff_view().and_then(DiffView::cursor_file_position),
            Some(("src/auth.rs".to_string(), Some(41)))
        );
    }

    fn typed_text(app: &App) -> Option<String> {
        app.comments_panel()
            .and_then(|panel| panel.compose.as_ref())
            .map(|compose| compose.buffer.value().to_string())
    }

    fn start_sending(app: &mut App, text: &str) {
        press(app, KeyCode::Char('r'));
        if let Some(compose) = app.comments_panel_mut().and_then(|p| p.compose.as_mut()) {
            compose.buffer.set_value(text.to_string());
            compose.sending = true;
        }
    }

    fn target(app: &App) -> CommentTarget {
        app.comments_panel()
            .map(|panel| panel.target.clone())
            .expect("a panel is open")
    }

    #[tokio::test]
    async fn enter_without_a_client_keeps_the_reply_and_says_why() {
        let mut app = app_with_panel(CommentEntity::MergeRequest);
        press(&mut app, KeyCode::Char('r'));
        press(&mut app, KeyCode::Char('o'));
        press(&mut app, KeyCode::Char('k'));

        let fx = press(&mut app, KeyCode::Enter);

        assert!(fx.into_vec().is_empty());
        assert_eq!(typed_text(&app).as_deref(), Some("ok"));
        assert_eq!(toast(&app), Some(NO_CLIENT_TO_POST));
    }

    fn type_ok_and_close_editor_with(app: &mut App, saved: &str) {
        press(app, KeyCode::Char('n'));
        press(app, KeyCode::Char('o'));
        press(app, KeyCode::Char('k'));
        let tx = app.tx.clone();
        post_from_editor(
            app,
            Posting::NewComment,
            saved.to_string(),
            &tx,
            &mut Effects::default(),
        );
    }

    #[tokio::test]
    async fn a_draft_the_editor_left_unchanged_returns_to_the_input_row() {
        let mut app = app_with_panel(CommentEntity::MergeRequest);

        type_ok_and_close_editor_with(&mut app, "ok");

        assert_eq!(typed_text(&app).as_deref(), Some("ok"));
        assert_eq!(toast(&app), None, "nothing tried to post");
    }

    #[tokio::test]
    async fn a_draft_changed_in_the_editor_is_posted() {
        let mut app = app_with_panel(CommentEntity::MergeRequest);

        type_ok_and_close_editor_with(&mut app, "ok, done");

        assert_eq!(typed_text(&app).as_deref(), Some("ok, done"));
        assert_eq!(toast(&app), Some(NO_CLIENT_TO_POST));
    }

    #[tokio::test]
    async fn a_refused_post_leaves_its_text_in_the_input_row_to_retry() {
        let mut app = app_with_panel(CommentEntity::MergeRequest);
        start_sending(&mut app, "Done");
        let target = target(&app);

        settle_post(&mut app, &target, &Err("403 Forbidden".to_string()));

        let compose = app.comments_panel().and_then(|p| p.compose.as_ref());
        assert_eq!(compose.map(|c| c.buffer.value()), Some("Done"));
        assert_eq!(compose.map(|c| c.sending), Some(false));
    }

    #[tokio::test]
    async fn an_accepted_post_clears_the_input_row() {
        let mut app = app_with_panel(CommentEntity::MergeRequest);
        start_sending(&mut app, "Done");
        let target = target(&app);

        settle_post(&mut app, &target, &Ok(()));

        assert!(app.comments_panel().is_some_and(|p| p.compose.is_none()));
    }

    #[tokio::test]
    async fn a_post_result_for_another_conversation_leaves_the_row_sending() {
        let mut app = app_with_panel(CommentEntity::MergeRequest);
        start_sending(&mut app, "Done");
        let other = CommentTarget {
            entity: CommentEntity::MergeRequest,
            project: "group/repo".to_string(),
            iid: 7,
        };

        settle_post(&mut app, &other, &Ok(()));

        let compose = app.comments_panel().and_then(|p| p.compose.as_ref());
        assert_eq!(compose.map(|c| c.sending), Some(true));
    }

    #[tokio::test]
    async fn keys_typed_while_a_post_is_sending_change_nothing() {
        let mut app = app_with_panel(CommentEntity::MergeRequest);
        start_sending(&mut app, "Done");

        press(&mut app, KeyCode::Char('x'));
        press(&mut app, KeyCode::Backspace);
        let fx = press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Esc);

        assert!(fx.into_vec().is_empty());
        assert_eq!(typed_text(&app).as_deref(), Some("Done"));
    }
}

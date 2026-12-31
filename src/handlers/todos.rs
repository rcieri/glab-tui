//! Todos tab actions: GitLab todos and GitHub notifications.

//! Todos tab actions: GitLab todos and GitHub notifications.
//!
//! - The read filter lives on `GitlabClient::show_read_notifications` (default
//!   `false`, unread only). `App::toggle_show_read_todos` flips it, and the
//!   refetch drops a list fetched before it.
//! - Mutations report `Event::TodoChanged(TodoChange, Result)`. On success
//!   `App::apply_todo_change` updates `app.todos` in place (no refetch): read
//!   and done items are restated while the tab shows them and dropped
//!   otherwise, and GitHub's done notifications always leave the list.
//! - Batch selection: `App::selected_todos` is filled by `select_todo`
//!   (`Space`), `selection_toggle` (`v`), and `select_all`. With a selection,
//!   `mark_as_read` and `mark_as_done` act on `App::todo_ids_to_act_on` and
//!   clear the selection (`mark_as_read` skips already-read items via
//!   `App::unread_todo_ids_to_act_on`).
//! - Inspector: `Enter` opens the target on this tab, so `toggle_preview` (`p`)
//!   shows the preview (`build_todo_document`). GitLab fills `body` from the
//!   todo list; GitHub fetches `Notification::detail_api_path` on `Event::Tick`
//!   via `fetch::dispatch_inspected_todo_detail_fetch` ->
//!   `Event::TodoDetailFetched`. Failures stay in `App::failed_todo_details`
//!   until the next list refresh. `set_todos` keeps a fetched body while
//!   `updated_at` is unchanged.
//! - `Notification::reference` (`!N` for GitLab MR, `#N` otherwise, `None` for
//!   targets without a view) and `type_label` (`MR` / `PR` / `Issue`) feed the
//!   ID and Type columns, inspector, out-of-scope error, and `copy_reference`.
//!   `target_type` remains a search and filter alias.
//! - GitLab todos have no read state: `mark_notification_as_read` and
//!   `mark_notification_as_done` both run `glab todo done`.
//! - `mark_as_read` and `Enter` share `activate_todo`: a batch selection is
//!   marked read, otherwise `open_selected` jumps to the highlighted todo in
//!   its own project (`Scope::contains_project`, `App::focus_issue` /
//!   `focus_mr`), raising an error and leaving it unread if out of scope or
//!   unviewable.

use crate::app::{App, ConfirmAction, SubmitDialog};
use crate::domain::client::GitlabClient;
use crate::domain::notifications::{self, Notification, NotificationTarget, TodoChange};
use crate::effect::Effects;
use crate::event::Event;
use crate::keymap::Action;
use crate::tab::Tab;
use tokio::sync::mpsc::UnboundedSender;

pub fn activate_todo(app: &mut App, tx: &UnboundedSender<Event>, fx: &mut Effects) {
    if app.selected_todos.is_empty() {
        open_selected(app, tx, fx);
    } else {
        mark_selected_read(app, tx, fx);
    }
}

/// Opens the highlighted todo's issue or MR/PR and marks the todo read. A
/// todo with nothing to open here stays unread.
fn open_selected(app: &mut App, tx: &UnboundedSender<Event>, fx: &mut Effects) {
    let Some(todo) = app.selected_todo().cloned() else {
        return;
    };
    let Some(client) = backend_client(app) else {
        return;
    };
    if !jump_to_target(app, &client, &todo, tx, fx) || !todo.is_unread() {
        return;
    }
    spawn_marks(tx, client, vec![todo.id], Mark::Read, fx);
}

fn mark_selected_read(app: &mut App, tx: &UnboundedSender<Event>, fx: &mut Effects) {
    mark_selection(app, tx, Mark::Read, fx);
}

/// Marks every selected todo done, or the highlighted one without a
/// selection.
pub fn mark_selected_done(app: &mut App, tx: &UnboundedSender<Event>, fx: &mut Effects) {
    mark_selection(app, tx, Mark::Done, fx);
}

#[derive(Clone, Copy)]
enum Mark {
    Read,
    Done,
}

impl Mark {
    fn change(self, ids: Vec<String>) -> TodoChange {
        match self {
            Mark::Read => TodoChange::MarkedRead(ids),
            Mark::Done => TodoChange::MarkedDone(ids),
        }
    }

    async fn apply(self, client: &GitlabClient, id: &str) -> anyhow::Result<()> {
        match self {
            Mark::Read => notifications::mark_notification_as_read(client, id).await,
            Mark::Done => notifications::mark_notification_as_done(client, id).await,
        }
    }
}

fn mark_selection(app: &mut App, tx: &UnboundedSender<Event>, mark: Mark, fx: &mut Effects) {
    let ids = match mark {
        Mark::Read => app.unread_todo_ids_to_act_on(),
        Mark::Done => app.todo_ids_to_act_on(),
    };
    if ids.is_empty() {
        if matches!(mark, Mark::Read) && !app.selected_todos.is_empty() {
            app.clear_selections();
            let todos = app.kind().term("todo_plural").to_lowercase();
            app.show_notice(format!("The selected {todos} are already read"));
        }
        return;
    }
    let Some(client) = backend_client(app) else {
        return;
    };
    app.clear_selections();
    spawn_marks(tx, client, ids, mark, fx);
}

/// Reports the accepted and the failed ids as one `TodoChange` each, so a
/// batch raises at most one toast.
fn spawn_marks(
    tx: &UnboundedSender<Event>,
    client: GitlabClient,
    ids: Vec<String>,
    mark: Mark,
    fx: &mut Effects,
) {
    let tx = tx.clone();
    fx.spawn(async move {
        let mut marked = Vec::new();
        let mut failed = Vec::new();
        let mut errors: Vec<String> = Vec::new();
        for (i, id) in ids.into_iter().enumerate() {
            if i > 0 {
                crate::backend::rate_limit::pace_bulk_operation().await;
            }
            match mark.apply(&client, &id).await {
                Ok(()) => marked.push(id),
                Err(error) => {
                    failed.push(id);
                    let error = format!("{error:#}");
                    if !errors.contains(&error) {
                        errors.push(error);
                    }
                }
            }
        }
        if !marked.is_empty() {
            let _ = tx.send(Event::TodoChanged(mark.change(marked), Ok(())));
        }
        if !failed.is_empty() {
            let _ = tx.send(Event::TodoChanged(
                mark.change(failed),
                Err(errors.join("; ")),
            ));
        }
    });
}

pub fn unsubscribe_selected(app: &mut App, tx: &UnboundedSender<Event>, fx: &mut Effects) {
    let Some(todo) = app.selected_todo().cloned() else {
        return;
    };
    let Some(client) = backend_client(app) else {
        return;
    };
    spawn_todo_change(
        tx,
        TodoChange::Unsubscribed(todo.id.clone()),
        async move { notifications::unsubscribe_from_notification(&client, &todo).await },
        fx,
    );
}

/// Asks before marking everything read: neither GitLab nor GitHub can undo
/// it in bulk.
pub fn confirm_mark_all_read(app: &mut App) {
    app.open_submit_dialog(SubmitDialog::build(ConfirmAction::MarkAllTodosRead, app));
}

pub fn mark_all_read(app: &mut App, tx: &UnboundedSender<Event>, fx: &mut Effects) {
    let Some(client) = backend_client(app) else {
        return;
    };
    spawn_todo_change(
        tx,
        TodoChange::MarkedAllRead,
        async move { notifications::mark_all_notifications_as_read(&client).await },
        fx,
    );
}

/// Switches the tab between unread-only and everything, and refetches it.
pub fn toggle_show_read(app: &mut App, tx: &UnboundedSender<Event>, fx: &mut Effects) {
    app.toggle_show_read_todos();
    let Some(client) = app.gitlab_client.clone() else {
        return;
    };
    crate::fetch::spawn_tab_refresh(fx, &client, app, Tab::Todos, tx);
}

fn backend_client(app: &mut App) -> Option<GitlabClient> {
    let client = app.gitlab_client.clone();
    if client.is_none() {
        app.show_error("No backend client available".to_string());
    }
    client
}

/// Runs a todo mutation in the background and reports it as `TodoChanged`,
/// which updates the list on success and raises the error otherwise.
fn spawn_todo_change(
    tx: &UnboundedSender<Event>,
    change: TodoChange,
    task: impl Future<Output = anyhow::Result<()>> + Send + 'static,
    fx: &mut Effects,
) {
    let tx = tx.clone();
    fx.spawn(async move {
        let result = task.await.map_err(|e| format!("{e:#}"));
        let _ = tx.send(Event::TodoChanged(change, result));
    });
}

/// Selects the todo's issue or MR/PR in its own project, fetching it when the
/// list does not hold it. Targets outside the scope cannot be listed here.
/// Returns `false`, after raising the reason, when there is nothing to open.
fn jump_to_target(
    app: &mut App,
    client: &GitlabClient,
    todo: &Notification,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) -> bool {
    let Some(target) = todo.target() else {
        app.show_error(format!(
            "{} {}s have no view in glab-tui.",
            todo.target_type,
            app.kind().term("todo").to_lowercase(),
        ));
        return false;
    };
    let project = todo.project_path.as_str();
    let iid = todo.target_iid;
    if !app.scope.contains_project(project) {
        let reference = todo.reference(app.kind()).unwrap_or_default();
        let open_in_browser = app.config.keybindings.display(Action::TodosOpenInBrowser);
        app.show_error(format!(
            "{project}{reference} is outside {}. Press {open_in_browser} to open it in the browser.",
            app.scope
        ));
        return false;
    }
    match target {
        NotificationTarget::Issue => {
            crate::handlers::tabs::focus_or_fetch_issue(app, client, project, iid, tx, fx);
        }
        NotificationTarget::MergeRequest => {
            crate::handlers::tabs::focus_or_fetch_mr(app, client, project, iid, tx, fx);
        }
    }
    true
}

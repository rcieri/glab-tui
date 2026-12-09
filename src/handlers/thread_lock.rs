//! The lock and unlock dialog of an issue or MR/PR (`toggle_lock`): which
//! dialog a row gets and the calls a confirmed dialog makes.

use crate::app::{App, ConfirmAction, SubmitDialog, Tab};
use crate::domain::thread_lock::{ThreadKind, ThreadLock};
use crate::effect::Effects;
use crate::event::{CommandOutcome, Event};
use tokio::sync::mpsc::UnboundedSender;

/// Opens the dialog of the selected row of the Issues or MRs tab: Unlock for
/// a row known to be locked, Lock for any other. In group scope the dialog
/// acts on the row's own project.
pub fn open_dialog(app: &mut App, kind: ThreadKind) {
    let Some((iid, project, is_locked)) = selected_thread(app, kind) else {
        return;
    };
    let action = if is_locked == Some(true) {
        ConfirmAction::UnlockThread(kind, iid)
    } else {
        ConfirmAction::LockThread(kind, iid)
    };
    app.open_submit_dialog(SubmitDialog::build_with_project(action, project, app));
}

fn selected_thread(app: &App, kind: ThreadKind) -> Option<(u64, String, Option<bool>)> {
    match kind {
        ThreadKind::Issue => {
            let issues = app.filtered_issues();
            let issue = issues.get(app.issues.state.selected()?)?;
            Some((
                issue.iid,
                app.scope.project_of(&issue.project_path).to_string(),
                issue.is_locked,
            ))
        }
        ThreadKind::MergeRequest => {
            let mrs = app.filtered_mrs();
            let mr = mrs.get(app.mrs.state.selected()?)?;
            Some((
                mr.iid,
                app.scope.project_of(&mr.project_path).to_string(),
                mr.is_locked,
            ))
        }
    }
}

/// Runs a confirmed dialog against `project`, the project it was opened
/// for. The tab's list is refetched afterwards, which brings the new lock
/// state into the row. A failure refetches it too: the lock may have landed
/// before the closing comment or the close failed.
pub fn run(
    app: &mut App,
    lock: ThreadLock,
    project: String,
    tx: UnboundedSender<Event>,
    fx: &mut Effects,
) {
    let Some(client) = app.gitlab_client.clone() else {
        return;
    };
    let tx = app.scoped_sender(tx);
    let tab = match lock.kind {
        ThreadKind::Issue => Tab::Issues,
        ThreadKind::MergeRequest => Tab::MergeRequests,
    };
    fx.spawn(async move {
        let iid = lock.iid;
        let result = async {
            match lock.kind {
                ThreadKind::Issue => client.set_issue_lock(&project, iid, &lock.change).await?,
                ThreadKind::MergeRequest => client.set_mr_lock(&project, iid, &lock.change).await?,
            }
            if !lock.also_close {
                return Ok(());
            }
            match lock.kind {
                ThreadKind::Issue => client.close_issue(&project, iid).await,
                ThreadKind::MergeRequest => client.close_mr(&project, iid).await,
            }
        }
        .await;
        let failed = result.is_err();
        let _ = tx.send_unscoped(Event::CommandCompleted(
            tab,
            CommandOutcome::mutation(result),
        ));
        if failed {
            let _ = tx.send(Event::RefreshAfterMutation(tab));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::open_dialog;
    use crate::app::{App, ConfirmAction, Tab};
    use crate::domain::thread_lock::ThreadKind;

    fn app_listing(issues: serde_json::Value, mrs: serde_json::Value) -> App {
        let mut app = App::default();
        app.scope = crate::scope::Scope::Group("acme".to_string());
        app.issues.items = serde_json::from_value(issues).expect("issue fixture parses");
        app.mrs.items = serde_json::from_value(mrs).expect("mr fixture parses");
        app.issues.state.select(Some(0));
        app.mrs.state.select(Some(0));
        app
    }

    fn issue_json(iid: u64, project: &str, extra: serde_json::Value) -> serde_json::Value {
        let mut issue = serde_json::json!({
            "iid": iid, "title": "Login loop", "state": "opened",
            "updated_at": "2026-01-01T00:00:00Z", "created_at": null, "closed_at": null,
            "author": {"username": "alice"}, "milestone": null, "description": null,
            "project_path": project,
        });
        issue
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        issue
    }

    fn mr_json(iid: u64, project: &str, extra: serde_json::Value) -> serde_json::Value {
        let mut mr = serde_json::json!({
            "iid": iid, "title": "Fix loop", "state": "opened",
            "updated_at": "2026-01-01T00:00:00Z", "author": {"username": "alice"},
            "milestone": null, "target_branch": "main", "draft": false,
            "description": null, "project_path": project,
        });
        mr.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        mr
    }

    #[test]
    fn a_row_gitlab_reports_as_locked_opens_the_unlock_dialog_for_its_own_project() {
        let mut app = app_listing(
            serde_json::json!([issue_json(
                7,
                "acme/web",
                serde_json::json!({"discussion_locked": true})
            )]),
            serde_json::json!([]),
        );
        app.active_tab = Tab::Issues;

        open_dialog(&mut app, ThreadKind::Issue);

        let dialog = app.submit_dialog().expect("a dialog opens");
        assert!(matches!(
            dialog.action,
            ConfirmAction::UnlockThread(ThreadKind::Issue, 7)
        ));
        assert_eq!(dialog.project_path, "acme/web");
    }

    #[test]
    fn a_row_with_unknown_lock_state_opens_the_lock_dialog() {
        let mut app = app_listing(
            serde_json::json!([]),
            serde_json::json!([mr_json(3, "acme/api", serde_json::json!({}))]),
        );
        app.active_tab = Tab::MergeRequests;

        open_dialog(&mut app, ThreadKind::MergeRequest);

        let dialog = app.submit_dialog().expect("a dialog opens");
        assert!(matches!(
            dialog.action,
            ConfirmAction::LockThread(ThreadKind::MergeRequest, 3)
        ));
        assert_eq!(dialog.project_path, "acme/api");
    }

    #[test]
    fn an_empty_list_opens_no_dialog() {
        let mut app = app_listing(serde_json::json!([]), serde_json::json!([]));

        open_dialog(&mut app, ThreadKind::Issue);

        assert!(app.submit_dialog().is_none());
    }
}

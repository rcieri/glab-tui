//! The list actions every list tab offers alike: opening the highlighted
//! row in the browser, copying one of its values, visual select mode,
//! select-all and the cursor keys.
//!
//! A tab takes part through two tables that hold only what differs between
//! tabs: `shared_action` names which of the tab's registry actions is which
//! shared action, and for a copy what it copies, and `browser_target` what
//! the tab's highlighted row opens. `handlers::tabs::handle_active_tab_key`
//! runs `handle` before the tab's own keys, and `move_cursor` /
//! `move_half_page` for the cursor keys.
//!
//! `needs_row` says which shared actions leave their key to the keys after
//! them while no row is highlighted, and `without_client` what opening in
//! the browser does without a backend client. Both differ between tabs.

use crate::app::App;
use crate::backend::{ViewEntity, WebTarget};
use crate::domain::milestones::Milestone;
use crate::domain::notifications::NotificationTarget;
use crate::effect::Effects;
use crate::event::{CommandOutcome, Event};
use crate::keybinding::KeyPress;
use crate::keymap::{Action, KeyContext};
use crate::scope::Scope;
use crate::tab::Tab;
use tokio::sync::mpsc::UnboundedSender;

/// What a shared registry action does.
#[derive(Clone, Copy)]
enum SharedAction {
    OpenInBrowser,
    /// Copies what `copy` reads off the highlighted row. `what` names it in
    /// the error, with `{mr}` read as the host's `MR` or `PR`.
    Copy {
        what: &'static str,
        copy: fn(&mut App) -> anyhow::Result<()>,
    },
    SelectionToggle,
    SelectAll,
}

/// The shared action a tab's registry action is, if it is one.
fn shared_action(action: Action) -> Option<SharedAction> {
    use SharedAction::{Copy, OpenInBrowser, SelectAll, SelectionToggle};
    Some(match action {
        Action::IssuesOpenInBrowser
        | Action::MrsOpenInBrowser
        | Action::PipelinesOpenInBrowser
        | Action::JobsOpenInBrowser
        | Action::RunnersOpenInBrowser
        | Action::ReleasesOpenInBrowser
        | Action::TodosOpenInBrowser
        | Action::MilestonesOpenInBrowser
        | Action::BranchesOpenInBrowser
        | Action::EnvironmentsOpenInBrowser => OpenInBrowser,
        Action::IssuesCopyReference => Copy {
            what: "issue reference",
            copy: App::copy_selected_issue_reference,
        },
        Action::MrsCopyReference => Copy {
            what: "{mr} reference",
            copy: App::copy_selected_mr_reference,
        },
        Action::PipelinesCopyUrl => Copy {
            what: "pipeline URL",
            copy: App::copy_selected_pipeline_url,
        },
        Action::PipelinesCopyId => Copy {
            what: "pipeline ID",
            copy: App::copy_selected_pipeline_id,
        },
        Action::PipelinesCopySha => Copy {
            what: "commit SHA",
            copy: App::copy_selected_pipeline_sha,
        },
        Action::JobsCopyUrl => Copy {
            what: "job URL",
            copy: App::copy_selected_job_url,
        },
        Action::JobsCopyId => Copy {
            what: "job ID",
            copy: App::copy_selected_job_id,
        },
        Action::JobsCopySha => Copy {
            what: "commit SHA",
            copy: App::copy_selected_job_sha,
        },
        Action::RunnersCopyUrl => Copy {
            what: "runner URL",
            copy: App::copy_selected_runner_url,
        },
        Action::RunnersCopyId => Copy {
            what: "runner ID",
            copy: App::copy_selected_runner_id,
        },
        Action::TodosCopyUrl => Copy {
            what: "URL",
            copy: App::copy_selected_todo_url,
        },
        Action::TodosCopyReference => Copy {
            what: "reference",
            copy: App::copy_selected_todo_reference,
        },
        Action::BranchesCopyBranch => Copy {
            what: "branch name",
            copy: App::copy_selected_branch_name,
        },
        Action::EnvironmentsCopyUrl => Copy {
            what: "environment URL",
            copy: App::copy_selected_environment_url,
        },
        Action::IssuesSelectionToggle
        | Action::MrsSelectionToggle
        | Action::PipelinesSelectionToggle
        | Action::JobsSelectionToggle
        | Action::TodosSelectionToggle
        | Action::BranchesSelectionToggle => SelectionToggle,
        Action::IssuesSelectAll
        | Action::MrsSelectAll
        | Action::PipelinesSelectAll
        | Action::JobsSelectAll
        | Action::TodosSelectAll
        | Action::BranchesSelectAll => SelectAll,
        _ => return None,
    })
}

/// Whether `shared` on `tab` leaves its key to the keys after it while no
/// row is highlighted.
fn needs_row(tab: Tab, shared: SharedAction) -> bool {
    match tab {
        Tab::Issues | Tab::Releases | Tab::Milestones => false,
        Tab::Todos => true,
        Tab::MergeRequests
        | Tab::Pipelines
        | Tab::Jobs
        | Tab::Runners
        | Tab::Branches
        | Tab::Environments
        | Tab::Dashboard
        | Tab::Terminal => matches!(
            shared,
            SharedAction::OpenInBrowser | SharedAction::Copy { .. }
        ),
    }
}

/// Runs the shared action `key_event` is bound to on the active tab.
/// Returns what `handlers::tabs::handle_active_tab_key` returns for the
/// key, or `None` when the key goes on to the tab's own keys.
pub(crate) fn handle(
    app: &mut App,
    key_event: &KeyPress,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) -> Option<bool> {
    let tab = app.active_tab;
    let shared = app
        .config
        .keybindings
        .resolve(KeyContext::Tab(tab), key_event)
        .and_then(shared_action)?;
    if needs_row(tab, shared) && !app.has_cursor_row(tab) {
        return None;
    }
    match shared {
        SharedAction::OpenInBrowser => return Some(open_in_browser(app, tab, tx, fx)),
        SharedAction::Copy { what, copy } => {
            if let Err(error) = copy(app) {
                let what = what.replace("{mr}", app.kind().term("mr_short"));
                app.show_error(format!("Failed to copy {what}: {error}"));
            }
        }
        SharedAction::SelectionToggle => app.toggle_select_mode(),
        SharedAction::SelectAll => {
            let added = app.select_all_filtered();
            if added > 0 {
                let plural = if added == 1 { "" } else { "s" };
                app.show_notice(format!("Selected all {added} item{plural}"));
            }
        }
    }
    Some(true)
}

/// What a highlighted row opens in the browser, owned so the task opening
/// it can hold it.
enum BrowserTarget {
    View {
        project: String,
        entity: ViewEntity,
        id: String,
    },
    Pipeline {
        project: String,
        id: String,
    },
    Milestone {
        project: String,
        milestone: Milestone,
    },
    Runner {
        scope: Scope,
        runner_id: u64,
    },
    Branch {
        project: String,
        branch: String,
    },
    Environment {
        project: String,
        name: String,
    },
    Job {
        web_url: String,
    },
}

impl BrowserTarget {
    fn web_target(&self) -> WebTarget<'_> {
        match self {
            BrowserTarget::View {
                project,
                entity,
                id,
            } => WebTarget::View {
                project,
                entity: *entity,
                id,
            },
            BrowserTarget::Pipeline { project, id } => WebTarget::Pipeline { project, id },
            BrowserTarget::Milestone { project, milestone } => {
                WebTarget::Milestone { project, milestone }
            }
            BrowserTarget::Runner { scope, runner_id } => WebTarget::Runner {
                scope,
                runner_id: *runner_id,
            },
            BrowserTarget::Branch { project, branch } => WebTarget::Branch { project, branch },
            BrowserTarget::Environment { project, name } => {
                WebTarget::Environment { project, name }
            }
            BrowserTarget::Job { web_url } => WebTarget::Job { web_url },
        }
    }
}

/// What the highlighted row of `tab` opens: `None` without a highlighted
/// row, the error to show when the row has nothing to open.
fn browser_target(app: &App, tab: Tab) -> Option<Result<BrowserTarget, String>> {
    let scope = &app.scope;
    let target = match tab {
        Tab::Issues => {
            let issue = app.issues.cursor_row()?;
            BrowserTarget::View {
                project: scope.project_of(&issue.project_path).to_string(),
                entity: ViewEntity::Issue,
                id: issue.iid.to_string(),
            }
        }
        Tab::MergeRequests => {
            let mr = app.mrs.cursor_row()?;
            BrowserTarget::View {
                project: scope.project_of(&mr.project_path).to_string(),
                entity: ViewEntity::MergeRequest,
                id: mr.iid.to_string(),
            }
        }
        Tab::Pipelines => {
            let pipeline = app.pipelines.cursor_row()?;
            BrowserTarget::Pipeline {
                project: scope.project_of(&pipeline.project_path).to_string(),
                id: pipeline.id().to_string(),
            }
        }
        Tab::Jobs => {
            app.selected_job()?;
            match app.selected_job_url() {
                Ok(web_url) => BrowserTarget::Job { web_url },
                Err(error) => return Some(Err(format!("Failed to open job: {error}"))),
            }
        }
        Tab::Runners => BrowserTarget::Runner {
            scope: scope.clone(),
            runner_id: app.runners.cursor_row()?.id,
        },
        Tab::Releases => {
            let release = app.releases.cursor_row()?;
            BrowserTarget::View {
                project: release.project_or(scope).to_string(),
                entity: ViewEntity::Release,
                id: release.tag_name.clone(),
            }
        }
        Tab::Todos => {
            let todo = app.selected_todo()?;
            BrowserTarget::View {
                project: scope.project_of(&todo.project_path).to_string(),
                entity: match todo.target() {
                    Some(NotificationTarget::MergeRequest) => ViewEntity::MergeRequest,
                    _ => ViewEntity::Issue,
                },
                id: todo.target_iid.to_string(),
            }
        }
        Tab::Milestones => {
            let milestone = app.milestones.cursor_row()?;
            BrowserTarget::Milestone {
                project: scope.project_of(&milestone.project_path).to_string(),
                milestone: milestone.clone(),
            }
        }
        Tab::Branches => BrowserTarget::Branch {
            project: scope.as_str().to_string(),
            branch: app.branches.cursor_row()?.name.clone(),
        },
        Tab::Environments => BrowserTarget::Environment {
            project: scope.as_str().to_string(),
            name: app.environments.cursor_row()?.name.clone(),
        },
        Tab::Dashboard | Tab::Terminal => return None,
    };
    Some(Ok(target))
}

/// What opening in the browser does on a tab without a backend client.
enum WithoutClient {
    /// `handle_active_tab_key` returns false at once, so no key handler
    /// after it sees the key.
    Decline,
    /// Takes the key and does nothing.
    Take,
    /// Takes the key and shows an error.
    Report,
}

fn without_client(tab: Tab) -> WithoutClient {
    match tab {
        Tab::Todos => WithoutClient::Report,
        Tab::Runners | Tab::Branches | Tab::Environments => WithoutClient::Take,
        Tab::Issues
        | Tab::MergeRequests
        | Tab::Pipelines
        | Tab::Jobs
        | Tab::Releases
        | Tab::Milestones
        | Tab::Dashboard
        | Tab::Terminal => WithoutClient::Decline,
    }
}

/// Opens the highlighted row of `tab` in the browser and reports the
/// outcome as `CommandCompleted` for `tab`. Returns what
/// `handle_active_tab_key` returns for the key: true without a highlighted
/// row, and what `without_client` says without a backend client.
fn open_in_browser(app: &mut App, tab: Tab, tx: &UnboundedSender<Event>, fx: &mut Effects) -> bool {
    let Some(target) = browser_target(app, tab) else {
        return true;
    };
    let Some(client) = app.gitlab_client.clone() else {
        return match without_client(tab) {
            WithoutClient::Decline => false,
            WithoutClient::Take => true,
            WithoutClient::Report => {
                app.show_error("No backend client available".to_string());
                true
            }
        };
    };
    match target {
        Ok(target) => {
            let tx = tx.clone();
            fx.spawn(async move {
                let result = client.open_in_browser(target.web_target()).await;
                let _ = tx.send(Event::CommandCompleted(
                    tab,
                    CommandOutcome::read_only(result),
                ));
            });
        }
        Err(message) => app.show_error(message),
    }
    true
}

/// One step of the cursor keys.
#[derive(Clone, Copy)]
pub(crate) enum CursorMove {
    Next,
    Previous,
    First,
    Last,
}

/// Moves the active tab's cursor one step, or scrolls the zoomed preview
/// instead.
pub(crate) fn move_cursor(app: &mut App, step: CursorMove, tx: &UnboundedSender<Event>) {
    if app.details_zoomed {
        match step {
            CursorMove::Next => app.detail_scroll = app.detail_scroll.saturating_add(1),
            CursorMove::Previous => app.detail_scroll = app.detail_scroll.saturating_sub(1),
            CursorMove::First => app.detail_scroll = 0,
            // Only the flag — the last line's index is the render pass's
            // `max`, which no handler knows. `settle_detail_scroll` resolves
            // it in the same frame.
            CursorMove::Last => app.detail_scroll_to_bottom = true,
        }
        return;
    }
    app.detail_scroll = 0;
    let tab = app.active_tab;
    if let Some(list) = app.list_navigation_mut(tab) {
        match step {
            CursorMove::Next => list.next(),
            CursorMove::Previous => list.previous(),
            CursorMove::First => list.first(),
            CursorMove::Last => list.last(),
        }
        close_log_left_behind(app);
    } else if tab == Tab::Dashboard {
        match step {
            CursorMove::Next => app.step_dashboard(true),
            CursorMove::Previous => app.step_dashboard(false),
            CursorMove::First => app.select_first_on_dashboard(),
            CursorMove::Last => app.select_last_on_dashboard(),
        }
    } else if tab == Tab::Terminal {
        // The terminal log counts its scroll up from the newest line.
        app.terminal_scroll = match step {
            CursorMove::Next => app.terminal_scroll.saturating_sub(1),
            CursorMove::Previous => app.terminal_scroll.saturating_add(1),
            CursorMove::First => usize::MAX,
            CursorMove::Last => 0,
        };
    }
    after_cursor_move(app, tx);
}

/// Moves the list selection by half a page for the half-page bindings while
/// the detail pane is hidden. A visible pane takes these keys first (see
/// `handlers::tabs::apply_page_scroll`). Returns true if a binding matched.
pub(crate) fn move_half_page(
    app: &mut App,
    key_event: &KeyPress,
    tx: &UnboundedSender<Event>,
) -> bool {
    if app.detail_visible || app.details_zoomed {
        return false;
    }
    let down = if app
        .config
        .keybindings
        .matches(Action::GlobalScrollHalfPageDown, key_event)
    {
        true
    } else if app
        .config
        .keybindings
        .matches(Action::GlobalScrollHalfPageUp, key_event)
    {
        false
    } else {
        return false;
    };
    let Some(rect) = app.table_area() else {
        return false;
    };
    // The table loses four rows to its borders, header and header gap.
    let rows = (rect.height.saturating_sub(4) / 2).max(1) as usize;
    if let Some(list) = app.list_navigation_mut(app.active_tab) {
        list.move_by(down, rows);
        close_log_left_behind(app);
    } else if app.active_tab == Tab::Terminal {
        // The terminal log counts its scroll up from the newest line.
        app.terminal_scroll = if down {
            app.terminal_scroll.saturating_sub(rows)
        } else {
            app.terminal_scroll.saturating_add(rows)
        };
    }
    app.detail_scroll = 0;
    after_cursor_move(app, tx);
    true
}

/// Closes the open log after a Jobs navigation key, so it never stays under
/// another job.
fn close_log_left_behind(app: &mut App) {
    if app.active_tab == Tab::Jobs {
        app.close_job_trace();
    }
}

/// What follows the cursor: the visual selection, and the related items the
/// Issues and MRs previews show.
fn after_cursor_move(app: &mut App, tx: &UnboundedSender<Event>) {
    if app.select_mode {
        app.update_visual_selection();
    }
    if app.active_tab == Tab::Issues {
        super::tabs::maybe_fetch_related_mrs(app, tx);
    }
    if app.active_tab == Tab::MergeRequests {
        super::tabs::maybe_fetch_mr_related_issues(app, tx);
    }
}

#[cfg(test)]
mod tests {
    use super::handle;
    use crate::app::Modal;
    use crate::effect::Effects;
    use crate::handlers::tabs::handle_active_tab_key;
    use crate::handlers::tabs::tests::{
        app_with_actionable_row, app_with_empty_list, shared_list_actions,
    };
    use crate::keybinding::KeyPress;
    use crate::keymap::{Action, KeyContext};
    use crate::tab::Tab;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    #[test]
    fn shared_list_actions_on_an_empty_list_take_or_leave_their_key_per_tab() {
        let remapped = KeyPress::from(KeyEvent::new(KeyCode::F(12), KeyModifiers::NONE));
        for action in shared_list_actions() {
            let KeyContext::Tab(tab) = action.context() else {
                unreachable!("shared list actions are tab actions");
            };
            let field = action.spec().field;
            let mut app = app_with_empty_list(tab);
            let _copied = app.record_clipboard();
            app.config.keybindings.set(action, &["F12"]);
            let tx = app.tx.clone();
            let mut fx = Effects::default();

            let handled = handle(&mut app, &remapped, &tx, &mut fx);

            let expected = match (tab, field) {
                (Tab::Todos, _) => None,
                (Tab::Issues | Tab::Releases | Tab::Milestones, _) => Some(true),
                (_, "selection_toggle" | "select_all") => Some(true),
                _ => None,
            };
            assert_eq!(handled, expected, "{action:?} on an empty {tab:?} list");
            let error_shown = app.toast_notice().is_some();
            assert_eq!(
                error_shown,
                tab == Tab::Issues && field == "copy_reference",
                "{action:?} on an empty {tab:?} list: error shown {error_shown}"
            );
            assert!(fx.into_vec().is_empty(), "{action:?} spawned a task");
        }
    }

    #[test]
    fn open_in_browser_without_a_client_takes_or_declines_its_key_per_tab() {
        let remapped = KeyPress::from(KeyEvent::new(KeyCode::F(12), KeyModifiers::NONE));
        for action in shared_list_actions()
            .into_iter()
            .filter(|action| action.spec().field == "open_in_browser")
        {
            let KeyContext::Tab(tab) = action.context() else {
                unreachable!("shared list actions are tab actions");
            };
            let mut app = app_with_actionable_row(tab);
            app.gitlab_client = None;
            app.config.keybindings.set(action, &["F12"]);
            let tx = app.tx.clone();
            let mut fx = Effects::default();

            let handled = handle(&mut app, &remapped, &tx, &mut fx);

            let expected = match tab {
                Tab::Todos | Tab::Runners | Tab::Branches | Tab::Environments => Some(true),
                _ => Some(false),
            };
            assert_eq!(handled, expected, "{action:?} without a client");
            assert_eq!(
                app.toast_notice().map(crate::notice::Notice::text),
                (tab == Tab::Todos).then_some("No backend client available"),
                "{action:?} without a client"
            );
            assert!(fx.into_vec().is_empty(), "{action:?} spawned a task");
        }
    }

    #[test]
    fn a_tab_action_remapped_onto_a_shared_default_key_wins_by_registry_order() {
        let mut app = app_with_empty_list(Tab::Issues);
        let _copied = app.record_clipboard();
        app.config
            .keybindings
            .set(Action::IssuesCreateIssue, &["y"]);
        let tx = app.tx.clone();
        let mut fx = Effects::default();
        let y = KeyPress::from(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));

        let handled = handle_active_tab_key(&mut app, &y, &tx, &mut fx);

        assert!(handled);
        assert!(
            matches!(app.top_modal(), Some(Modal::EditMenu(_))),
            "create_issue on y opens the creation form"
        );
        assert!(app.toast_notice().is_none(), "copy_reference ran on y");
    }
}

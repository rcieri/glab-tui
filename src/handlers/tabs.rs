use crate::app::App;
use crate::effect::{Effects, ForegroundJob};
use crate::event::{CommandOutcome, Event, ScopedSender};
use crate::git_helpers::{get_default_branch, slugify};
use crate::handlers::list_actions::{self, CursorMove};
use crate::keybinding::KeyPress;
use crate::keymap::{Action, KeyContext};
use crate::people_picker::Assignable;
use crate::tab::Tab;
use ratatui::widgets::ListState;
use tokio::sync::mpsc::UnboundedSender;

/// Fetches the MR/PR diff and opens the diff view when it is built. A second
/// request while one is in flight is dropped: it would repeat every CLI call
/// and build the view twice.
fn spawn_open_diff(
    app: &mut App,
    tx: &UnboundedSender<Event>,
    mr_iid: u64,
    project_context: String,
    scope: crate::fetch::DiffScope,
    fx: &mut Effects,
) {
    if app.diff_loading {
        return;
    }
    let Some(client) = app.gitlab_client.clone() else {
        app.show_error("No backend client available to fetch diff".to_string());
        return;
    };
    app.diff_loading = true;
    let sync_viewed = app.syncs_viewed_files();
    let fetched_at = app.viewed_settles;
    let tx = app.scoped_sender(tx.clone());
    fx.spawn(async move {
        let event = match crate::fetch::fetch_diff_view(
            &client,
            &project_context,
            mr_iid,
            scope,
            sync_viewed,
        )
        .await
        {
            Ok((diff_view, comments, viewed_files)) => Event::DiffFetched {
                diff_view,
                comments,
                viewed_files,
                fetched_at,
            },
            Err(err) => Event::DiffFetchFailed(format!("Failed to fetch diff: {err}")),
        };
        let _ = tx.send(event);
    });
}

/// What the key that opened a diff asks for. The whole diff wins when a remap
/// puts `view_diff` on `view_diff_since_review`'s key, as `Keymap::resolve`
/// lets the action registered first win.
fn opened_diff_scope(keymap: &crate::keymap::Keymap, press: &KeyPress) -> crate::fetch::DiffScope {
    if keymap.matches(Action::MrsViewDiff, press) {
        crate::fetch::DiffScope::Whole
    } else {
        crate::fetch::DiffScope::SinceLastReview
    }
}
pub(crate) fn open_create_mr_form(
    app: &mut App,
    values: crate::entity_editor::MrFieldValues,
    project: String,
    entity_iid: u64,
    source_on_forge: bool,
) {
    let is_github = app.is_github();
    let pr_suffix = if is_github {
        "Pull Request"
    } else {
        "Merge Request"
    };
    let title = if entity_iid > 0 {
        format!("Create {pr_suffix} from #{entity_iid}")
    } else {
        format!("Create {pr_suffix}")
    };
    let mut values = values;
    if values.target_branch.is_empty() {
        values.target_branch = get_default_branch().unwrap_or_else(|| "main".to_string());
    }
    if values.draft_status.is_empty() {
        values.draft_status = "Draft".to_string();
    }
    let fields = crate::entity_editor::mr_fields(
        values,
        is_github,
        if app.scope.is_group() {
            Some(project.clone())
        } else {
            None
        },
    );
    app.open_edit_menu(crate::app::EditMenu {
        title,
        entity_project: project,
        fields,
        initial_fields: std::collections::HashMap::new(),
        selected_idx: 0,
        entity_iid,
        entity_kind: crate::app::EditEntityKind::CreateMr,
        state: {
            let mut s = ListState::default();
            s.select(Some(0));
            s
        },
        workflow_inputs: vec![],
        cursor_pos: 0,
        editing: false,
        desc_scroll: 0,
        source_on_forge,
    });
}

/// A row whose status was set before the backend confirmed the mutation:
/// its id and the status it showed before, when the row was on screen.
pub(crate) type OptimisticRow = (u64, Option<String>);

/// The table an optimistic status flip was applied to.
#[derive(Clone, Copy)]
pub(crate) enum OptimisticTable {
    Pipelines,
    Jobs,
}

impl OptimisticTable {
    fn tab(self) -> Tab {
        match self {
            OptimisticTable::Pipelines => Tab::Pipelines,
            OptimisticTable::Jobs => Tab::Jobs,
        }
    }

    fn revert(self, id: u64, status: String) -> Event {
        match self {
            OptimisticTable::Pipelines => Event::PipelineStatusRevert {
                pipeline_id: id,
                status,
            },
            OptimisticTable::Jobs => Event::JobStatusRevert { job_id: id, status },
        }
    }
}

pub(crate) fn flip_pipeline_statuses(
    app: &mut App,
    ids: &[u64],
    status: &str,
) -> Vec<OptimisticRow> {
    ids.iter()
        .map(|&id| {
            let mut previous = None;
            app.pipeline_descent.on_screen_mut().update_first(
                |pipeline| pipeline.id() == id && pipeline.status != status,
                |pipeline| {
                    previous = Some(std::mem::replace(&mut pipeline.status, status.to_string()))
                },
            );
            (id, previous)
        })
        .collect()
}

pub(crate) fn flip_job_statuses(app: &mut App, ids: &[u64], status: &str) -> Vec<OptimisticRow> {
    ids.iter()
        .map(|&id| {
            let mut previous = None;
            app.jobs.update(&id, |job| {
                if job.status != status {
                    previous = Some(std::mem::replace(&mut job.status, status.to_string()));
                }
            });
            (id, previous)
        })
        .collect()
}

/// Runs `mutate` for every row, pacing bulk runs. A failed row gets its prior
/// status back, and all failures surface as a single error toast.
pub(crate) async fn run_optimistic_mutation<F, Fut>(
    table: OptimisticTable,
    action: &str,
    rows: Vec<OptimisticRow>,
    tx: &ScopedSender,
    mutate: F,
) where
    F: Fn(u64) -> Fut,
    Fut: Future<Output = anyhow::Result<()>>,
{
    let mut failures = Vec::new();
    for (i, (id, previous)) in rows.into_iter().enumerate() {
        if i > 0 {
            crate::backend::rate_limit::pace_bulk_operation().await;
        }
        if let Err(e) = mutate(id).await {
            if let Some(status) = previous {
                let _ = tx.send(table.revert(id, status));
            }
            failures.push(format!("#{id}: {e}"));
        }
    }
    if let Some(message) = mutation_failure_message(action, &failures) {
        let _ = tx.send_unscoped(Event::CommandCompleted(table.tab(), Err(message)));
    }
}

/// What a pipeline retry reruns.
#[derive(Clone, Copy)]
enum PipelineRetry {
    Pipeline,
    FailedJobs,
}

impl PipelineRetry {
    fn action(self) -> &'static str {
        match self {
            PipelineRetry::Pipeline => "retry pipeline",
            PipelineRetry::FailedJobs => "retry failed jobs",
        }
    }
}

/// Retries every selected pipeline, or `pipe_id` when none is selected,
/// showing them running until the refresh that follows.
fn spawn_pipeline_retry(
    app: &mut App,
    tx: &UnboundedSender<Event>,
    pipe_id: u64,
    retry: PipelineRetry,
    fx: &mut Effects,
) {
    let Some(client) = app.gitlab_client.clone() else {
        return;
    };
    let tab = app.active_tab;
    let tx = app.scoped_sender(tx.clone());
    let pipe_ids: Vec<u64> = if app.selected_pipelines.is_empty() {
        vec![pipe_id]
    } else {
        app.selected_pipelines.drain().collect()
    };
    let projects: std::collections::HashMap<u64, String> = pipe_ids
        .iter()
        .map(|&id| (id, app.project_path_for_pipeline(id)))
        .collect();
    let rows = flip_pipeline_statuses(app, &pipe_ids, "running");
    for &id in &pipe_ids {
        app.forget_pipeline_jobs(id);
    }
    fx.spawn(async move {
        run_optimistic_mutation(
            OptimisticTable::Pipelines,
            retry.action(),
            rows,
            &tx,
            |id| {
                let (client, project) = (&client, projects[&id].as_str());
                async move {
                    match retry {
                        PipelineRetry::Pipeline => client.retry_pipeline(project, id).await,
                        PipelineRetry::FailedJobs => client.retry_failed_jobs(project, id).await,
                    }
                }
            },
        )
        .await;
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        let _ = tx.send(Event::RefreshAfterMutation(tab));
    });
}

/// Cancels `rows`' jobs, then refreshes the pipeline's job list as the jobs
/// fetch numbered `request`.
pub(crate) fn spawn_cancel_jobs(
    client: crate::domain::client::GitlabClient,
    tx: ScopedSender,
    project_path: String,
    pipeline_id: u64,
    request: crate::app::JobsRequest,
    rows: Vec<OptimisticRow>,
    fx: &mut Effects,
) {
    fx.spawn(async move {
        run_optimistic_mutation(OptimisticTable::Jobs, "cancel job", rows, &tx, |id| {
            client.cancel_job(&project_path, id)
        })
        .await;
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        if let Ok(jobs) =
            crate::domain::pipelines::list_pipeline_jobs(&client, &project_path, pipeline_id).await
        {
            let _ = tx.send(Event::PipelineJobs {
                pipeline_id,
                request,
                jobs,
            });
        }
    });
}

fn mutation_failure_message(action: &str, failures: &[String]) -> Option<String> {
    let (first, rest) = failures.split_first()?;
    Some(match rest.len() {
        0 => format!("Failed to {action} {first}"),
        more => format!("Failed to {action} {first} (+{more} more failed)"),
    })
}

/// Returns whether a fetch started: there is none without a client.
pub(crate) fn spawn_job_trace_fetch(
    app: &mut App,
    tx: &UnboundedSender<Event>,
    job_id: u64,
    fx: &mut Effects,
) -> bool {
    let Some(client) = app.gitlab_client.clone() else {
        return false;
    };
    let project_context = app.project_path_for_jobs();
    let tx = app.scoped_sender(tx.clone());
    app.job_trace_loading = true;
    fx.spawn(async move {
        let res = crate::domain::pipelines::get_job_trace(&client, &project_context, job_id).await;
        let _ = tx.send(Event::JobTraceFetched(
            job_id,
            res.map_err(|e| e.to_string()),
        ));
    });
    true
}

/// Lists `environment`'s deployments into the detail pane.
fn spawn_fetch_deployments(
    app: &App,
    tx: &UnboundedSender<Event>,
    environment: String,
    fx: &mut Effects,
) {
    let Some(client) = app.gitlab_client.clone() else {
        return;
    };
    let _ = tx.send(Event::CommandStarted(format!(
        "Fetching deployments for {environment}"
    )));
    let scope = app.scope.clone();
    let tx = app.scoped_sender(tx.clone());
    fx.spawn(async move {
        match crate::domain::deployments::list_deployments(&client, &scope, Some(&environment))
            .await
        {
            Ok(deployments) => {
                let _ = tx.send(Event::DeploymentsFetched {
                    environment,
                    deployments,
                });
            }
            Err(e) => {
                let _ = tx.send(Event::CommandCompleted(
                    crate::tab::Tab::Environments,
                    Err(format!("Failed to fetch deployments: {e}")),
                ));
            }
        }
    });
}

/// Navigation keys while the deployments pane has focus. Returns whether
/// the key was taken.
fn handle_focused_deployments_key(app: &mut App, key_event: &KeyPress) -> bool {
    let action = app
        .config
        .keybindings
        .resolve(KeyContext::ListView, key_event);
    let Some(shown) = app.focused_deployments_mut() else {
        return false;
    };
    match action {
        Some(Action::ListNextRow) => shown.table.next_item(),
        Some(Action::ListPreviousRow) => shown.table.previous_item(),
        Some(Action::ListFirstRow) => shown.table.first_item(),
        Some(Action::ListLastRow) => shown.table.last_item(),
        Some(Action::ListBack) => shown.is_focused = false,
        _ => return false,
    }
    app.detail_scroll = 0;
    true
}

pub(crate) const NO_DEPLOYMENT_SELECTED: &str =
    "No deployment selected: list the environment's deployments first";

fn handle_environments_key(
    app: &mut App,
    key_event: &KeyPress,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) -> bool {
    let Some(environment) = app.environments.cursor_row().cloned() else {
        return false;
    };
    if app
        .config
        .keybindings
        .matches(Action::EnvironmentsViewDeployments, key_event)
    {
        app.detail_visible = true;
        if let Some(shown) = app.environment_deployments.as_mut() {
            shown.is_focused = !shown.table.items.is_empty();
        }
        app.show_cached_deployments(&environment.name);
        spawn_fetch_deployments(app, tx, environment.name, fx);
    } else if app.is_deployments_focus_key(key_event) {
        if let Some(shown) = app.environment_deployments.as_mut() {
            shown.is_focused = !shown.is_focused;
        }
    } else if app
        .config
        .keybindings
        .matches(Action::EnvironmentsViewDeploymentLog, key_event)
    {
        spawn_deployment_log_fetch(app, tx, fx);
    } else {
        return false;
    }
    true
}

/// Fetches the log of the selected deployment's job for the editor.
fn spawn_deployment_log_fetch(app: &mut App, tx: &UnboundedSender<Event>, fx: &mut Effects) {
    let Some(deployment) = app.selected_deployment() else {
        app.show_error(NO_DEPLOYMENT_SELECTED.to_string());
        return;
    };
    let deployment_id = deployment.id;
    let Some(job_id) = deployment.job_id() else {
        let iid = deployment.iid;
        app.show_error(format!("Deployment #{iid} has no job log"));
        return;
    };
    let Some(client) = app.gitlab_client.clone() else {
        return;
    };
    let project = app.scope.as_str().to_string();
    if app.pending_deployment_log.replace(deployment_id) == Some(deployment_id) {
        return;
    }
    let tx = app.scoped_sender(tx.clone());
    fx.spawn(async move {
        let result = crate::domain::pipelines::get_job_trace(&client, &project, job_id).await;
        let _ = tx.send(Event::DeploymentLogFetched {
            deployment_id,
            result: result.map_err(|e| e.to_string()),
        });
    });
}

/// Fetch `tab` unless it is already loading, fresh, or unlisted in the
/// current scope.
pub(crate) fn load_tab_if_needed(
    app: &mut App,
    tab: Tab,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) {
    if !tab.is_listable_with(app.capabilities()) {
        return;
    }
    if !app.tab_fetches.is_loading(tab)
        && app
            .tab_fetches
            .is_due(tab, app.last_tick, crate::tab_fetches::Trigger::Unrefreshed)
        && let Some(client) = app.gitlab_client.clone()
    {
        crate::fetch::spawn_tab_refresh(fx, &client, app, tab, tx);
    }
}

/// After the user moved to another tab: fetch it unless it is loading,
/// fresh, or failed within its backoff, and the related items its
/// highlighted row previews.
pub fn load_entered_tab(app: &mut App, tx: &UnboundedSender<Event>, fx: &mut Effects) {
    if app.shown_tab() == Tab::Dashboard {
        if !app.tab_fetches.is_loading(app.active_tab)
            && app.tab_fetches.is_due(
                app.active_tab,
                app.last_tick,
                crate::tab_fetches::Trigger::Unrefreshed,
            )
            && let Some(client) = app.gitlab_client.clone()
        {
            crate::fetch::spawn_refresh_shown_tab(
                fx,
                &client,
                app,
                crate::dashboard::DashboardRefresh::Missing,
                tx,
            );
        }
    } else {
        load_tab_if_needed(app, app.active_tab, tx, fx);
    }
    if app.active_tab == Tab::Issues {
        maybe_fetch_related_mrs(app, tx);
    }
    if app.active_tab == Tab::MergeRequests {
        maybe_fetch_mr_related_issues(app, tx);
    }
}

/// Record a request to fetch related MRs/PRs for the currently selected issue.
///
/// This is intentionally *cheap*: it just stores the iid in
/// `App::pending_related_mrs_iid` and a timestamp in
/// `App::pending_related_mrs_since`. The actual `spawn_fetch_related_mrs` is
/// deferred to `dispatch_pending_related_mrs_fetch`, which only fires once
/// the debounce window has elapsed — so holding `j`/`k` through the issue
/// list queues one request per scroll-stop, not one per issue scrolled past.
///
/// The `tx` parameter is accepted (not consumed) so existing keypress handler
/// call sites keep passing their sender without churn; the dispatcher is what
/// ultimately drives `spawn_fetch_related_mrs`.
pub fn maybe_fetch_related_mrs(app: &mut App, _tx: &UnboundedSender<Event>) {
    let Some(iid) = app.issues.cursor_row().map(|i| i.iid) else {
        return;
    };
    if app
        .issues
        .items()
        .iter()
        .any(|i| i.iid == iid && i.related_mrs.is_some())
    {
        if app.pending_related_mrs_iid == Some(iid) {
            app.pending_related_mrs_iid = None;
            app.pending_related_mrs_since = None;
        }
        return;
    }
    app.pending_related_mrs_iid = Some(iid);
    app.pending_related_mrs_since = Some(std::time::Instant::now());
}

/// Record a request to fetch linked issues for the currently selected MR/PR.
pub fn maybe_fetch_mr_related_issues(app: &mut App, _tx: &UnboundedSender<Event>) {
    let Some(iid) = app.mrs.cursor_row().map(|m| m.iid) else {
        return;
    };
    if app
        .mrs
        .items()
        .iter()
        .any(|m| m.iid == iid && m.related_issues.is_some())
    {
        if app.pending_mr_related_issues_iid == Some(iid) {
            app.pending_mr_related_issues_iid = None;
            app.pending_mr_related_issues_since = None;
        }
        return;
    }
    app.pending_mr_related_issues_iid = Some(iid);
    app.pending_mr_related_issues_since = Some(std::time::Instant::now());
}

/// Run `action` on the PR once the session knows its stack. When it does not
/// yet, the stack is fetched first and the action runs once it lands (see
/// `Event::PrStackFetched`).
fn with_pr_stack(
    app: &mut App,
    mr: &crate::domain::mr::MergeRequest,
    action: crate::app::StackAction,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) {
    use crate::domain::mr::StackLookup;
    let pr = app.mr_ref(mr);
    let is_known = matches!(
        app.pr_stack(&pr.0, pr.1),
        Some(StackLookup::NotStacked | StackLookup::Full(_))
    );
    // Stacks exist only in GitHub repositories; anywhere else the answer is
    // already known to be "not stacked".
    let can_be_stacked = app.is_github() && app.scope.is_repository();
    if !is_known
        && can_be_stacked
        && let Some(client) = app.gitlab_client.clone()
    {
        crate::fetch::request_pr_stack(fx, &client, app, pr.clone(), tx);
        app.show_notice(format!("Loading the stack of PR #{}…", pr.1));
        app.pending_stack_action = Some((pr, action));
        return;
    }
    run_stack_action(app, &pr.0, pr.1, action);
}

/// Run a PR action whose stack the session already knows.
pub fn run_stack_action(
    app: &mut App,
    project: &str,
    pr_number: u64,
    action: crate::app::StackAction,
) {
    match action {
        crate::app::StackAction::Browse => open_stack_selector(app, project, pr_number),
        crate::app::StackAction::Merge => open_merge_dialog(app, project, pr_number),
    }
}

/// A stacked PR merges with every open PR below it through GitHub's stack
/// merge; any other MR/PR gets the plain merge dialog.
fn open_merge_dialog(app: &mut App, project: &str, pr_number: u64) {
    let action = match app.pr_stack(project, pr_number) {
        Some(crate::domain::mr::StackLookup::Full(_)) => {
            crate::app::ConfirmAction::MergeStack(pr_number)
        }
        _ => crate::app::ConfirmAction::MergeMr(pr_number),
    };
    app.open_submit_dialog(crate::app::SubmitDialog::build_with_project(
        action,
        project.to_string(),
        app,
    ));
}

/// Open the selector over a PR's stack the session already knows, so the
/// user can jump to another PR in it, or say why there is nothing to open.
fn open_stack_selector(app: &mut App, project: &str, pr_number: u64) {
    use crate::domain::mr::StackLookup;
    let Some(StackLookup::Full(stack)) = app.pr_stack(project, pr_number) else {
        app.show_error("This PR is not part of a stack.".to_string());
        return;
    };
    if stack.entries.is_empty() {
        app.show_error("This PR has no stack entries to navigate.".to_string());
        return;
    }
    let current_marker = format!(" {} (current)", app.icons.nav_prev);
    let selector = crate::app::Selector {
        title: format!(
            " Stack #{} — {} PRs ",
            stack.info.number,
            stack.entries.len(),
        ),
        all_items: stack
            .entries
            .iter()
            .map(|e| {
                format!(
                    "#{}. #{}: {} ({}){}{}",
                    e.position,
                    e.number,
                    e.title,
                    e.state.to_uppercase(),
                    if e.is_draft { " [draft]" } else { "" },
                    if e.number == pr_number {
                        current_marker.as_str()
                    } else {
                        ""
                    },
                )
            })
            .collect(),
        selected_items: std::collections::HashSet::new(),
        cursor_idx: stack
            .entries
            .iter()
            .position(|e| e.number == pr_number)
            .unwrap_or(0),
        search_query: String::new(),
        is_filtering: false,
        is_loading: false,
        entity_iid: pr_number,
        entity_type: "mr".to_string(),
        purpose: crate::app::SelectorPurpose::StackEntries,
        multi_select: false,
        state: {
            let mut s = ListState::default();
            s.select(Some(0));
            s
        },
        request: None,
    };
    app.open_selector(selector);
}

/// Scrolls the detail pane by a full or half page for the
/// `scroll_page_down`/`scroll_page_up`/`scroll_half_page_down`/
/// `scroll_half_page_up` bindings, against the usable height of
/// `detail_rect` (its height minus the two border rows), or of the trace pane
/// below the job header while the Jobs tab shows a log. Returns true if a
/// page scroll action matched and was applied.
fn apply_page_scroll(app: &mut App, key_event: &KeyPress) -> bool {
    if let Some(rect) = app.detail_rect.filter(|_| app.detail_visible) {
        let trace_rows = app
            .job_trace
            .as_ref()
            .filter(|_| app.active_tab == crate::tab::Tab::Jobs)
            .map(|view| view.viewport_height())
            .filter(|&rows| rows > 0);
        let full_page = trace_rows
            .map_or_else(
                || rect.height.saturating_sub(2),
                |rows| u16::try_from(rows).unwrap_or(u16::MAX),
            )
            .max(1);
        let half_page = full_page / 2;
        if app
            .config
            .keybindings
            .matches(Action::GlobalScrollPageDown, key_event)
        {
            app.detail_scroll = app.detail_scroll.saturating_add(full_page);
            return true;
        } else if app
            .config
            .keybindings
            .matches(Action::GlobalScrollPageUp, key_event)
        {
            app.detail_scroll = app.detail_scroll.saturating_sub(full_page);
            return true;
        } else if app
            .config
            .keybindings
            .matches(Action::GlobalScrollHalfPageDown, key_event)
        {
            app.detail_scroll = app.detail_scroll.saturating_add(half_page);
            return true;
        } else if app
            .config
            .keybindings
            .matches(Action::GlobalScrollHalfPageUp, key_event)
        {
            app.detail_scroll = app.detail_scroll.saturating_sub(half_page);
            return true;
        }
    }
    false
}

pub fn handle_active_tab_key(
    app: &mut App,
    key_event: &KeyPress,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) -> bool {
    if Action::in_context(KeyContext::Tab(app.active_tab))
        .any(|a| !app.offers(a) && app.config.keybindings.matches(a, key_event))
    {
        return true;
    }
    if let Some(action) = Action::in_context(KeyContext::Tab(app.active_tab))
        .find(|a| a.is_destructive() && app.config.keybindings.matches(*a, key_event))
    {
        crate::handlers::confirm::confirmation(app, action);
        return true;
    }
    if app.active_tab == crate::tab::Tab::Environments
        && handle_focused_deployments_key(app, key_event)
    {
        return true;
    }
    if list_actions::handle(app, key_event, tx, fx) {
        return true;
    }
    if app.milestone_drill.is_some()
        && app
            .config
            .keybindings
            .matches(Action::MilestonesSwitchDrillKind, key_event)
    {
        if let Some(kind) = app.switch_milestone_drill_kind() {
            load_tab_if_needed(app, kind.tab(), tx, fx);
            match kind {
                crate::app::MilestoneItemsKind::Issues => maybe_fetch_related_mrs(app, tx),
                crate::app::MilestoneItemsKind::MergeRequests => {
                    maybe_fetch_mr_related_issues(app, tx)
                }
            }
        }
        return true;
    }
    let mut handled = true;
    match app.active_tab {
        crate::tab::Tab::Issues => match key_event.code {
            _ if app
                .config
                .keybindings
                .matches(Action::IssuesCreateIssue, key_event) =>
            {
                let is_github = app.is_github();
                let project = if app.scope.is_group() {
                    app.issues
                        .cursor_row()
                        .map(|i| {
                            if !i.project_path.is_empty() {
                                i.project_path.clone()
                            } else {
                                crate::git_helpers::parse_project_path_from_web_url(&i.web_url)
                                    .unwrap_or_default()
                            }
                        })
                        .filter(|p| !p.is_empty())
                        .unwrap_or_default()
                } else {
                    app.scope.as_str().to_string()
                };
                let fields = crate::entity_editor::issue_fields(
                    crate::entity_editor::IssueFieldValues {
                        confidential: "No".to_string(),
                        weight: "0".to_string(),
                        ..Default::default()
                    },
                    is_github,
                    if app.scope.is_group() {
                        Some(project.clone())
                    } else {
                        None
                    },
                );
                app.open_edit_menu(crate::app::EditMenu {
                    title: "Create Issue".to_string(),
                    entity_project: project,
                    fields,
                    initial_fields: std::collections::HashMap::new(),
                    selected_idx: 0,
                    entity_iid: 0,
                    entity_kind: crate::app::EditEntityKind::CreateIssue,
                    state: {
                        let mut s = ListState::default();
                        s.select(Some(0));
                        s
                    },
                    workflow_inputs: vec![],
                    cursor_pos: 0,
                    editing: false,
                    desc_scroll: 0,
                    source_on_forge: false,
                });
            }
            _ if app
                .config
                .keybindings
                .matches(Action::IssuesAssign, key_event) =>
            {
                crate::handlers::assign::open(app, Assignable::Issue, tx, fx);
            }
            _ if app
                .config
                .keybindings
                .matches(Action::IssuesEditEntity, key_event) =>
            {
                if app.selected_issues.len() > 1 {
                    let count = app.selected_issues.len();
                    app.open_edit_menu(crate::app::EditMenu {
                        title: format!("Bulk Edit {count} Issues"),
                        entity_project: app.scope.as_str().to_string(),
                        fields: vec![
                            crate::app::Field::multi_select("Assignees", String::new()),
                            crate::app::Field::multi_select("Milestone", String::new()),
                            crate::app::Field::multi_select("Labels", String::new()),
                        ],
                        // Bulk-edit forms start empty; `open_edit_menu` will snapshot all
                        // blank values as the baseline. The `IssueUpdate::is_empty()` guard
                        // in the dispatcher handles the true no-op case (nothing filled in).
                        initial_fields: std::collections::HashMap::new(),
                        selected_idx: 0,
                        entity_iid: 0,
                        entity_kind: crate::app::EditEntityKind::BulkEditIssues,
                        state: {
                            let mut s = ListState::default();
                            s.select(Some(0));
                            s
                        },
                        workflow_inputs: vec![],
                        cursor_pos: 0,
                        editing: false,
                        desc_scroll: 0,
                        source_on_forge: false,
                    });
                } else if let Some(issue) = app.issues.cursor_row() {
                    let is_github = app.is_github();
                    let mut doc = crate::entity_editor::build_issue_document(
                        issue,
                        is_github,
                        app.fetching_related_mrs.contains(&issue.iid),
                    );
                    doc.fields.push(crate::app::Field::text(
                        "Description",
                        issue.description.clone().unwrap_or_default(),
                    ));
                    app.open_edit_menu(crate::app::EditMenu {
                        title: format!("Edit Issue #{}", issue.iid),
                        entity_project: issue.project_path.clone(),
                        fields: doc.fields,
                        initial_fields: std::collections::HashMap::new(),
                        selected_idx: 0,
                        entity_iid: issue.iid,
                        entity_kind: crate::app::EditEntityKind::EditIssue,
                        state: {
                            let mut s = ListState::default();
                            s.select(Some(0));
                            s
                        },
                        workflow_inputs: vec![],
                        cursor_pos: 0,
                        editing: false,
                        desc_scroll: 0,
                        source_on_forge: false,
                    });
                }
            }
            _ if app
                .config
                .keybindings
                .matches(Action::IssuesJumpRelatedMrs, key_event) =>
            {
                let Some(issue_iid) = app.issues.cursor_row().map(|i| i.iid) else {
                    return false;
                };
                use crate::domain::issues::RelatedMrsState;
                let state = app
                    .issues
                    .items()
                    .iter()
                    .find(|i| i.iid == issue_iid)
                    .and_then(|i| i.related_mrs.as_ref());
                match state {
                    None if app.fetching_related_mrs.contains(&issue_iid) => {
                        app.show_error("Related Merge Requests still loading…".to_string());
                    }
                    None => {
                        app.show_error(
                            "No related Merge Requests cached yet — open the issue once and retry."
                                .to_string(),
                        );
                    }
                    Some(RelatedMrsState::Empty) => {
                        app.show_error(
                            "This issue has no related Merge Requests / Pull Requests.".to_string(),
                        );
                    }
                    Some(RelatedMrsState::Failed(msg)) => {
                        app.show_error(format!("Failed to fetch related Merge Requests: {msg}"));
                    }
                    Some(RelatedMrsState::Items(items)) => {
                        let is_github = app.is_github();
                        if items.len() == 1 {
                            let client = app.gitlab_client.clone();
                            jump_to_mr_tab(app, items[0].iid, client, tx.clone(), fx);
                        } else {
                            app.open_selector(crate::app::Selector {
                                title: format!(
                                    " Related {} for Issue #{} ",
                                    if is_github {
                                        "Pull Requests"
                                    } else {
                                        "Merge Requests"
                                    },
                                    issue_iid
                                ),
                                all_items: items
                                    .iter()
                                    .map(|r| {
                                        format!(
                                            "!{} [{}] {}",
                                            r.iid,
                                            match r.state.as_str() {
                                                "opened" | "open" => "OPEN",
                                                "closed" | "close" => "CLOSED",
                                                "merged" => "MERGED",
                                                other => other,
                                            },
                                            r.title
                                        )
                                    })
                                    .collect(),
                                selected_items: std::collections::HashSet::new(),
                                cursor_idx: 0,
                                search_query: String::new(),
                                is_filtering: false,
                                is_loading: false,
                                entity_iid: issue_iid,
                                entity_type: String::new(),
                                purpose: crate::app::SelectorPurpose::RelatedMrs,
                                multi_select: false,
                                state: {
                                    let mut s = ListState::default();
                                    s.select(Some(0));
                                    s
                                },
                                request: None,
                            });
                        }
                    }
                }
            }
            _ if app
                .config
                .keybindings
                .matches(Action::IssuesSelectIssue, key_event) =>
            {
                if let Some(i) = app.issues.cursor_row() {
                    let key = (i.project_path.clone(), i.iid);
                    if app.selected_issues.contains(&key) {
                        app.selected_issues.remove(&key);
                    } else {
                        app.selected_issues.insert(key);
                    }
                }
            }
            _ if app
                .config
                .keybindings
                .matches(Action::IssuesDrillIntoScope, key_event) =>
            {
                if app.scope.is_group()
                    && let Some(issue) = app.issues.cursor_row()
                    && !issue.project_path.is_empty()
                {
                    app.drill_into(issue.project_path.clone());
                }
            }
            _ if app
                .config
                .keybindings
                .matches(Action::IssuesCreateMr, key_event) =>
            {
                if let Some(issue) = app.issues.cursor_row() {
                    let title_val = issue.title.clone();
                    let source_branch_val = format!("{}-{}", issue.iid, slugify(&issue.title));
                    let create_from_val = format!("#{} - {}", issue.iid, issue.title);
                    let labels_val = if issue.labels.is_empty() {
                        String::new()
                    } else {
                        issue.labels.join(", ")
                    };
                    let assignees_val = if issue.assignees.is_empty() {
                        String::new()
                    } else {
                        issue
                            .assignees
                            .iter()
                            .map(|a| format!("@{}", a.username))
                            .collect::<Vec<_>>()
                            .join(", ")
                    };
                    let milestone_val = issue
                        .milestone
                        .as_ref()
                        .map(|m| m.title.clone())
                        .unwrap_or_default();
                    let project_val = if !issue.project_path.is_empty() {
                        issue.project_path.clone()
                    } else {
                        app.scope.as_str().to_string()
                    };
                    open_create_mr_form(
                        app,
                        crate::entity_editor::MrFieldValues {
                            title: title_val,
                            labels: labels_val,
                            assignees: assignees_val,
                            milestone: milestone_val,
                            create_from_issue: create_from_val,
                            source_branch: source_branch_val,
                            ..Default::default()
                        },
                        project_val,
                        issue.iid,
                        false,
                    );
                }
            }
            _ => handled = false,
        },
        crate::tab::Tab::MergeRequests => {
            if app
                .config
                .keybindings
                .matches(Action::MrsCreateMr, key_event)
            {
                let project = if app.scope.is_group() {
                    app.mrs
                        .cursor_row()
                        .map(|m| {
                            if !m.project_path.is_empty() {
                                m.project_path.clone()
                            } else {
                                m.web_url
                                    .as_deref()
                                    .and_then(crate::git_helpers::parse_project_path_from_web_url)
                                    .unwrap_or_default()
                            }
                        })
                        .filter(|p| !p.is_empty())
                        .unwrap_or_default()
                } else {
                    app.scope.as_str().to_string()
                };
                open_create_mr_form(
                    app,
                    crate::entity_editor::MrFieldValues::default(),
                    project,
                    0,
                    false,
                );
            } else if app
                .config
                .keybindings
                .matches(Action::MrsSelectMr, key_event)
            {
                if let Some(m) = app.mrs.cursor_row() {
                    let key = (m.project_path.clone(), m.iid);
                    if app.selected_mrs.contains(&key) {
                        app.selected_mrs.remove(&key);
                    } else {
                        app.selected_mrs.insert(key);
                    }
                }
            } else if app
                .config
                .keybindings
                .matches(Action::MrsDrillIntoScope, key_event)
            {
                if app.scope.is_group()
                    && let Some(mr) = app.mrs.cursor_row()
                    && !mr.project_path.is_empty()
                {
                    app.drill_into(mr.project_path.clone());
                }
            } else if app.config.keybindings.matches(Action::MrsAssign, key_event) {
                crate::handlers::assign::open(app, Assignable::Mr, tx, fx);
            } else if app
                .config
                .keybindings
                .matches(Action::MrsEditEntity, key_event)
            {
                if app.selected_mrs.len() > 1 {
                    let count = app.selected_mrs.len();
                    let pr_suffix = if app.is_github() { "PR" } else { "MR" };
                    app.open_edit_menu(crate::app::EditMenu {
                        title: format!("Bulk Edit {count} {pr_suffix}s"),
                        entity_project: app.scope.as_str().to_string(),
                        fields: vec![
                            crate::app::Field::multi_select("Assignees", String::new()),
                            crate::app::Field::multi_select("Milestone", String::new()),
                            crate::app::Field::multi_select("Labels", String::new()),
                        ],
                        // Bulk-edit forms start empty; `open_edit_menu` will snapshot all
                        // blank values as the baseline. The `MrUpdate::is_empty()` guard
                        // in the dispatcher handles the true no-op case (nothing filled in).
                        initial_fields: std::collections::HashMap::new(),
                        selected_idx: 0,
                        entity_iid: 0,
                        entity_kind: crate::app::EditEntityKind::BulkEditMrs,
                        state: {
                            let mut s = ListState::default();
                            s.select(Some(0));
                            s
                        },
                        workflow_inputs: vec![],
                        cursor_pos: 0,
                        editing: false,
                        desc_scroll: 0,
                        source_on_forge: false,
                    });
                } else if let Some(mr) = app.mrs.cursor_row() {
                    let is_github = app.is_github();
                    let pr_suffix = if is_github { "PR" } else { "MR" };
                    let unresolved = if app.diff_view().map(|d| d.mr_iid) == Some(mr.iid) {
                        Some(app.unresolved_threads_count())
                    } else {
                        None
                    };
                    let is_fetching_issues = app.fetching_mr_related_issues.contains(&mr.iid);
                    let mut doc = crate::entity_editor::build_mr_document(
                        mr,
                        is_github,
                        unresolved,
                        is_fetching_issues,
                        &app.icons,
                    );
                    doc.fields.push(crate::app::Field::text(
                        "Description",
                        mr.description.clone().unwrap_or_default(),
                    ));
                    app.open_edit_menu(crate::app::EditMenu {
                        title: format!("Edit {} #{}", pr_suffix, mr.iid),
                        entity_project: mr.project_path.clone(),
                        fields: doc.fields,
                        initial_fields: std::collections::HashMap::new(),
                        selected_idx: 0,
                        entity_iid: mr.iid,
                        entity_kind: crate::app::EditEntityKind::EditMr,
                        state: {
                            let mut s = ListState::default();
                            s.select(Some(0));
                            s
                        },
                        workflow_inputs: vec![],
                        cursor_pos: 0,
                        editing: false,
                        desc_scroll: 0,
                        source_on_forge: false,
                    });
                }
            } else if app.selected_mrs.len() > 1
                && app
                    .config
                    .keybindings
                    .matches(Action::MrsMergeMr, key_event)
            {
                let mut items: Vec<(String, u64)> = app.selected_mrs.iter().cloned().collect();
                items.sort_unstable();
                app.open_submit_dialog(crate::app::SubmitDialog::build(
                    crate::app::ConfirmAction::BulkMergeMrs(items),
                    app,
                ));
            } else if let Some(mr) = app.mrs.cursor_row().cloned() {
                let mr_iid = mr.iid;
                let mr_title = mr.title.clone();
                match key_event.code {
                    _ if app
                        .config
                        .keybindings
                        .matches(Action::MrsApproveMr, key_event) =>
                    {
                        if let Some(client) = app.gitlab_client.clone() {
                            let project_path = app.project_path_for_mr(mr_iid);
                            let tx2 = tx.clone();
                            fx.spawn(async move {
                                let result = client.approve_mr(&project_path, mr_iid).await;
                                let _ = tx2.send(Event::CommandCompleted(
                                    crate::tab::Tab::MergeRequests,
                                    CommandOutcome::mutation(result),
                                ));
                            });
                        }
                    }
                    _ if app
                        .config
                        .keybindings
                        .matches(Action::MrsRebaseMr, key_event) =>
                    {
                        use crate::domain::mr_state::{RebaseGate, rebase_gate};
                        match rebase_gate(mr.mergeability.as_ref()) {
                            RebaseGate::Allowed => {
                                app.open_submit_dialog(
                                    crate::app::SubmitDialog::build_with_project(
                                        crate::app::ConfirmAction::RebaseMr(mr_iid),
                                        app.scope.project_of(&mr.project_path).to_string(),
                                        app,
                                    ),
                                );
                            }
                            RebaseGate::ResolveLocally => {
                                app.show_error(
                                    "Resolve conflicts locally; rebase can't fix them".to_string(),
                                );
                            }
                            RebaseGate::NotNeeded => {
                                app.show_error("This MR doesn't need a rebase".to_string());
                            }
                        }
                    }
                    _ if app
                        .config
                        .keybindings
                        .matches(Action::MrsMergeMr, key_event) =>
                    {
                        with_pr_stack(app, &mr, crate::app::StackAction::Merge, tx, fx);
                    }
                    _ if app
                        .config
                        .keybindings
                        .matches(Action::MrsViewDiff, key_event)
                        || app
                            .config
                            .keybindings
                            .matches(Action::MrsViewDiffSinceReview, key_event) =>
                    {
                        let scope = opened_diff_scope(&app.config.keybindings, key_event);
                        let project_context = if !mr.project_path.is_empty() {
                            mr.project_path.clone()
                        } else {
                            app.scope.as_str().to_string()
                        };
                        spawn_open_diff(app, tx, mr_iid, project_context, scope, fx);
                    }
                    _ if app
                        .config
                        .keybindings
                        .matches(Action::MrsAddWorktree, key_event) =>
                    {
                        let project = if !mr.project_path.is_empty() {
                            mr.project_path.clone()
                        } else {
                            app.scope.as_str().to_string()
                        };
                        crate::handlers::diff_view::spawn_check_out_mr_worktree(
                            app, project, mr_iid, tx, fx,
                        );
                    }
                    _ if app
                        .config
                        .keybindings
                        .matches(Action::MrsViewRelatedPipelines, key_event) =>
                    {
                        let pipe_id = mr.head_pipeline.as_ref().map(|p| p.id()).or_else(|| {
                            app.root_pipelines()
                                .iter()
                                .find(|p| p.ref_branch() == mr.source_branch)
                                .map(|p| p.id())
                        });
                        app.set_active_tab_keeping_preview(crate::tab::Tab::Pipelines);
                        if pipe_id.is_some() {
                            while app.ascend() {}
                            app.clear_tab_filters(crate::tab::Tab::Pipelines);
                        }
                        // A refresh keeps the cursor on its row, so only a
                        // target the list lacks has to wait for one.
                        app.pending_pipeline_select =
                            pipe_id.filter(|id| !app.pipeline_descent.on_screen_mut().select(id));
                        if let Some(client) = app.gitlab_client.clone() {
                            crate::fetch::spawn_tab_refresh(
                                fx,
                                &client,
                                app,
                                crate::tab::Tab::Pipelines,
                                tx,
                            );
                        }
                    }
                    _ if app
                        .config
                        .keybindings
                        .matches(Action::MrsViewStack, key_event) =>
                    {
                        with_pr_stack(app, &mr, crate::app::StackAction::Browse, tx, fx);
                    }
                    _ if app
                        .config
                        .keybindings
                        .matches(Action::MrsToggleDraft, key_event) =>
                    {
                        let is_draft = app
                            .mrs
                            .items()
                            .iter()
                            .find(|m| m.iid == mr_iid)
                            .map(|m| m.draft)
                            .unwrap_or_else(|| {
                                mr_title.starts_with("Draft:") || mr_title.starts_with("WIP:")
                            });
                        app.mrs.update_first(
                            |m| m.iid == mr_iid,
                            |item| {
                                item.draft = !is_draft;
                            },
                        );
                        if let Some(client) = app.gitlab_client.clone() {
                            let project_path = app.project_path_for_mr(mr_iid);
                            let tx2 = tx.clone();
                            fx.spawn(async move {
                                let result = client
                                    .toggle_mr_draft(&project_path, mr_iid, !is_draft)
                                    .await;
                                let _ = tx2.send(Event::CommandCompleted(
                                    crate::tab::Tab::MergeRequests,
                                    CommandOutcome::mutation(result),
                                ));
                            });
                        }
                    }
                    _ if app
                        .config
                        .keybindings
                        .matches(Action::MrsJumpLinkedIssues, key_event) =>
                    {
                        use crate::domain::mr::RelatedIssuesState;
                        let state = app
                            .mrs
                            .items()
                            .iter()
                            .find(|m| m.iid == mr_iid)
                            .and_then(|m| m.related_issues.as_ref());
                        match state {
                            None if app.fetching_mr_related_issues.contains(&mr_iid) => {
                                app.show_error("Linked Issues still loading…".to_string());
                            }
                            None => {
                                app.show_error(
                                        "No linked Issues cached yet — open the Merge Request once and retry."
                                            .to_string(),
                                    );
                            }
                            Some(RelatedIssuesState::Empty) => {
                                app.show_error(
                                    "This Merge Request / Pull Request has no linked issues."
                                        .to_string(),
                                );
                            }
                            Some(RelatedIssuesState::Failed(msg)) => {
                                app.show_error(format!("Failed to fetch linked issues: {msg}"));
                            }
                            Some(RelatedIssuesState::Items(items)) => {
                                if items.len() == 1 {
                                    let client = app.gitlab_client.clone();
                                    jump_to_issue_tab(app, items[0].iid, client, tx.clone(), fx);
                                } else {
                                    let is_github = app.is_github();
                                    let pr_term = if is_github { "PR" } else { "MR" };
                                    app.open_selector(crate::app::Selector {
                                        title: format!(" Linked Issues for {pr_term} #{mr_iid} "),
                                        all_items: items
                                            .iter()
                                            .map(|r| {
                                                format!(
                                                    "#{} [{}] {}",
                                                    r.iid,
                                                    match r.state.as_str() {
                                                        "opened" | "open" => "OPEN",
                                                        "closed" | "close" => "CLOSED",
                                                        other => other,
                                                    },
                                                    r.title
                                                )
                                            })
                                            .collect(),
                                        selected_items: std::collections::HashSet::new(),
                                        cursor_idx: 0,
                                        search_query: String::new(),
                                        is_filtering: false,
                                        is_loading: false,
                                        entity_iid: mr_iid,
                                        entity_type: String::new(),
                                        purpose: crate::app::SelectorPurpose::LinkedIssues,
                                        multi_select: false,
                                        state: {
                                            let mut s = ListState::default();
                                            s.select(Some(0));
                                            s
                                        },
                                        request: None,
                                    });
                                }
                            }
                        }
                    }
                    _ => handled = false,
                }
            } else {
                handled = false;
            }
        }
        crate::tab::Tab::Pipelines => {
            if app
                .config
                .keybindings
                .matches(Action::PipelinesEnterJobs, key_event)
            {
                let pipe_id = app
                    .pipeline_descent
                    .on_screen()
                    .cursor_row()
                    .map(|p| p.id());
                if let Some(pipeline_id) = pipe_id {
                    let project_context = app.project_path_for_pipeline(pipeline_id);
                    spawn_open_pipeline(
                        app,
                        tx,
                        pipeline_id,
                        project_context,
                        PipelineOpening::OwnJobs,
                        fx,
                    );
                }
            } else if app
                .config
                .keybindings
                .matches(Action::PipelinesRunNew, key_event)
            {
                let current_branch =
                    crate::git_helpers::get_current_branch().unwrap_or_else(|| "main".to_string());

                let is_github = app.is_github();
                let mut fields = vec![];
                let default_project = if app.scope.is_group() {
                    let proj = app
                        .pipeline_descent
                        .on_screen()
                        .cursor_row()
                        .map(|p| p.project_path.clone())
                        .filter(|p| !p.is_empty())
                        .unwrap_or_default();
                    fields.push(crate::app::Field::ref_field("Project", proj.clone()));
                    proj
                } else {
                    app.scope.as_str().to_string()
                };
                fields.push(crate::app::Field::text(
                    "Branch / Ref",
                    current_branch.clone(),
                ));
                if is_github {
                    fields.push(crate::app::Field::text("Workflow File", String::new()));
                } else {
                    fields.push(crate::app::Field::toggle(
                        "Merge Request Pipeline",
                        "No".to_string(),
                    ));
                }
                fields.push(crate::app::Field::text("Inputs", String::new()));
                fields.push(crate::app::Field::text("Variables", String::new()));

                app.open_edit_menu(crate::app::EditMenu {
                    title: "Run Pipeline".to_string(),
                    entity_project: default_project,
                    fields,
                    initial_fields: std::collections::HashMap::new(),
                    selected_idx: 0,
                    entity_iid: 0,
                    entity_kind: crate::app::EditEntityKind::CreatePipeline,
                    state: {
                        let mut s = ListState::default();
                        s.select(Some(0));
                        s
                    },
                    workflow_inputs: vec![],
                    cursor_pos: 0,
                    editing: false,
                    desc_scroll: 0,
                    source_on_forge: false,
                });
            } else if app
                .config
                .keybindings
                .matches(Action::PipelinesCycleStatusFilter, key_event)
            {
                let shown = app.cycle_pipeline_status_filter().unwrap_or("ALL");
                app.show_notice(format!("Status filter: {shown}"));
            } else if app
                .config
                .keybindings
                .matches(Action::PipelinesTogglePreview, key_event)
            {
                app.detail_visible = !app.detail_visible;
                app.details_zoomed = false;
            } else if app
                .config
                .keybindings
                .matches(Action::PipelinesTriggerPipeline, key_event)
            {
                if let Some(client) = app.gitlab_client.clone() {
                    let project_path = app.scope.as_str().to_string();
                    let tx2 = tx.clone();
                    fx.spawn(async move {
                        let branch =
                            tokio::task::spawn_blocking(crate::git_helpers::get_current_branch)
                                .await
                                .ok()
                                .flatten()
                                .unwrap_or_else(|| "main".to_string());
                        let result = client
                            .run_pipeline(&project_path, &branch, false, &[], &[], "")
                            .await;
                        let _ = tx2.send(Event::CommandCompleted(
                            crate::tab::Tab::Pipelines,
                            CommandOutcome::mutation(result),
                        ));
                    });
                }
            } else if let Some(item) = app.pipeline_descent.on_screen().cursor_row().cloned() {
                let pipe_id = item.id();
                match key_event.code {
                    _ if app
                        .config
                        .keybindings
                        .matches(Action::PipelinesSelectPipeline, key_event) =>
                    {
                        if app.selected_pipelines.contains(&pipe_id) {
                            app.selected_pipelines.remove(&pipe_id);
                        } else {
                            app.selected_pipelines.insert(pipe_id);
                        }
                    }
                    _ if app
                        .config
                        .keybindings
                        .matches(Action::PipelinesRetry, key_event) =>
                    {
                        spawn_pipeline_retry(app, tx, pipe_id, PipelineRetry::Pipeline, fx);
                    }
                    _ if app
                        .config
                        .keybindings
                        .matches(Action::PipelinesRetryFailed, key_event) =>
                    {
                        spawn_pipeline_retry(app, tx, pipe_id, PipelineRetry::FailedJobs, fx);
                    }
                    _ if app
                        .config
                        .keybindings
                        .matches(Action::PipelinesOpenWorkflow, key_event) =>
                    {
                        if !app.is_github() {
                            app.show_error(
                                "Workflow browser is only available for GitHub Actions".to_string(),
                            );
                            return false;
                        }
                        let workflow = app
                            .pipeline_descent
                            .on_screen()
                            .get(&pipe_id)
                            .map(|pipeline| pipeline.name().to_string())
                            .filter(|name| !name.is_empty());
                        let Some(workflow) = workflow else {
                            app.show_error("Selected pipeline has no workflow name".to_string());
                            return false;
                        };
                        let Some(client) = app.gitlab_client.clone() else {
                            return false;
                        };
                        let project_context = app.project_path_for_pipeline(pipe_id);
                        let tx2 = tx.clone();
                        fx.spawn(async move {
                            let result = client
                                .open_in_browser(crate::backend::WebTarget::Workflow {
                                    project: &project_context,
                                    workflow: &workflow,
                                })
                                .await;
                            let _ = tx2.send(Event::CommandCompleted(
                                crate::tab::Tab::Pipelines,
                                CommandOutcome::read_only(result),
                            ));
                        });
                    }
                    _ if app
                        .config
                        .keybindings
                        .matches(Action::PipelinesToggleWatch, key_event) =>
                    {
                        crate::handlers::pipeline_watch::toggle(app, pipe_id);
                    }
                    _ => handled = false,
                }
            } else {
                handled = false;
            }
        }
        crate::tab::Tab::Jobs => {
            if app
                .config
                .keybindings
                .matches(Action::JobsEnterPipeline, key_event)
            {
                let pipelines: Vec<String> = app
                    .pipeline_descent
                    .on_screen()
                    .items()
                    .iter()
                    .map(|p| format!("#{} — {} ({})", p.id(), p.ref_branch(), p.status()))
                    .collect();
                let mut pre_selected = std::collections::HashSet::new();
                if let Some(active_id) = app.active_pipeline_id
                    && let Some(i) = app
                        .pipeline_descent
                        .on_screen()
                        .items()
                        .iter()
                        .position(|p| p.id() == active_id)
                    && let Some(p) = pipelines.get(i)
                {
                    pre_selected.insert(p.clone());
                }
                let start_idx = pre_selected
                    .iter()
                    .next()
                    .and_then(|sel| pipelines.iter().position(|p| p == sel))
                    .unwrap_or(0);
                app.open_selector(crate::app::Selector {
                    title: " Select Pipeline ".to_string(),
                    all_items: pipelines,
                    selected_items: pre_selected,
                    cursor_idx: start_idx,
                    search_query: String::new(),
                    is_filtering: false,
                    is_loading: false,
                    entity_iid: 0,
                    entity_type: String::new(),
                    purpose: crate::app::SelectorPurpose::PipelineSelect,
                    multi_select: false,
                    state: {
                        let mut s = ratatui::widgets::ListState::default();
                        s.select(Some(start_idx));
                        s
                    },
                    request: None,
                });
            } else if let Some((job_id, job_name)) =
                app.selected_job().map(|j| (j.id(), j.name().to_string()))
            {
                match key_event.code {
                    _ if app
                        .config
                        .keybindings
                        .matches(Action::JobsSelectJob, key_event) =>
                    {
                        if app.selected_jobs.contains(&job_id) {
                            app.selected_jobs.remove(&job_id);
                        } else {
                            app.selected_jobs.insert(job_id);
                        }
                    }
                    _ if app.config.keybindings.matches(Action::JobsRetry, key_event) => {
                        if let Some(client) = &app.gitlab_client {
                            let client_clone = client.clone();
                            let pipe_id = app.active_pipeline_id.unwrap_or(0);
                            let project_context = app.project_path_for_pipeline(pipe_id);
                            let tx = app.scoped_sender(tx.clone());
                            let job_ids: Vec<u64> = if app.selected_jobs.is_empty() {
                                vec![job_id]
                            } else {
                                app.clear_info_notices();
                                app.selected_jobs.drain().collect()
                            };
                            let rows = flip_job_statuses(app, &job_ids, "running");
                            let request = app.begin_jobs_request();
                            fx.spawn(async move {
                                run_optimistic_mutation(
                                    OptimisticTable::Jobs,
                                    "retry job",
                                    rows,
                                    &tx,
                                    |id| client_clone.retry_job(&project_context, id),
                                )
                                .await;
                                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                                if let Ok(jobs) = crate::domain::pipelines::list_pipeline_jobs(
                                    &client_clone,
                                    &project_context,
                                    pipe_id,
                                )
                                .await
                                {
                                    let _ = tx.send(Event::PipelineJobs {
                                        pipeline_id: pipe_id,
                                        request,
                                        jobs,
                                    });
                                }
                            });
                        }
                    }
                    _ if app
                        .config
                        .keybindings
                        .matches(Action::JobsStartJob, key_event) =>
                    {
                        // GitHub cannot start a manual job. The key is still
                        // taken there, so it never reaches a custom binding.
                        if !app.is_github()
                            && let Some(client) = &app.gitlab_client
                        {
                            let client_clone = client.clone();
                            let request = app.begin_jobs_request();
                            let pipe_id = app.active_pipeline_id.unwrap_or(0);
                            let project_context = app.project_path_for_pipeline(pipe_id);
                            let tx = app.scoped_sender(tx.clone());

                            let mut previous = None;
                            app.jobs.update(&job_id, |job| {
                                if job.status == "manual" {
                                    previous = Some(std::mem::replace(
                                        &mut job.status,
                                        "running".to_string(),
                                    ));
                                }
                            });
                            fx.spawn(async move {
                                run_optimistic_mutation(
                                    OptimisticTable::Jobs,
                                    "start job",
                                    vec![(job_id, previous)],
                                    &tx,
                                    |id| client_clone.start_job(&project_context, id),
                                )
                                .await;
                                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                                if let Ok(jobs) = crate::domain::pipelines::list_pipeline_jobs(
                                    &client_clone,
                                    &project_context,
                                    pipe_id,
                                )
                                .await
                                {
                                    let _ = tx.send(Event::PipelineJobs {
                                        pipeline_id: pipe_id,
                                        request,
                                        jobs,
                                    });
                                }
                            });
                        }
                    }
                    _ if app
                        .config
                        .keybindings
                        .matches(Action::JobsSelectStage, key_event) =>
                    {
                        let highlighted_stage =
                            app.selected_job().map(|job| job.stage().to_string());
                        if let Some(stage_name) = highlighted_stage {
                            let stage_ids: Vec<u64> = app
                                .jobs
                                .view_rows()
                                .filter(|job| job.stage() == stage_name)
                                .map(|job| job.id())
                                .collect();
                            app.selected_jobs.extend(stage_ids);
                            app.show_notice(format!("Selected all jobs in stage '{stage_name}'"));
                        }
                    }
                    _ if app
                        .config
                        .keybindings
                        .matches(Action::JobsDownloadArtifact, key_event) =>
                    {
                        if let Some(client) = app.gitlab_client.clone() {
                            let ref_name = app
                                .active_pipeline_id
                                .and_then(|pipe_id| {
                                    app.pipeline_descent
                                        .on_screen()
                                        .get(&pipe_id)
                                        .map(|p| p.ref_branch().to_string())
                                })
                                .unwrap_or_else(|| "master".to_string());
                            let active_pipe_path = app
                                .active_pipeline_id
                                .and_then(|p_id| {
                                    app.pipeline_descent
                                        .on_screen()
                                        .get(&p_id)
                                        .map(|p| p.project_path.clone())
                                })
                                .filter(|p| !p.is_empty());
                            let project_path =
                                active_pipe_path.unwrap_or_else(|| app.scope.as_str().to_string());
                            let tx2 = tx.clone();
                            fx.spawn(async move {
                                let result = client
                                    .download_artifact(&project_path, &ref_name, &job_name)
                                    .await;
                                let _ = tx2.send(Event::CommandCompleted(
                                    crate::tab::Tab::Jobs,
                                    CommandOutcome::read_only(result),
                                ));
                            });
                        }
                    }
                    _ if app
                        .config
                        .keybindings
                        .matches(Action::JobsViewTraceEditor, key_event) =>
                    {
                        if app.job_trace.is_some() {
                            fx.suspend(ForegroundJob::ViewJobTrace { job_id });
                        } else if spawn_job_trace_fetch(app, tx, job_id, fx) {
                            app.pending_job_trace_editor = Some(job_id);
                        }
                    }
                    _ if app
                        .config
                        .keybindings
                        .matches(Action::JobsViewTrace, key_event) =>
                    {
                        if app.job_trace.is_some() {
                            app.details_zoomed = !app.details_zoomed;
                        } else {
                            spawn_job_trace_fetch(app, tx, job_id, fx);
                        }
                    }
                    _ if app
                        .config
                        .keybindings
                        .matches(Action::JobsToggleTraceWrap, key_event) =>
                    {
                        app.job_trace_wrap = !app.job_trace_wrap;
                    }
                    _ if app
                        .config
                        .keybindings
                        .matches(Action::JobsToggleTraceFollow, key_event) =>
                    {
                        // GitHub serves only the logs of completed jobs, which
                        // never grow. The key is still taken there, so it never
                        // reaches a custom binding.
                        if !app.is_github() {
                            app.job_trace_follow = !app.job_trace_follow;
                            if app.job_trace_follow {
                                app.detail_scroll_to_bottom = true;
                            }
                        }
                    }
                    _ if app
                        .config
                        .keybindings
                        .matches(Action::JobsJumpToFailure, key_event) =>
                    {
                        if let Some(view) = &app.job_trace {
                            let after = view.failure_search_start();
                            app.jump_to_trace_failure(Some(after));
                        } else if spawn_job_trace_fetch(app, tx, job_id, fx) {
                            app.pending_job_trace_failure = Some(job_id);
                        }
                    }
                    _ => handled = false,
                }
            } else {
                handled = false;
            }
        }
        crate::tab::Tab::Runners => {
            if app
                .config
                .keybindings
                .matches(Action::RunnersCycleStatus, key_event)
            {
                app.cycle_runner_status_filter();
            } else if let Some(item) = app.runners.cursor_row() {
                let runner_id = item.id;
                match key_event.code {
                    _ if app
                        .config
                        .keybindings
                        .matches(Action::RunnersPause, key_event) =>
                    {
                        if let Some(client) = app.gitlab_client.clone() {
                            let scope = app.scope.clone();
                            let tx = tx.clone();
                            let _ = tx.send(Event::CommandStarted(format!(
                                "Pausing runner #{runner_id}"
                            )));
                            fx.spawn(async move {
                                let result = client.pause_runner(&scope, runner_id).await;
                                let _ = tx.send(Event::CommandCompleted(
                                    crate::tab::Tab::Runners,
                                    CommandOutcome::mutation(result),
                                ));
                            });
                        }
                    }
                    _ if app
                        .config
                        .keybindings
                        .matches(Action::RunnersResume, key_event) =>
                    {
                        if let Some(client) = app.gitlab_client.clone() {
                            let scope = app.scope.clone();
                            let tx = tx.clone();
                            let _ = tx.send(Event::CommandStarted(format!(
                                "Resuming runner #{runner_id}"
                            )));
                            fx.spawn(async move {
                                let result = client.resume_runner(&scope, runner_id).await;
                                let _ = tx.send(Event::CommandCompleted(
                                    crate::tab::Tab::Runners,
                                    CommandOutcome::mutation(result),
                                ));
                            });
                        }
                    }
                    _ if app
                        .config
                        .keybindings
                        .matches(Action::RunnersEditDescription, key_event) =>
                    {
                        let current_desc = item.description.clone().unwrap_or_default();
                        app.open_text_input(crate::app::TextInput::new(
                            " Edit Runner Description ",
                            current_desc,
                            crate::app::TextInputAction::EditField {
                                entity_iid: runner_id,
                                entity_type: "runner".to_string(),
                                field_type: "runner_description".to_string(),
                            },
                        ));
                    }
                    _ => handled = false,
                }
            } else {
                handled = false;
            }
        }
        crate::tab::Tab::Releases => match key_event.code {
            _ if app
                .config
                .keybindings
                .matches(Action::ReleasesCreateRelease, key_event) =>
            {
                let mut fields = vec![crate::app::Field::section("Details")];
                if app.scope.is_group() {
                    fields.push(crate::app::Field::ref_field("Project", String::new()));
                }
                fields.extend(vec![
                    crate::app::Field::ref_field("Tag", String::new()),
                    crate::app::Field::text("Release Name", String::new()),
                    crate::app::Field::section("Release Notes"),
                    crate::app::Field::text("Release Notes", String::new()),
                ]);
                app.open_edit_menu(crate::app::EditMenu {
                    title: "Create Release".to_string(),
                    entity_project: if app.scope.is_group() {
                        String::new()
                    } else {
                        app.scope.as_str().to_string()
                    },
                    fields,
                    initial_fields: std::collections::HashMap::new(),
                    selected_idx: 0,
                    entity_iid: 0,
                    entity_kind: crate::app::EditEntityKind::CreateRelease,
                    state: {
                        let mut s = ListState::default();
                        s.select(Some(0));
                        s
                    },
                    workflow_inputs: vec![],
                    cursor_pos: 0,
                    editing: false,
                    desc_scroll: 0,
                    source_on_forge: false,
                });
            }
            _ if app
                .config
                .keybindings
                .matches(Action::ReleasesEditRelease, key_event) =>
            {
                if let Some(release) = app.releases.cursor_row().cloned() {
                    crate::entity_editor::open_release_edit_menu(app, &release);
                }
            }
            _ => handled = false,
        },
        crate::tab::Tab::Todos => match key_event.code {
            _ if app
                .config
                .keybindings
                .matches(Action::TodosToggleShowRead, key_event) =>
            {
                crate::handlers::todos::toggle_show_read(app, tx, fx);
            }
            _ if app
                .config
                .keybindings
                .matches(Action::TodosTogglePreview, key_event) =>
            {
                app.detail_visible = !app.detail_visible;
                app.details_zoomed = false;
            }
            _ if app
                .config
                .keybindings
                .matches(Action::TodosMarkAsRead, key_event) =>
            {
                crate::handlers::todos::activate_todo(app, tx, fx);
            }
            _ if app
                .config
                .keybindings
                .matches(Action::TodosMarkAsDone, key_event) =>
            {
                crate::handlers::todos::mark_selected_done(app, tx, fx);
            }
            _ if app.selected_todo().is_none() => handled = false,
            _ if app
                .config
                .keybindings
                .matches(Action::TodosUnsubscribe, key_event) =>
            {
                crate::handlers::todos::unsubscribe_selected(app, tx, fx);
            }
            _ if app
                .config
                .keybindings
                .matches(Action::TodosSelectTodo, key_event) =>
            {
                app.toggle_todo_selection();
            }
            _ => handled = false,
        },
        crate::tab::Tab::Milestones => match key_event.code {
            _ if app
                .config
                .keybindings
                .matches(Action::MilestonesCreateMilestone, key_event) =>
            {
                let is_github = app.is_github();
                let project = if app.scope.is_group() {
                    app.milestones
                        .cursor_row()
                        .map(|m| m.project_path.clone())
                        .filter(|p| !p.is_empty())
                        .unwrap_or_default()
                } else {
                    app.scope.as_str().to_string()
                };
                let fields = crate::entity_editor::milestone_fields(
                    String::new(),
                    String::new(),
                    String::new(),
                    String::new(),
                    is_github,
                    if app.scope.is_group() {
                        Some(project.clone())
                    } else {
                        None
                    },
                );
                app.open_edit_menu(crate::app::EditMenu {
                    title: "Create Milestone".to_string(),
                    entity_project: project,
                    fields,
                    initial_fields: std::collections::HashMap::new(),
                    selected_idx: 0,
                    entity_iid: 0,
                    entity_kind: crate::app::EditEntityKind::CreateMilestone,
                    state: {
                        let mut s = ListState::default();
                        s.select(Some(0));
                        s
                    },
                    workflow_inputs: vec![],
                    cursor_pos: 0,
                    editing: false,
                    desc_scroll: 0,
                    source_on_forge: false,
                });
            }
            _ if app
                .config
                .keybindings
                .matches(Action::MilestonesEditMilestone, key_event) =>
            {
                let is_github = app.is_github();
                let milestone_opt = app.current_milestone().cloned();
                if let Some(m) = milestone_opt {
                    let issues_ref = app.milestone_issues(m.iid);
                    let progress = app.milestone_progress_cache.get(&m.iid).copied();
                    let mut doc = crate::entity_editor::build_milestone_document(
                        &m, issues_ref, progress, is_github,
                    );
                    doc.fields.push(crate::app::Field::text(
                        "Description",
                        m.description.clone().unwrap_or_default(),
                    ));
                    app.open_edit_menu(crate::app::EditMenu {
                        title: format!("Edit Milestone %{}", m.iid),
                        entity_project: m.project_path.clone(),
                        fields: doc.fields,
                        initial_fields: std::collections::HashMap::new(),
                        selected_idx: 0,
                        entity_iid: m.iid,
                        entity_kind: crate::app::EditEntityKind::EditMilestone,
                        state: {
                            let mut s = ratatui::widgets::ListState::default();
                            s.select(Some(0));
                            s
                        },
                        workflow_inputs: vec![],
                        cursor_pos: 0,
                        editing: false,
                        desc_scroll: 0,
                        source_on_forge: false,
                    });
                }
            }
            _ => handled = false,
        },
        crate::tab::Tab::Branches => {
            if app
                .config
                .keybindings
                .matches(Action::BranchesSelectBranch, key_event)
            {
                if let Some(branch) = app.branches.cursor_row() {
                    let name = branch.name.clone();
                    if app.selected_branches.contains(&name) {
                        app.selected_branches.remove(&name);
                    } else {
                        app.selected_branches.insert(name);
                    }
                }
            } else if app
                .config
                .keybindings
                .matches(Action::BranchesCreateBranch, key_event)
            {
                let create_from = app
                    .branches
                    .cursor_row()
                    .map(|b| b.name.clone())
                    .unwrap_or_else(|| get_default_branch().unwrap_or_else(|| "main".to_string()));
                let fields = crate::entity_editor::branch_fields(
                    String::new(),
                    create_from,
                    if app.scope.is_group() {
                        Some(String::new())
                    } else {
                        None
                    },
                );
                app.open_edit_menu(crate::app::EditMenu {
                    title: "Create Branch".to_string(),
                    entity_project: if app.scope.is_group() {
                        String::new()
                    } else {
                        app.scope.as_str().to_string()
                    },
                    fields,
                    initial_fields: std::collections::HashMap::new(),
                    selected_idx: 0,
                    entity_iid: 0,
                    entity_kind: crate::app::EditEntityKind::CreateBranch,
                    state: {
                        let mut s = ListState::default();
                        s.select(Some(0));
                        s
                    },
                    workflow_inputs: vec![],
                    cursor_pos: 0,
                    editing: false,
                    desc_scroll: 0,
                    source_on_forge: false,
                });
            } else if let Some(branch) = app.branches.cursor_row() {
                let branch_name = branch.name.clone();
                if app
                    .config
                    .keybindings
                    .matches(Action::BranchesCheckoutBranch, key_event)
                {
                    let tx = tx.clone();
                    fx.spawn(async move {
                        let result = tokio::task::spawn_blocking(move || {
                            crate::git_helpers::checkout_branch(&branch_name)
                        })
                        .await;
                        let _ = match result {
                            Ok(Ok(message)) => tx.send(Event::Notice(message)),
                            Ok(Err(e)) => {
                                tx.send(Event::CommandCompleted(Tab::Branches, Err(e.to_string())))
                            }
                            Err(e) => {
                                tx.send(Event::CommandCompleted(Tab::Branches, Err(e.to_string())))
                            }
                        };
                    });
                } else if app
                    .config
                    .keybindings
                    .matches(Action::BranchesCreateMr, key_event)
                {
                    let project = app.scope.as_str().to_string();
                    open_create_mr_form(
                        app,
                        crate::entity_editor::MrFieldValues {
                            source_branch: branch_name.clone(),
                            ..Default::default()
                        },
                        project,
                        0,
                        true,
                    );
                } else {
                    handled = false;
                }
            } else {
                handled = false;
            }
        }
        crate::tab::Tab::Environments => {
            handled = handle_environments_key(app, key_event, tx, fx);
        }
        crate::tab::Tab::Terminal => {
            handled = crate::handlers::terminal::handle_tab_key(app, key_event);
        }
        crate::tab::Tab::Dashboard => {
            use crate::dashboard::CardStep;
            if app
                .config
                .keybindings
                .matches(Action::DashboardCycleWindow, key_event)
            {
                app.cycle_contributors_view();
            } else if app
                .config
                .keybindings
                .matches(Action::GlobalPrevTab, key_event)
            {
                handled = app.step_dashboard_sideways(CardStep::Left);
            } else if app
                .config
                .keybindings
                .matches(Action::GlobalNextTab, key_event)
            {
                handled = app.step_dashboard_sideways(CardStep::Right);
            } else {
                handled = false;
            }
        }
    }

    if !handled {
        let mut detail_scrolled = true;
        let can_scroll_detail = app.detail_visible
            || app
                .milestone_drill
                .as_ref()
                .is_some_and(|d| d.on_milestone && !d.in_pane);
        if can_scroll_detail
            && app
                .config
                .keybindings
                .matches(Action::GlobalScrollDown, key_event)
        {
            app.detail_scroll = app.detail_scroll.saturating_add(1);
        } else if can_scroll_detail
            && app
                .config
                .keybindings
                .matches(Action::GlobalScrollUp, key_event)
        {
            app.detail_scroll = app.detail_scroll.saturating_sub(1);
        } else if can_scroll_detail
            && app
                .config
                .keybindings
                .matches(Action::GlobalScrollToEnd, key_event)
        {
            // Only the flag — the last line's index is the render pass's
            // `max`, which no handler knows. `settle_detail_scroll` resolves
            // it in the same frame.
            app.detail_scroll_to_bottom = true;
        } else if can_scroll_detail
            && app
                .config
                .keybindings
                .matches(Action::GlobalScrollTop, key_event)
        {
            // `scroll_top` jumps to the first line directly: 0 is a known
            // index, no flag round-trip needed.
            app.detail_scroll = 0;
        } else if !apply_page_scroll(app, key_event)
            && !list_actions::move_half_page(app, key_event, tx)
        {
            detail_scrolled = false;
        }

        match key_event.code {
            _ if app
                .config
                .keybindings
                .matches(Action::ListCheckUpdates, key_event) =>
            {
                app.show_notice("Checking for updates...");
                let tx = tx.clone();
                fx.spawn(async move {
                    match crate::utils::update::perform_self_update().await {
                        Ok(true) => {
                            let _ = tx.send(Event::Notice(
                                "Update complete! Please restart glab-tui.".to_string(),
                            ));
                        }
                        Ok(false) => {
                            let _ = tx.send(Event::Notice("Already up to date.".to_string()));
                        }
                        Err(e) => {
                            let _ = tx.send(Event::CommandCompleted(
                                crate::tab::Tab::Todos,
                                Err(format!("Update failed: {e}")),
                            ));
                        }
                    }
                });
            }
            _ if app.config.keybindings.matches(Action::ListBack, key_event) => {
                if app.clear_selections() {
                    app.clear_info_notices();
                } else if app.job_trace_loading {
                    app.job_trace_loading = false;
                    app.pending_job_trace_editor = None;
                    app.pending_job_trace_failure = None;
                } else if app.details_zoomed {
                    app.details_zoomed = false;
                    if app.active_tab == crate::tab::Tab::Jobs {
                        app.close_job_trace();
                    }
                } else if app.detail_visible {
                    app.detail_visible = false;
                } else if app.active_tab == crate::tab::Tab::Jobs {
                    if app.job_trace.is_some() {
                        app.close_job_trace();
                    } else {
                        app.close_opened_pipeline();
                        app.set_active_tab(crate::tab::Tab::Pipelines);
                    }
                } else if app.active_tab == crate::tab::Tab::Pipelines && app.nav_depth() > 0 {
                    app.ascend();
                    app.update_filter_selection();
                    crate::fetch::spawn_refresh_pipelines_level(fx, app, tx);
                    app.last_list_refresh = std::time::Instant::now();
                } else if (app.dashboard.queue_table.is_some() || app.milestone_drill.is_some())
                    && !app.search_query.is_empty()
                {
                    app.clear_search_query();
                } else if app.close_queue_table()
                    || app.leave_milestone_drill_level()
                    || (app.active_tab == crate::tab::Tab::Dashboard && app.leave_dashboard_level())
                {
                } else if !app.search_query.is_empty() {
                    // Last-resort Esc action: drop the active filter. The
                    // previous Esc press already exited the search input
                    // box (handled by the is_typing_search match arm above),
                    // so this press clears the query that was keeping the
                    // table filtered.
                    app.clear_search_query();
                }
                if app.job_trace.is_none() {
                    app.job_trace_search_query.clear();
                }
            }
            _ if app
                .config
                .keybindings
                .matches(Action::ListSearch, key_event) =>
            {
                app.is_typing_search = true;
            }
            _ if app.config.keybindings.matches(Action::ListOpen, key_event) => {
                match app.active_tab {
                    crate::tab::Tab::Dashboard => open_from_dashboard(app, tx, fx),
                    crate::tab::Tab::Pipelines => {
                        let pipe_info = app.pipeline_descent.on_screen().cursor_row().map(|p| {
                            // A group-scoped list mixes projects, so the row's
                            // own path wins over the scope it was listed under.
                            (p.id(), app.scope.project_of(&p.project_path).to_string())
                        });
                        if let Some((pipeline_id, project_context)) = pipe_info {
                            spawn_open_pipeline(
                                app,
                                tx,
                                pipeline_id,
                                project_context,
                                PipelineOpening::Descend,
                                fx,
                            );
                        }
                    }
                    crate::tab::Tab::Milestones => {
                        if app
                            .milestone_drill
                            .as_ref()
                            .is_some_and(|d| d.on_milestone && !d.in_pane)
                        {
                            if app.can_drill_milestone_items() {
                                app.set_milestone_drill_on_milestone(false);
                            }
                        } else if app
                            .milestone_drill
                            .as_ref()
                            .is_some_and(|d| d.focus.is_cards())
                        {
                            app.set_milestone_drill_focus(crate::ui::cards::CardFocus::Rows);
                        } else if app
                            .milestone_drill
                            .as_ref()
                            .is_some_and(|d| d.focus.is_rows())
                        {
                            if app.set_milestone_drill_in_pane(true) {
                                match app.active_tab {
                                    Tab::Issues => maybe_fetch_related_mrs(app, tx),
                                    Tab::MergeRequests => maybe_fetch_mr_related_issues(app, tx),
                                    _ => {}
                                }
                            }
                        } else if let Some(milestone) = app.milestones.cursor_row().cloned() {
                            enter_milestone_drill(
                                app,
                                milestone.iid,
                                milestone.title,
                                milestone.project_path,
                                tx,
                                fx,
                            );
                        }
                    }
                    _ => {
                        if !app.detail_visible {
                            app.detail_visible = true;
                            app.details_zoomed = false;
                        } else if !app.details_zoomed {
                            app.details_zoomed = true;
                        } else {
                            // Already zoomed in! Second Enter enters edit mode
                            match app.active_tab {
                                crate::tab::Tab::Issues => {
                                    if let Some(issue) = app.issues.cursor_row() {
                                        let is_github = app.is_github();
                                        let mut doc = crate::entity_editor::build_issue_document(
                                            issue,
                                            is_github,
                                            app.fetching_related_mrs.contains(&issue.iid),
                                        );
                                        doc.fields.push(crate::app::Field::text(
                                            "Description",
                                            issue.description.clone().unwrap_or_default(),
                                        ));
                                        app.open_edit_menu(crate::app::EditMenu {
                                            title: format!("Edit Issue #{}", issue.iid),
                                            entity_project: issue.project_path.clone(),
                                            fields: doc.fields,
                                            initial_fields: std::collections::HashMap::new(),
                                            selected_idx: 0,
                                            entity_iid: issue.iid,
                                            entity_kind: crate::app::EditEntityKind::EditIssue,
                                            state: {
                                                let mut s = ListState::default();
                                                s.select(Some(0));
                                                s
                                            },
                                            workflow_inputs: vec![],
                                            cursor_pos: 0,
                                            editing: false,
                                            desc_scroll: 0,
                                            source_on_forge: false,
                                        });
                                    }
                                }
                                crate::tab::Tab::MergeRequests => {
                                    if let Some(mr) = app.mrs.cursor_row() {
                                        {
                                            let is_github = app.is_github();
                                            let pr_suffix = if is_github { "PR" } else { "MR" };
                                            let unresolved = if app.diff_view().map(|d| d.mr_iid)
                                                == Some(mr.iid)
                                            {
                                                Some(app.unresolved_threads_count())
                                            } else {
                                                None
                                            };
                                            let is_fetching_issues =
                                                app.fetching_mr_related_issues.contains(&mr.iid);
                                            let mut doc = crate::entity_editor::build_mr_document(
                                                mr,
                                                is_github,
                                                unresolved,
                                                is_fetching_issues,
                                                &app.icons,
                                            );
                                            doc.fields.push(crate::app::Field::text(
                                                "Description",
                                                mr.description.clone().unwrap_or_default(),
                                            ));
                                            app.open_edit_menu(crate::app::EditMenu {
                                                title: format!("Edit {} #{}", pr_suffix, mr.iid),
                                                entity_project: mr.project_path.clone(),
                                                fields: doc.fields,
                                                initial_fields: std::collections::HashMap::new(),
                                                selected_idx: 0,
                                                entity_iid: mr.iid,
                                                entity_kind: crate::app::EditEntityKind::EditMr,
                                                state: {
                                                    let mut s = ListState::default();
                                                    s.select(Some(0));
                                                    s
                                                },
                                                workflow_inputs: vec![],
                                                cursor_pos: 0,
                                                editing: false,
                                                desc_scroll: 0,
                                                source_on_forge: false,
                                            });
                                        }
                                    }
                                }
                                crate::tab::Tab::Milestones => {
                                    if let Some(m) = app.current_milestone() {
                                        let is_github = app.is_github();
                                        let issues = app.milestone_issues(m.iid);
                                        let progress =
                                            app.milestone_progress_cache.get(&m.iid).copied();
                                        let mut doc =
                                            crate::entity_editor::build_milestone_document(
                                                m, issues, progress, is_github,
                                            );
                                        doc.fields.push(crate::app::Field::text(
                                            "Description",
                                            m.description.clone().unwrap_or_default(),
                                        ));
                                        app.open_edit_menu(crate::app::EditMenu {
                                            title: format!("Edit Milestone %{}", m.iid),
                                            entity_project: m.project_path.clone(),
                                            fields: doc.fields,
                                            initial_fields: std::collections::HashMap::new(),
                                            selected_idx: 0,
                                            entity_iid: m.iid,
                                            entity_kind: crate::app::EditEntityKind::EditMilestone,
                                            state: {
                                                let mut s = ListState::default();
                                                s.select(Some(0));
                                                s
                                            },
                                            workflow_inputs: vec![],
                                            cursor_pos: 0,
                                            editing: false,
                                            desc_scroll: 0,
                                            source_on_forge: false,
                                        });
                                    }
                                }
                                crate::tab::Tab::Releases => {
                                    if let Some(release) = app.releases.cursor_row().cloned() {
                                        crate::entity_editor::open_release_edit_menu(app, &release);
                                    }
                                }
                                _ => {
                                    app.details_zoomed = false;
                                }
                            }
                        }
                    }
                }
            }
            _ if app
                .config
                .keybindings
                .matches(Action::GlobalNextTab, key_event) =>
            {
                if app
                    .milestone_drill
                    .as_ref()
                    .is_some_and(|d| d.focus.is_cards())
                {
                    let on_milestone = app.milestone_drill.as_ref().is_some_and(|d| d.on_milestone);
                    if on_milestone {
                        if app
                            .focus_milestone_drill_kind(crate::app::MilestoneItemsKind::Issues)
                            .is_some()
                        {
                            load_tab_if_needed(app, crate::tab::Tab::Issues, tx, fx);
                            maybe_fetch_related_mrs(app, tx);
                        }
                    } else if crate::tab::Tab::MergeRequests.is_listable_with(app.capabilities())
                        && app
                            .focus_milestone_drill_kind(
                                crate::app::MilestoneItemsKind::MergeRequests,
                            )
                            .is_some()
                    {
                        load_tab_if_needed(app, crate::tab::Tab::MergeRequests, tx, fx);
                        maybe_fetch_mr_related_issues(app, tx);
                    }
                } else if app.tab_switch_enabled()
                    && app.dashboard.queue_table.is_none()
                    && app.milestone_drill.is_none()
                {
                    app.next_tab();
                    load_entered_tab(app, tx, fx);
                }
            }
            _ if app
                .config
                .keybindings
                .matches(Action::GlobalPrevTab, key_event) =>
            {
                if let Some((on_milestone, kind)) = app
                    .milestone_drill
                    .as_ref()
                    .filter(|d| d.focus.is_cards())
                    .map(|d| (d.on_milestone, d.kind))
                {
                    if !on_milestone && kind == crate::app::MilestoneItemsKind::MergeRequests {
                        if app
                            .focus_milestone_drill_kind(crate::app::MilestoneItemsKind::Issues)
                            .is_some()
                        {
                            load_tab_if_needed(app, crate::tab::Tab::Issues, tx, fx);
                            maybe_fetch_related_mrs(app, tx);
                        }
                    } else if !on_milestone {
                        app.set_milestone_drill_on_milestone(true);
                    }
                } else if app.tab_switch_enabled()
                    && app.dashboard.queue_table.is_none()
                    && app.milestone_drill.is_none()
                {
                    app.previous_tab();
                    load_entered_tab(app, tx, fx);
                }
            }
            _ if app
                .config
                .keybindings
                .matches(Action::ListNextRow, key_event) =>
            {
                if !app.details_zoomed && app.milestone_drill.is_some() {
                    step_milestone_drill(app, true, tx);
                } else {
                    list_actions::move_cursor(app, CursorMove::Next, tx);
                }
            }
            _ if app
                .config
                .keybindings
                .matches(Action::ListPreviousRow, key_event) =>
            {
                if !app.details_zoomed && app.milestone_drill.is_some() {
                    step_milestone_drill(app, false, tx);
                } else {
                    list_actions::move_cursor(app, CursorMove::Previous, tx);
                }
            }
            _ if app
                .config
                .keybindings
                .matches(Action::ListFirstRow, key_event) =>
            {
                list_actions::move_cursor(app, CursorMove::First, tx);
            }
            _ if app
                .config
                .keybindings
                .matches(Action::ListLastRow, key_event) =>
            {
                list_actions::move_cursor(app, CursorMove::Last, tx);
            }
            _ if !detail_scrolled => {
                handled = super::custom_commands::run_bound_command(app, key_event, tx, fx);
            }
            _ => {}
        }
    }

    handled
}

/// `Enter` on the Dashboard: one level down, or out to the issue, MR/PR,
/// pipeline, milestone or release under the cursor, in its tab with the
/// preview open.
fn open_from_dashboard(app: &mut App, tx: &UnboundedSender<Event>, fx: &mut Effects) {
    use crate::dashboard::DashboardAction;
    match app.enter_dashboard() {
        DashboardAction::Stay => {}
        DashboardAction::OpenPipeline(id) => {
            app.focus_pipeline(id);
            app.detail_visible = true;
            load_entered_tab(app, tx, fx);
        }
        DashboardAction::OpenMilestone(iid) => {
            if app.focus_milestone(iid)
                && let Some((title, project_path)) = app
                    .milestones
                    .items()
                    .iter()
                    .find(|m| m.iid == iid)
                    .map(|m| (m.title.clone(), m.project_path.clone()))
            {
                enter_milestone_drill(app, iid, title, project_path, tx, fx);
            } else {
                load_entered_tab(app, tx, fx);
            }
        }
        DashboardAction::OpenRelease(tag) => {
            app.focus_release(&tag);
            app.detail_visible = true;
            load_entered_tab(app, tx, fx);
        }
        DashboardAction::OpenIssue { project, iid } => {
            let is_listed = match app.gitlab_client.clone() {
                Some(client) => focus_or_fetch_issue(app, &client, &project, iid, tx, fx),
                None => app.focus_issue(Some(&project), iid),
            };
            if is_listed {
                maybe_fetch_related_mrs(app, tx);
            }
            app.detail_visible = true;
        }
        DashboardAction::OpenMr { project, iid } => {
            let is_listed = match app.gitlab_client.clone() {
                Some(client) => focus_or_fetch_mr(app, &client, &project, iid, tx, fx),
                None => app.focus_mr(Some(&project), iid),
            };
            if is_listed {
                maybe_fetch_mr_related_issues(app, tx);
            }
            app.detail_visible = true;
        }
    }
}

/// Fetches all issues belonging to milestone `iid` and reports them via
/// `Event::MilestoneIssuesFetched`.
pub(crate) fn spawn_milestone_issues_fetch(
    app: &mut App,
    iid: u64,
    title: String,
    project_path: String,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) {
    let Some(client) = app.gitlab_client.clone() else {
        return;
    };
    let project_context = if !project_path.is_empty() {
        project_path
    } else {
        app.scope.as_str().to_string()
    };
    let req_gen = app.bump_milestone_issue_gen(iid);
    app.mark_milestone_issue_in_flight(iid, req_gen);
    let tx = app.scoped_sender(tx.clone());
    fx.spawn(async move {
        let result = crate::domain::milestones::list_milestone_issues(
            &client,
            &project_context,
            iid,
            &title,
        )
        .await
        .map_err(|e| format!("Failed to fetch milestone issues: {e}"));
        let _ = tx.send(Event::MilestoneIssuesFetched(iid, req_gen, result));
    });
}

/// Opens the drill-down on milestone `iid` and fetches what it shows that is
/// not loaded yet: the Issues and MRs/PRs lists and the milestone's issues.
fn enter_milestone_drill(
    app: &mut App,
    iid: u64,
    title: String,
    project_path: String,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) {
    app.open_milestone_drill(
        iid,
        project_path.clone(),
        title.clone(),
        crate::app::MilestoneItemsKind::Issues,
    );
    if !app.can_drill_milestone_items() {
        return;
    }
    load_tab_if_needed(app, crate::tab::Tab::Issues, tx, fx);
    load_tab_if_needed(app, crate::tab::Tab::MergeRequests, tx, fx);
    crate::fetch::dispatch_state_query_refetch(app, tx, fx);
    if !app.milestone_issues_cache.contains_key(&iid) {
        spawn_milestone_issues_fetch(app, iid, title, project_path, tx, fx);
    }
}

fn step_milestone_drill(app: &mut App, down: bool, tx: &UnboundedSender<Event>) {
    let Some((kind, in_pane)) = app
        .milestone_drill
        .as_ref()
        .filter(|d| !d.on_milestone)
        .map(|d| (d.kind, d.in_pane))
    else {
        return;
    };
    app.detail_scroll = 0;

    if !in_pane {
        app.step_milestone_drill_stat(down);
        return;
    }

    use crate::ui::list_tab::ListNavigation;
    match kind {
        crate::app::MilestoneItemsKind::Issues => {
            if down {
                app.issues.next();
            } else {
                app.issues.previous();
            }
            if app.select_mode {
                app.update_visual_selection();
            }
            maybe_fetch_related_mrs(app, tx);
        }
        crate::app::MilestoneItemsKind::MergeRequests => {
            if down {
                app.mrs.next();
            } else {
                app.mrs.previous();
            }
            if app.select_mode {
                app.update_visual_selection();
            }
            maybe_fetch_mr_related_issues(app, tx);
        }
    }
}

/// Selects issue `iid` of `project` on the Issues tab, fetching it when the
/// list does not hold it. Returns whether it was listed. Until a fetched
/// issue arrives nothing is selected, so the preview never shows another
/// issue in its place.
pub(crate) fn focus_or_fetch_issue(
    app: &mut App,
    client: &crate::domain::client::GitlabClient,
    project: &str,
    iid: u64,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) -> bool {
    if app.focus_issue(Some(project), iid) {
        return true;
    }
    app.issues.clear_cursor();
    crate::fetch::spawn_fetch_issue(fx, client, project, iid, app.scoped_sender(tx.clone()));
    false
}

/// `focus_or_fetch_issue` for an MR/PR on the MRs/PRs tab.
pub(crate) fn focus_or_fetch_mr(
    app: &mut App,
    client: &crate::domain::client::GitlabClient,
    project: &str,
    iid: u64,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) -> bool {
    if app.focus_mr(Some(project), iid) {
        return true;
    }
    app.mrs.clear_cursor();
    crate::fetch::spawn_fetch_mr(
        fx,
        client,
        &app.scope,
        project,
        iid,
        app.scoped_sender(tx.clone()),
    );
    false
}

/// Switch to the Merge Requests tab, drop the filters that would hide the
/// target, and focus the given MR/PR. If the MR is already loaded, focus it
/// immediately; otherwise set `pending_mr_select` so the `Event::MrsFetched`
/// handler in `main.rs` can focus it once the in-flight tab refresh completes.
pub(crate) fn jump_to_mr_tab(
    app: &mut crate::app::App,
    mr_iid: u64,
    client: Option<crate::domain::client::GitlabClient>,
    tx: tokio::sync::mpsc::UnboundedSender<crate::event::Event>,
    fx: &mut Effects,
) {
    if !app.focus_mr(None, mr_iid) {
        app.pending_mr_select = Some(mr_iid);
    }
    app.detail_scroll = 0;
    if let Some(client) = client {
        crate::fetch::spawn_tab_refresh(fx, &client, app, crate::tab::Tab::MergeRequests, &tx);
    } else {
        app.show_error("No backend client available to load Merge Requests.".to_string());
    }
}

/// Public entry point used by the related-MRs selector.
pub fn jump_to_mr_tab_from_selector(
    app: &mut crate::app::App,
    mr_iid: u64,
    tx: tokio::sync::mpsc::UnboundedSender<crate::event::Event>,
    client: &crate::domain::client::GitlabClient,
    fx: &mut Effects,
) {
    jump_to_mr_tab(app, mr_iid, Some(client.clone()), tx, fx);
}

/// How a pipeline was opened from the Pipelines tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PipelineOpening {
    /// Only the pipeline's own jobs. None of them leaves the user on the
    /// Pipelines tab instead of stranding them on an empty Jobs tab.
    OwnJobs,
    /// The level below the pipeline: its downstream pipelines, or for a leaf
    /// pipeline its own jobs, entered even when there are none.
    Descend,
}

/// What lies below a pipeline opened from the Pipelines tab.
#[derive(Clone, Debug)]
pub enum PipelineContents {
    Downstream(crate::domain::pipelines::ChildLevel),
    Jobs(Vec<crate::domain::pipelines::Job>),
}

/// Fetches what lies below `pipeline_id` off the event loop and reports it as
/// `Event::PipelineOpened`, applied by `apply_opened_pipeline`. The fetch is
/// a request of the Jobs tab, so it supersedes a Jobs fetch in flight, which
/// begins again once the opening's reply is applied unless that reply puts
/// the pipeline's jobs on the Jobs tab.
fn spawn_open_pipeline(
    app: &mut App,
    tx: &UnboundedSender<Event>,
    pipeline_id: u64,
    project_context: String,
    opening: PipelineOpening,
    fx: &mut Effects,
) {
    let Some(client) = app.gitlab_client.clone() else {
        app.show_error("Failed to fetch jobs".to_string());
        return;
    };
    let (refetch_jobs, superseded_jobs_fetch) = match &app.opening_pipeline {
        Some(waiting)
            if app
                .tab_fetches
                .is_current(crate::tab::Tab::Jobs, waiting.request) =>
        {
            (waiting.refetch_jobs, waiting.superseded_jobs_fetch)
        }
        _ => (false, app.tab_fetches.is_loading(crate::tab::Tab::Jobs)),
    };
    let tx = app.start_tab_fetch(crate::tab::Tab::Jobs, tx.clone());
    app.opening_pipeline = Some(crate::app::OpeningPipeline {
        request: tx.request(),
        pipeline_id,
        project: project_context.clone(),
        opening,
        refetch_jobs,
        superseded_jobs_fetch,
    });
    fx.spawn(async move {
        let result = fetch_pipeline_contents(&client, &project_context, pipeline_id, opening).await;
        let _ = tx.send(Event::PipelineOpened {
            pipeline_id,
            opening,
            result,
        });
    });
}

/// Begins `opening` again as a new Jobs request. A Jobs refetch that waited
/// for it waits for the new request.
pub fn restart_pipeline_opening(
    app: &mut App,
    tx: &UnboundedSender<Event>,
    opening: crate::app::OpeningPipeline,
    fx: &mut Effects,
) {
    let (refetch_jobs, superseded_jobs_fetch) =
        (opening.refetch_jobs, opening.superseded_jobs_fetch);
    spawn_open_pipeline(
        app,
        tx,
        opening.pipeline_id,
        opening.project,
        opening.opening,
        fx,
    );
    if let Some(restarted) = app.opening_pipeline.as_mut() {
        restarted.refetch_jobs = refetch_jobs;
        restarted.superseded_jobs_fetch = superseded_jobs_fetch;
    }
}

/// Shows pipeline `pipeline_id` on the Jobs tab and fetches its jobs as a
/// request of the Jobs tab, reported as `Event::JobsTabFetched` or
/// `Event::FetchFailed`. `clear_rows` empties the Jobs list while the fetch
/// runs. Without a backend client it does nothing.
pub fn spawn_open_pipeline_jobs(
    app: &mut App,
    tx: &UnboundedSender<Event>,
    pipeline_id: u64,
    clear_rows: bool,
    fx: &mut Effects,
) {
    let Some(client) = app.gitlab_client.clone() else {
        return;
    };
    app.open_pipeline_in_jobs_tab(pipeline_id);
    let project_context = app.project_path_for_jobs();
    if clear_rows {
        app.jobs.set_items(Vec::new());
        app.jobs.reset_cursor();
    }
    let tx = app.start_tab_fetch(Tab::Jobs, tx.clone());
    fx.spawn(async move {
        match crate::domain::pipelines::list_pipeline_jobs(&client, &project_context, pipeline_id)
            .await
        {
            Ok(jobs) => {
                let _ = tx.send(Event::JobsTabFetched(pipeline_id, jobs));
            }
            Err(e) => {
                let _ = tx.send(Event::FetchFailed(
                    Tab::Jobs,
                    format!("Failed to fetch jobs for pipeline {pipeline_id}: {e}"),
                ));
            }
        }
    });
}

async fn fetch_pipeline_contents(
    client: &crate::domain::client::GitlabClient,
    project_context: &str,
    pipeline_id: u64,
    opening: PipelineOpening,
) -> Result<PipelineContents, String> {
    if opening == PipelineOpening::Descend {
        // Never fall back to the jobs path on failure: a failed fetch would
        // read as "no downstream pipelines", which is the silent emptiness
        // this drill-down exists to remove.
        let bridges =
            crate::domain::pipelines::list_pipeline_bridges(client, project_context, pipeline_id)
                .await
                .map_err(|_| "Failed to fetch downstream pipelines".to_string())?;
        if !bridges.is_empty() {
            return Ok(PipelineContents::Downstream(
                crate::domain::pipelines::bridges_to_level(bridges),
            ));
        }
    }
    crate::domain::pipelines::list_pipeline_jobs(client, project_context, pipeline_id)
        .await
        .map(PipelineContents::Jobs)
        .map_err(|_| "Failed to fetch jobs".to_string())
}

/// Applies an `Event::PipelineOpened` reply. A reply for a pipeline that is no
/// longer listed on the Pipelines tab (the user moved on while it was in
/// flight) only caches the jobs, so it never yanks the user to another view.
/// Returns whether it put the pipeline's jobs on the Jobs tab.
pub fn apply_opened_pipeline(
    app: &mut App,
    pipeline_id: u64,
    opening: PipelineOpening,
    result: Result<PipelineContents, String>,
) -> bool {
    app.tab_fetches.stop_loading(crate::tab::Tab::Jobs);
    app.opening_pipeline = None;
    let contents = match result {
        Ok(contents) => contents,
        Err(message) => {
            app.show_error(message);
            return false;
        }
    };
    let is_still_listed = app.active_tab == crate::tab::Tab::Pipelines
        && app.pipeline_descent.on_screen().get(&pipeline_id).is_some();
    match contents {
        PipelineContents::Downstream(level) => {
            if is_still_listed {
                app.descend_into(pipeline_id, level);
            }
            false
        }
        PipelineContents::Jobs(jobs) => {
            app.pipeline_jobs.insert(pipeline_id, jobs.clone());
            if !is_still_listed {
                return false;
            }
            if !jobs.is_empty() || opening == PipelineOpening::Descend {
                app.jobs.set_items(jobs);
                app.tab_fetches.succeed(crate::tab::Tab::Jobs);
                app.open_pipeline_in_jobs_tab(pipeline_id);
                app.jobs.reset_cursor();
                app.detail_scroll = 0;
                app.close_job_trace();
                app.set_active_tab_keeping_preview(crate::tab::Tab::Jobs);
                true
            } else {
                app.show_error(format!("Pipeline {pipeline_id} has no jobs of its own"));
                false
            }
        }
    }
}

/// Switch to the Issues tab, drop the filters that would hide the target, and
/// focus the given Issue. If the Issue is already loaded, focus it
/// immediately; otherwise set `pending_issue_select` so the
/// `Event::IssuesFetched` handler in `main.rs` can focus it once the in-flight
/// tab refresh completes.
pub(crate) fn jump_to_issue_tab(
    app: &mut crate::app::App,
    issue_iid: u64,
    client: Option<crate::domain::client::GitlabClient>,
    tx: tokio::sync::mpsc::UnboundedSender<crate::event::Event>,
    fx: &mut Effects,
) {
    if !app.focus_issue(None, issue_iid) {
        app.pending_issue_select = Some(issue_iid);
    }
    app.detail_scroll = 0;
    if let Some(client) = client {
        crate::fetch::spawn_tab_refresh(fx, &client, app, crate::tab::Tab::Issues, &tx);
    } else {
        app.show_error("No backend client available to load Issues.".to_string());
    }
}

/// Public entry point used by the linked-issues selector.
pub fn jump_to_issue_tab_from_selector(
    app: &mut crate::app::App,
    issue_iid: u64,
    tx: tokio::sync::mpsc::UnboundedSender<crate::event::Event>,
    client: &crate::domain::client::GitlabClient,
    fx: &mut Effects,
) {
    jump_to_issue_tab(app, issue_iid, Some(client.clone()), tx, fx);
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::app::App;
    use crate::event::ScopeGeneration;
    use crate::notice::Notice;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::collections::{HashMap, HashSet};

    #[tokio::test]
    async fn failed_bulk_mutation_reverts_only_failed_rows_and_reports_once() {
        let (raw_tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let tx = ScopedSender::new(raw_tx, ScopeGeneration::default());
        let rows = vec![
            (1, Some("failed".to_string())),
            (2, Some("success".to_string())),
            (3, Some("failed".to_string())),
        ];

        run_optimistic_mutation(
            OptimisticTable::Pipelines,
            "retry pipeline",
            rows,
            &tx,
            |id| async move {
                if id == 2 {
                    Ok(())
                } else {
                    Err(anyhow::anyhow!("offline"))
                }
            },
        )
        .await;
        drop(tx);

        let mut reverted = Vec::new();
        let mut errors = Vec::new();
        while let Some(event) = rx.recv().await {
            match event
                .for_scope(ScopeGeneration::default())
                .expect("event from the current scope")
            {
                Event::PipelineStatusRevert {
                    pipeline_id,
                    status,
                } => reverted.push((pipeline_id, status)),
                Event::CommandCompleted(Tab::Pipelines, Err(message)) => errors.push(message),
                other => panic!("unexpected event {other:?}"),
            }
        }
        assert_eq!(
            reverted,
            vec![(1, "failed".to_string()), (3, "failed".to_string())]
        );
        assert_eq!(
            errors,
            vec!["Failed to retry pipeline #1: offline (+1 more failed)".to_string()]
        );
    }

    #[tokio::test]
    async fn successful_mutation_sends_nothing() {
        let (raw_tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let tx = ScopedSender::new(raw_tx, ScopeGeneration::default());
        run_optimistic_mutation(
            OptimisticTable::Jobs,
            "cancel job",
            vec![(7, Some("running".to_string()))],
            &tx,
            |_| async { Ok(()) },
        )
        .await;
        drop(tx);
        assert!(rx.recv().await.is_none());
    }

    #[tokio::test]
    async fn failed_mutation_still_reports_after_a_scope_switch_but_drops_its_revert() {
        let (raw_tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let tx = ScopedSender::new(raw_tx, ScopeGeneration::default());
        run_optimistic_mutation(
            OptimisticTable::Jobs,
            "cancel job",
            vec![(7, Some("running".to_string()))],
            &tx,
            |_| async { Err(anyhow::anyhow!("offline")) },
        )
        .await;
        drop(tx);

        let after_switch = ScopeGeneration::default().next();
        let mut delivered = Vec::new();
        while let Some(event) = rx.recv().await {
            if let Some(event) = event.for_scope(after_switch) {
                delivered.push(event);
            }
        }
        match delivered.as_slice() {
            [Event::CommandCompleted(Tab::Jobs, Err(message))] => {
                assert_eq!(message, "Failed to cancel job #7: offline");
            }
            other => panic!("unexpected events {other:?}"),
        }
    }

    #[test]
    fn second_flip_while_in_flight_keeps_the_revert_with_the_first() {
        let mut app = App::default();
        app.pipeline_descent
            .on_screen_mut()
            .set_items(vec![crate::domain::pipelines::Pipeline {
                id: 1,
                status: "failed".to_string(),
                r#ref: "main".to_string(),
                updated_at: String::new(),
                name: String::new(),
                display_title: String::new(),
                event: String::new(),
                head_sha: String::new(),
                actor_login: String::new(),
                duration_seconds: None,
                created_at: None,
                source: None,
                project_path: String::new(),
                web_url: None,
                commit: None,
            }]);

        let first = flip_pipeline_statuses(&mut app, &[1], "running");
        let second = flip_pipeline_statuses(&mut app, &[1], "running");

        assert_eq!(first, vec![(1, Some("failed".to_string()))]);
        assert_eq!(second, vec![(1, None)]);
        assert_eq!(
            app.pipeline_descent.on_screen().items()[0].status,
            "running"
        );
    }

    /// Dispatches `key_event` through `handle_active_tab_key`, discarding the
    /// effects it asks for.
    pub(crate) fn dispatch(app: &mut App, key_event: &KeyEvent) {
        dispatch_press(app, &KeyPress::from(*key_event));
    }

    fn dispatch_press(app: &mut App, press: &KeyPress) {
        let tx = app.tx.clone();
        handle_active_tab_key(app, press, &tx, &mut crate::effect::Effects::default());
    }

    #[tokio::test]
    async fn j_and_k_scroll_the_detail_pane_by_one_line_with_default_config() {
        let mut app = App::default();
        app.detail_visible = true;
        app.detail_scroll = 5;

        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('J'), KeyModifiers::SHIFT),
        );
        assert_eq!(app.detail_scroll, 6);

        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('K'), KeyModifiers::SHIFT),
        );
        assert_eq!(app.detail_scroll, 5);
    }

    #[tokio::test]
    async fn j_and_k_are_ignored_while_the_detail_pane_is_hidden() {
        let mut app = App::default();
        app.detail_visible = false;
        app.detail_scroll = 5;

        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('J'), KeyModifiers::SHIFT),
        );
        assert_eq!(app.detail_scroll, 5);

        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('K'), KeyModifiers::SHIFT),
        );
        assert_eq!(app.detail_scroll, 5);
    }

    #[tokio::test]
    async fn remapped_scroll_down_stops_the_old_default_key() {
        let mut app = App::default();
        app.detail_visible = true;
        app.detail_scroll = 5;
        app.config.keybindings.set(Action::GlobalScrollDown, &["z"]);

        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE),
        );
        assert_eq!(app.detail_scroll, 6);

        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('J'), KeyModifiers::SHIFT),
        );
        assert_eq!(app.detail_scroll, 6, "the old default no longer fires");
    }

    #[tokio::test]
    async fn home_and_end_navigate_table_selection() {
        let mut app = App::default();
        let mk_issue = |iid: u64| crate::domain::issues::Issue {
            iid,
            title: format!("Issue {iid}"),
            state: "opened".to_string(),
            labels: vec![],
            updated_at: String::new(),
            created_at: None,
            closed_at: None,
            author: crate::domain::issues::Author {
                username: "user".to_string(),
            },
            milestone: None,
            assignees: vec![],
            description: None,
            due_date: None,
            web_url: String::new(),
            project_path: String::new(),
            related_mrs: None,
        };

        app.issues
            .set_items(vec![mk_issue(1), mk_issue(2), mk_issue(3), mk_issue(4)]);
        app.issues.select(&(String::new(), 3));
        app.detail_scroll = 3;

        // End key jumps to last element and resets detail_scroll
        dispatch(&mut app, &KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
        assert_eq!(app.issues.cursor_pos(), Some(3));
        assert_eq!(app.detail_scroll, 0);

        // Home key jumps to first element
        dispatch(&mut app, &KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
        assert_eq!(app.issues.cursor_pos(), Some(0));
        assert_eq!(app.detail_scroll, 0);
    }

    /// `PageDown` advances `detail_scroll` by the detail pane's usable
    /// height (its `rect.height` minus the two border rows) — the convention
    /// `less` and `man` share.
    #[tokio::test]
    async fn page_down_scrolls_detail_pane_by_one_viewport() {
        let mut app = App::default();
        app.detail_visible = true;
        app.detail_rect = Some(ratatui::layout::Rect::new(0, 0, 40, 22));
        app.detail_scroll = 5;

        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
        );
        assert_eq!(app.detail_scroll, 25);
    }

    /// While the Jobs tab shows a log under the job header, a page is the
    /// log pane's height, not the whole detail column's. A log left open on
    /// the Jobs tab does not change paging on other tabs.
    #[tokio::test]
    async fn page_down_on_a_shown_job_log_moves_by_the_log_pane_rows() {
        let mut app = App::default();
        app.active_tab = crate::tab::Tab::Jobs;
        app.detail_visible = true;
        app.detail_rect = Some(ratatui::layout::Rect::new(0, 0, 40, 30));
        let mut view = crate::ui::job_trace::JobTraceView::new(
            crate::domain::job_trace::JobTrace::from_read("l\n".repeat(200).as_bytes(), false),
        );
        view.visible_lines(&crate::config::Theme::default(), None, 0, 20);
        app.job_trace = Some(view);
        let page_down = KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE);

        dispatch(&mut app, &page_down);
        assert_eq!(app.detail_scroll, 20);

        app.active_tab = crate::tab::Tab::Issues;
        dispatch(&mut app, &page_down);
        assert_eq!(app.detail_scroll, 48);
    }

    /// `PageUp` is the symmetric `PageDown` — subtracts the same page size.
    #[tokio::test]
    async fn page_up_scrolls_detail_pane_back_by_one_viewport() {
        let mut app = App::default();
        app.detail_visible = true;
        app.detail_rect = Some(ratatui::layout::Rect::new(0, 0, 40, 22));
        app.detail_scroll = 25;

        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE),
        );
        assert_eq!(app.detail_scroll, 5);
    }

    /// The `2`-row border means `rect.height < 3` leaves no usable rows, so
    /// `PageUp` must not underflow and `PageDown` must step by exactly one.
    #[tokio::test]
    async fn page_scroll_clamps_to_one_line_for_short_detail_pane() {
        let mut app = App::default();
        app.detail_visible = true;
        app.detail_rect = Some(ratatui::layout::Rect::new(0, 0, 40, 2));
        app.detail_scroll = 0;

        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE),
        );
        assert_eq!(app.detail_scroll, 0);

        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
        );
        assert_eq!(app.detail_scroll, 1);
    }

    /// Without a rendered `detail_rect` the handler has no viewport to step
    /// against, so the key must be a no-op rather than subtract from
    /// `detail_scroll` and risk wrapping.
    #[tokio::test]
    async fn page_scroll_keys_do_nothing_without_detail_rect() {
        let mut app = App::default();
        app.detail_visible = true;
        app.detail_rect = None;
        app.detail_scroll = 5;

        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
        );
        assert_eq!(app.detail_scroll, 5);

        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE),
        );
        assert_eq!(app.detail_scroll, 5);
    }

    /// `PageDown` must only page-scroll, not also fire a tab handler that
    /// uses the bare key code - `PageDown` is not bound to any tab action
    /// today, so the existing `J`/`K` cascade is the only thing that could
    /// accidentally catch it.
    #[tokio::test]
    async fn page_down_does_not_also_navigate_the_table() {
        let mut app = App::default();
        app.detail_visible = true;
        app.detail_rect = Some(ratatui::layout::Rect::new(0, 0, 40, 22));
        app.issues.set_items(
            (1..=4)
                .map(|iid| crate::domain::issues::Issue {
                    iid,
                    title: format!("Issue {iid}"),
                    state: "opened".to_string(),
                    labels: vec![],
                    updated_at: String::new(),
                    created_at: None,
                    closed_at: None,
                    author: crate::domain::issues::Author {
                        username: "user".to_string(),
                    },
                    milestone: None,
                    assignees: vec![],
                    description: None,
                    due_date: None,
                    web_url: String::new(),
                    project_path: String::new(),
                    related_mrs: None,
                })
                .collect(),
        );
        app.refresh_list_view(crate::tab::Tab::Issues);
        app.detail_scroll = 5;

        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
        );

        assert_eq!(app.issues.cursor_pos(), Some(0));
        assert_eq!(app.detail_scroll, 25);
    }

    /// `Ctrl+d` must not cancel the selected pipeline - the bare `d` arm
    /// matches on character alone and previously swallowed the Ctrl form,
    /// blocking any future vim half-page binding.
    #[tokio::test]
    async fn ctrl_d_does_not_cancel_the_selected_pipeline() {
        use crate::domain::pipelines::Pipeline;

        let mut app = App::default();
        app.active_tab = crate::tab::Tab::Pipelines;
        let pipe = Pipeline {
            id: 42,
            status: "running".to_string(),
            r#ref: String::new(),
            updated_at: String::new(),
            name: String::new(),
            display_title: String::new(),
            event: String::new(),
            head_sha: String::new(),
            actor_login: String::new(),
            duration_seconds: None,
            created_at: None,
            source: None,
            project_path: String::new(),
            web_url: None,
            commit: None,
        };
        app.pipeline_descent.on_screen_mut().set_items(vec![pipe]);
        let id = app.pipeline_descent.on_screen().items()[0].id();
        app.pipeline_descent.on_screen_mut().select(&id);

        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL),
        );

        assert_eq!(
            app.pipeline_descent.on_screen().items()[0].status,
            "running",
            "Ctrl+d must not flip the pipeline status to canceled"
        );
    }

    #[tokio::test]
    async fn d_on_a_pipeline_asks_for_confirmation_before_cancelling() {
        use crate::domain::pipelines::Pipeline;

        let mut app = App::default();
        app.active_tab = crate::tab::Tab::Pipelines;
        app.pipeline_descent
            .on_screen_mut()
            .set_items(vec![Pipeline {
                id: 42,
                status: "running".to_string(),
                r#ref: String::new(),
                updated_at: String::new(),
                name: String::new(),
                display_title: String::new(),
                event: String::new(),
                head_sha: String::new(),
                actor_login: String::new(),
                duration_seconds: None,
                created_at: None,
                source: None,
                project_path: String::new(),
                web_url: None,
                commit: None,
            }]);
        let id = app.pipeline_descent.on_screen().items()[0].id();
        app.pipeline_descent.on_screen_mut().select(&id);

        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE),
        );

        let dialog = app.submit_dialog().expect("a confirmation opens");
        assert!(matches!(
            dialog.action,
            crate::app::ConfirmAction::CancelPipeline(42)
        ));
        assert_eq!(
            app.pipeline_descent.on_screen().items()[0].status,
            "running"
        );
    }

    #[tokio::test]
    async fn remapped_pipeline_retry_stops_the_old_default_key_and_fires_the_new_one() {
        let mut app = App::default();
        app.gitlab_client = Some(crate::domain::client::GitlabClient {
            is_github: false,
            backend: crate::backend::create_backend(false),
            tx: None,
            page_size: 100,
            api_per_page: 100,
            show_read_notifications: false,
            opened_pipeline: None,
        });
        app.active_tab = crate::tab::Tab::Pipelines;
        app.pipeline_descent
            .on_screen_mut()
            .set_items(vec![listed_pipeline(42)]);
        let id = app.pipeline_descent.on_screen().items()[0].id();
        app.pipeline_descent.on_screen_mut().select(&id);
        app.config.keybindings.set(Action::PipelinesRetry, &["z"]);

        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE),
        );
        assert_ne!(
            app.pipeline_descent.on_screen().items()[0].status,
            "running",
            "the old default no longer retries"
        );

        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE),
        );
        assert_eq!(
            app.pipeline_descent.on_screen().items()[0].status,
            "running",
            "the remapped key retries"
        );
    }

    #[test]
    fn view_diff_remapped_onto_the_since_review_key_opens_the_whole_diff() {
        let alt_d = KeyPress::from(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::ALT));
        let mut keymap = crate::keymap::Keymap::default();
        assert_eq!(
            opened_diff_scope(&keymap, &alt_d),
            crate::fetch::DiffScope::SinceLastReview
        );

        keymap.set(Action::MrsViewDiff, &["Alt+d"]);

        assert_eq!(
            opened_diff_scope(&keymap, &alt_d),
            crate::fetch::DiffScope::Whole
        );
    }

    fn group_app_with_gitlab_client(tab: crate::tab::Tab) -> App {
        let mut app = App::default();
        app.gitlab_client = Some(crate::domain::client::GitlabClient {
            is_github: false,
            backend: crate::backend::create_backend(false),
            tx: None,
            page_size: 100,
            api_per_page: 100,
            show_read_notifications: false,
            opened_pipeline: None,
        });
        app.scope = crate::scope::Scope::Group("acme".to_string());
        app.active_tab = tab;
        app
    }

    #[tokio::test]
    async fn trigger_pipeline_key_spawns_nothing_on_the_group_pipelines_placeholder() {
        let mut app = group_app_with_gitlab_client(crate::tab::Tab::Pipelines);
        let press = KeyPress::from(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE));
        let tx = app.tx.clone();
        let mut fx = crate::effect::Effects::default();

        let consumed = handle_active_tab_key(&mut app, &press, &tx, &mut fx);

        assert!(consumed);
        assert!(fx.into_vec().is_empty());
    }

    #[tokio::test]
    async fn n_on_the_group_releases_placeholder_still_opens_the_create_release_form() {
        let mut app = group_app_with_gitlab_client(crate::tab::Tab::Releases);

        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE),
        );

        let menu = app.edit_menu().expect("create release form opened");
        assert_eq!(menu.title, "Create Release");
    }

    #[tokio::test]
    async fn cancelling_selected_jobs_asks_for_confirmation_first() {
        use crate::domain::pipelines::Job;

        let job = |id| Job {
            id,
            status: "running".to_string(),
            stage: "test".to_string(),
            name: format!("job-{id}"),
            matrix: None,
            duration_seconds: None,
            runner: None,
            ..Default::default()
        };
        let mut app = App::default();
        app.active_tab = crate::tab::Tab::Jobs;
        app.active_pipeline_id = Some(7);
        app.jobs.set_items(vec![job(3), job(1), job(2)]);
        app.jobs.select(&3);
        app.selected_jobs.extend([3, 1]);

        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE),
        );

        let dialog = app.submit_dialog().expect("a confirmation opens");
        match &dialog.action {
            crate::app::ConfirmAction::CancelJobs {
                pipeline_id,
                job_ids,
            } => {
                assert_eq!(*pipeline_id, 7);
                assert_eq!(job_ids, &vec![1, 3]);
            }
            other => panic!("expected CancelJobs, got {other:?}"),
        }
        assert!(app.jobs.items().iter().all(|j| j.status == "running"));
        assert_eq!(app.selected_jobs.len(), 2);
    }

    #[tokio::test]
    async fn follow_key_on_github_jobs_tab_is_consumed_without_enabling_follow() {
        use crate::domain::pipelines::Job;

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
        app.active_tab = crate::tab::Tab::Jobs;
        app.jobs.set_items(vec![Job {
            id: 1,
            status: "success".to_string(),
            stage: "test".to_string(),
            name: "build".to_string(),
            ..Default::default()
        }]);
        app.jobs.select(&1);
        app.job_trace = Some(crate::ui::job_trace::JobTraceView::new(
            crate::domain::job_trace::JobTrace::from_read(b"done\n", false),
        ));
        let tx = app.tx.clone();

        let handled = handle_active_tab_key(
            &mut app,
            &KeyPress::from(key(KeyCode::Char('f'))),
            &tx,
            &mut crate::effect::Effects::default(),
        );

        assert!(handled, "the follow key is consumed on GitHub");
        assert!(!app.job_trace_follow, "follow mode stays off on GitHub");
        assert!(!app.detail_scroll_to_bottom);
    }

    /// `Ctrl+u` must not start a self-update check.
    #[tokio::test]
    async fn ctrl_u_does_not_trigger_a_self_update() {
        let mut app = App::default();
        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
        );

        assert_eq!(
            app.header_notice(),
            None,
            "Ctrl+u must not raise the 'Checking for updates' notice",
        );
    }

    /// `Ctrl+f` must not open the inline search bar.
    #[tokio::test]
    async fn ctrl_f_does_not_open_inline_search() {
        let mut app = App::default();
        app.is_typing_search = false;

        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL),
        );

        assert!(
            !app.is_typing_search,
            "Ctrl+f must not flip is_typing_search"
        );
    }

    /// The handler must not write `detail_scroll` itself: the last line's
    /// index is the render pass's `max`, which no handler knows. It raises
    /// the flag and `settle_detail_scroll` resolves it in the same frame.
    ///
    /// The hardcoded `End` arm runs in the same dispatch and resets
    /// `detail_scroll` to `0` (the existing #492 behaviour that jumps the
    /// table to its last row), so the post-dispatch value is `0` here. The
    /// render pass, not the test, is what consumes the flag and snaps the
    /// scroll to the pane's actual last line — that path is covered by the
    /// `render_tab_*_clamps_*` tests in `ui::tabs`.
    #[tokio::test]
    async fn scroll_to_end_raises_the_jump_flag() {
        let mut app = App::default();
        app.detail_visible = true;
        app.detail_scroll = 5;
        app.config
            .keybindings
            .set(Action::GlobalScrollToEnd, &["End"]);

        dispatch(&mut app, &KeyEvent::new(KeyCode::End, KeyModifiers::NONE));

        assert!(app.detail_scroll_to_bottom);
    }

    /// `scroll_to_end` is a detail-pane action; without a visible pane it
    /// has nothing to scroll.
    #[tokio::test]
    async fn scroll_to_end_is_ignored_while_the_detail_pane_is_hidden() {
        let mut app = App::default();
        app.detail_visible = false;
        app.config
            .keybindings
            .set(Action::GlobalScrollToEnd, &["End"]);

        dispatch(&mut app, &KeyEvent::new(KeyCode::End, KeyModifiers::NONE));

        assert!(!app.detail_scroll_to_bottom);
    }

    /// Remap `scroll_to_end` to a different key and confirm the new key fires
    /// while the old default does not. `Issues` already binds `G` to
    /// `drill_into_scope`, so the test moves the local key aside too —
    /// without that, the per-tab arm claims `G` before the global fallback
    /// runs.
    #[tokio::test]
    async fn scroll_to_end_remap_to_a_custom_key_works() {
        let mut app = App::default();
        app.detail_visible = true;
        app.detail_scroll = 5;
        app.scope = crate::scope::Scope::Repository("group/project".to_string());
        app.config
            .keybindings
            .set(Action::GlobalScrollToEnd, &["G"]);
        app.config
            .keybindings
            .set(Action::IssuesDrillIntoScope, &["P"]);

        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT),
        );

        assert!(app.detail_scroll_to_bottom);
        assert_eq!(app.detail_scroll, 5);
    }

    /// `scroll_top` writes the scroll directly: 0 is a known index, so
    /// unlike `scroll_to_end` there is no flag round-trip and the
    /// dispatch sets the value in one shot.
    #[tokio::test]
    async fn scroll_top_zeroes_the_scroll() {
        let mut app = App::default();
        app.detail_visible = true;
        app.detail_scroll = 5;
        app.config
            .keybindings
            .set(Action::GlobalScrollTop, &["Home"]);

        dispatch(&mut app, &KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));

        assert_eq!(app.detail_scroll, 0);
    }

    /// The default binding ships as `Home`, which is the same physical key
    /// the hardcoded #492 arm already dispatches. The two paths land on
    /// the same `detail_scroll = 0`, so the compound behaviour is
    /// idempotent for the user.
    #[tokio::test]
    async fn scroll_top_default_does_not_raise_the_jump_to_bottom_flag() {
        let mut app = App::default();
        app.detail_visible = true;
        app.detail_scroll = 5;

        dispatch(&mut app, &KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));

        assert_eq!(app.detail_scroll, 0);
        assert!(!app.detail_scroll_to_bottom);
    }

    /// `gg` jumps to a known index, so it writes the scroll directly and
    /// must not raise the jump-to-bottom flag on the way.
    #[tokio::test]
    async fn scroll_top_bound_to_a_sequence_scrolls_to_the_first_line() {
        let mut app = App::default();
        app.detail_visible = true;
        app.detail_scroll = 5;
        app.config.keybindings.set(Action::GlobalScrollTop, &["gg"]);

        dispatch_press(&mut app, &KeyPress::Sequence("gg".to_string()));

        assert_eq!(app.detail_scroll, 0);
        assert!(!app.detail_scroll_to_bottom);
    }

    #[tokio::test]
    async fn next_tab_bound_to_a_sequence_switches_tab() {
        let mut app = App::default();
        app.active_tab = Tab::Issues;
        app.config.keybindings.set(Action::GlobalNextTab, &["zz"]);

        dispatch_press(&mut app, &KeyPress::Sequence("zz".to_string()));

        assert_eq!(app.active_tab, Tab::MergeRequests);
    }

    /// `J` scrolls the detail pane whatever the config says, but a sequence
    /// ending in `J` is not a `J` keypress.
    #[tokio::test]
    async fn sequence_does_not_fire_the_fixed_key_of_its_last_character() {
        let mut app = App::default();
        app.detail_visible = true;
        app.detail_scroll = 5;

        dispatch_press(&mut app, &KeyPress::Sequence("JJ".to_string()));

        assert_eq!(app.detail_scroll, 5);
    }

    /// The default `scroll_top = "Home"` shares its key with the hardcoded
    /// #492 table-navigation arm, which fires regardless of
    /// `detail_visible`. Confirm `dispatch` does not panic on the
    /// default binding while the detail pane is hidden — the table
    /// navigation either jumps to row 0 (when there's a row) or no-ops
    /// on an empty table, and the `scroll_top` arm itself does not run.
    #[tokio::test]
    async fn scroll_top_default_dispatches_without_panic_in_hidden_detail() {
        let mut app = App::default();
        app.detail_visible = false;
        app.config
            .keybindings
            .set(Action::GlobalScrollTop, &["Home"]);

        dispatch(&mut app, &KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));

        // detail_scroll was never touched by `scroll_top` (which is
        // gated on detail_visible); the hardcoded Home arm runs but
        // resets to 0 unconditionally.
        assert_eq!(app.detail_scroll, 0);
    }

    /// When the binding is remapped to a key with no other handler,
    /// `scroll_top` is gated on `detail_visible` and stays out of the way
    /// while the pane is hidden.
    #[tokio::test]
    async fn scroll_top_remapped_to_unbound_key_ignores_hidden_detail() {
        let mut app = App::default();
        app.detail_visible = false;
        app.detail_scroll = 5;
        app.config.keybindings.set(Action::GlobalScrollTop, &["F1"]);

        dispatch(&mut app, &KeyEvent::new(KeyCode::F(1), KeyModifiers::NONE));

        assert_eq!(app.detail_scroll, 5);
    }

    /// Full page scrolling defaults to PageDown / PageUp while half page
    /// scrolling defaults to Ctrl+d / Ctrl+u. These tests drive the
    /// Ctrl+f/b/d/u spelling, so we ensure the full page bindings are set.
    fn bind_vim_page_keys(app: &mut App) {
        app.config
            .keybindings
            .set(Action::GlobalScrollPageDown, &["Ctrl+f"]);
        app.config
            .keybindings
            .set(Action::GlobalScrollPageUp, &["Ctrl+b"]);
        app.config
            .keybindings
            .set(Action::GlobalScrollHalfPageDown, &["Ctrl+d"]);
        app.config
            .keybindings
            .set(Action::GlobalScrollHalfPageUp, &["Ctrl+u"]);
    }

    /// `Ctrl+f`/`Ctrl+b` move a full viewport, `Ctrl+d`/`Ctrl+u` half of it,
    /// against the usable height of `detail_rect` (its height minus the two
    /// border rows).
    #[tokio::test]
    async fn ctrl_f_b_d_u_scroll_by_full_and_half_viewport() {
        let mut app = App::default();
        bind_vim_page_keys(&mut app);
        app.detail_visible = true;
        app.detail_rect = Some(ratatui::layout::Rect::new(0, 0, 40, 22));
        app.detail_scroll = 5;

        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL),
        );
        assert_eq!(app.detail_scroll, 25);

        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL),
        );
        assert_eq!(app.detail_scroll, 5);

        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL),
        );
        assert_eq!(app.detail_scroll, 15);

        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
        );
        assert_eq!(app.detail_scroll, 5);
    }

    /// Without a rendered `detail_rect`, there is no known viewport height,
    /// so page-scroll keys move nothing (Entscheidung 4).
    #[tokio::test]
    async fn ctrl_page_scroll_keys_do_nothing_without_detail_rect() {
        let mut app = App::default();
        bind_vim_page_keys(&mut app);
        app.detail_visible = true;
        app.detail_rect = None;
        app.detail_scroll = 5;

        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL),
        );
        assert_eq!(app.detail_scroll, 5);

        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL),
        );
        assert_eq!(app.detail_scroll, 5);
    }

    /// `Ctrl+b`/`Ctrl+u` do not underflow at the top of the pane, and a
    /// two-row-or-smaller rect (no usable height) does not panic.
    #[tokio::test]
    async fn page_scroll_up_does_not_underflow_at_top() {
        let mut app = App::default();
        bind_vim_page_keys(&mut app);
        app.detail_visible = true;
        app.detail_rect = Some(ratatui::layout::Rect::new(0, 0, 40, 2));
        app.detail_scroll = 0;

        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL),
        );
        assert_eq!(app.detail_scroll, 0);

        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
        );
        assert_eq!(app.detail_scroll, 0);
    }

    /// `Ctrl+f` must only page-scroll, not also trigger the hardcoded plain
    /// `f` shortcut (open inline search) that ignores modifiers.
    #[tokio::test]
    async fn ctrl_f_does_not_also_open_inline_search() {
        let mut app = App::default();
        bind_vim_page_keys(&mut app);
        app.detail_visible = true;
        app.detail_rect = Some(ratatui::layout::Rect::new(0, 0, 40, 22));

        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL),
        );
        assert!(!app.is_typing_search);
    }

    /// `Ctrl+d` on the Pipelines tab must only page-scroll, not also trigger
    /// the hardcoded plain `d` shortcut (cancel the selected pipeline) that
    /// ignores modifiers.
    #[tokio::test]
    async fn ctrl_d_does_not_also_cancel_pipeline() {
        let mut app = App::default();
        bind_vim_page_keys(&mut app);
        app.active_tab = crate::tab::Tab::Pipelines;
        app.pipeline_descent
            .on_screen_mut()
            .set_items(vec![crate::domain::pipelines::Pipeline {
                id: 1,
                status: "running".to_string(),
                r#ref: "main".to_string(),
                updated_at: "".to_string(),
                name: "".to_string(),
                display_title: "".to_string(),
                event: "".to_string(),
                head_sha: "".to_string(),
                actor_login: "".to_string(),
                duration_seconds: None,
                created_at: None,
                source: None,
                project_path: String::new(),
                web_url: None,
                commit: None,
            }]);
        let id = app.pipeline_descent.on_screen().items()[0].id();
        app.pipeline_descent.on_screen_mut().select(&id);
        app.detail_visible = true;
        app.detail_rect = Some(ratatui::layout::Rect::new(0, 0, 40, 22));
        app.detail_scroll = 5;

        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL),
        );
        assert_eq!(
            app.pipeline_descent.on_screen().items()[0].status,
            "running"
        );
        assert_eq!(app.detail_scroll, 15);
    }

    /// `Ctrl+u` must only page-scroll, not also trigger the hardcoded plain
    /// `u` shortcut (check for updates) that ignores modifiers.
    #[tokio::test]
    async fn ctrl_u_does_not_also_trigger_self_update() {
        let mut app = App::default();
        bind_vim_page_keys(&mut app);
        app.detail_visible = true;
        app.detail_rect = Some(ratatui::layout::Rect::new(0, 0, 40, 22));

        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
        );
        assert_eq!(app.header_notice(), None);
    }

    fn app_with_branches(count: usize) -> App {
        let mut app = App::default();
        app.active_tab = crate::tab::Tab::Branches;
        app.branches.set_items(
            (0..count)
                .map(|i| crate::domain::branches::Branch {
                    name: format!("branch-{i:02}"),
                    default: false,
                    protected: false,
                    web_url: String::new(),
                    can_push: false,
                    commit_sha: String::new(),
                    ..Default::default()
                })
                .collect(),
        );
        app.sync_list_views();
        // 4 rows of table chrome leave 20 data rows, so half a page is 10.
        app.content_rect = Some(ratatui::layout::Rect::new(0, 0, 80, 24));
        app
    }

    /// With the detail pane hidden, `Ctrl+d`/`Ctrl+u` move the list
    /// selection by half the table rows and stop at both ends.
    #[tokio::test]
    async fn ctrl_d_u_move_the_list_by_half_a_page_when_detail_is_hidden() {
        let mut app = app_with_branches(25);
        app.detail_visible = false;
        let ctrl = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);

        dispatch(&mut app, &ctrl('d'));
        assert_eq!(app.selected_branch_name().as_deref(), Some("branch-10"));
        dispatch(&mut app, &ctrl('d'));
        dispatch(&mut app, &ctrl('d'));
        assert_eq!(
            app.selected_branch_name().as_deref(),
            Some("branch-24"),
            "stops on the last row"
        );
        dispatch(&mut app, &ctrl('u'));
        assert_eq!(app.selected_branch_name().as_deref(), Some("branch-14"));
        dispatch(&mut app, &ctrl('u'));
        dispatch(&mut app, &ctrl('u'));
        assert_eq!(
            app.selected_branch_name().as_deref(),
            Some("branch-00"),
            "stops on the first row"
        );
    }

    /// While the detail pane shows, `Ctrl+d` keeps scrolling the pane and
    /// leaves the list selection alone.
    #[tokio::test]
    async fn ctrl_d_scrolls_the_visible_detail_pane_not_the_list() {
        let mut app = app_with_branches(25);
        app.detail_visible = true;
        app.detail_rect = Some(ratatui::layout::Rect::new(0, 0, 40, 22));

        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL),
        );
        assert_eq!(app.selected_branch_name().as_deref(), Some("branch-00"));
        assert_eq!(app.detail_scroll, 10);
    }

    #[tokio::test]
    async fn milestone_close_in_group_scope_targets_the_selected_rows_project() {
        use crate::domain::milestones::Milestone;
        let mut app = App::default();
        app.scope = crate::scope::Scope::Group("acme".to_string());
        app.active_tab = crate::tab::Tab::Milestones;
        let milestone = |id: u64, project: &str| Milestone {
            id,
            iid: 3,
            title: format!("{project} v1"),
            state: "active".to_string(),
            project_path: project.to_string(),
            ..Milestone::default()
        };
        app.milestones.set_items(vec![
            milestone(10, "acme/alpha"),
            milestone(20, "acme/beta"),
        ]);
        app.milestones
            .select(&crate::ui::list_tab::Row::key(&app.milestones.items()[1]));

        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE),
        );

        let dialog = app
            .submit_dialog()
            .cloned()
            .expect("close opens a confirm dialog");
        assert!(matches!(
            dialog.action,
            crate::app::ConfirmAction::CloseMilestone(ref milestone) if milestone.id == 20
        ));
        assert_eq!(dialog.project_path, "acme/beta");
    }

    fn mr_in(project: &str, iid: u64, author: &str) -> crate::domain::mr::MergeRequest {
        serde_json::from_value(serde_json::json!({
            "iid": iid,
            "title": format!("MR {iid}"),
            "state": "opened",
            "updated_at": "2026-01-01T00:00:00Z",
            "author": { "username": author },
            "target_branch": "main",
            "draft": false,
            "project_path": project,
        }))
        .expect("merge request fixture")
    }

    #[test]
    fn opening_an_unlisted_mr_clears_the_selection_until_it_is_fetched() {
        let mut app = App::default();
        app.scope = crate::scope::Scope::Repository("acme/alpha".to_string());
        app.mrs.set_items(vec![mr_in("acme/alpha", 1, "bob")]);
        app.refresh_list_view(crate::tab::Tab::MergeRequests);
        let client = crate::domain::client::GitlabClient {
            is_github: false,
            backend: crate::backend::create_backend(false),
            tx: None,
            page_size: 30,
            api_per_page: 30,
            show_read_notifications: false,
            opened_pipeline: None,
        };
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut fx = Effects::default();

        let is_listed = focus_or_fetch_mr(&mut app, &client, "acme/alpha", 9, &tx, &mut fx);
        app.refresh_list_view(crate::tab::Tab::MergeRequests);

        assert!(!is_listed);
        assert_eq!(app.mrs.cursor_pos(), None);
        assert!(app.mrs.cursor_row().is_none());
        assert_eq!(fx.into_vec().len(), 1);
    }

    #[test]
    fn opening_an_unlisted_issue_clears_the_selection_until_it_is_fetched() {
        let mut app = App::default();
        app.scope = crate::scope::Scope::Repository("acme/alpha".to_string());
        app.issues.set_items(vec![
            serde_json::from_value(serde_json::json!({
                "iid": 1, "title": "t", "state": "opened", "labels": [], "updated_at": "",
                "author": { "username": "bob" }, "project_path": "acme/alpha"
            }))
            .expect("issue fixture"),
        ]);
        app.refresh_list_view(crate::tab::Tab::Issues);
        let client = crate::domain::client::GitlabClient {
            is_github: false,
            backend: crate::backend::create_backend(false),
            tx: None,
            page_size: 30,
            api_per_page: 30,
            show_read_notifications: false,
            opened_pipeline: None,
        };
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut fx = Effects::default();

        let is_listed = focus_or_fetch_issue(&mut app, &client, "acme/alpha", 9, &tx, &mut fx);
        app.refresh_list_view(crate::tab::Tab::Issues);

        assert!(!is_listed);
        assert!(app.issues.cursor_row().is_none());
        assert_eq!(fx.into_vec().len(), 1);
    }

    #[tokio::test]
    async fn following_an_mr_pipeline_from_an_open_preview_keeps_the_preview_open() {
        let mut app = App::default();
        app.active_tab = crate::tab::Tab::MergeRequests;
        app.detail_visible = true;
        app.mrs.set_items(vec![mr_in("acme/app", 3, "alice")]);
        app.refresh_list_view(crate::tab::Tab::MergeRequests);

        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('P'), KeyModifiers::SHIFT),
        );

        assert_eq!(app.active_tab, crate::tab::Tab::Pipelines);
        assert!(app.detail_visible);
    }

    fn column_filter(column: &str, value: &str) -> HashMap<String, HashSet<String>> {
        HashMap::from([(column.to_string(), HashSet::from([value.to_string()]))])
    }

    #[tokio::test]
    async fn group_milestone_create_uses_project_of_highlighted_filtered_row() {
        let mut app = App::default();
        app.scope = crate::scope::Scope::Group("grp".to_string());
        app.active_tab = crate::tab::Tab::Milestones;
        app.milestones.set_items(
            serde_json::from_value(serde_json::json!([
                { "iid": 1, "title": "Alpha", "description": null, "start_date": null,
                  "due_date": null, "project_path": "grp/a" },
                { "iid": 2, "title": "Beta", "description": null, "start_date": null,
                  "due_date": null, "project_path": "grp/b" },
            ]))
            .expect("milestone fixtures"),
        );
        app.column_filters
            .insert(crate::tab::Tab::Milestones, column_filter("Title", "Beta"));
        app.refresh_list_view(crate::tab::Tab::Milestones);

        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE),
        );

        let menu = app.edit_menu().cloned().expect("create milestone menu");
        assert_eq!(menu.entity_project, "grp/b");
    }

    #[tokio::test]
    async fn select_stage_selects_visible_jobs_in_the_highlighted_stage() {
        let mut app = App::default();
        app.active_tab = crate::tab::Tab::Jobs;
        app.jobs.set_items(
            serde_json::from_value(serde_json::json!([
                { "id": 1, "status": "success", "stage": "build", "name": "compile" },
                { "id": 2, "status": "success", "stage": "test", "name": "unit" },
                { "id": 3, "status": "failed", "stage": "test", "name": "e2e" },
            ]))
            .expect("job fixtures"),
        );
        app.column_filters
            .insert(crate::tab::Tab::Jobs, column_filter("Name", "e2e"));
        app.jobs.select(&3);
        app.sync_list_views();

        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE),
        );

        assert_eq!(app.selected_jobs, HashSet::from([3]));
    }

    #[test]
    fn jump_to_mr_tab_highlights_target_mr_while_a_filter_hides_earlier_rows() {
        let mut app = App::default();
        app.scope = crate::scope::Scope::Repository("me/repo".to_string());
        app.mrs.set_items(vec![
            mr_in("me/repo", 1, "alice"),
            mr_in("me/repo", 2, "bob"),
            mr_in("me/repo", 3, "bob"),
        ]);
        app.column_filters.insert(
            crate::tab::Tab::MergeRequests,
            column_filter("Author", "bob"),
        );
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();

        jump_to_mr_tab(
            &mut app,
            3,
            None,
            tx,
            &mut crate::effect::Effects::default(),
        );

        assert_eq!(app.active_tab, crate::tab::Tab::MergeRequests);
        assert_eq!(app.selected_mr_ref(), Some(("me/repo".to_string(), 3)));
    }

    fn listed_pipeline(id: u64) -> crate::domain::pipelines::Pipeline {
        serde_json::from_value(serde_json::json!({
            "id": id, "status": "success", "ref": "main", "updated_at": "",
            "name": "", "display_title": "", "event": "", "head_sha": "",
            "actor_login": "", "project_path": ""
        }))
        .unwrap()
    }

    fn job(id: u64) -> crate::domain::pipelines::Job {
        serde_json::from_value(serde_json::json!({
            "id": id, "status": "success", "stage": "test", "name": "unit"
        }))
        .unwrap()
    }

    /// The user left the Pipelines tab while the jobs fetch was in flight: the
    /// reply is cached but must not pull them onto the Jobs tab.
    #[test]
    fn jobs_reply_after_leaving_pipelines_is_cached_without_switching_tabs() {
        let mut app = App::default();
        app.pipeline_descent
            .on_screen_mut()
            .set_items(vec![listed_pipeline(7)]);
        app.active_tab = crate::tab::Tab::Issues;
        app.tab_fetches.start(crate::tab::Tab::Jobs);

        apply_opened_pipeline(
            &mut app,
            7,
            PipelineOpening::Descend,
            Ok(PipelineContents::Jobs(vec![job(70)])),
        );

        assert_eq!(app.active_tab, crate::tab::Tab::Issues);
        assert_eq!(app.active_pipeline_id, None);
        assert!(app.jobs.items().is_empty());
        let cached: Vec<u64> = app.pipeline_jobs[&7].iter().map(|j| j.id()).collect();
        assert_eq!(cached, vec![70]);
        assert!(!app.tab_fetches.is_loading(crate::tab::Tab::Jobs));
    }

    /// Opening a pipeline is a Jobs request, so the jobs it puts on the Jobs
    /// tab end that tab's failure.
    #[test]
    fn opened_jobs_end_a_failure_of_the_jobs_tab() {
        let mut app = App::default();
        app.pipeline_descent
            .on_screen_mut()
            .set_items(vec![listed_pipeline(7)]);
        app.active_tab = crate::tab::Tab::Pipelines;
        app.tab_fetches.fail(
            crate::tab::Tab::Jobs,
            crate::tab_fetches::Kept::Rows,
            std::time::Instant::now(),
        );
        app.tab_fetches.start(crate::tab::Tab::Jobs);

        apply_opened_pipeline(
            &mut app,
            7,
            PipelineOpening::Descend,
            Ok(PipelineContents::Jobs(vec![job(70)])),
        );

        assert_eq!(app.active_tab, crate::tab::Tab::Jobs);
        assert!(app.tab_fetches.is_refreshed(crate::tab::Tab::Jobs));
        assert_eq!(app.tab_fetches.stale(crate::tab::Tab::Jobs), None);
    }

    /// A group-scope pipeline with no project of its own must not record the
    /// group as the Jobs tab's project: the jobs' web URLs name it instead.
    #[test]
    fn opening_a_pipeline_without_a_project_records_none_in_group_scope() {
        let mut app = App::default();
        app.scope = crate::scope::Scope::Group("acme".to_string());
        app.active_tab = crate::tab::Tab::Pipelines;
        app.pipeline_descent
            .on_screen_mut()
            .set_items(vec![listed_pipeline(7)]);

        apply_opened_pipeline(
            &mut app,
            7,
            PipelineOpening::Descend,
            Ok(PipelineContents::Jobs(vec![job(70)])),
        );

        assert_eq!(app.active_pipeline_id, Some(7));
        assert_eq!(app.active_pipeline_project, None);
        assert_eq!(app.jobs_project(), None);
        assert_eq!(app.project_path_for_jobs(), "acme");
    }

    #[test]
    fn opening_a_pipeline_from_an_open_inspector_keeps_the_preview_open_on_jobs() {
        let mut app = App::default();
        app.active_tab = crate::tab::Tab::Pipelines;
        app.detail_visible = true;
        app.pipeline_descent
            .on_screen_mut()
            .set_items(vec![listed_pipeline(7)]);

        apply_opened_pipeline(
            &mut app,
            7,
            PipelineOpening::Descend,
            Ok(PipelineContents::Jobs(vec![job(70)])),
        );

        assert_eq!(app.active_tab, crate::tab::Tab::Jobs);
        assert!(app.detail_visible);
    }

    /// Enter pressed twice before the first reply: the first reply descends,
    /// so the second finds its pipeline no longer listed and must not push a
    /// second level.
    #[test]
    fn downstream_reply_for_a_pipeline_no_longer_listed_does_not_descend() {
        let mut app = App::default();
        app.active_tab = crate::tab::Tab::Pipelines;
        app.pipeline_descent
            .on_screen_mut()
            .set_items(vec![listed_pipeline(7)]);
        let level = || crate::domain::pipelines::ChildLevel {
            children: vec![listed_pipeline(8)],
            pending: vec![],
        };

        for _ in 0..2 {
            apply_opened_pipeline(
                &mut app,
                7,
                PipelineOpening::Descend,
                Ok(PipelineContents::Downstream(level())),
            );
        }

        assert_eq!(app.nav_depth(), 1);
        assert_eq!(app.pipeline_descent.parent_id(), Some(7));
        let listed: Vec<u64> = app
            .pipeline_descent
            .on_screen()
            .items()
            .iter()
            .map(|p| p.id())
            .collect();
        assert_eq!(listed, vec![8]);
    }

    #[tokio::test]
    async fn branches_tab_create_mr_prefills_source_branch() {
        let mut app = app_with_branches(2);
        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE),
        );
        let menu = app.edit_menu().expect("MR creation form opened");
        let source_field = menu.fields.iter().find(|f| f.label == "Source Branch");
        assert_eq!(source_field.map(|f| f.value.as_str()), Some("branch-00"));
    }

    #[tokio::test]
    async fn space_toggles_cursor_branch_selection() {
        let mut app = app_with_branches(2);
        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE),
        );
        assert!(app.selected_branches.contains("branch-00"));

        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE),
        );
        assert!(!app.selected_branches.contains("branch-00"));
    }

    #[tokio::test]
    async fn delete_with_one_selected_opens_single_delete_dialog() {
        let mut app = app_with_branches(2);
        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE),
        );
        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE),
        );
        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE),
        );
        let dialog = app.submit_dialog().expect("Delete dialog shown");
        assert_eq!(dialog.form.title, "Delete Branch 'branch-00'");
        if let crate::app::ConfirmAction::DeleteBranch(name) = &dialog.action {
            assert_eq!(name, "branch-00");
        } else {
            panic!("Expected ConfirmAction::DeleteBranch");
        }
    }

    #[tokio::test]
    async fn delete_with_two_selected_opens_bulk_delete_dialog() {
        let mut app = app_with_branches(3);
        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE),
        );
        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE),
        );
        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE),
        );
        assert_eq!(app.selected_branches.len(), 2);

        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE),
        );
        let dialog = app.submit_dialog().expect("Bulk delete dialog shown");
        assert_eq!(dialog.form.title, "Delete 2 Branches");
        if let crate::app::ConfirmAction::BulkDeleteBranches(names) = &dialog.action {
            assert_eq!(
                names.as_slice(),
                &["branch-00".to_string(), "branch-01".to_string()]
            );
        } else {
            panic!("Expected ConfirmAction::BulkDeleteBranches");
        }
    }

    #[tokio::test]
    async fn ctrl_a_selects_every_visible_branch() {
        let mut app = app_with_branches(3);
        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL),
        );
        assert_eq!(app.selected_branches.len(), 3);
    }

    #[tokio::test]
    async fn visual_mode_selects_range_on_cursor_move() {
        let mut app = app_with_branches(3);
        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE),
        );
        assert!(app.select_mode);
        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE),
        );
        assert_eq!(app.selected_branches.len(), 2);
    }

    fn deployment_json(id: u64, iid: u64, job: Option<u64>) -> serde_json::Value {
        let mut deployment = serde_json::json!({
            "id": id, "iid": iid, "ref_name": "main", "tag": false,
            "sha": format!("{id:0>40}"), "status": "success",
            "created_at": "2026-10-01T00:00:00Z", "updated_at": "2026-10-01T00:00:00Z"
        });
        if let Some(job) = job {
            deployment["deployable"] = serde_json::json!({ "id": job, "name": "deploy" });
        }
        deployment
    }

    /// `production` (highlighted) and `staging` beside an open detail pane,
    /// with `deployments` listed for production and focused unless the list
    /// is empty.
    fn app_with_focused_deployments(deployments: serde_json::Value) -> App {
        let mut app = App::default();
        app.active_tab = crate::tab::Tab::Environments;
        app.detail_visible = true;
        app.detail_rect = Some(ratatui::layout::Rect::new(0, 0, 40, 22));
        app.environments.set_items(
            serde_json::from_value(serde_json::json!([
                {"id": 1, "name": "production", "state": "available"},
                {"id": 2, "name": "staging", "state": "available"}
            ]))
            .expect("environment fixture parses"),
        );
        app.sync_list_views();
        app.show_deployments(
            "production".to_string(),
            serde_json::from_value(deployments).expect("deployment fixture parses"),
        );
        app
    }

    fn two_deployments() -> serde_json::Value {
        serde_json::json!([
            deployment_json(11, 2, Some(501)),
            deployment_json(10, 1, Some(500))
        ])
    }

    fn key(code: KeyCode) -> KeyEvent {
        let modifiers = match code {
            KeyCode::Char(c) if c.is_ascii_uppercase() => KeyModifiers::SHIFT,
            _ => KeyModifiers::NONE,
        };
        KeyEvent::new(code, modifiers)
    }

    fn highlighted_environment(app: &App) -> Option<&str> {
        app.environments.cursor_row().map(|env| env.name.as_str())
    }

    #[tokio::test]
    async fn j_moves_through_focused_deployments_and_keeps_the_environment() {
        let mut app = app_with_focused_deployments(two_deployments());

        dispatch(&mut app, &key(KeyCode::Char('j')));

        assert_eq!(app.selected_deployment().map(|d| d.id), Some(10));
        assert_eq!(highlighted_environment(&app), Some("production"));
    }

    #[tokio::test]
    async fn focused_deployments_keep_a_key_remapped_onto_a_shared_action() {
        let mut app = app_with_focused_deployments(two_deployments());
        let _copied = app.record_clipboard();
        app.config
            .keybindings
            .set(Action::EnvironmentsCopyUrl, &["j"]);

        dispatch(&mut app, &key(KeyCode::Char('j')));

        assert_eq!(app.selected_deployment().map(|d| d.id), Some(10));
    }

    #[tokio::test]
    async fn esc_hands_navigation_back_to_the_environment_list() {
        let mut app = app_with_focused_deployments(two_deployments());

        dispatch(&mut app, &key(KeyCode::Esc));
        dispatch(&mut app, &key(KeyCode::Char('j')));

        assert_eq!(highlighted_environment(&app), Some("staging"));
    }

    #[tokio::test]
    async fn view_key_refocuses_deployments_already_listed() {
        let mut app = app_with_focused_deployments(two_deployments());

        dispatch(&mut app, &key(KeyCode::Esc));
        dispatch(&mut app, &key(KeyCode::Enter));
        dispatch(&mut app, &key(KeyCode::Char('j')));

        assert_eq!(app.selected_deployment().map(|d| d.id), Some(10));
        assert_eq!(highlighted_environment(&app), Some("production"));
    }

    #[tokio::test]
    async fn view_key_shows_the_cached_deployments_until_the_fetch_lands() {
        let mut app = app_with_focused_deployments(serde_json::json!([]));
        app.environment_deployments = None;
        let cached = &mut app.project_cache.data;
        cached.set_environments(app.environments.items());
        cached.set_deployments(
            "production",
            &serde_json::from_value::<Vec<_>>(two_deployments())
                .expect("deployment fixture parses"),
        );

        dispatch(&mut app, &key(KeyCode::Enter));
        dispatch(&mut app, &key(KeyCode::Char('j')));

        assert_eq!(app.selected_deployment().map(|d| d.id), Some(10));
        assert_eq!(highlighted_environment(&app), Some("production"));
    }

    #[tokio::test]
    async fn focus_key_toggles_between_the_list_and_the_deployments() {
        let mut app = app_with_focused_deployments(two_deployments());
        let tab = key(KeyCode::Tab);
        assert!(app.is_deployments_focus_key(&tab.into()));

        dispatch(&mut app, &tab);
        dispatch(&mut app, &key(KeyCode::Char('j')));
        assert_eq!(highlighted_environment(&app), Some("staging"));
    }

    #[tokio::test]
    async fn deployments_left_off_a_narrow_screen_take_no_keys() {
        let mut app = app_with_focused_deployments(two_deployments());
        app.detail_rect = None;

        assert!(!app.is_deployments_focus_key(&key(KeyCode::Tab).into()));
        dispatch(&mut app, &key(KeyCode::Char('j')));
        assert_eq!(highlighted_environment(&app), Some("staging"));
    }

    #[tokio::test]
    async fn rollback_key_confirms_a_rollback_to_the_selected_deployment() {
        let mut app = app_with_focused_deployments(two_deployments());

        dispatch(&mut app, &key(KeyCode::Char('j')));
        dispatch(&mut app, &key(KeyCode::Char('R')));

        let dialog = app.submit_dialog().expect("a confirmation opens");
        let crate::app::ConfirmAction::RollbackDeployment {
            environment,
            deployment,
        } = &dialog.action
        else {
            panic!("expected a rollback confirmation, got {:?}", dialog.action);
        };
        assert_eq!((environment.as_str(), deployment.id), ("production", 10));
        assert!(dialog.is_on_cancel());
    }

    #[tokio::test]
    async fn rollback_key_without_listed_deployments_raises_an_error() {
        let mut app = app_with_focused_deployments(serde_json::json!([]));

        dispatch(&mut app, &key(KeyCode::Char('R')));

        assert!(app.submit_dialog().is_none());
        assert_eq!(
            app.toast_notice().map(Notice::text),
            Some(NO_DEPLOYMENT_SELECTED)
        );
    }

    #[tokio::test]
    async fn gitlab_rollback_of_a_deployment_without_a_job_is_refused() {
        let mut app =
            app_with_focused_deployments(serde_json::json!([deployment_json(10, 1, None)]));

        dispatch(&mut app, &key(KeyCode::Char('R')));

        assert!(app.submit_dialog().is_none());
        assert_eq!(
            app.toast_notice().map(Notice::text),
            Some("Deployment #1 has no deploy job to re-run")
        );
    }

    #[tokio::test]
    async fn stop_key_confirms_before_stopping_the_highlighted_environment() {
        let mut app = app_with_focused_deployments(two_deployments());

        dispatch(&mut app, &key(KeyCode::Char('d')));

        let dialog = app.submit_dialog().expect("a confirmation opens");
        assert!(matches!(
            &dialog.action,
            crate::app::ConfirmAction::StopEnvironment(env) if env.id == 1
        ));
        assert!(dialog.is_on_cancel());
    }

    /// A fixture App for the destructive-action coverage test: one row
    /// selected on the action's tab (plus a deployment for rollback, and a
    /// pipeline/job context for jobs).
    pub(crate) fn app_for_destructive_action(action: crate::keymap::Action) -> App {
        use crate::keymap::Action;
        match action {
            Action::IssuesCloseEntity | Action::IssuesReopenEntity | Action::IssuesDeleteEntity => {
                let mut app = App::default();
                app.active_tab = Tab::Issues;
                app.issues.set_items(vec![crate::domain::issues::Issue {
                    iid: 1,
                    title: "Issue 1".to_string(),
                    state: "opened".to_string(),
                    labels: vec![],
                    updated_at: String::new(),
                    created_at: None,
                    closed_at: None,
                    author: crate::domain::issues::Author {
                        username: "user".to_string(),
                    },
                    milestone: None,
                    assignees: vec![],
                    description: None,
                    due_date: None,
                    web_url: String::new(),
                    project_path: "acme/a".to_string(),
                    related_mrs: None,
                }]);
                app.refresh_list_view(crate::tab::Tab::Issues);
                app
            }
            Action::MrsRevokeMr
            | Action::MrsCloseEntity
            | Action::MrsReopenEntity
            | Action::MrsDeleteEntity => {
                let mut app = App::default();
                app.active_tab = Tab::MergeRequests;
                app.mrs.set_items(vec![mr_in("acme/a", 1, "user")]);
                app.refresh_list_view(crate::tab::Tab::MergeRequests);
                app
            }
            Action::PipelinesCancel => {
                let mut app = App::default();
                app.active_tab = Tab::Pipelines;
                app.pipeline_descent
                    .on_screen_mut()
                    .set_items(vec![listed_pipeline(1)]);
                let id = app.pipeline_descent.on_screen().items()[0].id();
                app.pipeline_descent.on_screen_mut().select(&id);
                app
            }
            Action::JobsCancel => {
                let mut app = App::default();
                app.active_tab = Tab::Jobs;
                app.jobs.set_items(vec![job(1)]);
                app.jobs.select(&1);
                app.active_pipeline_id = Some(1);
                app
            }
            Action::ReleasesDeleteRelease => {
                let mut app = App::default();
                app.active_tab = Tab::Releases;
                app.releases
                    .set_items(vec![crate::domain::releases::Release {
                        name: "v1".to_string(),
                        tag_name: "v1".to_string(),
                        released_at: String::new(),
                        description: None,
                        author_name: None,
                        commit_id: None,
                        commit_title: None,
                        assets_link: None,
                        project_path: "acme/a".to_string(),
                    }]);
                app.sync_list_views();
                app
            }
            Action::MilestonesCloseMilestone
            | Action::MilestonesReopenMilestone
            | Action::MilestonesDeleteMilestone => {
                let mut app = App::default();
                app.active_tab = Tab::Milestones;
                app.milestones
                    .set_items(vec![crate::domain::milestones::Milestone {
                        iid: 1,
                        project_path: "acme/a".to_string(),
                        ..Default::default()
                    }]);
                app.refresh_list_view(crate::tab::Tab::Milestones);
                app
            }
            Action::BranchesDeleteBranch => app_with_branches(1),
            Action::EnvironmentsStopEnvironment => {
                let mut app = App::default();
                app.active_tab = Tab::Environments;
                app.environments.set_items(
                    serde_json::from_value(serde_json::json!([
                        {"id": 1, "name": "production", "state": "available"}
                    ]))
                    .expect("environment fixture parses"),
                );
                app.sync_list_views();
                app
            }
            Action::EnvironmentsRollbackDeployment => {
                app_with_focused_deployments(two_deployments())
            }
            Action::TodosMarkAllAsRead => {
                let mut app = App::default();
                app.active_tab = Tab::Todos;
                app
            }
            other => panic!("no fixture for destructive action {other:?}"),
        }
    }

    /// The registry rows every list tab offers alike: opening the
    /// highlighted row in the browser, copying one of its values, visual
    /// select mode and select-all. The Terminal tab's log is no list.
    pub(crate) fn shared_list_actions() -> Vec<Action> {
        Tab::ALL
            .into_iter()
            .filter(|tab| *tab != Tab::Terminal)
            .flat_map(|tab| Action::in_context(KeyContext::Tab(tab)))
            .filter(|action| {
                let field = action.spec().field;
                field == "open_in_browser"
                    || field.starts_with("copy_")
                    || field == "selection_toggle"
                    || field == "select_all"
            })
            .collect()
    }

    /// An app on `tab` with a GitLab client and no rows.
    pub(crate) fn app_with_empty_list(tab: Tab) -> App {
        let mut app = App::default();
        app.gitlab_client = Some(crate::domain::client::GitlabClient {
            is_github: false,
            backend: crate::backend::create_backend(false),
            tx: None,
            page_size: 100,
            api_per_page: 100,
            show_read_notifications: false,
            opened_pipeline: None,
        });
        app.scope = crate::scope::Scope::Repository("acme/a".to_string());
        app.active_tab = tab;
        app
    }

    /// An app on `tab` with one highlighted row that has every value a
    /// shared list action reads: a project, a web URL and a commit SHA.
    pub(crate) fn app_with_actionable_row(tab: Tab) -> App {
        let mut app = app_with_empty_list(tab);
        let pipeline: crate::domain::pipelines::Pipeline =
            serde_json::from_value(serde_json::json!({
                "id": 7, "status": "success", "ref": "main", "updated_at": "",
                "head_sha": "abc123", "project_path": "acme/a",
                "web_url": "https://gitlab.com/acme/a/-/pipelines/7"
            }))
            .expect("pipeline fixture");
        match tab {
            Tab::Issues => app.issues.set_items(vec![crate::domain::issues::Issue {
                iid: 1,
                title: "Issue 1".to_string(),
                state: "opened".to_string(),
                labels: vec![],
                updated_at: String::new(),
                created_at: None,
                closed_at: None,
                author: crate::domain::issues::Author {
                    username: "user".to_string(),
                },
                milestone: None,
                assignees: vec![],
                description: None,
                due_date: None,
                web_url: "https://gitlab.com/acme/a/-/issues/1".to_string(),
                project_path: "acme/a".to_string(),
                related_mrs: None,
            }]),
            Tab::MergeRequests => app.mrs.set_items(vec![mr_in("acme/a", 1, "user")]),
            Tab::Pipelines => app
                .pipeline_descent
                .on_screen_mut()
                .set_items(vec![pipeline]),
            Tab::Jobs => {
                app.pipeline_descent
                    .on_screen_mut()
                    .set_items(vec![pipeline]);
                app.active_pipeline_id = Some(7);
                app.jobs.set_items(vec![
                    serde_json::from_value(serde_json::json!({
                        "id": 1, "status": "success", "stage": "test", "name": "unit",
                        "web_url": "https://gitlab.com/acme/a/-/jobs/1"
                    }))
                    .expect("job fixture"),
                ]);
            }
            Tab::Runners => app.runners.set_items(vec![
                serde_json::from_value(serde_json::json!({
                    "id": 1, "description": "runner", "status": "online", "active": true,
                    "web_url": "https://gitlab.com/acme/a/-/runners/1"
                }))
                .expect("runner fixture"),
            ]),
            Tab::Releases => app
                .releases
                .set_items(vec![crate::domain::releases::Release {
                    name: "v1".to_string(),
                    tag_name: "v1".to_string(),
                    released_at: String::new(),
                    description: None,
                    author_name: None,
                    commit_id: None,
                    commit_title: None,
                    assets_link: None,
                    project_path: "acme/a".to_string(),
                }]),
            Tab::Todos => app
                .todos
                .set_items(vec![crate::domain::notifications::Notification {
                    id: "1".to_string(),
                    project_path: "acme/a".to_string(),
                    title: "Todo 1".to_string(),
                    target_type: "Issue".to_string(),
                    target_iid: 1,
                    state: "pending".to_string(),
                    web_url: "https://gitlab.com/acme/a/-/issues/1".to_string(),
                    ..Default::default()
                }]),
            Tab::Milestones => {
                app.milestones
                    .set_items(vec![crate::domain::milestones::Milestone {
                        iid: 1,
                        project_path: "acme/a".to_string(),
                        ..Default::default()
                    }])
            }
            Tab::Branches => app
                .branches
                .set_items(vec![crate::domain::branches::Branch {
                    name: "main".to_string(),
                    ..Default::default()
                }]),
            Tab::Environments => app.environments.set_items(
                serde_json::from_value(serde_json::json!([{
                    "id": 1, "name": "production", "state": "available",
                    "external_url": "https://example.com"
                }]))
                .expect("environment fixture"),
            ),
            other => panic!("no list fixture for {other:?}"),
        }
        app.list_navigation_mut(tab).expect("a list tab").first();
        app
    }

    #[derive(Debug, PartialEq)]
    struct Observed {
        spawned: usize,
        copied: Option<String>,
        select_mode: bool,
        selected: bool,
    }

    fn press_and_observe(
        app: &mut App,
        copied: &std::cell::RefCell<Option<String>>,
        press: &KeyPress,
    ) -> Observed {
        let tx = app.tx.clone();
        let mut fx = Effects::default();
        handle_active_tab_key(app, press, &tx, &mut fx);
        let select_mode = app.select_mode;
        Observed {
            spawned: fx
                .into_vec()
                .iter()
                .filter(|effect| matches!(effect, crate::effect::Effect::Spawn(_)))
                .count(),
            copied: copied.borrow_mut().take(),
            select_mode,
            selected: app.clear_selections(),
        }
    }

    /// What a copy action copies from `app_with_actionable_row`'s row.
    fn expected_copy(action: Action) -> &'static str {
        match action {
            Action::IssuesCopyReference => "[#1: Issue 1](https://gitlab.com/acme/a/-/issues/1)",
            Action::MrsCopyReference => "[!1: MR 1](https://gitlab.com/acme/a/-/merge_requests/1)",
            Action::PipelinesCopyUrl => "https://gitlab.com/acme/a/-/pipelines/7",
            Action::PipelinesCopyId => "#7",
            Action::PipelinesCopySha | Action::JobsCopySha => "abc123",
            Action::JobsCopyUrl => "https://gitlab.com/acme/a/-/jobs/1",
            Action::JobsCopyId => "1",
            Action::RunnersCopyUrl => "https://gitlab.com/acme/a/-/runners/1",
            Action::RunnersCopyId => "1",
            Action::TodosCopyUrl => "https://gitlab.com/acme/a/-/issues/1",
            Action::TodosCopyReference => "#1",
            Action::BranchesCopyBranch => "main",
            Action::EnvironmentsCopyUrl => "https://example.com",
            other => panic!("no expected copy for {other:?}"),
        }
    }

    #[test]
    fn every_shared_list_action_runs_under_a_remapped_key_on_every_tab_offering_it() {
        let actions = shared_list_actions();
        assert!(!actions.is_empty());
        let nothing = Observed {
            spawned: 0,
            copied: None,
            select_mode: false,
            selected: false,
        };
        let remapped = KeyPress::from(KeyEvent::new(KeyCode::F(12), KeyModifiers::NONE));
        for action in actions {
            let KeyContext::Tab(tab) = action.context() else {
                unreachable!("shared list actions are tab actions");
            };
            let mut app = app_with_actionable_row(tab);
            let copied = app.record_clipboard();
            let default = app.config.keybindings.bindings(action)[0].clone();
            let default_press = KeyPress::from(
                crate::keybinding::binding_key_event(&default)
                    .unwrap_or_else(|| panic!("{action:?}: default {default} is one key")),
            );
            app.config.keybindings.set(action, &["F12"]);

            assert_eq!(
                press_and_observe(&mut app, &copied, &default_press),
                nothing,
                "{action:?}: the old default {default} no longer runs it"
            );

            let observed = press_and_observe(&mut app, &copied, &remapped);
            let field = action.spec().field;
            let ran = match field {
                "open_in_browser" => observed.spawned == 1,
                "selection_toggle" => observed.select_mode,
                "select_all" => observed.selected,
                _ => observed.copied.as_deref() == Some(expected_copy(action)),
            };
            assert!(
                ran,
                "{action:?} ({field}) on {tab:?} did not run as expected: {observed:?}"
            );
        }
    }

    #[test]
    fn tab_switch_in_zoom_false_blocks_tab_keys_only_when_preview_zooms() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut fx = Effects::default();
        let mut app = App::default();
        app.config.layout.tab_switch_in_zoom = false;
        app.active_tab = Tab::Issues;
        app.details_zoomed = true;

        let next_key = crate::keybinding::KeyPress::from(KeyEvent::new(
            KeyCode::Char('l'),
            KeyModifiers::NONE,
        ));
        let prev_key = crate::keybinding::KeyPress::from(KeyEvent::new(
            KeyCode::Char('h'),
            KeyModifiers::NONE,
        ));

        handle_active_tab_key(&mut app, &next_key, &tx, &mut fx);
        assert_eq!(app.active_tab, Tab::Issues, "next tab blocked while zoomed");
        handle_active_tab_key(&mut app, &prev_key, &tx, &mut fx);
        assert_eq!(app.active_tab, Tab::Issues, "prev tab blocked while zoomed");

        // Pipelines cannot zoom its preview, even with jobs loaded, so tab keys still switch.
        app.active_tab = Tab::Pipelines;
        app.jobs.set_items(vec![
            serde_json::from_value(serde_json::json!({
                "id": 70, "status": "running", "stage": "test", "name": "job-70"
            }))
            .expect("job fixture"),
        ]);
        handle_active_tab_key(&mut app, &next_key, &tx, &mut fx);
        assert_ne!(
            app.active_tab,
            Tab::Pipelines,
            "Pipelines cannot zoom so tab switching stays enabled"
        );
    }

    #[tokio::test]
    async fn milestone_drill_down_enter_filters_switches_and_esc_returns() {
        use crate::app::MilestoneItemsKind;
        use crate::domain::issues::{Author, Issue};
        use crate::domain::milestones::Milestone;

        let make_issue = |iid: u64, title: &str, milestone: Option<&str>| Issue {
            iid,
            title: title.to_string(),
            state: "opened".to_string(),
            description: None,
            author: Author {
                username: "alice".to_string(),
            },
            assignees: vec![],
            labels: vec![],
            milestone: milestone.map(|t| crate::domain::issues::Milestone {
                title: t.to_string(),
                iid: 0,
                id: 0,
                state: String::new(),
            }),
            due_date: None,
            created_at: None,
            closed_at: None,
            updated_at: String::new(),
            project_path: String::new(),
            web_url: String::new(),
            related_mrs: None,
        };
        let make_mr = |iid: u64, title: &str, milestone: Option<&str>| {
            let mut mr = mr_in("", iid, "alice");
            mr.title = title.to_string();
            mr.milestone = milestone.map(|t| crate::domain::mr::Milestone {
                title: t.to_string(),
            });
            mr
        };

        let mut app = App::default();
        app.active_tab = Tab::Milestones;
        app.milestones.set_items(vec![
            Milestone {
                iid: 1,
                title: "v1.0".to_string(),
                state: "active".to_string(),
                ..Milestone::default()
            },
            Milestone {
                iid: 2,
                title: "v2.0".to_string(),
                state: "active".to_string(),
                ..Milestone::default()
            },
        ]);
        app.refresh_list_view(Tab::Milestones);
        app.milestones.select(&(String::new(), 2));
        app.issues.set_items(vec![
            make_issue(10, "One", Some("v1.0")),
            make_issue(20, "Two", Some("v2.0")),
            make_issue(21, "Two-B", Some("v2.0")),
        ]);
        app.mrs.set_items(vec![
            make_mr(100, "MR One", Some("v1.0")),
            make_mr(200, "MR Two", Some("v2.0")),
        ]);

        // Enter drills down to the Milestone overview card with Issues selected (`!in_pane`)
        dispatch(&mut app, &KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.shown_tab(), Tab::Milestones);
        assert_eq!(app.active_tab, Tab::Milestones);
        let drill = app
            .milestone_drill
            .as_ref()
            .expect("drill-down should be open");
        assert_eq!(drill.milestone_iid, 2);
        assert_eq!(drill.milestone_title, "v2.0");
        assert_eq!(drill.kind, MilestoneItemsKind::Issues);
        assert!(!drill.in_pane);

        app.sync_list_views();
        app.refresh_list_view(Tab::MergeRequests);
        let issue_iids: Vec<u64> = app.issues.view_rows().map(|i| i.iid).collect();
        assert_eq!(issue_iids, vec![20, 21]);
        let initial_mr_iids: Vec<u64> = app.mrs.view_rows().map(|m| m.iid).collect();
        assert_eq!(initial_mr_iids, vec![200]);

        // Drill-down opens on Card 1 (Milestone); `j` stays on Milestone, `l` moves right to Issues,
        // `l` again moves right to MergeRequests, `h` moves left back to Issues and Milestone.
        assert_eq!(
            app.milestone_drill.as_ref().map(|d| d.on_milestone),
            Some(true)
        );
        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE),
        );
        assert_eq!(
            app.milestone_drill.as_ref().map(|d| d.on_milestone),
            Some(true)
        );
        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE),
        );
        assert_eq!(
            app.milestone_drill
                .as_ref()
                .map(|d| (d.on_milestone, d.kind, d.in_pane)),
            Some((false, MilestoneItemsKind::Issues, false))
        );
        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE),
        );
        assert_eq!(app.shown_tab(), Tab::Milestones);
        assert_eq!(
            app.milestone_drill.as_ref().map(|d| (d.kind, d.in_pane)),
            Some((MilestoneItemsKind::MergeRequests, false))
        );
        assert_eq!(app.active_tab, Tab::Milestones);

        // `h` moves left to Issues; `h` again moves left to Milestone; `l` back to Issues
        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE),
        );
        assert_eq!(
            app.milestone_drill
                .as_ref()
                .map(|d| (d.on_milestone, d.kind, d.in_pane)),
            Some((false, MilestoneItemsKind::Issues, false))
        );
        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE),
        );
        assert_eq!(
            app.milestone_drill.as_ref().map(|d| d.on_milestone),
            Some(true)
        );
        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE),
        );
        assert_eq!(
            app.milestone_drill
                .as_ref()
                .map(|d| (d.on_milestone, d.kind, d.in_pane)),
            Some((false, MilestoneItemsKind::Issues, false))
        );
        // In Cards focus, `j` does not pick stat rows until `Enter` enters Rows focus;
        // then `Enter` opens the Issues pane (`List` focus).
        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE),
        );
        assert_eq!(
            app.milestone_drill.as_ref().map(|d| (d.focus, d.issue_row)),
            Some((crate::ui::cards::CardFocus::Cards, 0))
        );
        dispatch(&mut app, &KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(
            app.milestone_drill
                .as_ref()
                .map(|d| (d.focus, d.kind, d.in_pane)),
            Some((
                crate::ui::cards::CardFocus::Rows,
                MilestoneItemsKind::Issues,
                false
            ))
        );
        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE),
        );
        assert_eq!(app.milestone_drill.as_ref().map(|d| d.issue_row), Some(1));
        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE),
        );
        assert_eq!(app.milestone_drill.as_ref().map(|d| d.issue_row), Some(0));
        dispatch(&mut app, &KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(
            app.milestone_drill.as_ref().map(|d| (d.kind, d.in_pane)),
            Some((MilestoneItemsKind::Issues, true))
        );
        assert_eq!(app.active_tab, Tab::Issues);
        assert_eq!(app.issues.cursor_pos(), Some(0));

        // Inside the entered Issues pane, `j` moves rows within Issues only
        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE),
        );
        assert_eq!(app.issues.cursor_pos(), Some(1));
        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE),
        );
        assert_eq!(
            app.milestone_drill.as_ref().map(|d| (d.kind, d.in_pane)),
            Some((MilestoneItemsKind::Issues, true))
        );

        // Tab switches to Merge Requests inside the entered pane
        dispatch(&mut app, &KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(
            app.milestone_drill.as_ref().map(|d| (d.kind, d.in_pane)),
            Some((MilestoneItemsKind::MergeRequests, true))
        );
        assert_eq!(app.active_tab, Tab::MergeRequests);

        // Esc clears search_query first, then exits the entered pane back to pane-selection,
        // then closes the drill-down back to Milestones
        app.search_query = "MR Two".to_string();
        app.sync_list_views();
        assert_eq!(app.mrs.view_rows().count(), 1);
        dispatch(&mut app, &KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(app.search_query.is_empty());
        assert_eq!(
            app.milestone_drill.as_ref().map(|d| (d.kind, d.in_pane)),
            Some((MilestoneItemsKind::MergeRequests, true))
        );

        // Esc steps List -> Rows -> Cards -> closed
        dispatch(&mut app, &KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(
            app.milestone_drill
                .as_ref()
                .map(|d| (d.focus, d.kind, d.in_pane)),
            Some((
                crate::ui::cards::CardFocus::Rows,
                MilestoneItemsKind::MergeRequests,
                false
            ))
        );
        assert_eq!(app.active_tab, Tab::Milestones);

        dispatch(&mut app, &KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(
            app.milestone_drill
                .as_ref()
                .map(|d| (d.focus, d.kind, d.in_pane)),
            Some((
                crate::ui::cards::CardFocus::Cards,
                MilestoneItemsKind::MergeRequests,
                false
            ))
        );

        dispatch(&mut app, &KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(app.milestone_drill.is_none());
        assert_eq!(app.active_tab, Tab::Milestones);
        assert_eq!(app.shown_tab(), Tab::Milestones);
        assert_eq!(app.milestones.cursor_pos(), Some(1));
    }

    #[tokio::test]
    async fn tab_in_entered_milestone_drill_switches_kind_instead_of_opening_configure() {
        use crate::app::MilestoneItemsKind;
        let mut app = App::default();
        app.open_milestone_drill(
            7,
            String::new(),
            "v3.0".to_string(),
            MilestoneItemsKind::Issues,
        );
        app.set_milestone_drill_in_pane(true);
        assert_eq!(app.active_tab, Tab::Issues);
        assert_eq!(app.shown_tab(), Tab::Milestones);

        crate::update::update(
            &mut app,
            Event::KeyPress(crate::keybinding::KeyPress::Key(KeyEvent::new(
                KeyCode::Tab,
                KeyModifiers::NONE,
            ))),
        );
        assert!(
            !app.has_modal(),
            "Tab in entered drill-down must not open Configure"
        );
        assert_eq!(
            app.milestone_drill.as_ref().map(|d| (d.kind, d.in_pane)),
            Some((MilestoneItemsKind::MergeRequests, true))
        );
        assert_eq!(app.active_tab, Tab::MergeRequests);
    }

    #[tokio::test]
    async fn switching_tabs_closes_milestone_drill_down() {
        use crate::app::MilestoneItemsKind;
        let mut app = App::default();
        app.open_milestone_drill(
            7,
            String::new(),
            "v3.0".to_string(),
            MilestoneItemsKind::Issues,
        );
        assert!(app.milestone_drill.is_some());
        assert_eq!(app.shown_tab(), Tab::Milestones);

        app.switch_to_tab(Tab::Pipelines);
        assert!(app.milestone_drill.is_none());
        assert_eq!(app.active_tab, Tab::Pipelines);
        assert_eq!(app.shown_tab(), Tab::Pipelines);
    }

    #[test]
    fn enter_on_milestone_card_is_noop_without_milestone_items_capability() {
        use crate::app::MilestoneItemsKind;
        let mut app = App::default();
        app.scope = crate::scope::Scope::Group("org".to_string());
        app.open_milestone_drill(
            7,
            String::new(),
            "v3.0".to_string(),
            MilestoneItemsKind::Issues,
        );
        assert!(!app.can_drill_milestone_items());
        assert!(app.milestone_drill.as_ref().is_some_and(|d| d.on_milestone));

        dispatch(&mut app, &KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(
            app.milestone_drill
                .as_ref()
                .is_some_and(|d| d.on_milestone && !d.in_pane),
            "Enter on Milestone card without MILESTONE_ITEMS must stay on Milestone card"
        );
    }

    #[test]
    fn j_k_on_milestone_card_preserves_description_scroll() {
        use crate::app::MilestoneItemsKind;
        let mut app = App::default();
        app.open_milestone_drill(
            7,
            String::new(),
            "v3.0".to_string(),
            MilestoneItemsKind::Issues,
        );
        app.detail_scroll = 5;

        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE),
        );
        assert_eq!(app.detail_scroll, 5);

        dispatch(
            &mut app,
            &KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE),
        );
        assert_eq!(app.detail_scroll, 5);
    }
}

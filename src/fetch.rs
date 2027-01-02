//! Background fetches, each reporting its result as an `Event`.
//!
//! - `spawn_refresh_active_tab` fetches one tab's list, `refresh_tab` is the same
//!   fetch as a future, for code already running inside a task.
//! - `spawn_refresh_shown_tab` refreshes the tab on screen, the Dashboard
//!   included.
//! - `spawn_refresh_all_tabs` fetches the other tabs ahead of time when
//!   `prefetch_tabs` is set.
//! - `prefetch_highlighted` fetches the missing jobs of the highlighted pipeline
//!   or of the highlighted MR's head pipeline, or the issues of the highlighted
//!   milestone. The other preview fetches (related MRs and issues, PR stack, todo
//!   detail) wait for a debounce and run from the tick.
//! - `derive_workflow` has to run on every MR/PR list that was fetched or read
//!   from the cache, which does not hold the `workflow` column.

use crate::app;
use crate::domain;
use crate::domain::state_query::StateQueries;
use crate::effect::Effects;
use crate::event::{Event, ScopedSender, TabSender};
use crate::git_helpers::get_current_branch;
use crate::tab::Tab;

/// Which changes of an MR/PR the diff view shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiffScope {
    Whole,
    /// The commits pushed since the viewer's last submitted review.
    SinceLastReview,
    /// A range resolved earlier, kept when an open since-last-review diff is
    /// fetched again after a mutation (a review just submitted would
    /// otherwise leave nothing to show). Its head moves to the MR/PR's
    /// current head first.
    Range(domain::review::ReviewedRange),
}

/// Fetches an MR/PR diff with its review comments and, when `sync_viewed`,
/// GitHub's viewed state of its files, all concurrently so syncing does not
/// make opening the diff slower. Only the diff itself is required: comments
/// and viewed state that fail to load come back as their error beside the
/// diff. The `DiffView` is built on a blocking thread, so the event loop keeps
/// drawing (and the loading overlay stays up) while a large diff is parsed and
/// highlighted. A since-last-review diff never syncs the viewed state: its
/// marks stay in the session. It also diffs the whole MR/PR at the range's
/// head, whose new-side lines are the only ones the host accepts comments on.
pub async fn fetch_diff_view(
    client: &domain::client::GitlabClient,
    project_path: &str,
    mr_iid: u64,
    scope: DiffScope,
    sync_viewed: bool,
) -> anyhow::Result<(
    Box<app::DiffView>,
    Result<Vec<domain::mr::DiscussionNote>, String>,
    Option<Result<Box<domain::viewed_files::PrViewedFiles>, String>>,
)> {
    let sync_viewed = sync_viewed && scope == DiffScope::Whole;
    let viewed_files = async {
        if sync_viewed {
            Some(client.list_viewed_files(project_path, mr_iid).await)
        } else {
            None
        }
    };
    let diff = async {
        match scope {
            DiffScope::Whole => anyhow::Ok((client.get_mr_diff(project_path, mr_iid).await?, None)),
            DiffScope::SinceLastReview => {
                let range = find_range_since_last_review(client, project_path, mr_iid).await?;
                since_review_diffs(client, project_path, mr_iid, range).await
            }
            DiffScope::Range(kept) => {
                let current = client.find_reviewed_range(project_path, mr_iid).await?;
                let range = match current {
                    Some(current) => kept.following_head(Some(current)),
                    None => {
                        let head_sha = client
                            .backend
                            .get_mr(project_path, mr_iid)
                            .await
                            .ok()
                            .and_then(|mr| mr.sha)
                            .filter(|sha| !sha.is_empty());
                        match head_sha {
                            Some(head_sha) => domain::review::ReviewedRange { head_sha, ..kept },
                            None => kept,
                        }
                    }
                };
                since_review_diffs(client, project_path, mr_iid, range).await
            }
        }
    };
    let (diff_res, comments_res, viewed_files) = tokio::join!(
        diff,
        client.list_mr_notes(project_path, mr_iid),
        viewed_files,
    );
    let (raw_diff, since_review) = diff_res?;
    let project_path = project_path.to_string();
    let diff_view = tokio::task::spawn_blocking(move || {
        let mut view = app::DiffView::new(mr_iid, project_path, raw_diff);
        if let Some((range, whole_raw_diff)) = since_review {
            view.since_review = Some(range);
            view.whole_diff_new_lines = Some(app::DiffView::new_side_lines(whole_raw_diff));
        }
        Box::new(view)
    })
    .await?;
    Ok((
        diff_view,
        comments_res.map_err(|err| format!("{err:#}")),
        viewed_files.map(|result| result.map(Box::new).map_err(|err| format!("{err:#}"))),
    ))
}

/// The diff of `range` and the whole MR/PR diff at the same head. They run one
/// after the other because both may fetch into the same clone.
async fn since_review_diffs(
    client: &domain::client::GitlabClient,
    project_path: &str,
    mr_iid: u64,
    range: domain::review::ReviewedRange,
) -> anyhow::Result<(String, Option<(domain::review::ReviewedRange, String)>)> {
    let raw_diff = client
        .get_mr_diff_between(project_path, mr_iid, &range)
        .await?;
    let whole = client.get_mr_diff_at(project_path, mr_iid, &range).await?;
    Ok((raw_diff, Some((range, whole))))
}

/// The commits since the viewer's last review, or why there is nothing to show.
async fn find_range_since_last_review(
    client: &domain::client::GitlabClient,
    project_path: &str,
    mr_iid: u64,
) -> anyhow::Result<domain::review::ReviewedRange> {
    let reference = format!("{}{mr_iid}", client.kind().mr_reference_prefix());
    let range = client
        .find_reviewed_range(project_path, mr_iid)
        .await?
        .ok_or_else(|| anyhow::anyhow!("you have not reviewed {reference} yet"))?;
    if range.reviewed_sha == range.head_sha {
        anyhow::bail!(
            "no commits were pushed to {reference} since your last review at {}",
            domain::review::short_sha(&range.reviewed_sha)
        );
    }
    Ok(range)
}

/// Derive `workflow` for every MR in place.
///
/// Called from three sites: the live fetch path below, and both cache-load
/// paths in `main.rs`. `workflow` is `#[serde(skip)]` (it is a derived value,
/// never persisted), so an `MergeRequest` deserialized straight from the
/// on-disk cache always arrives with `workflow: None` — even though
/// `approval`, which the cascade reads from, *is* persisted and survives the
/// round trip. Without calling this after a cache load, a permanently
/// offline session would show real cached Approval/Mergeable values next to
/// a uniformly `—` Workflow column, which reads as "could not determine"
/// when the data to determine it was sitting right there.
pub fn derive_workflow(mrs: &mut [crate::domain::mr::MergeRequest]) {
    for mr in mrs.iter_mut() {
        let ap = mr.approval.as_ref();
        let assignees: Vec<String> = mr.assignees.iter().map(|a| a.username.clone()).collect();
        let reviewers: Vec<String> = mr.reviewers.iter().map(|r| r.username.clone()).collect();
        mr.workflow =
            crate::domain::mr_state::workflow_status(&crate::domain::mr_state::WorkflowInputs {
                current_user: ap.and_then(|a| a.current_user.as_deref()),
                author: &mr.author.username,
                assignees: &assignees,
                reviewers: &reviewers,
                changes_requested: ap.map(|a| a.changes_requested).unwrap_or(false),
                approved: ap.map(|a| a.approved).unwrap_or(false),
                you_approved: ap.map(|a| a.you_approved).unwrap_or(false),
                you_reviewed: ap.map(|a| a.you_reviewed).unwrap_or(false),
            });
    }
}

/// Bidirectionally link issues and MRs/PRs across tabs and populate missing states/titles.
pub fn sync_linked_references(
    issues: &mut [crate::domain::issues::Issue],
    mrs: &mut [crate::domain::mr::MergeRequest],
) {
    // 1. Cross-populate missing links from MRs to issues
    for mr in mrs.iter() {
        if let Some(crate::domain::mr::RelatedIssuesState::Items(linked_issues)) =
            &mr.related_issues
        {
            for issue_ref in linked_issues {
                if let Some(issue) = issues.iter_mut().find(|i| i.iid == issue_ref.iid) {
                    match &mut issue.related_mrs {
                        None | Some(crate::domain::issues::RelatedMrsState::Empty) => {
                            issue.related_mrs =
                                Some(crate::domain::issues::RelatedMrsState::Items(vec![
                                    crate::domain::issues::RelatedMrRef {
                                        iid: mr.iid,
                                        title: mr.title.clone(),
                                        state: mr.state.clone(),
                                        project_path: if mr.project_path.is_empty() {
                                            None
                                        } else {
                                            Some(mr.project_path.clone())
                                        },
                                    },
                                ]));
                        }
                        Some(crate::domain::issues::RelatedMrsState::Items(existing)) => {
                            if let Some(pos) = existing.iter().position(|r| r.iid == mr.iid) {
                                if existing[pos].state.is_empty() && !mr.state.is_empty() {
                                    existing[pos].state = mr.state.clone();
                                }
                                if existing[pos].title.is_empty() && !mr.title.is_empty() {
                                    existing[pos].title = mr.title.clone();
                                }
                            } else {
                                existing.push(crate::domain::issues::RelatedMrRef {
                                    iid: mr.iid,
                                    title: mr.title.clone(),
                                    state: mr.state.clone(),
                                    project_path: if mr.project_path.is_empty() {
                                        None
                                    } else {
                                        Some(mr.project_path.clone())
                                    },
                                });
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    // 2. Cross-populate missing links from issues to MRs
    for issue in issues.iter() {
        if let Some(crate::domain::issues::RelatedMrsState::Items(related_mrs)) = &issue.related_mrs
        {
            for mr_ref in related_mrs {
                if let Some(mr) = mrs.iter_mut().find(|m| m.iid == mr_ref.iid) {
                    match &mut mr.related_issues {
                        None | Some(crate::domain::mr::RelatedIssuesState::Empty) => {
                            mr.related_issues =
                                Some(crate::domain::mr::RelatedIssuesState::Items(vec![
                                    crate::domain::mr::RelatedIssueRef {
                                        iid: issue.iid,
                                        title: issue.title.clone(),
                                        state: issue.state.clone(),
                                        project_path: if issue.project_path.is_empty() {
                                            None
                                        } else {
                                            Some(issue.project_path.clone())
                                        },
                                    },
                                ]));
                        }
                        Some(crate::domain::mr::RelatedIssuesState::Items(existing)) => {
                            if let Some(pos) = existing.iter().position(|r| r.iid == issue.iid) {
                                if existing[pos].state.is_empty() && !issue.state.is_empty() {
                                    existing[pos].state = issue.state.clone();
                                }
                                if existing[pos].title.is_empty() && !issue.title.is_empty() {
                                    existing[pos].title = issue.title.clone();
                                }
                            } else {
                                existing.push(crate::domain::mr::RelatedIssueRef {
                                    iid: issue.iid,
                                    title: issue.title.clone(),
                                    state: issue.state.clone(),
                                    project_path: if issue.project_path.is_empty() {
                                        None
                                    } else {
                                        Some(issue.project_path.clone())
                                    },
                                });
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    // 3. Enrich any remaining empty states and titles in issues
    for issue in issues.iter_mut() {
        if let Some(crate::domain::issues::RelatedMrsState::Items(existing)) =
            &mut issue.related_mrs
        {
            for r in existing.iter_mut() {
                if (r.state.is_empty() || r.title.is_empty())
                    && let Some(mr) = mrs.iter().find(|m| m.iid == r.iid)
                {
                    if r.state.is_empty() {
                        r.state = mr.state.clone();
                    }
                    if r.title.is_empty() {
                        r.title = mr.title.clone();
                    }
                }
            }
        }
    }

    // 4. Enrich any remaining empty states and titles in MRs
    for mr in mrs.iter_mut() {
        if let Some(crate::domain::mr::RelatedIssuesState::Items(existing)) = &mut mr.related_issues
        {
            for r in existing.iter_mut() {
                if (r.state.is_empty() || r.title.is_empty())
                    && let Some(issue) = issues.iter().find(|i| i.iid == r.iid)
                {
                    if r.state.is_empty() {
                        r.state = issue.state.clone();
                    }
                    if r.title.is_empty() {
                        r.title = issue.title.clone();
                    }
                }
            }
        }
    }
}

pub fn spawn_fetch_repo_attributes(
    fx: &mut Effects,
    client: &domain::client::GitlabClient,
    scope: &crate::scope::Scope,
    tx: ScopedSender,
) {
    let client = client.clone();
    let scope = scope.clone();
    fx.spawn(async move {
        let (labels_res, members_res) =
            tokio::join!(client.fetch_labels(&scope), client.fetch_members(&scope),);
        let labels = labels_res.unwrap_or_default();
        let members = members_res.unwrap_or_default();
        let _ = tx.send(Event::RepoAttributesFetched { labels, members });
    });
}

/// Kick off a single related-MRs fetch for one issue. The task body suppresses
/// the terminal command log so the issue preview stays quiet, matching the
/// convention used by every other background `spawn_refresh_*` helper.
pub fn spawn_fetch_related_mrs(
    fx: &mut Effects,
    client: &domain::client::GitlabClient,
    project_context: &str,
    issue_iid: u64,
    tx: ScopedSender,
) {
    let client = client.clone().muted();
    let project_context = project_context.to_string();
    fx.spawn(async move {
        let result = domain::issues::fetch_related_mrs(&client, &project_context, issue_iid).await;
        let result = result.map_err(|e| e.to_string());
        let _ = tx.send(Event::RelatedMrsFetched { issue_iid, result });
    });
}

/// How long the related-MRs dispatcher waits after the last keypress before
/// firing the actual `gh api graphql` (or `/projects/.../closed_by`) call.
/// Tuned so a normal keypress lands within the next tick (250 ms), while a
/// held-down `j`/`k` only ever fires one call per scroll-stop instead of one
/// per issue scrolled past.
pub const RELATED_MRS_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(500);

/// Dispatch the most recent pending related-MRs request, if the debounce has
/// elapsed and the iid is still not cached. Called from `Event::Tick` in the
/// main loop, so it runs at most every `EventHandler::tick_rate` (250 ms by
/// default) regardless of how many j/k presses arrived between ticks.
///
/// Returns `true` when an actual `spawn_fetch_related_mrs` was dispatched in
/// this call, so tests can assert the gating behavior without standing up a
/// tokio runtime.
pub fn dispatch_pending_related_mrs_fetch(
    fx: &mut Effects,
    client: &domain::client::GitlabClient,
    app: &mut app::App,
    tx: &tokio::sync::mpsc::UnboundedSender<Event>,
) -> bool {
    let Some(iid) = app.pending_related_mrs_iid else {
        return false;
    };
    let Some(since) = app.pending_related_mrs_since else {
        app.pending_related_mrs_iid = None;
        return false;
    };
    if since.elapsed() < RELATED_MRS_DEBOUNCE {
        return false;
    }
    app.pending_related_mrs_iid = None;
    app.pending_related_mrs_since = None;

    if app
        .issues
        .items()
        .iter()
        .any(|i| i.iid == iid && i.related_mrs.is_some())
    {
        return false;
    }
    if !app.fetching_related_mrs.insert(iid) {
        return false;
    }
    let project_path = app.project_path_for_issue(iid);
    spawn_fetch_related_mrs(
        fx,
        client,
        &project_path,
        iid,
        app.scoped_sender(tx.clone()),
    );
    true
}

pub fn spawn_fetch_mr_related_issues(
    fx: &mut Effects,
    client: &domain::client::GitlabClient,
    project_context: &str,
    mr_iid: u64,
    tx: ScopedSender,
) {
    let client = client.clone().muted();
    let project_context = project_context.to_string();
    fx.spawn(async move {
        let result = domain::mr::fetch_related_issues(&client, &project_context, mr_iid).await;
        let result = result.map_err(|e| e.to_string());
        let _ = tx.send(Event::MrRelatedIssuesFetched { mr_iid, result });
    });
}

pub fn dispatch_pending_mr_related_issues_fetch(
    fx: &mut Effects,
    client: &domain::client::GitlabClient,
    app: &mut app::App,
    tx: &tokio::sync::mpsc::UnboundedSender<Event>,
) -> bool {
    let Some(iid) = app.pending_mr_related_issues_iid else {
        return false;
    };
    let Some(since) = app.pending_mr_related_issues_since else {
        app.pending_mr_related_issues_iid = None;
        return false;
    };
    if since.elapsed() < RELATED_MRS_DEBOUNCE {
        return false;
    }
    app.pending_mr_related_issues_iid = None;
    app.pending_mr_related_issues_since = None;

    if app
        .mrs
        .items()
        .iter()
        .any(|m| m.iid == iid && m.related_issues.is_some())
    {
        return false;
    }
    if !app.fetching_mr_related_issues.insert(iid) {
        return false;
    }
    let project_path = app.project_path_for_mr(iid);
    spawn_fetch_mr_related_issues(
        fx,
        client,
        &project_path,
        iid,
        app.scoped_sender(tx.clone()),
    );
    true
}

/// Refetches the child level on screen, in the project of its parent. A
/// failed fetch keeps the rows, since an emptied list would be wrong, and marks
/// the level (`Descent::refresh_failed`). Does nothing at the top level. The
/// Terminal tab logs the call unless `client` is muted.
pub fn spawn_refresh_child_level(
    fx: &mut Effects,
    client: &domain::client::GitlabClient,
    app: &mut app::App,
    tx: &tokio::sync::mpsc::UnboundedSender<Event>,
) {
    let Some(project) = app.pipeline_descent.project().map(str::to_owned) else {
        return;
    };
    let Some(request) = app.pipeline_descent.begin_refetch() else {
        return;
    };
    let client = client.clone();
    let tx = app.scoped_sender(tx.clone());
    fx.spawn(async move {
        let level =
            domain::pipelines::list_pipeline_bridges(&client, &project, request.parent_id())
                .await
                .ok()
                .map(domain::pipelines::bridges_to_level);
        let _ = tx.send(Event::ChildLevelFetched(request, level));
    });
}

/// Refetches the Pipelines level on screen: the child level inside a descent,
/// the top-level list at the top level.
pub fn spawn_refresh_pipelines_level(
    fx: &mut Effects,
    app: &mut app::App,
    tx: &tokio::sync::mpsc::UnboundedSender<Event>,
) {
    let Some(client) = app.gitlab_client.clone() else {
        return;
    };
    if app.nav_depth() > 0 {
        spawn_refresh_child_level(fx, &client.muted(), app, tx);
    } else if !app.tab_fetches.is_loading(Tab::Pipelines) {
        spawn_tab_refresh(fx, &client.muted(), app, Tab::Pipelines, tx);
    }
}

/// The pipeline the Jobs tab shows, with its jobs: the one opened from the
/// Pipelines tab, else the newest for the checked-out branch.
async fn fetch_jobs_tab(
    client: &domain::client::GitlabClient,
    project_path: &str,
) -> Result<(domain::pipelines::Pipeline, Vec<domain::pipelines::Job>), String> {
    let Some(opened) = &client.opened_pipeline else {
        return fetch_current_branch_jobs(client, project_path).await;
    };
    let (pipeline, jobs) = tokio::join!(
        domain::pipelines::get_pipeline(client, &opened.project, opened.id),
        domain::pipelines::list_pipeline_jobs(client, &opened.project, opened.id),
    );
    let pipeline = pipeline.map_err(|e| format!("Failed to read pipeline {}: {e}", opened.id))?;
    let jobs = jobs.map_err(|e| format!("Failed to fetch jobs for pipeline {}: {e}", opened.id))?;
    Ok((pipeline, jobs))
}

/// Jobs of the newest pipeline for the checked-out branch, with the pipeline.
async fn fetch_current_branch_jobs(
    client: &domain::client::GitlabClient,
    project_path: &str,
) -> Result<(domain::pipelines::Pipeline, Vec<domain::pipelines::Job>), String> {
    let branch = tokio::task::spawn_blocking(get_current_branch)
        .await
        .ok()
        .flatten()
        .ok_or_else(|| "Not on a git branch, so there is no pipeline to show.".to_string())?;
    let pipeline = domain::pipelines::find_branch_pipeline(client, project_path, &branch)
        .await
        .map_err(|e| format!("Failed to find the pipeline for branch '{branch}': {e}"))?
        .ok_or_else(|| "No pipeline found for the current branch/MR.".to_string())?;
    let jobs = domain::pipelines::list_pipeline_jobs(client, project_path, pipeline.id)
        .await
        .map_err(|e| format!("Failed to fetch jobs for pipeline {}: {e}", pipeline.id))?;
    Ok((pipeline, jobs))
}

/// Refetch Issues and MRs/PRs whose State column filter now asks the server
/// for different states. `update` calls it after every event, so every path
/// that edits a filter (the picker, jumping to an item, a scope switch)
/// refetches without each one having to remember to, and the refetch begins
/// before a reply listed for the previous states can be applied.
pub fn dispatch_state_query_refetch(
    app: &mut app::App,
    tx: &tokio::sync::mpsc::UnboundedSender<Event>,
    fx: &mut Effects,
) {
    let Some(client) = app.gitlab_client.clone() else {
        return;
    };
    let tabs = app.take_state_query_refetches();
    if tabs.is_empty() {
        return;
    }
    let states = app.requested_state_queries();
    for tab in tabs {
        let tab_tx = app.start_tab_fetch(tab, tx.clone());
        spawn_refresh_active_tab(fx, &client, &app.scope, states, tab_tx);
    }
}

/// Marks `tab` loading, begins a new request for its list and fetches it in
/// the background.
/// A tab the client cannot list begins no request, so the one in flight
/// stays current.
pub fn spawn_tab_refresh(
    fx: &mut Effects,
    client: &domain::client::GitlabClient,
    app: &mut app::App,
    tab: Tab,
    tx: &tokio::sync::mpsc::UnboundedSender<Event>,
) {
    if !tab.is_listable_with(client.capabilities(&app.scope)) {
        return;
    }
    let states = app.requested_state_queries();
    let tab_tx = app.start_tab_fetch(tab, tx.clone());
    spawn_refresh_active_tab(fx, client, &app.scope, states, tab_tx);
}

/// Fetch the list of `tx`'s tab in the background. The Dashboard has no list
/// of its own and refreshes through `spawn_refresh_dashboard`, which reads
/// the app to decide what to fetch.
pub fn spawn_refresh_active_tab(
    fx: &mut Effects,
    client: &domain::client::GitlabClient,
    scope: &crate::scope::Scope,
    states: StateQueries,
    tx: TabSender,
) {
    if tx.tab().is_listable_with(client.capabilities(scope)) {
        fx.spawn(refresh_tab(client.clone(), scope.clone(), states, tx));
    }
}

/// Lists the rows of `tx`'s tab and reports them, or the failure, on `tx`.
/// Event handlers go through `spawn_refresh_active_tab`, and the background
/// prefetcher's task spawns it for each tab.
pub async fn refresh_tab(
    client: domain::client::GitlabClient,
    scope: crate::scope::Scope,
    states: StateQueries,
    tx: TabSender,
) {
    if !tx.tab().is_listable_with(client.capabilities(&scope)) {
        return;
    }
    if tx.tab() == Tab::Dashboard {
        let _ = tx.send(Event::DashboardRefreshed);
    } else {
        refresh_list(client, scope, states, tx).await;
    }
}

/// Refresh the tab on screen: its list, or on the Dashboard what `refresh`
/// calls for.
pub fn spawn_refresh_shown_tab(
    fx: &mut Effects,
    client: &domain::client::GitlabClient,
    app: &mut app::App,
    refresh: crate::dashboard::DashboardRefresh,
    tx: &tokio::sync::mpsc::UnboundedSender<Event>,
) {
    if app.shown_tab() == Tab::Dashboard {
        spawn_refresh_dashboard(fx, client, app, refresh, tx);
    } else {
        let tab = app.active_tab;
        spawn_tab_refresh(fx, client, app, tab, tx);
    }
}

/// Refresh what `refresh` calls for on the Dashboard. `Event::DashboardRefreshed`
/// completes its loading mark, or this does at once when nothing is fetched.
pub fn spawn_refresh_dashboard(
    fx: &mut Effects,
    client: &domain::client::GitlabClient,
    app: &mut app::App,
    refresh: crate::dashboard::DashboardRefresh,
    tx: &tokio::sync::mpsc::UnboundedSender<Event>,
) {
    let plan = app.dashboard_fetch_plan(refresh);
    if plan.restarts_slow_refresh {
        app.dashboard.slow_refreshed_at = Some(std::time::Instant::now());
    }
    if plan.fetches_nothing() {
        // No task, so the cards never flash `Loading` for a refresh that reads nothing.
        app.tab_fetches.complete(Tab::Dashboard);
        return;
    }
    app.start_loading_tab(Tab::Dashboard);
    for tab in &plan.sources {
        app.start_loading_tab(*tab);
        if refresh == crate::dashboard::DashboardRefresh::Full {
            app.tab_fetches.clear_failure_reason(*tab);
        }
    }
    let sources: Vec<TabSender> = plan
        .sources
        .iter()
        .map(|source| app.tab_sender(*source, tx.clone()))
        .collect();
    let dashboard_tx = app.tab_sender(Tab::Dashboard, tx.clone());
    fx.spawn(refresh_dashboard(
        client.clone(),
        app.scope.clone(),
        app.requested_state_queries(),
        sources,
        plan.reads_activity,
        dashboard_tx,
    ));
}

async fn refresh_dashboard(
    client: domain::client::GitlabClient,
    scope: crate::scope::Scope,
    states: StateQueries,
    sources: Vec<TabSender>,
    reads_activity: bool,
    tx: TabSender,
) {
    let client = client.muted();
    let mut fetches: Vec<_> = sources
        .into_iter()
        .map(|source| tokio::spawn(refresh_list(client.clone(), scope.clone(), states, source)))
        .collect();
    if reads_activity {
        fetches.push(spawn_contributions_fetch(
            &client,
            &scope,
            tx.scoped().clone(),
        ));
    }
    for fetch in fetches {
        let _ = fetch.await;
    }
    let _ = tx.send(Event::DashboardRefreshed);
}

async fn refresh_list(
    client: domain::client::GitlabClient,
    scope: crate::scope::Scope,
    states: StateQueries,
    tx: TabSender,
) {
    let tab = tx.tab();
    let repo_path = scope.as_str().to_string();
    match tab {
        Tab::Dashboard => {}
        Tab::Issues => match domain::issues::list_issues(&client, &scope, states.issues).await {
            Ok(issues) => {
                let _ = tx.send(Event::IssuesFetched(states.issues, issues));
            }
            Err(e) => {
                let _ = tx.send(Event::FetchFailed(
                    tab,
                    format!("Failed to fetch issues: {e}"),
                ));
            }
        },
        Tab::MergeRequests => {
            match domain::mr::list_mrs(&client, &scope, states.mrs).await {
                Ok(mut mrs) => {
                    // Both axes come from bulk GraphQL queries per project.
                    if fetches_mr_state(&client, &scope) && !mrs.is_empty() {
                        let mut by_project: std::collections::HashMap<String, Vec<u64>> =
                            std::collections::HashMap::new();
                        for mr in mrs.iter() {
                            let proj = if !mr.project_path.is_empty() {
                                mr.project_path.clone()
                            } else if let Some(p) = mr
                                .web_url
                                .as_deref()
                                .and_then(crate::git_helpers::parse_project_path_from_web_url)
                            {
                                p
                            } else {
                                repo_path.clone()
                            };
                            by_project.entry(proj).or_default().push(mr.iid);
                        }
                        for (proj, iids) in by_project {
                            if let Ok(state) = client.list_mr_state(&proj, &iids).await {
                                for mr in mrs.iter_mut() {
                                    let mr_proj = if !mr.project_path.is_empty() {
                                        mr.project_path.clone()
                                    } else {
                                        mr.web_url
                                            .as_deref()
                                            .and_then(
                                                crate::git_helpers::parse_project_path_from_web_url,
                                            )
                                            .unwrap_or_default()
                                    };
                                    if (mr_proj == proj || scope.is_repository())
                                        && let Some(mr_state) = state.get(&mr.iid)
                                    {
                                        apply_mr_state(client.is_github, mr, mr_state);
                                    }
                                }
                            }
                        }
                    }
                    // Derive the workflow status once the approval state
                    // is merged, since the cascade reads from it.
                    derive_workflow(&mut mrs);
                    let _ = tx.send(Event::MrsFetched(states.mrs, mrs));
                }
                Err(e) => {
                    let _ = tx.send(Event::FetchFailed(tab, format!("Failed to fetch MRs: {e}")));
                }
            }
        }
        Tab::Pipelines => match domain::pipelines::list_pipelines(&client, &scope).await {
            Ok(pipelines) => {
                let _ = tx.send(Event::PipelinesFetched(pipelines));
            }
            Err(e) => {
                let _ = tx.send(Event::FetchFailed(
                    tab,
                    format!("Failed to fetch pipelines: {e}"),
                ));
            }
        },
        Tab::Runners => match domain::runners::list_runners(&client, &scope).await {
            Ok(runners) => {
                let _ = tx.send(Event::RunnersFetched(runners));
            }
            Err(e) => {
                let _ = tx.send(Event::FetchFailed(
                    tab,
                    format!("Failed to fetch runners: {e}"),
                ));
            }
        },
        Tab::Releases => match domain::releases::list_releases(&client, &scope).await {
            Ok(releases) => {
                let _ = tx.send(Event::ReleasesFetched(releases));
            }
            Err(e) => {
                let _ = tx.send(Event::FetchFailed(
                    tab,
                    format!("Failed to fetch releases: {e}"),
                ));
            }
        },
        Tab::Todos => {
            match domain::notifications::list_notifications(&client, client.show_read_notifications)
                .await
            {
                Ok(notifications) => {
                    let _ = tx.send(Event::TodosFetched { notifications });
                }
                Err(e) => {
                    let _ = tx.send(Event::FetchFailed(
                        tab,
                        format!("Failed to fetch notifications: {e}"),
                    ));
                }
            }
        }
        Tab::Jobs => match fetch_jobs_tab(&client, &repo_path).await {
            Ok((pipeline, jobs)) => {
                let pipeline_id = pipeline.id;
                let _ = tx.send(Event::JobsPipelineFetched(Box::new(pipeline)));
                let _ = tx.send(Event::JobsTabFetched(pipeline_id, jobs));
            }
            Err(message) => {
                let _ = tx.send(Event::FetchFailed(tab, message));
            }
        },
        Tab::Milestones => match domain::milestones::list_milestones(&client, &scope).await {
            Ok(milestones) => {
                let _ = tx.send(Event::MilestonesFetched(milestones));
            }
            Err(e) => {
                let _ = tx.send(Event::FetchFailed(
                    tab,
                    format!("Failed to fetch milestones: {e}"),
                ));
            }
        },
        Tab::Branches => match domain::branches::list_branches(&client, &scope).await {
            Ok(branches) => {
                let _ = tx.send(Event::BranchesFetched(branches));
            }
            Err(e) => {
                let _ = tx.send(Event::FetchFailed(
                    tab,
                    format!("Failed to fetch branches: {e}"),
                ));
            }
        },
        Tab::Environments => match domain::deployments::list_environments(&client, &scope).await {
            Ok(envs) => {
                let _ = tx.send(Event::EnvironmentsFetched(envs));
            }
            Err(e) => {
                let _ = tx.send(Event::FetchFailed(
                    tab,
                    format!("Failed to fetch environments: {e}"),
                ));
            }
        },
        Tab::Terminal => {}
    }
}

fn spawn_contributions_fetch(
    client: &domain::client::GitlabClient,
    scope: &crate::scope::Scope,
    tx: ScopedSender,
) -> tokio::task::JoinHandle<()> {
    let client = client.clone();
    let scope = scope.clone();
    tokio::spawn(async move {
        let result = domain::contributions::list_contributions(&client, &scope, chrono::Utc::now())
            .await
            .map_err(|e| format!("Failed to fetch activity: {e}"));
        let _ = tx.send(Event::ContributionsFetched(result));
    })
}

/// Fetch a single issue by iid from `project_path` for the "go to issue/MR by
/// ID" prompt. Suppresses the terminal command log like other background fetches.
pub fn spawn_fetch_issue(
    fx: &mut Effects,
    client: &domain::client::GitlabClient,
    project_path: &str,
    iid: u64,
    tx: ScopedSender,
) {
    let client = client.clone().muted();
    let project_path = project_path.to_string();
    fx.spawn(async move {
        let result = domain::issues::get_issue(&client, &project_path, iid).await;
        let result = result.map(|mut issue| {
            if issue.project_path.is_empty() {
                issue.project_path = project_path.clone();
            }
            issue
        });
        let _ = tx.send(Event::IssueFetched(
            iid,
            result.map(Box::new).map_err(|e| e.to_string()),
        ));
    });
}

/// Whether MRs/PRs listed in `scope` get their approval, mergeability and
/// check state. GitHub org listings carry none.
fn fetches_mr_state(client: &domain::client::GitlabClient, scope: &crate::scope::Scope) -> bool {
    client
        .capabilities(scope)
        .contains(crate::backend::Capabilities::LIST_MR_STATE)
}

/// Puts the fetched approval, mergeability, head pipeline and check status on
/// `mr`. A head pipeline the state query did not report leaves the listed one,
/// a missing check status clears an older one. On GitHub a review requested
/// again from the signed-in user is owed, whatever they reviewed before
/// (`reopen_requested_review`).
fn apply_mr_state(
    is_github: bool,
    mr: &mut domain::mr::MergeRequest,
    (approval, mergeability, head_pipeline, check_status): &(
        Option<domain::mr_state::ApprovalState>,
        Option<domain::mr_state::MergeabilityState>,
        Option<domain::pipelines::Pipeline>,
        Option<domain::mr_state::CheckStatus>,
    ),
) {
    mr.approval = approval.clone();
    mr.mergeability = mergeability.clone();
    mr.check_status = *check_status;
    if head_pipeline.is_some() {
        mr.head_pipeline = head_pipeline.clone();
    }
    if is_github {
        crate::backend::gh::reopen_requested_review(mr.approval.as_mut(), &mr.reviewers);
    }
}

/// Fetch a single MR/PR by iid from `project_path` for the "go to issue/MR by
/// ID" prompt. The approval/mergeability axes come from the same bulk
/// GraphQL state query the list path uses, in the scopes `fetches_mr_state`
/// allows. Suppresses the terminal command log like other background fetches.
pub fn spawn_fetch_mr(
    fx: &mut Effects,
    client: &domain::client::GitlabClient,
    scope: &crate::scope::Scope,
    project_path: &str,
    iid: u64,
    tx: ScopedSender,
) {
    let client = client.clone().muted();
    let project_path = project_path.to_string();
    let fetches_state = fetches_mr_state(&client, scope);
    fx.spawn(async move {
        let result = domain::mr::get_mr(&client, &project_path, iid).await;
        let result = match result {
            Ok(mut mr) => {
                // Merge the Approval/Mergeable state, then re-derive the
                // workflow column (it reads from approval state).
                if fetches_state
                    && let Ok(state) = client.list_mr_state(&project_path, &[iid]).await
                    && let Some(mr_state) = state.get(&iid)
                {
                    apply_mr_state(client.is_github, &mut mr, mr_state);
                }
                if mr.project_path.is_empty() {
                    mr.project_path = project_path.clone();
                }
                derive_workflow(std::slice::from_mut(&mut mr));
                Ok(mr)
            }
            Err(e) => Err(e),
        };
        let _ = tx.send(Event::MrFetched(
            iid,
            result.map(Box::new).map_err(|e| e.to_string()),
        ));
    });
}

/// Fetch one PR's stack on demand, unless that fetch is already in flight.
/// The result arrives as `Event::PrStackFetched`; returns whether a fetch
/// was started.
pub fn request_pr_stack(
    fx: &mut Effects,
    client: &domain::client::GitlabClient,
    app: &mut app::App,
    pr: (String, u64),
    tx: &tokio::sync::mpsc::UnboundedSender<Event>,
) -> bool {
    if !app.fetching_pr_stacks.insert(pr.clone()) {
        return false;
    }
    let (project_path, pr_number) = pr;
    let client = client.clone().muted();
    let tx = app.scoped_sender(tx.clone());
    fx.spawn(async move {
        let result = client.get_pr_stack(&project_path, pr_number).await;
        let _ = tx.send(Event::PrStackFetched {
            pr_number,
            project_path,
            result: result.map_err(|e| e.to_string()),
        });
    });
    true
}

/// Read the merge methods of every project the open merge dialog waits on
/// and nobody is reading yet. Each answer arrives as
/// `Event::MergeMethodsFetched`.
pub fn fetch_missing_merge_methods(
    app: &mut app::App,
    tx: &tokio::sync::mpsc::UnboundedSender<Event>,
    fx: &mut Effects,
) {
    let Some(client) = app.gitlab_client.clone() else {
        return;
    };
    for project in app.take_merge_methods_to_fetch() {
        let client = client.clone();
        let tx = app.scoped_sender(tx.clone());
        fx.spawn(async move {
            let result = client.list_merge_methods(&project).await;
            let _ = tx.send(Event::MergeMethodsFetched {
                project,
                result: result.map_err(|e| format!("{e:#}")),
            });
        });
    }
}

/// Fetch the stack positions behind the Stack column for `pr_numbers`, in one
/// query. A failure sends nothing, so the column keeps what it showed: stack
/// positions decorate the list and nothing acts on them.
pub fn spawn_fetch_pr_stack_summaries(
    fx: &mut Effects,
    client: &domain::client::GitlabClient,
    project_path: &str,
    pr_numbers: Vec<u64>,
    tx: ScopedSender,
) {
    let client = client.clone().muted();
    let project_path = project_path.to_string();
    fx.spawn(async move {
        if let Ok(stacks) = client
            .list_pr_stack_summaries(&project_path, &pr_numbers)
            .await
        {
            let _ = tx.send(Event::PrStackSummariesFetched {
                project_path,
                pr_numbers,
                stacks,
            });
        }
    });
}

/// Fetch the stack of the PR open in the inspector once it has stayed
/// selected for `RELATED_MRS_DEBOUNCE`, so scrolling with the inspector open
/// only fetches where the user stops. Called from `Event::Tick`; returns
/// whether a fetch was started.
pub fn dispatch_inspected_pr_stack_fetch(
    fx: &mut Effects,
    client: &domain::client::GitlabClient,
    app: &mut app::App,
    tx: &tokio::sync::mpsc::UnboundedSender<Event>,
) -> bool {
    let Some(pr) = inspected_pr_without_stack(app) else {
        app.pr_stack_candidate = None;
        return false;
    };
    match &app.pr_stack_candidate {
        Some((candidate, since)) if *candidate == pr => {
            if since.elapsed() < RELATED_MRS_DEBOUNCE {
                return false;
            }
        }
        _ => {
            app.pr_stack_candidate = Some((pr, std::time::Instant::now()));
            return false;
        }
    }
    app.pr_stack_candidate = None;
    request_pr_stack(fx, client, app, pr, tx)
}

/// The PR shown in the inspector, when the session has neither its entries
/// nor a verdict that it is unstacked. Stacks exist only in GitHub
/// repositories, so other backends and group scope never ask.
fn inspected_pr_without_stack(app: &app::App) -> Option<(String, u64)> {
    if !app.is_github()
        || !app.scope.is_repository()
        || app.active_tab != Tab::MergeRequests
        || !app.detail_visible
    {
        return None;
    }
    let pr = app.selected_mr_ref()?;
    let is_known = matches!(
        app.pr_stack(&pr.0, pr.1),
        Some(domain::mr::StackLookup::NotStacked | domain::mr::StackLookup::Full(_))
    );
    if is_known || app.fetching_pr_stacks.contains(&pr) {
        return None;
    }
    Some(pr)
}

/// Toggles inside this window reach GitHub as one request, and a file toggled
/// back and forth sends only its final state. Follow-up flushes wait it too,
/// which spaces out the batches of a large toggle.
const VIEWED_SYNC_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(400);

/// Schedules a pull request's flush. Viewed-sync events travel on the raw
/// sender, not a `ScopedSender`: a node id names its pull request in any
/// scope, and a result dropped by a scope switch would strand every batch
/// queued behind it.
pub fn spawn_viewed_sync_flush(
    fx: &mut Effects,
    pull_request_id: String,
    tx: tokio::sync::mpsc::UnboundedSender<Event>,
) {
    fx.spawn(async move {
        tokio::time::sleep(VIEWED_SYNC_DEBOUNCE).await;
        let _ = tx.send(Event::ViewedSyncFlush(pull_request_id));
    });
}

/// Sends one batch of viewed-state `changes` of a PR to GitHub. `ViewedSync`
/// keeps it the only request in flight and chains the next batch after it.
pub fn spawn_viewed_files_sync(
    fx: &mut Effects,
    client: &domain::client::GitlabClient,
    pull_request_id: String,
    changes: Vec<(String, bool)>,
    tx: tokio::sync::mpsc::UnboundedSender<Event>,
) {
    let client = client.clone();
    fx.spawn(async move {
        let result = client
            .set_files_viewed(&pull_request_id, &changes)
            .await
            .map_err(|e| e.to_string());
        let _ = tx.send(Event::ViewedFilesSynced {
            pull_request_id,
            changes,
            result,
        });
    });
}

/// Fetch the comment or description of the GitHub notification in the
/// inspector once it has stayed highlighted for `RELATED_MRS_DEBOUNCE`, so
/// scrolling through the list only fetches where the user stops. Called
/// from `Event::Tick`; returns whether a fetch was started.
pub fn dispatch_inspected_todo_detail_fetch(
    fx: &mut Effects,
    client: &domain::client::GitlabClient,
    app: &mut app::App,
    tx: &tokio::sync::mpsc::UnboundedSender<Event>,
) -> bool {
    let Some((id, detail_api_path)) = inspected_todo_without_detail(app) else {
        app.todo_detail_candidate = None;
        return false;
    };
    match &app.todo_detail_candidate {
        Some((candidate, since)) if *candidate == id => {
            if since.elapsed() < RELATED_MRS_DEBOUNCE {
                return false;
            }
        }
        _ => {
            app.todo_detail_candidate = Some((id, std::time::Instant::now()));
            return false;
        }
    }
    app.todo_detail_candidate = None;
    app.fetching_todo_details.insert(id.clone());
    let client = client.clone().muted();
    let tx = app.scoped_sender(tx.clone());
    fx.spawn(async move {
        let result =
            domain::notifications::get_notification_detail(&client, &detail_api_path).await;
        let _ = tx.send(Event::TodoDetailFetched {
            id,
            detail_api_path,
            result: result.map_err(|e| format!("{e:#}")),
        });
    });
    true
}

/// The id and detail path of the notification shown in the inspector, when
/// its body is still unknown and no fetch for it is running or has failed.
fn inspected_todo_without_detail(app: &app::App) -> Option<(String, String)> {
    if app.active_tab != Tab::Todos || !(app.detail_visible || app.details_zoomed) {
        return None;
    }
    let todo = app.selected_todo()?;
    if todo.body.is_some()
        || app.fetching_todo_details.contains(&todo.id)
        || app.failed_todo_details.contains_key(&todo.id)
    {
        return None;
    }
    Some((todo.id.clone(), todo.detail_api_path.clone()?))
}

/// Lines of a job's log the Jobs pane previews. More than a pane shows, so a
/// tall terminal fills it.
pub(crate) const JOB_TAIL_LINES: usize = 200;

/// How long a running job's tail is trusted before it is read again.
const JOB_TAIL_REFRESH: std::time::Duration = std::time::Duration::from_secs(5);

/// Read the log tail of the job highlighted on the Jobs tab once it has
/// stayed highlighted for `RELATED_MRS_DEBOUNCE`, so scrolling through the
/// jobs only reads where the user stops. A running job's tail already shown
/// reads on from its cursor instead of reading the log again from its first
/// byte. Called from `Event::Tick`; returns whether a read was started.
pub fn dispatch_highlighted_job_tail_fetch(
    fx: &mut Effects,
    client: &domain::client::GitlabClient,
    app: &mut app::App,
    tx: &tokio::sync::mpsc::UnboundedSender<Event>,
) -> bool {
    let Some((job_id, status)) = highlighted_job_without_tail(app) else {
        app.job_tail_candidate = None;
        return false;
    };
    match &app.job_tail_candidate {
        Some((candidate, since)) if *candidate == job_id => {
            if since.elapsed() < RELATED_MRS_DEBOUNCE {
                return false;
            }
        }
        _ => {
            app.job_tail_candidate = Some((job_id, std::time::Instant::now()));
            return false;
        }
    }
    app.job_tail_candidate = None;
    app.fetching_job_tail = Some(job_id);
    app.job_tail_request += 1;
    let request = app.job_tail_request;
    let cursor = app
        .job_tail
        .as_ref()
        .filter(|tail| tail.job_id == job_id && tail.status == status)
        .and_then(|tail| tail.outcome.as_ref().ok())
        .map(|shown| shown.view.trace().cursor().clone());
    let client = client.clone().muted();
    let project = app.project_path_for_jobs();
    let tx = app.scoped_sender(tx.clone());
    fx.spawn(async move {
        let event = match cursor {
            Some(cursor) => Event::JobTailFollowed {
                job_id,
                request,
                result: domain::pipelines::get_job_trace_since(&client, &project, job_id, &cursor)
                    .await
                    .map_err(|e| format!("{e:#}")),
            },
            None => Event::JobTailFetched {
                job_id,
                request,
                status,
                result: domain::pipelines::get_job_trace(&client, &project, job_id)
                    .await
                    .map(|trace| Box::new(trace.tail(JOB_TAIL_LINES)))
                    .map_err(|e| format!("{e:#}")),
            },
        };
        let _ = tx.send(event);
    });
    true
}

/// The id and status of the job highlighted on the Jobs tab, when its log
/// tail is wanted and not at hand: the preview is on screen, no whole log is
/// open or loading, the job has a log, and the tail held is another job's,
/// from before a status change or, for a running job, older than
/// `JOB_TAIL_REFRESH`. A read that failed is not repeated until the status
/// changes or the list is fetched again, and a tail cut at the byte limit is
/// not read on, since its cursor has nothing left to read.
fn highlighted_job_without_tail(app: &app::App) -> Option<(u64, String)> {
    if app.active_tab != Tab::Jobs
        || !(app.detail_visible || app.details_zoomed)
        || app.job_trace.is_some()
        || app.fetching_job_trace.is_some()
    {
        return None;
    }
    if !app.selected_job_has_log() {
        return None;
    }
    let job = app.selected_job()?;
    if app.fetching_job_tail == Some(job.id) {
        return None;
    }
    let is_current = app.job_tail.as_ref().is_some_and(|tail| {
        tail.job_id == job.id
            && tail.status == job.status
            && (job.status != "running"
                || tail
                    .outcome
                    .as_ref()
                    .map_or(true, crate::ui::job_trace::TailView::is_truncated)
                || tail.fetched_at.elapsed() < JOB_TAIL_REFRESH)
    });
    (!is_current).then(|| (job.id, job.status.clone()))
}

/// Kick off background fetches for `app`'s enabled tabs in order,
/// skipping the active tab (the caller has already fired its
/// synchronous fetch), `Tab::Terminal` and `Tab::Dashboard`, which have
/// no list of their own, and any tab already loading or loaded. The tabs
/// it queues are marked loading, so switching to one meanwhile, or the
/// Dashboard reading what is missing, does not fetch it again.
///
/// Each tab fetches through `refresh_tab` so it shares the existing
/// per-tab error handling. The queue paces itself through
/// `backend::rate_limit::pace_bulk_operation` before each tab to stay under
/// the GitLab/GitHub rate limit on cold start.
pub fn spawn_refresh_all_tabs(
    fx: &mut Effects,
    client: &domain::client::GitlabClient,
    app: &mut app::App,
    tx: &tokio::sync::mpsc::UnboundedSender<Event>,
) {
    let client = client.clone();
    let scope = app.scope.clone();
    let states = app.requested_state_queries();
    let tabs: Vec<Tab> = app
        .available_tabs()
        .into_iter()
        .filter(|tab| {
            *tab != app.active_tab
                && !matches!(tab, Tab::Terminal | Tab::Dashboard)
                && tab.is_listable_with(client.capabilities(&app.scope))
                && !app.tab_fetches.is_loading(*tab)
                && !app.tab_fetches.is_loaded(*tab)
        })
        .collect();
    let senders: Vec<TabSender> = tabs
        .into_iter()
        .map(|tab| app.start_tab_fetch(tab, tx.clone()))
        .collect();
    fx.spawn(async move {
        for tab_tx in senders {
            crate::backend::rate_limit::pace_bulk_operation().await;
            tokio::spawn(refresh_tab(client.clone(), scope.clone(), states, tab_tx));
        }
    });
}

/// Fetches what the preview of the highlighted row needs and is not cached:
/// a pipeline's jobs, the jobs of an MR's head pipeline, or a milestone's
/// issues. `update` calls it after every event that can move the highlight
/// or change what is cached, never on a bare tick.
pub fn prefetch_highlighted(
    app: &mut app::App,
    tx: &tokio::sync::mpsc::UnboundedSender<Event>,
    fx: &mut Effects,
) {
    match app.active_tab {
        Tab::Pipelines => prefetch_pipeline_jobs(app, tx, fx),
        Tab::MergeRequests => prefetch_mr_head_jobs(app, tx, fx),
        Tab::Milestones => select_milestone_issues(app, tx, fx),
        _ => {}
    }
}

/// The highlighted pipeline's jobs, which the inspector's failed jobs and
/// the `Stages` dots read.
fn prefetch_pipeline_jobs(
    app: &mut app::App,
    tx: &tokio::sync::mpsc::UnboundedSender<Event>,
    fx: &mut Effects,
) {
    app.refresh_list_view(Tab::Pipelines);
    let can_list = app
        .gitlab_client
        .as_ref()
        .is_some_and(|client| Tab::Pipelines.is_listable_with(client.capabilities(&app.scope)));
    let highlighted = app.pipeline_descent.on_screen().cursor_row();
    if let Some(pipeline_id) = highlighted.map(|pipeline| pipeline.id())
        && can_list
    {
        let project = app.project_path_for_pipeline(pipeline_id);
        prefetch_missing_jobs(app, pipeline_id, project, tx, fx);
    }
}

/// The jobs of the highlighted MR's head pipeline.
fn prefetch_mr_head_jobs(
    app: &mut app::App,
    tx: &tokio::sync::mpsc::UnboundedSender<Event>,
    fx: &mut Effects,
) {
    app.refresh_list_view(Tab::MergeRequests);
    let highlighted = app.mrs.cursor_row().and_then(|mr| {
        let head = mr.head_pipeline.as_ref()?;
        Some((head.id(), mr.project_path.clone()))
    });
    if let Some((pipeline_id, mr_project)) = highlighted {
        let project = if mr_project.is_empty() {
            app.project_path_for_pipeline(pipeline_id)
        } else {
            mr_project
        };
        prefetch_missing_jobs(app, pipeline_id, project, tx, fx);
    }
}

/// Fetches the jobs of `pipeline_id` unless they are held, on their way or
/// failed. A failure is not raised: `PipelineJobs` keeps it for the previews.
fn prefetch_missing_jobs(
    app: &mut app::App,
    pipeline_id: u64,
    project: String,
    tx: &tokio::sync::mpsc::UnboundedSender<Event>,
    fx: &mut Effects,
) {
    let Some(client) = app.gitlab_client.clone() else {
        return;
    };
    let Some(request) = app.pipeline_jobs.request_missing(pipeline_id) else {
        return;
    };
    let tx = app.scoped_sender(tx.clone());
    fx.spawn(async move {
        let jobs = domain::pipelines::list_pipeline_jobs(&client, &project, pipeline_id)
            .await
            .ok();
        let _ = tx.send(Event::PipelineJobs(request, jobs));
    });
}

/// Shows the issues of the highlighted milestone, from the cache or, on a
/// miss, from a fetch.
fn select_milestone_issues(
    app: &mut app::App,
    tx: &tokio::sync::mpsc::UnboundedSender<Event>,
    fx: &mut Effects,
) {
    app.refresh_list_view(Tab::Milestones);
    if let Some(client) = &app.gitlab_client {
        let milestone = app
            .milestones
            .cursor_row()
            .map(|m| (m.iid, m.title.clone(), m.project_path.clone()));
        if let Some((milestone_iid, milestone_title, m_proj)) = milestone
            && app.selected_milestone_iid != Some(milestone_iid)
        {
            app.selected_milestone_iid = Some(milestone_iid);
            if app.scope.is_group() {
                // In group scope milestones aggregate across projects; per-milestone
                // issue previews require repository scope. Skip the fetch and rely on
                // the progress cache + drill-in via the project selector.
                app.selected_milestone_issues = None;
            } else {
                // Use the issues cache when we already have it
                // (set by an earlier selection). The progress cache
                // alone only holds `(closed, total)` counts — not the
                // actual issue list — so it does NOT suppress the
                // fetch: the milestone preview renders the issues,
                // not just their counts.
                let cached = app.milestone_issues_cache.get(&milestone_iid);
                if let Some(cached) = cached {
                    app.selected_milestone_issues = Some(cached.clone());
                } else {
                    app.selected_milestone_issues = None;
                    let client_clone = client.clone();
                    let project_context = if !m_proj.is_empty() {
                        m_proj
                    } else {
                        app.scope.as_str().to_string()
                    };
                    // `glab issue list --milestone` filters by milestone
                    // title, not iid — passing the title here is required
                    // for the glab backend to return any issues.
                    let tx = app.scoped_sender(tx.clone());
                    fx.spawn(async move {
                        match domain::milestones::list_milestone_issues(
                            &client_clone,
                            &project_context,
                            milestone_iid,
                            &milestone_title,
                        )
                        .await
                        {
                            Ok(issues) => {
                                let _ =
                                    tx.send(Event::MilestoneIssuesFetched(milestone_iid, issues));
                            }
                            Err(e) => {
                                // Don't silently substitute an empty list: that
                                // renders as 0% progress with no explanation.
                                let _ = tx.send(Event::CommandCompleted(
                                    Tab::Milestones,
                                    Err(format!("Failed to fetch milestone issues: {e}")),
                                ));
                            }
                        }
                    });
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::mr::{Author, MergeRequest};
    use crate::domain::mr_state::{ApprovalState, CheckStatus, WorkflowStatus};
    use rstest::rstest;

    fn mr_fixture(iid: u64, author: &str, approval: Option<ApprovalState>) -> MergeRequest {
        MergeRequest {
            iid,
            title: format!("mr {iid}"),
            state: "opened".to_string(),
            labels: vec![],
            updated_at: "2026-01-01T00:00:00Z".to_string(),
            author: Author {
                username: author.to_string(),
            },
            milestone: None,
            assignees: vec![],
            reviewers: vec![],
            target_branch: "main".to_string(),
            source_branch: "feature".to_string(),
            sha: None,
            draft: false,
            squash: false,
            description: None,
            head_pipeline: None,
            blocking_discussions_resolved: None,
            approval,
            mergeability: None,
            check_status: None,
            workflow: None,
            project_path: String::new(),
            web_url: None,
            related_issues: None,
            stack: None,
            stack_entries: None,
        }
    }

    #[test]
    fn derive_workflow_fills_in_a_status_from_cached_approval_state() {
        // The cache-load regression: `workflow` is `#[serde(skip)]`, so a
        // deserialized MR always arrives with `workflow: None`, even when
        // its `approval` (which the cascade reads) survived the round trip
        // intact. This must not stay `—` forever offline.
        let mut mrs = vec![mr_fixture(
            1,
            "chandler.anderson",
            Some(ApprovalState {
                current_user: Some("chandler.anderson".to_string()),
                ..Default::default()
            }),
        )];

        derive_workflow(&mut mrs);

        assert_eq!(mrs[0].workflow, Some(WorkflowStatus::YourMergeRequest));
    }

    #[test]
    fn derive_workflow_leaves_none_when_approval_state_is_unknown() {
        // No `approval` means no `current_user`, so the cascade is
        // unanswerable and must stay `None` — never a guessed status.
        let mut mrs = vec![mr_fixture(2, "someone", None)];

        derive_workflow(&mut mrs);

        assert_eq!(mrs[0].workflow, None);
    }

    fn dummy_client() -> crate::domain::client::GitlabClient {
        crate::domain::client::GitlabClient {
            is_github: false,
            backend: crate::backend::create_backend(false),
            tx: None,
            page_size: 100,
            api_per_page: 100,
            show_read_notifications: false,
            opened_pipeline: None,
        }
    }

    #[test]
    fn mr_prefetch_reads_the_row_the_changed_view_highlights() {
        let mut app = app::App::default();
        app.gitlab_client = Some(dummy_client());
        app.active_tab = Tab::MergeRequests;
        let mr = |iid: u64, title: &str, pipeline: u64| -> crate::domain::mr::MergeRequest {
            serde_json::from_value(serde_json::json!({
                "iid": iid, "title": title, "state": "opened", "updated_at": "",
                "author": { "username": "u" }, "target_branch": "main", "draft": false,
                "head_pipeline": { "id": pipeline, "status": "success", "ref": "main",
                                   "updated_at": "" }
            }))
            .expect("merge request fixture")
        };
        app.mrs
            .set_items(vec![mr(1, "alpha", 10), mr(2, "beta", 20)]);
        app.refresh_list_view(Tab::MergeRequests);
        app.pipeline_jobs.hold(10, vec![]);
        app.search_query = "beta".to_string();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();

        prefetch_highlighted(&mut app, &tx, &mut crate::effect::Effects::default());

        assert!(app.pipeline_jobs.is_requested(20));
    }

    /// An app on the merge requests tab that highlights an MR from branch
    /// `feature`, with run 10 of that branch in the Pipelines list.
    fn app_highlighting_mr_with_a_listed_run(
        client: domain::client::GitlabClient,
        head: Option<domain::pipelines::Pipeline>,
    ) -> app::App {
        let mut app = app::App::default();
        app.gitlab_client = Some(client);
        app.active_tab = Tab::MergeRequests;
        let mut listed_run = head_pipeline(10);
        listed_run.r#ref = "feature".to_string();
        app.pipeline_descent.set_top(vec![listed_run]);
        let mut mr = mr_fixture(1, "author", None);
        mr.head_pipeline = head;
        app.mrs.set_items(vec![mr]);
        app
    }

    #[test]
    fn highlighting_a_github_pr_fetches_no_jobs_of_a_run_on_its_branch() {
        let client = domain::client::GitlabClient {
            is_github: true,
            backend: crate::backend::create_backend(true),
            ..dummy_client()
        };
        let mut app = app_highlighting_mr_with_a_listed_run(client, None);
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut fx = crate::effect::Effects::default();

        prefetch_highlighted(&mut app, &tx, &mut fx);

        assert!(fx.into_vec().is_empty());
    }

    #[test]
    fn highlighting_a_gitlab_mr_fetches_its_head_pipelines_jobs() {
        let mut app =
            app_highlighting_mr_with_a_listed_run(dummy_client(), Some(head_pipeline(20)));
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut fx = crate::effect::Effects::default();

        prefetch_highlighted(&mut app, &tx, &mut fx);

        assert!(app.pipeline_jobs.is_requested(20));
        assert_eq!(fx.into_vec().len(), 1);
    }

    #[test]
    fn dispatch_pending_related_mrs_returns_false_when_nothing_pending() {
        let mut app = app::App::default();
        let client = dummy_client();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();

        assert!(!dispatch_pending_related_mrs_fetch(
            &mut crate::effect::Effects::default(),
            &client,
            &mut app,
            &tx
        ));
    }

    #[test]
    fn dispatch_pending_related_mrs_returns_false_within_debounce_window() {
        let mut app = app::App::default();
        let client = dummy_client();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();

        app.pending_related_mrs_iid = Some(42);
        app.pending_related_mrs_since = Some(std::time::Instant::now());

        assert!(
            !dispatch_pending_related_mrs_fetch(
                &mut crate::effect::Effects::default(),
                &client,
                &mut app,
                &tx
            ),
            "a fresh request must wait the full debounce window",
        );
        // Pending state must survive a no-op dispatch so the next tick can
        // actually fire the request once the timer elapses.
        assert_eq!(app.pending_related_mrs_iid, Some(42));
        assert!(app.pending_related_mrs_since.is_some());
        assert!(
            app.fetching_related_mrs.is_empty(),
            "the in-flight set must not be touched by a no-op dispatch",
        );
    }

    #[test]
    fn dispatch_pending_related_mrs_clears_state_when_iid_already_fetched() {
        let mut app = app::App::default();
        let client = dummy_client();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();

        let now =
            std::time::Instant::now() - RELATED_MRS_DEBOUNCE - std::time::Duration::from_millis(10);
        app.pending_related_mrs_iid = Some(7);
        app.pending_related_mrs_since = Some(now);
        app.issues.push(crate::domain::issues::Issue {
            iid: 7,
            title: "already fetched".into(),
            state: "opened".into(),
            labels: vec![],
            updated_at: "2026-01-01T00:00:00Z".into(),
            created_at: None,
            closed_at: None,
            author: crate::domain::issues::Author {
                username: "alice".into(),
            },
            project_path: "alice/repo".into(),
            web_url: String::new(),
            description: None,
            milestone: None,
            assignees: vec![],
            due_date: None,
            related_mrs: Some(crate::domain::issues::RelatedMrsState::Empty),
        });

        assert!(!dispatch_pending_related_mrs_fetch(
            &mut crate::effect::Effects::default(),
            &client,
            &mut app,
            &tx
        ));
        assert_eq!(app.pending_related_mrs_iid, None);
        assert_eq!(app.pending_related_mrs_since, None);
        assert!(app.fetching_related_mrs.is_empty());
    }

    #[test]
    fn a_second_periodic_dashboard_refresh_in_group_scope_leaves_milestones_out() {
        let mut app = app::App::default();
        app.config.dashboard.enabled = true;
        app.scope = crate::scope::Scope::Group("group".to_string());
        let client = dummy_client();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut fx = crate::effect::Effects::default();

        spawn_refresh_dashboard(
            &mut fx,
            &client,
            &mut app,
            crate::dashboard::DashboardRefresh::Periodic,
            &tx,
        );
        assert!(app.tab_fetches.is_loading(Tab::Milestones));

        app.tab_fetches.stop_all_loading();
        spawn_refresh_dashboard(
            &mut fx,
            &client,
            &mut app,
            crate::dashboard::DashboardRefresh::Periodic,
            &tx,
        );
        assert!(!app.tab_fetches.is_loading(Tab::Milestones));
    }

    #[test]
    fn a_periodic_dashboard_refresh_with_nothing_due_spawns_nothing_and_leaves_no_loading_mark() {
        let mut app = app::App::default();
        app.config.dashboard.enabled = true;
        app.scope = crate::scope::Scope::Repository("group/project".to_string());
        app.dashboard.slow_refreshed_at = Some(std::time::Instant::now());
        app.start_loading_tab(Tab::Dashboard);
        let client = dummy_client();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut fx = crate::effect::Effects::default();

        spawn_refresh_dashboard(
            &mut fx,
            &client,
            &mut app,
            crate::dashboard::DashboardRefresh::Periodic,
            &tx,
        );

        assert!(fx.into_vec().is_empty());
        assert!(!app.tab_fetches.is_any_loading());
    }

    /// A GitHub app on the PRs tab with the inspector open on PR #11.
    fn app_inspecting_pr_11() -> app::App {
        let mut app = app::App::default();
        app.gitlab_client = Some(crate::domain::client::GitlabClient {
            is_github: true,
            backend: crate::backend::create_backend(true),
            tx: None,
            page_size: 100,
            api_per_page: 100,
            show_read_notifications: false,
            opened_pipeline: None,
        });
        app.scope = crate::scope::Scope::Repository("owner/repo".to_string());
        app.active_tab = Tab::MergeRequests;
        app.detail_visible = true;
        app.mrs.set_items(vec![mr_fixture(11, "alice", None)]);
        app.refresh_list_view(crate::tab::Tab::MergeRequests);
        app
    }

    fn pr_11() -> (String, u64) {
        ("owner/repo".to_string(), 11)
    }

    #[tokio::test]
    async fn inspector_fetches_a_pr_stack_only_after_the_selection_rests() {
        let mut app = app_inspecting_pr_11();
        let client = app.gitlab_client.clone().unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();

        assert!(!dispatch_inspected_pr_stack_fetch(
            &mut crate::effect::Effects::default(),
            &client,
            &mut app,
            &tx
        ));
        assert!(!dispatch_inspected_pr_stack_fetch(
            &mut crate::effect::Effects::default(),
            &client,
            &mut app,
            &tx
        ));
        assert!(app.fetching_pr_stacks.is_empty());

        let rested = std::time::Instant::now() - RELATED_MRS_DEBOUNCE;
        app.pr_stack_candidate = Some((pr_11(), rested));
        assert!(dispatch_inspected_pr_stack_fetch(
            &mut crate::effect::Effects::default(),
            &client,
            &mut app,
            &tx
        ));
        assert_eq!(app.fetching_pr_stacks, [pr_11()].into_iter().collect());
        assert_eq!(app.pr_stack_candidate, None);

        assert!(
            !dispatch_inspected_pr_stack_fetch(
                &mut crate::effect::Effects::default(),
                &client,
                &mut app,
                &tx
            ),
            "an in-flight fetch is not requested again"
        );
    }

    #[rstest]
    #[case::no_stack(None)]
    #[case::a_stack(Some(pr_stack_of_11()))]
    fn inspector_fetches_no_stack_the_session_already_settled(
        #[case] known: Option<crate::domain::mr::PrStack>,
    ) {
        let mut app = app_inspecting_pr_11();
        let client = app.gitlab_client.clone().unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        app.record_pr_stack("owner/repo", 11, known);
        app.pr_stack_candidate = Some((pr_11(), std::time::Instant::now() - RELATED_MRS_DEBOUNCE));

        assert!(!dispatch_inspected_pr_stack_fetch(
            &mut crate::effect::Effects::default(),
            &client,
            &mut app,
            &tx
        ));
        assert_eq!(app.pr_stack_candidate, None);
    }

    #[test]
    fn closed_inspector_fetches_no_stack() {
        let mut app = app_inspecting_pr_11();
        app.detail_visible = false;
        let client = app.gitlab_client.clone().unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        app.pr_stack_candidate = Some((pr_11(), std::time::Instant::now() - RELATED_MRS_DEBOUNCE));

        assert!(!dispatch_inspected_pr_stack_fetch(
            &mut crate::effect::Effects::default(),
            &client,
            &mut app,
            &tx
        ));
        assert_eq!(app.pr_stack_candidate, None);
    }

    /// A GitHub app on the Todos tab with the inspector open on
    /// notification 1, whose body is not known yet.
    fn app_inspecting_notification_1() -> app::App {
        let mut app = app_inspecting_pr_11();
        app.active_tab = Tab::Todos;
        app.todos
            .set_items(vec![crate::domain::notifications::Notification {
                id: "1".to_string(),
                target_type: "Issue".to_string(),
                target_iid: 9,
                detail_api_path: Some("repos/owner/repo/issues/9".to_string()),
                ..Default::default()
            }]);
        app.todos.select(&"1".to_string());
        app
    }

    #[tokio::test]
    async fn inspector_fetches_a_notification_body_once_after_the_selection_rests() {
        let mut app = app_inspecting_notification_1();
        let client = app.gitlab_client.clone().unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();

        assert!(!dispatch_inspected_todo_detail_fetch(
            &mut crate::effect::Effects::default(),
            &client,
            &mut app,
            &tx
        ));
        assert!(app.fetching_todo_details.is_empty());

        let rested = std::time::Instant::now() - RELATED_MRS_DEBOUNCE;
        app.todo_detail_candidate = Some(("1".to_string(), rested));
        assert!(dispatch_inspected_todo_detail_fetch(
            &mut crate::effect::Effects::default(),
            &client,
            &mut app,
            &tx
        ));
        assert_eq!(
            app.fetching_todo_details,
            ["1".to_string()].into_iter().collect()
        );

        app.todo_detail_candidate = Some(("1".to_string(), rested));
        assert!(
            !dispatch_inspected_todo_detail_fetch(
                &mut crate::effect::Effects::default(),
                &client,
                &mut app,
                &tx
            ),
            "an in-flight fetch is not requested again"
        );
    }

    #[rstest]
    #[case::known(|app: &mut app::App| {
        app.todos
            .update(&"1".to_string(), |t| t.body = Some("Hello".to_string()));
    })]
    #[case::failed(|app: &mut app::App| {
        app.failed_todo_details
            .insert("1".to_string(), "HTTP 404".to_string());
    })]
    #[case::gitlab(|app: &mut app::App| {
        app.todos
            .update(&"1".to_string(), |t| t.detail_api_path = None);
    })]
    fn inspector_fetches_no_notification_body_already_known_or_failed(
        #[case] prepare: fn(&mut app::App),
    ) {
        let rested = std::time::Instant::now() - RELATED_MRS_DEBOUNCE;
        let mut app = app_inspecting_notification_1();
        prepare(&mut app);
        let client = app.gitlab_client.clone().unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        app.todo_detail_candidate = Some(("1".to_string(), rested));

        assert!(!dispatch_inspected_todo_detail_fetch(
            &mut crate::effect::Effects::default(),
            &client,
            &mut app,
            &tx
        ));
        assert!(app.fetching_todo_details.is_empty());
        assert_eq!(app.todo_detail_candidate, None);
    }

    #[tokio::test]
    async fn a_list_refresh_retries_a_notification_body_that_failed() {
        let mut app = app_inspecting_notification_1();
        let client = app.gitlab_client.clone().unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let listed = app.todos.items().to_vec();
        app.failed_todo_details
            .insert("1".to_string(), "HTTP 502".to_string());
        let rested = std::time::Instant::now() - RELATED_MRS_DEBOUNCE;
        app.todo_detail_candidate = Some(("1".to_string(), rested));
        assert!(!dispatch_inspected_todo_detail_fetch(
            &mut crate::effect::Effects::default(),
            &client,
            &mut app,
            &tx
        ));

        app.set_todos(listed);

        app.todo_detail_candidate = Some(("1".to_string(), rested));
        assert!(dispatch_inspected_todo_detail_fetch(
            &mut crate::effect::Effects::default(),
            &client,
            &mut app,
            &tx
        ));
    }

    /// A GitLab app on the Jobs tab with the preview open on job #7.
    fn app_previewing_job_7(status: &str) -> app::App {
        let mut app = app::App::default();
        app.gitlab_client = Some(dummy_client());
        app.scope = crate::scope::Scope::Repository("group/project".to_string());
        app.active_tab = Tab::Jobs;
        app.detail_visible = true;
        app.jobs.set_items(vec![
            serde_json::from_value(serde_json::json!({
                "id": 7, "status": status, "stage": "test", "name": "unit"
            }))
            .unwrap(),
        ]);
        app.sync_list_views();
        app
    }

    fn job_7_tail(
        status: &str,
        age: std::time::Duration,
        ok: bool,
    ) -> crate::ui::job_trace::JobTail {
        crate::ui::job_trace::JobTail {
            job_id: 7,
            status: status.to_string(),
            fetched_at: std::time::Instant::now() - age,
            outcome: if ok {
                Ok(crate::ui::job_trace::TailView::new(
                    7,
                    crate::domain::job_trace::JobTrace::from_read(b"ok\n", false).tail(10),
                ))
            } else {
                Err("HTTP 404".to_string())
            },
        }
    }

    fn dispatch_job_tail(app: &mut app::App) -> bool {
        let client = app.gitlab_client.clone().unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        dispatch_highlighted_job_tail_fetch(
            &mut crate::effect::Effects::default(),
            &client,
            app,
            &tx,
        )
    }

    #[test]
    fn a_job_log_tail_is_read_once_the_highlight_rests() {
        let mut app = app_previewing_job_7("failed");

        assert!(!dispatch_job_tail(&mut app), "a fresh highlight waits");
        assert_eq!(app.fetching_job_tail, None);

        app.job_tail_candidate = Some((7, std::time::Instant::now() - RELATED_MRS_DEBOUNCE));
        assert!(dispatch_job_tail(&mut app));
        assert_eq!(app.fetching_job_tail, Some(7));

        app.job_tail_candidate = Some((7, std::time::Instant::now() - RELATED_MRS_DEBOUNCE));
        assert!(
            !dispatch_job_tail(&mut app),
            "a read in flight is not repeated"
        );
    }

    #[test]
    fn no_job_log_tail_is_read_for_a_job_without_a_log_or_with_a_log_open() {
        let rested = std::time::Instant::now() - RELATED_MRS_DEBOUNCE;
        let mut manual = app_previewing_job_7("manual");
        let mut open_log = app_previewing_job_7("failed");
        open_log.job_trace = Some(crate::ui::job_trace::JobTraceView::default());
        let mut loading_log = app_previewing_job_7("failed");
        loading_log.fetching_job_trace = Some(7);
        let mut hidden_preview = app_previewing_job_7("failed");
        hidden_preview.detail_visible = false;

        for app in [
            &mut manual,
            &mut open_log,
            &mut loading_log,
            &mut hidden_preview,
        ] {
            app.job_tail_candidate = Some((7, rested));
            assert!(!dispatch_job_tail(app));
            assert_eq!(app.fetching_job_tail, None);
            assert_eq!(app.job_tail_candidate, None);
        }
    }

    #[test]
    fn a_github_jobs_tail_is_read_only_once_its_run_completed() {
        let rested = std::time::Instant::now() - RELATED_MRS_DEBOUNCE;
        let mut app = app_previewing_job_7("success");
        app.gitlab_client = Some(crate::domain::client::GitlabClient {
            is_github: true,
            backend: crate::backend::create_backend(true),
            ..dummy_client()
        });
        let job = |id: u64, status: &str| -> crate::domain::pipelines::Job {
            serde_json::from_value(serde_json::json!({
                "id": id, "status": status, "stage": "", "name": format!("job-{id}")
            }))
            .unwrap()
        };
        app.jobs
            .set_items(vec![job(7, "success"), job(8, "running")]);
        app.sync_list_views();
        app.jobs.select(&7);
        app.job_tail_candidate = Some((7, rested));
        assert!(!dispatch_job_tail(&mut app), "the run is still in progress");
        assert!(app.job_tail.is_none());

        app.jobs
            .set_items(vec![job(7, "success"), job(8, "success")]);
        app.sync_list_views();
        app.job_tail_candidate = Some((7, rested));
        assert!(dispatch_job_tail(&mut app), "the run completed");
    }

    #[test]
    fn a_finished_jobs_tail_is_read_once_and_a_status_change_reads_it_again() {
        let rested = std::time::Instant::now() - RELATED_MRS_DEBOUNCE;
        let mut app = app_previewing_job_7("success");
        app.job_tail = Some(job_7_tail(
            "success",
            std::time::Duration::from_secs(600),
            true,
        ));
        app.job_tail_candidate = Some((7, rested));
        assert!(!dispatch_job_tail(&mut app));

        app.job_tail = Some(job_7_tail("running", std::time::Duration::ZERO, true));
        app.job_tail_candidate = Some((7, rested));
        assert!(dispatch_job_tail(&mut app));
    }

    #[test]
    fn a_running_jobs_tail_is_read_again_after_the_refresh_interval() {
        let rested = std::time::Instant::now() - RELATED_MRS_DEBOUNCE;
        let mut app = app_previewing_job_7("running");
        app.job_tail = Some(job_7_tail(
            "running",
            std::time::Duration::from_secs(1),
            true,
        ));
        app.job_tail_candidate = Some((7, rested));
        assert!(!dispatch_job_tail(&mut app));

        app.job_tail = Some(job_7_tail("running", JOB_TAIL_REFRESH, true));
        app.job_tail_candidate = Some((7, rested));
        assert!(dispatch_job_tail(&mut app));
    }

    #[test]
    fn a_failed_tail_read_is_not_repeated_while_the_job_keeps_its_status() {
        let rested = std::time::Instant::now() - RELATED_MRS_DEBOUNCE;
        let mut app = app_previewing_job_7("running");
        app.job_tail = Some(job_7_tail("running", JOB_TAIL_REFRESH * 4, false));
        app.job_tail_candidate = Some((7, rested));

        assert!(!dispatch_job_tail(&mut app));
    }

    #[test]
    fn a_running_jobs_tail_cut_at_the_byte_limit_is_not_read_again() {
        let rested = std::time::Instant::now() - RELATED_MRS_DEBOUNCE;
        let mut app = app_previewing_job_7("running");
        let mut tail = job_7_tail("running", JOB_TAIL_REFRESH * 4, true);
        tail.outcome = Ok(crate::ui::job_trace::TailView::new(
            7,
            crate::domain::job_trace::JobTrace::from_read(b"ok\n", true).tail(10),
        ));
        app.job_tail = Some(tail);
        app.job_tail_candidate = Some((7, rested));

        assert!(!dispatch_job_tail(&mut app));
    }

    fn pr_stack_of_11() -> crate::domain::mr::PrStack {
        crate::domain::mr::PrStack {
            info: crate::domain::mr::StackInfo {
                number: 7,
                size: 2,
                position: 2,
            },
            entries: Vec::new(),
        }
    }

    #[test]
    fn test_sync_linked_references_bidirectional() {
        use crate::domain::issues::{Author as IssueAuthor, Issue, RelatedMrRef, RelatedMrsState};
        use crate::domain::mr::{RelatedIssueRef, RelatedIssuesState};

        let mut issues = vec![
            Issue {
                iid: 1,
                title: "Bug 1".into(),
                state: "opened".into(),
                labels: vec![],
                updated_at: "2026-01-01T00:00:00Z".into(),
                created_at: None,
                closed_at: None,
                author: IssueAuthor {
                    username: "alice".into(),
                },
                project_path: "owner/repo".into(),
                web_url: String::new(),
                description: None,
                milestone: None,
                assignees: vec![],
                due_date: None,
                related_mrs: Some(RelatedMrsState::Items(vec![RelatedMrRef {
                    iid: 101,
                    title: "".into(),
                    state: "".into(),
                    project_path: None,
                }])),
            },
            Issue {
                iid: 2,
                title: "Bug 2".into(),
                state: "closed".into(),
                labels: vec![],
                updated_at: "2026-01-01T00:00:00Z".into(),
                created_at: None,
                closed_at: None,
                author: IssueAuthor {
                    username: "bob".into(),
                },
                project_path: "owner/repo".into(),
                web_url: String::new(),
                description: None,
                milestone: None,
                assignees: vec![],
                due_date: None,
                related_mrs: None,
            },
        ];

        let mut mrs = vec![mr_fixture(101, "charlie", None), {
            let mut mr = mr_fixture(102, "dave", None);
            mr.state = "merged".into();
            mr.related_issues = Some(RelatedIssuesState::Items(vec![RelatedIssueRef {
                iid: 2,
                title: "".into(),
                state: "".into(),
                project_path: None,
            }]));
            mr
        }];
        mrs[0].title = "Fix bug 1".into();
        mrs[0].state = "opened".into();

        sync_linked_references(&mut issues, &mut mrs);

        // Issue 1's related MR 101 should now have title and state enriched
        if let Some(RelatedMrsState::Items(refs)) = &issues[0].related_mrs {
            assert_eq!(refs.len(), 1);
            assert_eq!(refs[0].iid, 101);
            assert_eq!(refs[0].title, "Fix bug 1");
            assert_eq!(refs[0].state, "opened");
        } else {
            panic!("Expected RelatedMrsState::Items on issue 1");
        }

        // MR 101 should now have issue 1 in related_issues
        if let Some(RelatedIssuesState::Items(refs)) = &mrs[0].related_issues {
            assert_eq!(refs.len(), 1);
            assert_eq!(refs[0].iid, 1);
            assert_eq!(refs[0].title, "Bug 1");
            assert_eq!(refs[0].state, "opened");
        } else {
            panic!("Expected RelatedIssuesState::Items on MR 101");
        }

        // MR 102's related issue 2 should now have title and state enriched
        if let Some(RelatedIssuesState::Items(refs)) = &mrs[1].related_issues {
            assert_eq!(refs.len(), 1);
            assert_eq!(refs[0].iid, 2);
            assert_eq!(refs[0].title, "Bug 2");
            assert_eq!(refs[0].state, "closed");
        } else {
            panic!("Expected RelatedIssuesState::Items on MR 102");
        }

        // Issue 2 should now have MR 102 in related_mrs
        if let Some(RelatedMrsState::Items(refs)) = &issues[1].related_mrs {
            assert_eq!(refs.len(), 1);
            assert_eq!(refs[0].iid, 102);
            assert_eq!(refs[0].title, "mr 102");
            assert_eq!(refs[0].state, "merged");
        } else {
            panic!("Expected RelatedMrsState::Items on issue 2");
        }
    }

    fn requested_from_octocat() -> MergeRequest {
        let mut mr = mr_fixture(1, "author", None);
        mr.reviewers = vec![crate::domain::mr::Reviewer {
            username: "octocat".to_string(),
            is_team: false,
        }];
        mr
    }

    fn reviewed_by_octocat() -> (
        Option<ApprovalState>,
        Option<domain::mr_state::MergeabilityState>,
        Option<domain::pipelines::Pipeline>,
        Option<domain::mr_state::CheckStatus>,
    ) {
        let approval = ApprovalState {
            you_reviewed: true,
            current_user: Some("octocat".to_string()),
            ..ApprovalState::default()
        };
        (Some(approval), None, None, None)
    }

    fn head_pipeline(id: u64) -> domain::pipelines::Pipeline {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "status": "failed",
            "ref": "refs/merge-requests/1/head",
            "updated_at": "2026-11-30T10:00:00Z",
        }))
        .expect("pipeline fixture")
    }

    #[test]
    fn a_head_pipeline_from_the_state_query_lands_on_the_mr() {
        let mut mr = mr_fixture(1, "author", None);

        apply_mr_state(
            false,
            &mut mr,
            &(None, None, Some(head_pipeline(12345)), None),
        );

        assert_eq!(mr.head_pipeline.map(|p| p.id), Some(12345));
    }

    #[test]
    fn a_state_without_a_head_pipeline_keeps_the_listed_one() {
        let mut mr = mr_fixture(1, "author", None);
        mr.head_pipeline = Some(head_pipeline(777));

        apply_mr_state(true, &mut mr, &(None, None, None, None));

        assert_eq!(mr.head_pipeline.map(|p| p.id), Some(777));
    }

    #[test]
    fn a_check_status_from_the_state_query_lands_on_the_pr() {
        let mut mr = mr_fixture(1, "author", None);

        apply_mr_state(
            true,
            &mut mr,
            &(None, None, None, Some(CheckStatus::Failed)),
        );

        assert_eq!(mr.check_status, Some(CheckStatus::Failed));
    }

    #[test]
    fn a_state_without_checks_clears_an_older_check_status() {
        let mut mr = mr_fixture(1, "author", None);
        mr.check_status = Some(CheckStatus::Success);

        apply_mr_state(true, &mut mr, &(None, None, None, None));

        assert_eq!(mr.check_status, None);
    }

    #[test]
    fn a_github_review_requested_again_is_owed_once_the_state_lands() {
        let mut mr = requested_from_octocat();

        apply_mr_state(true, &mut mr, &reviewed_by_octocat());

        assert!(!mr.approval.expect("review state").you_reviewed);
    }

    #[test]
    fn a_gitlab_reviewer_who_reviewed_stays_reviewed() {
        let mut mr = requested_from_octocat();

        apply_mr_state(false, &mut mr, &reviewed_by_octocat());

        assert!(mr.approval.expect("review state").you_reviewed);
    }
}

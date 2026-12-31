use crate::app::App;
use crate::domain::mr::head_pipelines;
use crate::effect::{Effects, ForegroundJob};
use crate::event::{CommandOutcome, Event};
use crate::handlers;
use crate::handlers::tabs::PipelineContents;
use crate::pipeline_jobs::StatusList;
use crate::tab::Tab;
use tokio::sync::mpsc::UnboundedSender;

/// Applies a background result or a mouse event.
pub(super) fn apply(app: &mut App, event: Event, tx: &UnboundedSender<Event>, fx: &mut Effects) {
    match event {
        Event::PipelineOpened {
            pipeline_id,
            opening,
            result,
        } => {
            let waiting = app.opening_pipeline.take();
            if let (Some(waiting), Ok(PipelineContents::Jobs(jobs))) = (&waiting, &result) {
                app.pipeline_jobs
                    .settle(waiting.jobs_request, Some(jobs.clone()));
                app.sync_cached_jobs();
            }
            let shows_jobs =
                handlers::tabs::apply_opened_pipeline(app, pipeline_id, opening, result);
            if let (Some(waiting), Some(client)) = (waiting, app.gitlab_client.clone()) {
                if waiting.refetch_jobs {
                    refetch_tab(app, &client.muted(), Tab::Jobs, tx, fx);
                } else if waiting.superseded_jobs_fetch && !shows_jobs {
                    crate::fetch::spawn_tab_refresh(fx, &client.muted(), app, Tab::Jobs, tx);
                }
            }
        }
        Event::ClientReady { scope, result } => {
            handlers::scope::apply_client_ready(app, scope, result, tx, fx);
        }
        Event::ChildLevelFetched(request, level) => {
            // Drop a reply for a level the user left, or one a later refetch
            // of the level superseded.
            if app.pipeline_descent.settle(request) {
                match level {
                    Some(level) => {
                        app.pipeline_jobs
                            .see(StatusList::Pipelines, &level.children);
                        app.pipeline_descent.set_on_screen(level);
                        app.sync_cached_jobs();
                    }
                    None => app.pipeline_descent.mark_refresh_failed(),
                }
            }
        }
        Event::PipelineJobs(request, jobs) => {
            if app.pipeline_jobs.settle(request, jobs) {
                app.sync_cached_jobs();
                crate::utils::cache::save_cache(app.scope.as_str(), &app.project_cache);
            }
        }
        Event::JobsChanged { pipeline_ids } => {
            for pipeline_id in pipeline_ids {
                app.pipeline_jobs.forget(pipeline_id);
            }
            app.sync_cached_jobs();
            crate::utils::cache::save_cache(app.scope.as_str(), &app.project_cache);
        }
        Event::JobsTabFetched(pipeline_id, jobs) => {
            app.tab_fetches.succeed(Tab::Jobs);
            if app.active_pipeline_id == Some(pipeline_id) {
                let selected = app.selected_job().map(|job| {
                    (
                        job.id,
                        job.stage.clone(),
                        job.name.clone(),
                        job.matrix.clone(),
                    )
                });
                app.jobs.set_items(jobs);
                // The rows on screen decide: a job the search or a filter now
                // hides is no longer the one the log pane is under.
                app.refresh_list_view(Tab::Jobs);
                let same_run = selected
                    .as_ref()
                    .is_some_and(|(id, ..)| app.jobs.view_rows().any(|job| job.id == *id));
                if !same_run {
                    app.detail_scroll = 0;
                    app.close_job_trace();
                    // A retry lists the job under a new id, and its log belongs
                    // to the previous run.
                    let retried = app
                        .jobs
                        .view_rows()
                        .find(|job| {
                            selected.as_ref().is_some_and(|(_, stage, name, matrix)| {
                                job.stage == *stage && job.name == *name && job.matrix == *matrix
                            })
                        })
                        .map(|job| job.id);
                    match retried {
                        Some(id) => {
                            app.jobs.select(&id);
                        }
                        None => app.jobs.reset_cursor(),
                    }
                }
            } else {
                app.jobs.set_items(jobs);
                app.active_pipeline_id = Some(pipeline_id);
                app.jobs.reset_cursor();
                app.detail_scroll = 0;
                app.close_job_trace();
            }
        }
        Event::JobTraceFetched(job_id, result) => {
            app.job_trace_loading = false;
            let opens_editor = app.pending_job_trace_editor == Some(job_id);
            if opens_editor {
                app.pending_job_trace_editor = None;
            }
            let jumps_to_failure = app.pending_job_trace_failure == Some(job_id);
            if jumps_to_failure {
                app.pending_job_trace_failure = None;
            }
            if app.trace_job_id() == Some(job_id) {
                match result {
                    Ok(trace) => {
                        app.job_trace = Some(crate::ui::job_trace::JobTraceView::new(trace));
                        app.detail_scroll_to_bottom = app.job_trace_follow;
                        app.job_trace_last_refresh = std::time::Instant::now();
                        app.details_zoomed = true;
                        app.detail_visible = true;
                        if jumps_to_failure {
                            app.jump_to_trace_failure(None);
                        }
                        if opens_editor {
                            fx.suspend(ForegroundJob::ViewJobTrace { job_id });
                        }
                    }
                    Err(e) => {
                        app.show_cli_error(e);
                    }
                }
            }
        }
        Event::JobTraceFollowed(job_id, result) => {
            app.job_trace_poll_in_flight = false;
            app.job_trace_last_refresh = std::time::Instant::now();
            if app.trace_job_id() == Some(job_id) {
                match result {
                    Ok(update) => {
                        let has_new_text = update.has_new_text();
                        let is_applied = app
                            .job_trace
                            .as_mut()
                            .is_some_and(|view| view.apply(update));
                        if is_applied && has_new_text && app.job_trace_follow {
                            app.detail_scroll_to_bottom = true;
                        }
                    }
                    Err(e) => {
                        app.show_cli_error(e);
                    }
                }
            }
        }
        Event::IssuesFetched(listed, issues) => {
            app.tab_fetches.succeed(Tab::Issues);
            if app.saved_repo_issues.is_some() {
                app.project_cache.data.issues = issues.clone();
                app.saved_repo_issues = Some(issues);
            } else {
                app.issues.set_items(issues);
                app.project_cache.data.issues = app.issues.items().to_vec();
            }
            app.sync_linked_references();
            if let Some(target_iid) = app.pending_issue_select.take() {
                app.select_visible_issue(None, target_iid);
            }
            app.rebuild_milestone_progress_cache();
            app.update_filter_selection();
            crate::handlers::tabs::maybe_fetch_related_mrs(app, tx);
            app.project_cache.data.issues_state_query = listed;
            crate::utils::cache::save_cache(app.scope.as_str(), &app.project_cache);
        }
        Event::MrsFetched(listed, mrs) => {
            app.tab_fetches.succeed(Tab::MergeRequests);
            app.pipeline_jobs
                .see(StatusList::MergeRequests, head_pipelines(&mrs));
            app.mrs.set_items(mrs);
            app.sync_cached_jobs();
            app.apply_pr_stacks();
            app.sync_linked_references();
            if let Some(target_iid) = app.pending_mr_select.take() {
                app.select_visible_mr(None, target_iid);
            }
            app.update_filter_selection();
            if app.is_stack_column_needed()
                && let Some(client) = &app.gitlab_client
            {
                crate::fetch::spawn_fetch_pr_stack_summaries(
                    fx,
                    client,
                    app.scope.as_str(),
                    app.mrs.items().iter().map(|mr| mr.iid).collect(),
                    app.scoped_sender(tx.clone()),
                );
            }
            crate::handlers::tabs::maybe_fetch_mr_related_issues(app, tx);
            app.project_cache.data.mrs = app.mrs.items().to_vec();
            app.project_cache.data.mrs_state_query = listed;
            crate::utils::cache::save_cache(app.scope.as_str(), &app.project_cache);
        }
        Event::IssueFetched(iid, Ok(issue)) => {
            let project = issue.project_path.clone();
            let is_listed = app
                .issues
                .items()
                .iter()
                .any(|i| i.iid == iid && app.is_listed_in(&i.project_path, Some(&project)));
            if !is_listed {
                app.issues.push(*issue.clone());
                app.update_filter_selection();
            }
            let in_saved = app.saved_repo_issues.as_deref().is_some_and(|saved| {
                saved
                    .iter()
                    .any(|i| i.iid == iid && app.is_listed_in(&i.project_path, Some(&project)))
            });
            if !in_saved && let Some(saved) = app.saved_repo_issues.as_mut() {
                saved.push(*issue);
            }
            app.focus_issue(Some(&project), iid);
            crate::handlers::tabs::maybe_fetch_related_mrs(app, tx);
            app.project_cache.data.issues = app.repo_issues().to_vec();
            crate::utils::cache::save_cache(app.scope.as_str(), &app.project_cache);
        }
        Event::IssueFetched(iid, Err(err)) => {
            app.show_error(format!("Failed to fetch issue #{iid}: {err}"));
        }
        Event::MrFetched(iid, Ok(mr)) => {
            let project = mr.project_path.clone();
            let is_listed = app
                .mrs
                .items()
                .iter()
                .any(|m| m.iid == iid && app.is_listed_in(&m.project_path, Some(&project)));
            if !is_listed {
                app.pipeline_jobs
                    .see(StatusList::MergeRequests, &mr.head_pipeline);
                app.mrs.push(*mr);
                app.sync_cached_jobs();
                app.apply_pr_stacks();
                app.update_filter_selection();
            }
            app.focus_mr(Some(&project), iid);
            crate::handlers::tabs::maybe_fetch_mr_related_issues(app, tx);
            app.project_cache.data.mrs = app.mrs.items().to_vec();
            crate::utils::cache::save_cache(app.scope.as_str(), &app.project_cache);
        }
        Event::MrFetched(iid, Err(err)) => {
            app.show_error(format!("Failed to fetch MR #{iid}: {err}"));
        }
        Event::MergeMethodsFetched { project, result } => {
            app.apply_merge_methods(project, result);
        }
        Event::PrStackFetched {
            pr_number,
            project_path,
            result,
        } => {
            let pr = (project_path, pr_number);
            app.fetching_pr_stacks.remove(&pr);
            let awaited = app
                .pending_stack_action
                .take_if(|(pending, _)| *pending == pr)
                .map(|(_, action)| action);
            if awaited.is_some() {
                app.clear_info_notices();
            }
            match result {
                Ok(stack) => {
                    app.record_pr_stack(&pr.0, pr.1, stack);
                    app.update_filter_selection();
                    if let Some(action) = awaited
                        && !app.has_modal()
                        && app.selected_mr_ref().as_ref() == Some(&pr)
                    {
                        crate::handlers::tabs::run_stack_action(app, &pr.0, pr.1, action);
                    }
                }
                // The inspector simply keeps showing no stack; only an
                // explicit key press is owed an answer.
                Err(e) if awaited.is_some() => {
                    app.show_error(format!("Failed to fetch the stack of PR #{}: {e}", pr.1));
                }
                Err(_) => {}
            }
        }
        Event::PrStackSummariesFetched {
            project_path,
            pr_numbers,
            stacks,
        } => {
            app.record_pr_stack_summaries(&project_path, &pr_numbers, stacks);
            app.update_filter_selection();
        }
        Event::PipelinesFetched(pipelines) => {
            app.tab_fetches.succeed(Tab::Pipelines);
            app.pipeline_jobs.see(StatusList::Pipelines, &pipelines);
            if app.nav_depth() > 0 {
                // Inside a descent the list on screen is a child level;
                // the top-level list goes into the saved top level.
                app.pipeline_descent.set_top(pipelines);
            } else {
                app.pipeline_descent.on_screen_mut().set_items(pipelines);
                if let Some(pipe_id) = app.pending_pipeline_select.take() {
                    app.pipeline_descent.on_screen_mut().select(&pipe_id);
                }
            }
            app.update_filter_selection();
            app.sync_cached_jobs();
            app.project_cache.data.pipelines = app.root_pipelines().to_vec();
            crate::utils::cache::save_cache(app.scope.as_str(), &app.project_cache);
        }
        Event::TodosFetched { notifications } => {
            app.tab_fetches.succeed(Tab::Todos);
            app.set_todos(notifications);
            app.update_filter_selection();
            app.project_cache.data.todos = app.todos.items().to_vec();
            crate::utils::cache::save_cache(app.scope.as_str(), &app.project_cache);
        }
        Event::TodoChanged(change, Ok(())) => {
            app.apply_todo_change(&change);
            app.project_cache.data.todos = app.todos.items().to_vec();
            crate::utils::cache::save_cache(app.scope.as_str(), &app.project_cache);
        }
        Event::TodoChanged(change, Err(err)) => {
            app.show_cli_error(change.failure_message(app.kind(), &err));
        }
        Event::TodoDetailFetched {
            id,
            detail_api_path,
            result,
        } => {
            app.apply_todo_detail(&id, &detail_api_path, result);
        }
        Event::RunnersFetched(runners) => {
            app.tab_fetches.succeed(Tab::Runners);
            app.runners.set_items(runners);
            app.update_filter_selection();
            app.project_cache.data.runners = app.runners.items().to_vec();
            crate::utils::cache::save_cache(app.scope.as_str(), &app.project_cache);
        }
        Event::ReleasesFetched(releases) => {
            app.tab_fetches.succeed(Tab::Releases);
            app.releases.set_items(releases);
            app.update_filter_selection();
            app.project_cache.data.releases = app.releases.items().to_vec();
            crate::utils::cache::save_cache(app.scope.as_str(), &app.project_cache);
        }
        Event::MilestonesFetched(mut milestones) => {
            app.tab_fetches.succeed(Tab::Milestones);
            milestones.sort_by(|a, b| {
                crate::domain::milestones::default_milestone_sort_key(a)
                    .cmp(&crate::domain::milestones::default_milestone_sort_key(b))
            });
            app.milestones.set_items(milestones);
            app.update_filter_selection();
            app.project_cache.data.milestones = app.milestones.items().to_vec();
            let listed_iids: std::collections::HashSet<u64> =
                app.milestones.items().iter().map(|m| m.iid).collect();
            app.milestone_issues_cache
                .retain(|iid, _| listed_iids.contains(iid));
            app.project_cache
                .data
                .milestone_issues
                .retain(|iid, _| listed_iids.contains(iid));
            app.rebuild_milestone_progress_cache();
            if let Some(iid) = app.selected_milestone_iid {
                if !listed_iids.contains(&iid) {
                    app.selected_milestone_iid = None;
                    app.selected_milestone_issues = None;
                } else if let Some(cached) = app.milestone_issues_cache.get(&iid) {
                    app.selected_milestone_issues = Some(cached.clone());
                }
            }
            if let Some(drill) = app.milestone_drill.as_mut()
                && let Some(ms) = app.milestones.items().iter().find(|m| {
                    m.iid == drill.milestone_iid && m.project_path == drill.milestone_project
                })
                && drill.milestone_title != ms.title
            {
                drill.milestone_title = ms.title.clone();
                app.update_filter_selection();
            }
            crate::utils::cache::save_cache(app.scope.as_str(), &app.project_cache);

            if app.can_drill_milestone_items() {
                let client = app.gitlab_client.clone();
                let tx = app.scoped_sender(tx.clone());
                let repo_path = app.scope.as_str().to_string();
                let milestones = app.milestones.items().to_vec();
                let gens = std::sync::Arc::clone(&app.milestone_issue_gen);
                if let Some(client) = client {
                    let prefetch = fx.spawn_cancellable(async move {
                        for (i, m) in milestones.iter().filter(|m| m.iid > 0).enumerate() {
                            if i > 0 {
                                crate::backend::rate_limit::pace_bulk_operation().await;
                            }
                            let project_context = if !m.project_path.is_empty() {
                                &m.project_path
                            } else {
                                &repo_path
                            };
                            let req_gen = crate::app::bump_milestone_issue_gen_in(&gens, m.iid);
                            match crate::domain::milestones::list_milestone_issues(
                                &client,
                                project_context,
                                m.iid,
                                &m.title,
                            )
                            .await
                            {
                                Ok(issues) => {
                                    if tx
                                        .send(Event::MilestoneIssuesFetched(
                                            m.iid,
                                            req_gen,
                                            Ok(issues),
                                        ))
                                        .is_err()
                                    {
                                        break;
                                    }
                                }
                                Err(e) => {
                                    let _ = tx.send(Event::CommandCompleted(
                                        Tab::Milestones,
                                        Err(format!(
                                            "Failed to fetch milestone issues for '{}': {e}",
                                            m.title
                                        )),
                                    ));
                                    break;
                                }
                            }
                        }
                    });
                    app.milestone_prefetch = Some(prefetch);
                }
            }
        }
        Event::MilestoneIssuesFetched(iid, req_gen, result) => {
            app.clear_milestone_issue_in_flight(iid, req_gen);
            if req_gen < app.current_milestone_issue_gen(iid) {
                return;
            }
            let issues = match result {
                Ok(issues) => issues,
                Err(msg) => {
                    app.show_cli_error(msg);
                    return;
                }
            };
            let total = issues.len();
            let closed = issues.iter().filter(|i| i.state == "closed").count();
            app.milestone_progress_cache.insert(iid, (closed, total));
            app.milestone_issues_cache.insert(iid, issues.clone());
            if app
                .milestone_drill
                .as_ref()
                .is_some_and(|d| d.milestone_iid == iid)
            {
                app.sync_milestone_drill_issues();
                app.update_filter_selection();
            }
            if app.selected_milestone_iid == Some(iid) {
                app.selected_milestone_issues = Some(issues.clone());
            }
            app.project_cache.data.milestone_issues.insert(iid, issues);
            crate::utils::cache::save_cache(app.scope.as_str(), &app.project_cache);
        }
        Event::MilestoneUpdated | Event::MilestoneClosed | Event::MilestoneReopened => {
            app.project_cache.data.milestones = app.milestones.items().to_vec();
            crate::utils::cache::save_cache(app.scope.as_str(), &app.project_cache);
        }
        Event::MilestoneDeleted => {
            app.tab_fetches.complete(Tab::Milestones);
            if let Some((project_path, iid)) = app.pending_delete_milestone.take() {
                app.milestones.retain(|m| {
                    m.iid != iid || app.scope.project_of(&m.project_path) != project_path
                });
                app.milestone_issues_cache.remove(&iid);
                app.project_cache.data.milestone_issues.remove(&iid);
                if app.selected_milestone_iid == Some(iid) {
                    app.selected_milestone_iid = None;
                    app.selected_milestone_issues = None;
                }
                if app.milestone_drill.as_ref().is_some_and(|d| {
                    d.milestone_iid == iid
                        && app.scope.project_of(&d.milestone_project) == project_path
                }) {
                    app.close_milestone_drill();
                }
            }
            app.rebuild_milestone_progress_cache();
            app.project_cache.data.milestones = app.milestones.items().to_vec();
            crate::utils::cache::save_cache(app.scope.as_str(), &app.project_cache);
        }
        Event::ReleaseUpdated => {
            app.project_cache.data.releases = app.releases.items().to_vec();
            crate::utils::cache::save_cache(app.scope.as_str(), &app.project_cache);
        }
        Event::ReleaseDeleted => {
            app.tab_fetches.complete(Tab::Releases);
            if let Some((project, tag)) = app.pending_delete_release.take() {
                app.releases
                    .retain(|r| r.tag_name != tag || r.project_or(&app.scope) != project);
            }
            app.project_cache.data.releases = app.releases.items().to_vec();
            crate::utils::cache::save_cache(app.scope.as_str(), &app.project_cache);
        }
        // A deletion's `CommandCompleted` arrives first and already refetches
        // the list, so this arm only clears the rows the fetch replaces.
        Event::IssueDeleted => {
            app.issues.set_items(Vec::new());
            app.milestone_progress_cache.clear();
        }
        Event::MrDeleted => {
            app.mrs.set_items(Vec::new());
        }
        Event::BranchesFetched(branches) => {
            app.tab_fetches.succeed(Tab::Branches);
            app.branches.set_items(branches);
            app.update_filter_selection();
            app.project_cache.data.branches = app.branches.items().to_vec();
            crate::utils::cache::save_cache(app.scope.as_str(), &app.project_cache);
        }
        Event::EnvironmentsFetched(envs) => {
            app.tab_fetches.succeed(Tab::Environments);
            app.environments.set_items(envs);
            app.update_filter_selection();
            app.project_cache
                .data
                .set_environments(app.environments.items());
            crate::utils::cache::save_cache(app.scope.as_str(), &app.project_cache);
        }
        Event::DashboardRefreshed => {
            app.tab_fetches.complete(Tab::Dashboard);
        }
        Event::ContributionsFetched(result) => app.apply_contributions(result),
        Event::SelectorItemsFetched { request, items } => {
            if app.apply_selector_items(request, items) {
                crate::utils::cache::save_cache(app.scope.as_str(), &app.project_cache);
            }
        }
        Event::RepoAttributesFetched { labels, members } => {
            if !labels.is_empty() {
                let names: Vec<String> = labels.iter().map(|l| l.name.clone()).collect();
                app.cached_labels = names.clone();
                app.project_cache.data.labels = names;
                if app.config.fetch_label_colors {
                    let colors: std::collections::HashMap<String, String> = labels
                        .iter()
                        .filter_map(|l| l.color.as_ref().map(|c| (l.name.clone(), c.clone())))
                        .collect();
                    app.project_cache.data.label_colors = colors.clone();
                    app.label_colors = colors
                        .iter()
                        .filter_map(|(name, hex)| {
                            crate::config::parse_color(hex).map(|c| (name.clone(), c))
                        })
                        .collect();
                }
            }
            if !members.is_empty() {
                app.cached_members = members.clone();
                app.project_cache.data.members = members;
            }
            crate::utils::cache::save_cache(app.scope.as_str(), &app.project_cache);
        }
        Event::ProjectAttributesFetched {
            project,
            labels,
            members,
            milestones,
            branches,
        } => {
            let mut proj_cache = crate::utils::cache::load_cache(&project);
            let mut cache_updated = false;

            if !labels.is_empty() {
                let names: Vec<String> = labels.iter().map(|l| l.name.clone()).collect();
                proj_cache.data.labels = names;
                if app.config.fetch_label_colors {
                    let colors: std::collections::HashMap<String, String> = labels
                        .iter()
                        .filter_map(|l| l.color.as_ref().map(|c| (l.name.clone(), c.clone())))
                        .collect();
                    proj_cache.data.label_colors = colors;
                }
                cache_updated = true;
            }
            if !members.is_empty() {
                proj_cache.data.members = members.clone();
                cache_updated = true;
            }
            if !milestones.is_empty() {
                proj_cache.data.milestones = milestones
                    .iter()
                    .map(|title| crate::domain::milestones::Milestone {
                        id: 0,
                        iid: 0,
                        title: title.clone(),
                        description: None,
                        state: "active".to_string(),
                        due_date: None,
                        start_date: None,
                        created_at: String::new(),
                        project_path: project.clone(),
                        web_url: None,
                        group_milestone: false,
                    })
                    .collect();
                cache_updated = true;
            }
            if !branches.is_empty() {
                proj_cache.data.branches = branches
                    .iter()
                    .map(|name| crate::domain::branches::Branch {
                        name: name.clone(),
                        default: false,
                        protected: false,
                        web_url: String::new(),
                        can_push: false,
                        commit_sha: String::new(),
                        ..Default::default()
                    })
                    .collect();
                cache_updated = true;
            }
            if cache_updated {
                crate::utils::cache::save_cache(&project, &proj_cache);
            }

            if let Some(sel) = app.selector_mut() {
                let updated = match &sel.purpose {
                    crate::app::SelectorPurpose::Field(crate::app::SelectorField::Labels)
                        if !labels.is_empty() =>
                    {
                        sel.all_items = labels.into_iter().map(|l| l.name).collect();
                        true
                    }
                    crate::app::SelectorPurpose::Field(
                        crate::app::SelectorField::Assignees | crate::app::SelectorField::Reviewers,
                    ) if !members.is_empty() => {
                        sel.all_items = members;
                        true
                    }
                    crate::app::SelectorPurpose::Field(crate::app::SelectorField::Milestone)
                        if !milestones.is_empty() =>
                    {
                        sel.all_items = milestones;
                        true
                    }
                    crate::app::SelectorPurpose::Field(
                        crate::app::SelectorField::SourceBranch
                        | crate::app::SelectorField::TargetBranch
                        | crate::app::SelectorField::PipelineBranch
                        | crate::app::SelectorField::CreateFrom,
                    ) if !branches.is_empty() => {
                        sel.all_items = branches;
                        true
                    }
                    _ => false,
                };
                if updated {
                    sel.is_loading = false;
                }
            }
        }
        Event::DeploymentsFetched {
            environment,
            deployments,
        } => {
            if deployments.is_empty() {
                app.show_notice(format!("No deployments for {environment}"));
            }
            app.project_cache
                .data
                .set_deployments(&environment, &deployments);
            crate::utils::cache::save_cache(app.scope.as_str(), &app.project_cache);
            app.show_deployments(environment, deployments);
            app.update_filter_selection();
        }
        Event::DeploymentLogFetched {
            deployment_id,
            result,
        } if app.take_pending_deployment_log(deployment_id) => match result {
            Ok(log) => fx.suspend(ForegroundJob::ViewDeploymentLog { deployment_id, log }),
            Err(error) => {
                app.show_cli_error(format!("Failed to fetch deployment log: {error}"));
            }
        },
        Event::DeploymentLogFetched { .. } => {}
        Event::RelatedMrsFetched { issue_iid, result } => {
            app.fetching_related_mrs.remove(&issue_iid);
            let new_state = match result {
                Ok(items) => {
                    if items.is_empty() {
                        crate::domain::issues::RelatedMrsState::Empty
                    } else {
                        crate::domain::issues::RelatedMrsState::Items(items)
                    }
                }
                Err(e) => crate::domain::issues::RelatedMrsState::Failed(e),
            };
            let updated_displayed = app.issues.update_first(
                |i| i.iid == issue_iid,
                |issue| {
                    issue.related_mrs = Some(new_state.clone());
                },
            );
            let mut updated_saved = false;
            if let Some(saved) = app.saved_repo_issues.as_mut()
                && let Some(issue) = saved.iter_mut().find(|i| i.iid == issue_iid)
            {
                issue.related_mrs = Some(new_state);
                updated_saved = true;
            }
            if updated_displayed || updated_saved {
                app.sync_linked_references();
                app.project_cache.data.issues = app.repo_issues().to_vec();
                crate::utils::cache::save_cache(app.scope.as_str(), &app.project_cache);
            }
        }
        Event::MrRelatedIssuesFetched { mr_iid, result } => {
            app.fetching_mr_related_issues.remove(&mr_iid);
            let new_state = match result {
                Ok(items) => {
                    if items.is_empty() {
                        crate::domain::mr::RelatedIssuesState::Empty
                    } else {
                        crate::domain::mr::RelatedIssuesState::Items(items)
                    }
                }
                Err(e) => crate::domain::mr::RelatedIssuesState::Failed(e),
            };
            if app.mrs.update_first(
                |m| m.iid == mr_iid,
                |mr| {
                    mr.related_issues = Some(new_state);
                },
            ) {
                app.sync_linked_references();
                app.project_cache.data.mrs = app.mrs.items().to_vec();
                crate::utils::cache::save_cache(app.scope.as_str(), &app.project_cache);
            }
        }
        Event::FetchFailed(tab, err_msg) => {
            // Read before `fail` replaces the previous failure.
            let is_on_a_card = app.dashboard_card_shows_failure(tab, &err_msg);
            if tab == Tab::Pipelines {
                app.pending_pipeline_select = None;
            }
            if app.has_rows(tab) {
                app.tab_fetches
                    .fail(tab, crate::tab_fetches::Kept::Rows, app.last_tick);
            } else {
                let reason = err_msg.clone();
                app.tab_fetches.fail(
                    tab,
                    crate::tab_fetches::Kept::Nothing { reason },
                    app.last_tick,
                );
                if !is_on_a_card {
                    app.show_cli_error(err_msg);
                }
            }
        }
        Event::DiffFetched {
            diff_view,
            comments,
            viewed_files,
            fetched_at,
        } => {
            app.diff_loading = false;
            let mut diff_view = *diff_view;
            let mr_iid = diff_view.mr_iid;
            let held_back = app.restore_draft_comments(&diff_view);
            let reopened = app
                .diff_view()
                .is_none_or(|v| v.mr_iid != mr_iid || v.project_path != diff_view.project_path);
            let (server_state, viewed_error) = match viewed_files {
                Some(Ok(server_state)) => (Some(*server_state), None),
                Some(Err(err)) => (None, Some(err)),
                None => (None, None),
            };
            if diff_view.persists_review_marks() {
                let project_path = diff_view.project_path.clone();
                diff_view.restore_review_state(
                    &app.review_marks_for_mr(&project_path, mr_iid),
                    server_state,
                    app.hide_reviewed_files,
                );
                app.reload_viewed_sync(&mut diff_view, fetched_at);
                app.store_review_marks(&project_path, mr_iid, diff_view.review_marks());
                diff_view.restore_hunk_marks(&app.hunk_marks_for_mr(&project_path, mr_iid));
                app.store_hunk_marks(&project_path, mr_iid, diff_view.hunk_marks());
                let changed = diff_view.changed_since_review.len();
                if reopened && changed > 0 {
                    app.show_notice(format!(
                        "{changed} reviewed file(s) changed since you reviewed them"
                    ));
                }
            } else {
                let marks = match app.diff_view() {
                    Some(open) if !reopened => crate::app::SinceReviewMarks {
                        files: open.review_marks(),
                        hunks: open.hunk_marks(),
                    },
                    _ => app.since_review_marks_for(&diff_view),
                };
                diff_view.restore_review_state(&marks.files, None, app.hide_reviewed_files);
                diff_view.restore_hunk_marks(&marks.hunks);
                app.store_since_review_marks(&diff_view);
                if reopened && let Some(range) = &diff_view.since_review {
                    app.show_notice(format!(
                        "Showing the changes since your last review ({}). Review marks made \
                         here last for this session only",
                        range.label()
                    ));
                }
            }
            app.apply_diff_folds(&mut diff_view);
            app.open_diff_view(diff_view);
            let set_aside = match held_back {
                0 => None,
                1 => {
                    Some("1 draft comment no longer matches the diff and was set aside".to_string())
                }
                _ => Some(format!(
                    "{held_back} draft comments no longer match the diff and were set aside"
                )),
            };
            let mut failures = Vec::new();
            match comments {
                Ok(comments) => app.current_comments = comments,
                Err(err) => {
                    app.current_comments.clear();
                    failures.push(format!("Failed to load review comments: {err}"));
                }
            }
            if let Some(err) = viewed_error {
                failures.push(format!(
                    "Failed to load GitHub viewed state, so marks stay local until the next \
                     open replaces them with GitHub's (sync_viewed_files = false keeps them \
                     local): {err}"
                ));
            }
            // One toast for all of them: a second would replace the first
            // unseen. Drafts set aside ran no CLI call, so alone they neither
            // point at the terminal log nor mark an entry failed.
            if failures.is_empty() {
                if let Some(set_aside) = set_aside {
                    app.raise_error_toast(set_aside);
                }
            } else {
                let messages: Vec<String> = set_aside.into_iter().chain(failures).collect();
                app.show_cli_error(messages.join(". "));
            }
            let mut diff_ref: Option<&crate::app::DiffView> = None;
            let mut overview_mut: Option<&mut crate::app::ReviewThreadsOverview> = None;
            for m in &mut app.modal_stack {
                match m {
                    crate::app::Modal::Diff(d) => diff_ref = Some(&**d),
                    crate::app::Modal::ReviewThreads(r) => overview_mut = Some(&mut **r),
                    _ => {}
                }
            }
            if let (Some(overview), Some(diff_view)) = (overview_mut, diff_ref) {
                overview.refresh(&app.current_comments, diff_view);
            }
            app.last_fetched_mr_iid = Some(mr_iid);
            app.in_review_mode = true;
            if let Some(row) = app
                .terminal_commands
                .find_latest(|cmd| cmd.command.contains("diff") && cmd.status == "Running")
            {
                app.terminal_commands.set_status(row, "Success".to_string());
            }
        }
        Event::CustomCommandFinished(report) => {
            handlers::custom_commands::report_runs(app, report);
        }
        Event::DiffFetchFailed(err_msg) => {
            app.diff_loading = false;
            app.show_cli_error(err_msg);
        }
        Event::ViewedSyncFlush(pull_request_id) => {
            let Some(entry) = app.viewed_syncs.get_mut(&pull_request_id) else {
                return;
            };
            let changes = entry.sync.take_changes();
            if !changes.is_empty() {
                crate::fetch::spawn_viewed_files_sync(
                    fx,
                    &entry.client,
                    pull_request_id,
                    changes,
                    tx.clone(),
                );
            }
        }
        Event::ViewedFilesSynced {
            pull_request_id,
            changes,
            result,
        } => {
            let rejected: std::collections::HashSet<&str> = match &result {
                Ok(refused) => refused.iter().map(|r| r.path.as_str()).collect(),
                Err(_) => changes.iter().map(|(path, _)| path.as_str()).collect(),
            };
            app.viewed_settles = app.viewed_settles.next();
            let settled_at = app.viewed_settles;
            let mut settled = None;
            if let Some(entry) = app.viewed_syncs.get_mut(&pull_request_id) {
                let corrections = entry.sync.settle(&changes, &rejected, settled_at);
                if entry.sync.claim_follow_up_flush() {
                    crate::fetch::spawn_viewed_sync_flush(fx, pull_request_id.clone(), tx.clone());
                }
                settled = Some((
                    entry.scopes.clone(),
                    entry.project_path.clone(),
                    entry.mr_iid,
                    corrections,
                ));
            }
            if let Some((saved_in, project_path, mr_iid, corrections)) = settled {
                app.apply_viewed_corrections(&saved_in, &project_path, mr_iid, &corrections);
            }
            match result {
                Err(err) => app.show_cli_error(format!(
                    "Could not sync the viewed state of {} file(s) with GitHub; reverted: {err}",
                    changes.len()
                )),
                Ok(refused) => {
                    if let Some(first) = refused.first() {
                        app.show_cli_error(format!(
                            "GitHub refused the viewed state of {} of {} file(s), reverted: \
                             {}: {}",
                            refused.len(),
                            changes.len(),
                            first.path,
                            first.reason
                        ));
                    }
                }
            }
        }
        Event::ReviewSubmitted { mr_iid, result } => {
            if crate::handlers::review_submit::finish(app, mr_iid, result) {
                refetch_after_mutation(app, Tab::MergeRequests, tx, fx);
            }
        }
        Event::EditorClosed { purpose, text } => {
            crate::handlers::editor_result::apply(app, purpose, text, tx, fx);
        }
        Event::ViewerFailed(message) => app.show_error(message),
        Event::TerminalCommandLogged(entry) => {
            app.log_cli_command(*entry);
        }
        Event::CommandRerun {
            row,
            status,
            execution,
        } => {
            app.finish_rerun(row, status, *execution);
        }
        Event::AssigneesSent {
            target,
            sent,
            failed,
        } => {
            crate::handlers::assign::finish(app, target, sent, failed);
        }
        Event::CommandStarted(msg) => {
            app.show_notice(msg.clone());
            app.start_command(msg);
        }
        Event::CommandCompleted(tab, Ok(outcome)) => {
            if let Some(row) = app.latest_running_cli_command() {
                app.terminal_commands.set_status(row, "Success".to_string());
            }
            if outcome == CommandOutcome::Mutated {
                refetch_after_mutation(app, tab, tx, fx);
            }
        }
        Event::CommandCompleted(_, Err(err)) => {
            app.show_cli_error(err);
        }
        Event::RefreshAfterMutation(tab) => {
            if let Some(client) = app.gitlab_client.clone() {
                refetch_tab(app, &client, tab, tx, fx);
            }
        }
        Event::Notice(msg) => {
            app.show_notice(msg);
        }
        Event::MrWorktreeCheckedOut { worktree, result } => {
            app.checking_out_worktrees.remove(&worktree);
            app.clear_info_notices();
            match result {
                Ok(notice) => app.show_notice(notice),
                Err(failure) if failure.failed_call_logged => app.show_cli_error(failure.message),
                Err(failure) => app.show_error(failure.message),
            }
        }
        Event::PipelineStatusRevert {
            pipeline_id,
            status,
        } => {
            // The row may sit in a list saved above the child pipelines on
            // screen.
            app.pipeline_descent
                .saved_rows_mut()
                .filter(|pipeline| pipeline.id() == pipeline_id)
                .for_each(|pipeline| pipeline.status.clone_from(&status));
            app.pipeline_descent
                .on_screen_mut()
                .update(&pipeline_id, |pipeline| pipeline.status = status);
        }
        Event::JobStatusRevert { job_id, status } => {
            app.jobs.update(&job_id, |job| job.status = status);
        }
        Event::WatchedPipelinePolled(reply) => {
            handlers::pipeline_watch::apply_poll(app, reply, tx, fx);
        }
        Event::Mouse(mouse_event) => {
            handlers::mouse::handle_mouse_event(app, &mouse_event, tx, fx);
        }
        _ => {}
    }
}

/// Refetches `tab` after a mutation. A Jobs refetch that waits for the
/// pipeline opening in flight is marked in `App::opening_pipeline`
/// instead, and comes back here once the opening's reply is applied. While
/// another tab is active, Jobs is fetched when it is next entered: leaving it
/// may have closed the pipeline the mutation was on.
/// A mutation of jobs changes the status of their pipeline, so the pipelines
/// are refetched too, or when next shown if none are loaded.
fn refetch_tab(
    app: &mut App,
    client: &crate::domain::client::GitlabClient,
    tab: Tab,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) {
    if tab == Tab::Jobs {
        if app.active_tab == Tab::Pipelines || app.has_rows(Tab::Pipelines) {
            refetch_tab(app, &client.clone().muted(), Tab::Pipelines, tx, fx);
        } else {
            app.tab_fetches.forget(Tab::Pipelines);
        }
    }
    if app.waits_for_pipeline_opening(tab) {
        if let Some(opening) = app.opening_pipeline.as_mut() {
            opening.refetch_jobs = true;
        }
        return;
    }
    if tab == Tab::Jobs && app.active_tab != Tab::Jobs {
        app.tab_fetches.forget(Tab::Jobs);
        return;
    }
    if tab == Tab::Pipelines && app.nav_depth() > 0 {
        // A mutation may change the child list on screen (a retry) or the
        // top-level list (a new pipeline), so both are refetched. The
        // top-level reply goes into the saved list. A top-level request
        // already in flight may have read the list before the mutation, so
        // the new request supersedes it and its reply is dropped.
        crate::fetch::spawn_refresh_pipelines_level(fx, app, tx);
        crate::fetch::spawn_tab_refresh(fx, client, app, tab, tx);
        return;
    }
    crate::fetch::spawn_tab_refresh(fx, client, app, tab, tx);
}

/// Refetches `tab`, and the open diff, which a successful mutation may have
/// changed.
fn refetch_after_mutation(app: &mut App, tab: Tab, tx: &UnboundedSender<Event>, fx: &mut Effects) {
    if let Some(client) = app.gitlab_client.clone() {
        refetch_tab(app, &client.muted(), tab, tx, fx);
    }
    if tab == Tab::Issues
        && let Some((iid, title)) = app
            .milestone_drill
            .as_ref()
            .map(|d| (d.milestone_iid, d.milestone_title.clone()))
    {
        let project_path = app
            .milestones
            .items()
            .iter()
            .find(|m| m.iid == iid)
            .map(|m| m.project_path.clone())
            .unwrap_or_default();
        crate::handlers::tabs::spawn_milestone_issues_fetch(app, iid, title, project_path, tx, fx);
    }
    let (Some((project_context, mr_iid, scope)), Some(client)) = (
        app.diff_view().map(|d| {
            let scope = d.since_review.clone().map_or(
                crate::fetch::DiffScope::Whole,
                crate::fetch::DiffScope::Range,
            );
            (d.project_path.clone(), d.mr_iid, scope)
        }),
        app.gitlab_client.clone(),
    ) else {
        return;
    };
    let sync_viewed = app.syncs_viewed_files();
    let fetched_at = app.viewed_settles;
    let tx = app.scoped_sender(tx.clone());
    fx.spawn(async move {
        if let Ok((diff_view, comments, viewed_files)) =
            crate::fetch::fetch_diff_view(&client, &project_context, mr_iid, scope, sync_viewed)
                .await
        {
            let _ = tx.send(Event::DiffFetched {
                diff_view,
                comments,
                viewed_files,
                fetched_at,
            });
        }
    });
}

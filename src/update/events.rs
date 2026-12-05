use crate::app::App;
use crate::effect::{Effects, ForegroundJob};
use crate::event::{CommandOutcome, Event};
use crate::fetch::spawn_refresh_active_tab;
use crate::{app, handlers};
use tokio::sync::mpsc::UnboundedSender;

/// Applies a background result or a mouse event.
pub(super) fn apply(app: &mut App, event: Event, tx: &UnboundedSender<Event>, fx: &mut Effects) {
    match event {
        Event::PipelineOpened {
            pipeline_id,
            opening,
            result,
        } => {
            handlers::tabs::apply_opened_pipeline(app, pipeline_id, opening, result);
        }
        Event::ClientReady { scope, result } => {
            handlers::scope::apply_client_ready(app, scope, result, tx, fx);
        }
        Event::ChildLevelFetched(parent_id, level) => {
            // Drop a reply that arrives after the user has already
            // moved to another level.
            if app.current_parent_id() == Some(parent_id) {
                let cursor = app.pipelines.state.selected();
                app.drop_jobs_of_changed_children(&level.children);
                app.pipelines.items = level.children;
                app.pending_triggers = level.pending;
                let selected = if app.pipelines.items.is_empty() {
                    None
                } else {
                    Some(cursor.unwrap_or(0).min(app.pipelines.items.len() - 1))
                };
                app.pipelines.state.select(selected);
            }
        }
        Event::PipelineJobs(id, jobs) => {
            app.fetching_pipelines.remove(&id);
            app.pipeline_jobs.insert(id, jobs.clone());

            if app.active_tab == app::Tab::Jobs && app.active_pipeline_id == Some(id) {
                let is_first_listing = app.jobs.items().is_empty();
                app.jobs.set_items(jobs);
                if is_first_listing {
                    app.open_jobs_on_first_failure();
                }
            }

            app.project_cache.data.set_pipeline_jobs(&app.pipeline_jobs);
            crate::utils::cache::save_cache(app.scope.as_str(), &app.project_cache);
        }
        Event::BranchPipelineFetched(pipeline) => {
            app.branch_pipeline = Some(*pipeline);
        }
        Event::JobsTabFetched(source, pipeline_id, jobs) => {
            // The reply is for another pipeline than the requested one.
            // Checked before the loading flag is cleared, since that flag
            // belongs to the current request.
            let current = app
                .gitlab_client
                .as_ref()
                .map(|client| client.jobs_source());
            if current != Some(source) {
                return;
            }
            app.complete_loading_tab(app::Tab::Jobs, "Success");
            app.loaded_tabs.insert(app::Tab::Jobs);
            if app
                .job_tail
                .as_ref()
                .is_some_and(|tail| tail.outcome.is_err())
            {
                app.job_tail = None;
            }
            let opens_afresh = std::mem::take(&mut app.jobs_opened_afresh);
            if app.active_pipeline_id == Some(pipeline_id) {
                let opens_afresh = opens_afresh || app.jobs.items().is_empty();
                let selected = app.selected_job().filter(|_| !opens_afresh).map(|job| {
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
                app.refresh_list_view(app::Tab::Jobs);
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
                        None => app.open_jobs_on_first_failure(),
                    }
                }
            } else {
                app.jobs.set_items(jobs);
                app.active_pipeline_id = Some(pipeline_id);
                app.open_jobs_on_first_failure();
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
        Event::JobTailFetched {
            job_id,
            status,
            result,
        } => {
            if app.fetching_job_tail == Some(job_id) {
                app.fetching_job_tail = None;
            }
            if app.trace_job_id() == Some(job_id) {
                app.job_tail = Some(crate::ui::job_trace::JobTail {
                    job_id,
                    status,
                    fetched_at: std::time::Instant::now(),
                    outcome: result.map(|tail| crate::ui::job_trace::TailView::new(*tail)),
                });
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
        // Listed before the State filter widened: showing these rows
        // would pass a narrower list off as the wider view. The
        // refetch the filter change started replaces them.
        Event::IssuesFetched(listed, _) if !app.covers_state_filter(app::Tab::Issues, listed) => {}
        Event::MrsFetched(listed, _)
            if !app.covers_state_filter(app::Tab::MergeRequests, listed) => {}
        Event::IssuesFetched(listed, issues) => {
            app.complete_loading_tab(app::Tab::Issues, "Success");
            app.loaded_tabs.insert(app::Tab::Issues);
            app.refreshed_tabs.insert(app::Tab::Issues);
            app.stale_tabs.remove(&app::Tab::Issues);
            app.issues.items = issues;
            crate::fetch::sync_linked_references(&mut app.issues.items, &mut app.mrs.items);
            if let Some(target_iid) = app.pending_issue_select.take() {
                app.select_visible_issue(None, target_iid);
            }
            app.rebuild_milestone_progress_cache();
            app.update_filter_selection();
            crate::handlers::tabs::maybe_fetch_related_mrs(app, tx);
            app.project_cache.data.issues = app.issues.items.clone();
            app.project_cache.data.issues_state_query = listed;
            crate::utils::cache::save_cache(app.scope.as_str(), &app.project_cache);
        }
        Event::MrsFetched(listed, mrs) => {
            app.complete_loading_tab(app::Tab::MergeRequests, "Success");
            app.loaded_tabs.insert(app::Tab::MergeRequests);
            app.refreshed_tabs.insert(app::Tab::MergeRequests);
            app.stale_tabs.remove(&app::Tab::MergeRequests);
            app.mrs.items = mrs;
            app.apply_pr_stacks();
            crate::fetch::sync_linked_references(&mut app.issues.items, &mut app.mrs.items);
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
                    app.mrs.items.iter().map(|mr| mr.iid).collect(),
                    app.scoped_sender(tx.clone()),
                );
            }
            crate::handlers::tabs::maybe_fetch_mr_related_issues(app, tx);
            app.project_cache.data.mrs = app.mrs.items.clone();
            app.project_cache.data.mrs_state_query = listed;
            crate::utils::cache::save_cache(app.scope.as_str(), &app.project_cache);
        }
        Event::IssueFetched(iid, Ok(issue)) => {
            let project = issue.project_path.clone();
            let is_listed = app
                .issues
                .items
                .iter()
                .any(|i| i.iid == iid && app.is_listed_in(&i.project_path, Some(&project)));
            if !is_listed {
                app.issues.items.push(*issue);
                app.update_filter_selection();
            }
            app.focus_issue(Some(&project), iid);
            crate::handlers::tabs::maybe_fetch_related_mrs(app, tx);
            app.project_cache.data.issues = app.issues.items.clone();
            crate::utils::cache::save_cache(app.scope.as_str(), &app.project_cache);
        }
        Event::IssueFetched(iid, Err(err)) => {
            app.show_error(format!("Failed to fetch issue #{iid}: {err}"));
        }
        Event::MrFetched(iid, Ok(mr)) => {
            let project = mr.project_path.clone();
            let is_listed = app
                .mrs
                .items
                .iter()
                .any(|m| m.iid == iid && app.is_listed_in(&m.project_path, Some(&project)));
            if !is_listed {
                app.mrs.items.push(*mr);
                app.apply_pr_stacks();
                app.update_filter_selection();
            }
            app.focus_mr(Some(&project), iid);
            crate::handlers::tabs::maybe_fetch_mr_related_issues(app, tx);
            app.project_cache.data.mrs = app.mrs.items.clone();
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
            app.complete_loading_tab(app::Tab::Pipelines, "Success");
            app.loaded_tabs.insert(app::Tab::Pipelines);
            app.refreshed_tabs.insert(app::Tab::Pipelines);
            app.stale_tabs.remove(&app::Tab::Pipelines);
            app.drop_jobs_of_changed_pipelines(&pipelines);
            if app.nav_depth() > 0 {
                // Inside a descent the visible list belongs to a child
                // level. A freshly fetched top-level list belongs to
                // the outermost frame, so it lands there and shows up
                // when the user ascends back out.
                app.replace_root_level(pipelines);
            } else {
                app.pipelines.items = pipelines;
                if let Some(pipe_id) = app.pending_pipeline_select.take()
                    && let Some(idx) = app.pipelines.items.iter().position(|p| p.id() == pipe_id)
                {
                    app.pipelines.state.select(Some(idx));
                }
            }
            app.update_filter_selection();
            let new_ids: std::collections::HashSet<u64> =
                app.pipelines.items.iter().map(|p| p.id()).collect();
            app.pipeline_jobs.retain(|id, _| new_ids.contains(id));
            app.fetching_pipelines.clear();
            app.project_cache.data.pipelines = app.pipelines.items.clone();
            app.project_cache.data.set_pipeline_jobs(&app.pipeline_jobs);
            crate::utils::cache::save_cache(app.scope.as_str(), &app.project_cache);
        }
        Event::TodosFetched { show_read, .. } if show_read != app.shows_read_todos() => {}
        Event::TodosFetched { notifications, .. } => {
            app.complete_loading_tab(app::Tab::Todos, "Success");
            app.loaded_tabs.insert(app::Tab::Todos);
            app.refreshed_tabs.insert(app::Tab::Todos);
            app.stale_tabs.remove(&app::Tab::Todos);
            app.set_todos(notifications);
            app.update_filter_selection();
            app.project_cache.data.todos = app.todos.items.clone();
            crate::utils::cache::save_cache(app.scope.as_str(), &app.project_cache);
        }
        Event::TodoChanged(change, Ok(())) => {
            app.apply_todo_change(&change);
            app.project_cache.data.todos = app.todos.items.clone();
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
            app.complete_loading_tab(app::Tab::Runners, "Success");
            app.loaded_tabs.insert(app::Tab::Runners);
            app.refreshed_tabs.insert(app::Tab::Runners);
            app.stale_tabs.remove(&app::Tab::Runners);
            app.runners.set_items(runners);
            app.update_filter_selection();
            app.project_cache.data.runners = app.runners.items().to_vec();
            crate::utils::cache::save_cache(app.scope.as_str(), &app.project_cache);
        }
        Event::ReleasesFetched(releases) => {
            app.complete_loading_tab(app::Tab::Releases, "Success");
            app.loaded_tabs.insert(app::Tab::Releases);
            app.refreshed_tabs.insert(app::Tab::Releases);
            app.stale_tabs.remove(&app::Tab::Releases);
            app.releases.set_items(releases);
            app.update_filter_selection();
            app.project_cache.data.releases = app.releases.items().to_vec();
            crate::utils::cache::save_cache(app.scope.as_str(), &app.project_cache);
        }
        Event::MilestonesFetched(milestones) => {
            app.complete_loading_tab(app::Tab::Milestones, "Success");
            app.loaded_tabs.insert(app::Tab::Milestones);
            app.refreshed_tabs.insert(app::Tab::Milestones);
            app.stale_tabs.remove(&app::Tab::Milestones);
            app.milestones.items = milestones;
            app.update_filter_selection();
            app.project_cache.data.milestones = app.milestones.items.clone();
            let listed_iids: std::collections::HashSet<u64> =
                app.milestones.items.iter().map(|m| m.iid).collect();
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
            crate::utils::cache::save_cache(app.scope.as_str(), &app.project_cache);

            if app.scope.is_repository() {
                let client = app.gitlab_client.clone();
                let tx = app.scoped_sender(tx.clone());
                let repo_path = app.scope.as_str().to_string();
                let milestones = app.milestones.items.clone();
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
                                        .send(Event::MilestoneIssuesFetched(m.iid, issues))
                                        .is_err()
                                    {
                                        break;
                                    }
                                }
                                Err(e) => {
                                    let _ = tx.send(Event::CommandCompleted(
                                        app::Tab::Milestones,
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
        Event::MilestoneIssuesFetched(iid, issues) => {
            let total = issues.len();
            let closed = issues.iter().filter(|i| i.state == "closed").count();
            app.milestone_progress_cache.insert(iid, (closed, total));
            app.milestone_issues_cache.insert(iid, issues.clone());
            if app.selected_milestone_iid == Some(iid) {
                app.selected_milestone_issues = Some(issues.clone());
            }
            app.project_cache.data.milestone_issues.insert(iid, issues);
            crate::utils::cache::save_cache(app.scope.as_str(), &app.project_cache);
        }
        Event::MilestoneUpdated | Event::MilestoneClosed | Event::MilestoneReopened => {
            app.project_cache.data.milestones = app.milestones.items.clone();
            crate::utils::cache::save_cache(app.scope.as_str(), &app.project_cache);
        }
        Event::MilestoneDeleted => {
            app.complete_loading_tab(app::Tab::Milestones, "Success");
            if let Some((project_path, iid)) = app.pending_delete_milestone.take() {
                if let Some(pos) = app.milestone_index(&project_path, iid) {
                    app.milestones.items.remove(pos);
                }
                app.milestone_issues_cache.remove(&iid);
                app.project_cache.data.milestone_issues.remove(&iid);
                if app.selected_milestone_iid == Some(iid) {
                    app.selected_milestone_iid = None;
                    app.selected_milestone_issues = None;
                }
            }
            app.rebuild_milestone_progress_cache();
            app.project_cache.data.milestones = app.milestones.items.clone();
            crate::utils::cache::save_cache(app.scope.as_str(), &app.project_cache);
        }
        Event::ReleaseUpdated => {
            app.project_cache.data.releases = app.releases.items().to_vec();
            crate::utils::cache::save_cache(app.scope.as_str(), &app.project_cache);
        }
        Event::ReleaseDeleted => {
            app.complete_loading_tab(app::Tab::Releases, "Success");
            if let Some((project, tag)) = app.pending_delete_release.take() {
                app.releases
                    .retain(|r| r.tag_name != tag || r.project_or(&app.scope) != project);
            }
            app.project_cache.data.releases = app.releases.items().to_vec();
            crate::utils::cache::save_cache(app.scope.as_str(), &app.project_cache);
        }
        Event::IssueDeleted => {
            app.complete_loading_tab(app::Tab::Issues, "Success");
            app.issues.items.clear();
            app.milestone_progress_cache.clear();
            if let Some(client) = app.gitlab_client.clone() {
                if !app.loading_tabs.contains(&app::Tab::Issues) {
                    app.start_loading_tab(app::Tab::Issues);
                }
                spawn_refresh_active_tab(
                    fx,
                    &client.muted(),
                    &app.scope,
                    app.requested_state_queries(),
                    app::Tab::Issues,
                    app.scoped_sender(tx.clone()),
                );
            }
        }
        Event::MrDeleted => {
            app.complete_loading_tab(app::Tab::MergeRequests, "Success");
            app.mrs.items.clear();
            if let Some(client) = app.gitlab_client.clone() {
                if !app.loading_tabs.contains(&app::Tab::MergeRequests) {
                    app.start_loading_tab(app::Tab::MergeRequests);
                }
                spawn_refresh_active_tab(
                    fx,
                    &client.muted(),
                    &app.scope,
                    app.requested_state_queries(),
                    app::Tab::MergeRequests,
                    app.scoped_sender(tx.clone()),
                );
            }
        }
        Event::BranchesFetched(branches) => {
            app.complete_loading_tab(app::Tab::Branches, "Success");
            app.loaded_tabs.insert(app::Tab::Branches);
            app.refreshed_tabs.insert(app::Tab::Branches);
            app.stale_tabs.remove(&app::Tab::Branches);
            app.branches.set_items(branches);
            app.update_filter_selection();
            app.project_cache.data.branches = app.branches.items().to_vec();
            crate::utils::cache::save_cache(app.scope.as_str(), &app.project_cache);
        }
        Event::EnvironmentsFetched(envs) => {
            app.complete_loading_tab(app::Tab::Environments, "Success");
            app.loaded_tabs.insert(app::Tab::Environments);
            app.refreshed_tabs.insert(app::Tab::Environments);
            app.stale_tabs.remove(&app::Tab::Environments);
            app.environments.set_items(envs);
            app.update_filter_selection();
            app.project_cache
                .data
                .set_environments(app.environments.items());
            crate::utils::cache::save_cache(app.scope.as_str(), &app.project_cache);
        }
        Event::DashboardRefreshed => {
            app.complete_loading_tab(app::Tab::Dashboard, "Success");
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
            if let Some(issue) = app.issues.items.iter_mut().find(|i| i.iid == issue_iid) {
                issue.related_mrs = Some(new_state);
                crate::fetch::sync_linked_references(&mut app.issues.items, &mut app.mrs.items);
                app.project_cache.data.issues = app.issues.items.clone();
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
            if let Some(mr) = app.mrs.items.iter_mut().find(|m| m.iid == mr_iid) {
                mr.related_issues = Some(new_state);
                crate::fetch::sync_linked_references(&mut app.issues.items, &mut app.mrs.items);
                app.project_cache.data.mrs = app.mrs.items.clone();
                crate::utils::cache::save_cache(app.scope.as_str(), &app.project_cache);
            }
        }
        Event::FetchFailed(tab, err_msg) => {
            // Read before `complete_loading_tab` forgets the previous failure.
            let is_on_a_card = app.dashboard_card_shows_failure(tab, &err_msg);
            app.complete_loading_tab(tab, &format!("Failed: {err_msg}"));
            if app.has_rows(tab) {
                app.stale_tabs.insert(tab, app::StaleData::RefreshFailed);
            } else {
                app.fetch_failures.insert(tab, err_msg.clone());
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
            let reopened = app.diff_view().is_none_or(|v| v.mr_iid != mr_iid);
            let (server_state, viewed_error) = match viewed_files {
                Some(Ok(server_state)) => (Some(*server_state), None),
                Some(Err(err)) => (None, Some(err)),
                None => (None, None),
            };
            diff_view.restore_review_state(
                &app.review_marks_for_mr(&diff_view.project_path, mr_iid),
                server_state,
                app.hide_reviewed_files,
            );
            app.reload_viewed_sync(&mut diff_view, fetched_at);
            app.store_review_marks(&diff_view.project_path, mr_iid, diff_view.review_marks());
            let changed = diff_view.changed_since_review.len();
            if reopened && changed > 0 {
                app.show_notice(format!(
                    "{changed} reviewed file(s) changed since you reviewed them"
                ));
            }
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
                refetch_after_mutation(app, app::Tab::MergeRequests, tx, fx);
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
        Event::Notice(msg) => {
            app.show_notice(msg);
        }
        Event::PipelineStatusRevert {
            pipeline_id,
            status,
        } => {
            if let Some(pipeline) = app
                .pipelines
                .items
                .iter_mut()
                .find(|p| p.id() == pipeline_id)
            {
                pipeline.status = status;
            }
        }
        Event::JobStatusRevert { job_id, status } => {
            app.jobs.update(&job_id, |job| job.status = status);
        }
        Event::Mouse(mouse_event) => {
            handlers::mouse::handle_mouse_event(app, &mouse_event, tx, fx);
        }
        _ => {}
    }
}

/// Refetches `tab`, and the open diff, which a successful mutation may have
/// changed.
fn refetch_after_mutation(
    app: &mut App,
    tab: app::Tab,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) {
    if let Some(client) = app.gitlab_client.clone() {
        app.start_loading_tab(tab);
        spawn_refresh_active_tab(
            fx,
            &client.muted(),
            &app.scope,
            app.requested_state_queries(),
            tab,
            app.scoped_sender(tx.clone()),
        );
    }
    let (Some((project_context, mr_iid)), Some(client)) = (
        app.diff_view().map(|d| (d.project_path.clone(), d.mr_iid)),
        app.gitlab_client.clone(),
    ) else {
        return;
    };
    let sync_viewed = app.syncs_viewed_files();
    let fetched_at = app.viewed_settles;
    let tx = app.scoped_sender(tx.clone());
    fx.spawn(async move {
        if let Ok((diff_view, comments, viewed_files)) =
            crate::fetch::fetch_diff_view(&client, &project_context, mr_iid, sync_viewed).await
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

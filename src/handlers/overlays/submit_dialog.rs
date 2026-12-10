use crate::app::{App, ConfirmAction, DialogChoice, MergeChoices, SubmitDialog};
use crate::effect::{EditPurpose, Effects, ForegroundJob};
use crate::event::{CommandOutcome, Event};
use crate::form::FormAction;
use crate::handlers::tabs::{
    OptimisticTable, flip_job_statuses, flip_pipeline_statuses, run_optimistic_mutation,
    spawn_cancel_jobs,
};
use crate::keybinding::KeyPress;
use tokio::sync::mpsc::UnboundedSender;

/// Reached only if `merge_blocker` let Submit through without a picked
/// method, which the dialog has already been popped for.
const NO_MERGE_METHOD: &str = "No merge method is picked";

pub fn handle_submit_dialog(
    app: &mut App,
    key_event: &KeyPress,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) -> bool {
    if app.submit_dialog().is_none() {
        return false;
    }
    let resolved = app
        .config
        .keybindings
        .resolve(crate::keymap::KeyContext::Dialog, key_event);

    let Some(dialog) = app.submit_dialog_mut() else {
        return false;
    };
    if dialog.form.is_editing() {
        let action = dialog.form.handle_key(key_event);
        apply_form_action(app, action, tx, fx);
        return true;
    }

    let action = match resolved {
        Some(action) => dialog.form.handle_action(action),
        None => dialog.form.handle_unbound_key(key_event),
    };
    apply_form_action(app, action, tx, fx);
    true
}

/// Clicks on the open dialog's rows and buttons, at the places its last draw
/// recorded.
pub fn click_submit_dialog(
    app: &mut App,
    row: u16,
    col: u16,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) {
    let Some(dialog) = app.submit_dialog_mut() else {
        return;
    };
    let action = dialog.form.click_at(col, row);
    apply_form_action(app, action, tx, fx);
}

/// Every outcome but a button press or Cancel keeps the dialog open, and so
/// does Submit while the merge has no method to merge with.
fn apply_form_action(
    app: &mut App,
    action: FormAction,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) {
    match action {
        FormAction::None => {}
        FormAction::OpenEditor { path, text } => fx.suspend(ForegroundJob::Edit {
            text,
            file_suffix: ".txt".to_string(),
            purpose: EditPurpose::DialogField { path },
        }),
        FormAction::Cancel => {
            app.pop_submit_dialog();
        }
        FormAction::Activate(button) => {
            if button == SubmitDialog::SUBMIT_BUTTON_INDEX
                && let Some(blocker) = app.submit_dialog().and_then(SubmitDialog::merge_blocker)
            {
                app.show_error(blocker);
                return;
            }
            let Some(dialog) = app.pop_submit_dialog() else {
                return;
            };
            if button == SubmitDialog::SUBMIT_BUTTON_INDEX {
                let merge = dialog.merge_choices();
                run_submit_action(
                    app,
                    dialog.action,
                    dialog.project_path,
                    merge,
                    tx.clone(),
                    fx,
                );
            } else if let Some(choice) = dialog.choice_at(button) {
                run_dialog_choice(app, &dialog.action, &dialog.project_path, choice);
            }
        }
    }
}

fn run_dialog_choice(
    app: &mut App,
    action: &ConfirmAction,
    project_path: &str,
    choice: DialogChoice,
) {
    let ConfirmAction::SubmitReview(mr_iid) = *action else {
        return;
    };
    match choice {
        DialogChoice::KeepDrafts => {
            let notice = app.kept_drafts_notice();
            // The project cache already holds them, and opening this diff
            // again restores them from there.
            app.draft_comments.clear();
            app.stale_draft_comments.clear();
            app.show_notice(notice);
        }
        DialogChoice::DiscardDrafts => {
            let drafts = app.all_drafts_phrase();
            app.draft_comments.clear();
            app.stale_draft_comments.clear();
            app.persist_draft_comments(project_path, mr_iid);
            app.in_review_mode = false;
            app.show_notice(format!("Discarded {drafts}"));
        }
    }
    app.close_diff_view();
}

/// One MR of a bulk merge, captured before its row leaves the list.
struct BulkMergeItem {
    project: String,
    iid: u64,
    /// The head commit the merge must find.
    sha: Option<String>,
    squashes_every_merge: bool,
}

/// Whether `project` squashes whatever merge method it is asked for, which
/// decides whether its merges leave the MR's own squash flag alone.
fn squashes_every_merge(app: &App, project: &str) -> bool {
    app.merge_methods
        .get(project)
        .is_some_and(crate::domain::mr::MergeMethods::squashes_every_merge)
}

/// The PRs among `items` that sit in a stack, as (project path, number),
/// which only the stack merge can merge. A failed lookup leaves a project's
/// PRs to the plain merge, whose error then names the problem.
async fn stacked_prs(
    client: &crate::domain::client::GitlabClient,
    items: &[BulkMergeItem],
) -> std::collections::HashSet<(String, u64)> {
    let mut by_project: std::collections::HashMap<&str, Vec<u64>> =
        std::collections::HashMap::new();
    for item in items {
        by_project.entry(&item.project).or_default().push(item.iid);
    }
    let mut stacked = std::collections::HashSet::new();
    for (project, iids) in by_project {
        if let Ok(stacks) = client.list_pr_stack_summaries(project, &iids).await {
            stacked.extend(stacks.into_keys().map(|iid| (project.to_string(), iid)));
        }
    }
    stacked
}

/// Runs the dialog's action against its `project_path`, the project the
/// dialog was opened for, never one re-resolved from the iid. `merge` is
/// `None` for actions that do not merge.
fn run_submit_action(
    app: &mut App,
    confirm_action: crate::app::ConfirmAction,
    project_path: String,
    merge: Option<MergeChoices>,
    tx: UnboundedSender<Event>,
    fx: &mut Effects,
) {
    match confirm_action {
        crate::app::ConfirmAction::DeleteMilestone(milestone) => {
            app.pending_delete_milestone = Some((project_path.clone(), milestone.iid));
            let client = app.gitlab_client.clone().unwrap();
            fx.spawn(async move {
                let res =
                    crate::domain::milestones::delete_milestone(&client, &project_path, &milestone)
                        .await;
                match res {
                    Ok(_) => {
                        let _ = tx.send(Event::CommandCompleted(
                            crate::tab::Tab::Milestones,
                            Ok(CommandOutcome::Mutated),
                        ));
                        let _ = tx.send(Event::MilestoneDeleted);
                    }
                    Err(e) => {
                        let _ = tx.send(Event::CommandCompleted(
                            crate::tab::Tab::Milestones,
                            Err(e.to_string()),
                        ));
                    }
                }
            });
        }
        crate::app::ConfirmAction::CloseMilestone(milestone) => {
            if let Some(key) = app.milestone_key(&project_path, milestone.iid) {
                app.milestones
                    .update(&key, |listed| listed.state = "closed".to_string());
            }
            app.project_cache.data.milestones = app.milestones.items().to_vec();
            let client = app.gitlab_client.clone().unwrap();
            let tx2 = tx.clone();
            fx.spawn(async move {
                let res = crate::domain::milestones::update_milestone_state(
                    &client,
                    &project_path,
                    &milestone,
                    true,
                )
                .await;
                match res {
                    Ok(_) => {
                        let _ = tx2.send(Event::MilestoneClosed);
                    }
                    Err(e) => {
                        let _ = tx2.send(Event::CommandCompleted(
                            crate::tab::Tab::Milestones,
                            Err(e.to_string()),
                        ));
                    }
                }
            });
        }
        crate::app::ConfirmAction::ReopenMilestone(milestone) => {
            if let Some(key) = app.milestone_key(&project_path, milestone.iid) {
                app.milestones
                    .update(&key, |listed| listed.state = "active".to_string());
            }
            app.project_cache.data.milestones = app.milestones.items().to_vec();
            let client = app.gitlab_client.clone().unwrap();
            let tx2 = tx.clone();
            fx.spawn(async move {
                let res = crate::domain::milestones::update_milestone_state(
                    &client,
                    &project_path,
                    &milestone,
                    false,
                )
                .await;
                match res {
                    Ok(_) => {
                        let _ = tx2.send(Event::MilestoneReopened);
                    }
                    Err(e) => {
                        let _ = tx2.send(Event::CommandCompleted(
                            crate::tab::Tab::Milestones,
                            Err(e.to_string()),
                        ));
                    }
                }
            });
        }
        crate::app::ConfirmAction::DeleteRelease(tag_name) => {
            app.pending_delete_release = Some((project_path.clone(), tag_name.clone()));
            let client = app.gitlab_client.clone().unwrap();
            fx.spawn(async move {
                let res =
                    crate::domain::releases::delete_release(&client, &project_path, &tag_name)
                        .await;
                match res {
                    Ok(_) => {
                        let _ = tx.send(Event::CommandCompleted(
                            crate::tab::Tab::Releases,
                            Ok(CommandOutcome::Mutated),
                        ));
                        let _ = tx.send(Event::ReleaseDeleted);
                    }
                    Err(e) => {
                        let _ = tx.send(Event::CommandCompleted(
                            crate::tab::Tab::Releases,
                            Err(e.to_string()),
                        ));
                    }
                }
            });
        }
        crate::app::ConfirmAction::DeleteBranch(branch_name) => {
            app.selected_branches.remove(&branch_name);
            app.branches.retain(|b| b.name != branch_name);
            let client = app.gitlab_client.clone().unwrap();
            fx.spawn(async move {
                let res =
                    crate::domain::branches::delete_branch(&client, &project_path, &branch_name)
                        .await;
                match res {
                    Ok(_) => {
                        let _ = tx.send(Event::CommandCompleted(
                            crate::tab::Tab::Branches,
                            Ok(CommandOutcome::Mutated),
                        ));
                    }
                    Err(e) => {
                        let _ = tx.send(Event::CommandCompleted(
                            crate::tab::Tab::Branches,
                            Ok(CommandOutcome::Mutated),
                        ));
                        let _ = tx.send(Event::CommandCompleted(
                            crate::tab::Tab::Branches,
                            Err(format!("Failed to delete branch: {e}")),
                        ));
                    }
                }
            });
        }
        crate::app::ConfirmAction::BulkDeleteBranches(branch_names) => {
            app.selected_branches.clear();
            app.branches.retain(|b| !branch_names.contains(&b.name));
            let Some(client) = app.gitlab_client.clone() else {
                return;
            };
            fx.spawn(async move {
                let mut errors = Vec::new();
                for (i, branch_name) in branch_names.iter().enumerate() {
                    if i > 0 {
                        crate::backend::rate_limit::pace_bulk_operation().await;
                    }
                    if let Err(e) =
                        crate::domain::branches::delete_branch(&client, &project_path, branch_name)
                            .await
                    {
                        errors.push(format!("{branch_name}: {e}"));
                    }
                }
                let _ = tx.send(Event::CommandCompleted(
                    crate::tab::Tab::Branches,
                    Ok(CommandOutcome::Mutated),
                ));
                if !errors.is_empty() {
                    let _ = tx.send(Event::CommandCompleted(
                        crate::tab::Tab::Branches,
                        Err(format!("Failed to delete branches: {}", errors.join("; "))),
                    ));
                }
            });
        }
        crate::app::ConfirmAction::CloseIssue(iid) => {
            if let Some(key) = app.issue_key(&project_path, iid) {
                app.issues
                    .retain(|issue| !crate::ui::list_tab::Row::has_key(issue, &key));
            }
            app.update_filter_selection();
            let Some(client) = app.gitlab_client.clone() else {
                return;
            };
            let tx2 = tx.clone();
            fx.spawn(async move {
                let result = client.close_issue(&project_path, iid).await;
                let _ = tx2.send(Event::CommandCompleted(
                    crate::tab::Tab::Issues,
                    CommandOutcome::mutation(result),
                ));
            });
        }
        crate::app::ConfirmAction::DeleteIssue(iid) => {
            let client = app.gitlab_client.clone().unwrap();
            fx.spawn(async move {
                let res = client.delete_issue(&project_path, iid).await;
                match res {
                    Ok(_) => {
                        let _ = tx.send(Event::CommandCompleted(
                            crate::tab::Tab::Issues,
                            Ok(CommandOutcome::Mutated),
                        ));
                        let _ = tx.send(Event::IssueDeleted);
                    }
                    Err(e) => {
                        let _ = tx.send(Event::CommandCompleted(
                            crate::tab::Tab::Issues,
                            Err(format!("Failed to delete issue: {e}")),
                        ));
                    }
                }
            });
        }
        crate::app::ConfirmAction::ReopenIssue(iid) => {
            if let Some(key) = app.issue_key(&project_path, iid) {
                app.issues
                    .update(&key, |issue| issue.state = "opened".to_string());
            }
            let Some(client) = app.gitlab_client.clone() else {
                return;
            };
            let tx2 = tx.clone();
            fx.spawn(async move {
                let result = client.reopen_issue(&project_path, iid).await;
                let _ = tx2.send(Event::CommandCompleted(
                    crate::tab::Tab::Issues,
                    CommandOutcome::mutation(result),
                ));
            });
        }
        crate::app::ConfirmAction::CloseMr(iid) => {
            if let Some(key) = app
                .listed_mr(&project_path, iid)
                .map(crate::ui::list_tab::Row::key)
            {
                app.mrs
                    .retain(|mr| !crate::ui::list_tab::Row::has_key(mr, &key));
            }
            app.update_filter_selection();
            let Some(client) = app.gitlab_client.clone() else {
                return;
            };
            let tx2 = tx.clone();
            fx.spawn(async move {
                let result = client.close_mr(&project_path, iid).await;
                let _ = tx2.send(Event::CommandCompleted(
                    crate::tab::Tab::MergeRequests,
                    CommandOutcome::mutation(result),
                ));
            });
        }
        crate::app::ConfirmAction::DeleteMr(iid) => {
            let client = app.gitlab_client.clone().unwrap();
            fx.spawn(async move {
                let res = client.delete_mr(&project_path, iid).await;
                match res {
                    Ok(_) => {
                        let _ = tx.send(Event::CommandCompleted(
                            crate::tab::Tab::MergeRequests,
                            Ok(CommandOutcome::Mutated),
                        ));
                        let _ = tx.send(Event::MrDeleted);
                    }
                    Err(e) => {
                        let _ = tx.send(Event::CommandCompleted(
                            crate::tab::Tab::MergeRequests,
                            Err(format!("Failed to delete merge request: {e}")),
                        ));
                    }
                }
            });
        }
        crate::app::ConfirmAction::ReopenMr(iid) => {
            if let Some(key) = app
                .listed_mr(&project_path, iid)
                .map(crate::ui::list_tab::Row::key)
            {
                app.mrs.update(&key, |mr| mr.state = "opened".to_string());
            }
            let Some(client) = app.gitlab_client.clone() else {
                return;
            };
            let tx2 = tx.clone();
            fx.spawn(async move {
                let result = client.reopen_mr(&project_path, iid).await;
                let _ = tx2.send(Event::CommandCompleted(
                    crate::tab::Tab::MergeRequests,
                    CommandOutcome::mutation(result),
                ));
            });
        }
        crate::app::ConfirmAction::MergeMr(iid) => {
            let Some(merge) = merge else {
                app.show_error(NO_MERGE_METHOD.to_string());
                return;
            };
            // Capture the source-branch head SHA before removing the row so
            // `glab mr merge --sha=<sha>` can satisfy GitLab 19.2+ merge
            // requirements (#470). Pre-19.2 instances ignore it; GitHub's
            // `GhBackend::merge_mr` also ignores it.
            let listed = app
                .listed_mr(&project_path, iid)
                .map(|mr| (crate::ui::list_tab::Row::key(mr), mr.sha.clone()));
            let mr_sha = listed.and_then(|(key, sha)| {
                app.mrs
                    .retain(|mr| !crate::ui::list_tab::Row::has_key(mr, &key));
                sha
            });
            app.update_filter_selection();
            let squashes_every_merge = squashes_every_merge(app, &project_path);
            let Some(client) = app.gitlab_client.clone() else {
                return;
            };
            let tx2 = tx.clone();
            fx.spawn(async move {
                let options = merge.options(mr_sha.as_deref(), squashes_every_merge);
                let result = client.merge_mr(&project_path, iid, &options).await;
                let _ = tx2.send(Event::CommandCompleted(
                    crate::tab::Tab::MergeRequests,
                    result
                        .map_err(|e| {
                            // Strip the verbose glab prefix so the toast stays readable.
                            e.to_string()
                                .trim_start_matches("glab command failed: ")
                                .lines()
                                .next()
                                .unwrap_or("merge failed")
                                .to_string()
                        })
                        .map(|()| CommandOutcome::Mutated),
                ));
            });
        }
        crate::app::ConfirmAction::MergeStack(pr_number) => {
            let Some(MergeChoices { method, .. }) = merge else {
                app.show_error(NO_MERGE_METHOD.to_string());
                return;
            };
            let merged: Vec<u64> = match app.pr_stack(&project_path, pr_number) {
                Some(crate::domain::mr::StackLookup::Full(stack)) => {
                    stack.downstack_open_entries().map(|e| e.number).collect()
                }
                _ => vec![pr_number],
            };
            app.mrs.retain(|m| !merged.contains(&m.iid));
            app.update_filter_selection();
            let Some(client) = app.gitlab_client.clone() else {
                return;
            };
            fx.spawn(async move {
                let result = client
                    .merge_pr_stack(&project_path, pr_number, method)
                    .await;
                let _ = tx.send(Event::CommandCompleted(
                    crate::tab::Tab::MergeRequests,
                    CommandOutcome::mutation(result),
                ));
            });
        }
        crate::app::ConfirmAction::BulkMergeMrs(items) => {
            let Some(merge) = merge else {
                app.show_error(NO_MERGE_METHOD.to_string());
                return;
            };
            // Snapshot each MR's head SHA before removing the rows so the
            // async merge loop can forward `--sha` to GitLab 19.2+ (#470).
            let mut merge_items: Vec<BulkMergeItem> = Vec::with_capacity(items.len());
            for (project_path, mr_iid) in &items {
                let sha = app
                    .mrs
                    .items()
                    .iter()
                    .find(|m| {
                        m.iid == *mr_iid
                            && (project_path.is_empty() || m.project_path == *project_path)
                    })
                    .and_then(|m| m.sha.clone());
                let project = app.scope.project_of(project_path).to_string();
                merge_items.push(BulkMergeItem {
                    squashes_every_merge: squashes_every_merge(app, &project),
                    project,
                    iid: *mr_iid,
                    sha,
                });
                if let Some(key) = app
                    .mrs
                    .items()
                    .iter()
                    .find(|m| {
                        m.iid == *mr_iid
                            && (project_path.is_empty() || m.project_path == *project_path)
                    })
                    .map(crate::ui::list_tab::Row::key)
                {
                    app.mrs
                        .retain(|mr| !crate::ui::list_tab::Row::has_key(mr, &key));
                }
            }
            app.update_filter_selection();
            let Some(client) = app.gitlab_client.clone() else {
                return;
            };
            let tx2 = tx.clone();
            let total = items.len();
            fx.spawn(async move {
                let stacked = stacked_prs(&client, &merge_items).await;
                let mut failures: Vec<(u64, String)> = Vec::new();
                for (i, item) in merge_items.into_iter().enumerate() {
                    if i > 0 {
                        crate::backend::rate_limit::pace_bulk_operation().await;
                    }
                    let result = if stacked.contains(&(item.project.clone(), item.iid)) {
                        client
                            .merge_pr_stack(&item.project, item.iid, merge.method)
                            .await
                    } else {
                        let options = merge.options(item.sha.as_deref(), item.squashes_every_merge);
                        client.merge_mr(&item.project, item.iid, &options).await
                    };
                    if let Err(e) = result {
                        failures.push((item.iid, e.to_string()));
                    }
                }
                let _ = tx2.send(Event::CommandCompleted(
                    crate::tab::Tab::MergeRequests,
                    if failures.is_empty() {
                        Ok(CommandOutcome::Mutated)
                    } else {
                        let succeeded = total - failures.len();
                        // Build a concise summary: "2/5 merged. Failed: #12: ..., #34: ..."
                        // Truncate individual error messages so the toast stays readable.
                        let detail: Vec<String> = failures
                            .iter()
                            .map(|(iid, err)| {
                                // Trim the verbose glab prefix from error strings.
                                let trimmed = err
                                    .trim_start_matches("glab command failed: ")
                                    .lines()
                                    .next()
                                    .unwrap_or(err.as_str());
                                format!("#{iid}: {trimmed}")
                            })
                            .collect();
                        Err(format!(
                            "{succeeded}/{total} merged. {} failed: {}",
                            failures.len(),
                            detail.join(", ")
                        ))
                    },
                ));
            });
        }
        crate::app::ConfirmAction::RevokeMr(iid) => {
            let Some(client) = app.gitlab_client.clone() else {
                return;
            };
            let tx2 = tx.clone();
            fx.spawn(async move {
                let result = client.revoke_mr(&project_path, iid).await;
                let _ = tx2.send(Event::CommandCompleted(
                    crate::tab::Tab::MergeRequests,
                    CommandOutcome::mutation(result),
                ));
            });
        }
        crate::app::ConfirmAction::RebaseMr(iid) => {
            let Some(client) = app.gitlab_client.clone() else {
                return;
            };
            let tx2 = tx.clone();
            fx.spawn(async move {
                let result = client.rebase_mr(&project_path, iid).await;
                let _ = tx2.send(Event::CommandCompleted(
                    crate::tab::Tab::MergeRequests,
                    CommandOutcome::mutation(result),
                ));
            });
        }
        crate::app::ConfirmAction::SubmitReview(mr_iid) => {
            crate::handlers::review_submit::open(app, mr_iid, project_path);
        }
        crate::app::ConfirmAction::MarkAllTodosRead => {
            crate::handlers::todos::mark_all_read(app, &tx, fx);
        }
        crate::app::ConfirmAction::DeleteFilterPreset { tab, name } => {
            app.delete_filter_preset(tab, &name);
        }
        crate::app::ConfirmAction::RerunCommand(invocation) => {
            crate::handlers::terminal::rerun(app, invocation, tx, fx);
        }
        crate::app::ConfirmAction::CancelPipeline(pipeline_id) => {
            let Some(client) = app.gitlab_client.clone() else {
                return;
            };
            let rows = flip_pipeline_statuses(app, &[pipeline_id], "canceled");
            let tab = app.active_tab;
            let tx = app.scoped_sender(tx);
            fx.spawn(async move {
                run_optimistic_mutation(
                    OptimisticTable::Pipelines,
                    "cancel pipeline",
                    rows,
                    &tx,
                    |id| client.cancel_pipeline(&project_path, id),
                )
                .await;
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                let _ = tx.send(Event::RefreshAfterMutation(tab));
            });
        }
        crate::app::ConfirmAction::CancelJobs {
            pipeline_id,
            job_ids,
        } => {
            let Some(client) = app.gitlab_client.clone() else {
                return;
            };
            let rows = flip_job_statuses(app, &job_ids, "canceled");
            app.selected_jobs.clear();
            app.clear_info_notices();
            let request = app.begin_jobs_request();
            spawn_cancel_jobs(
                client,
                app.scoped_sender(tx.clone()),
                project_path,
                pipeline_id,
                request,
                rows,
                fx,
            );
        }
        crate::app::ConfirmAction::DeleteCaches(caches) => {
            let Some(client) = app.gitlab_client.clone() else {
                return;
            };
            let deleted: std::collections::HashSet<u64> =
                caches.iter().map(|cache| cache.id).collect();
            app.selected_caches.clear();
            app.ci_caches.retain(|cache| !deleted.contains(&cache.id));
            app.update_filter_selection();
            let tx = app.scoped_sender(tx);
            fx.spawn(async move {
                let mut errors = Vec::new();
                let mut freed_bytes = 0;
                let mut deleted_count = 0;
                for (i, cache) in caches.iter().enumerate() {
                    if i > 0 {
                        crate::backend::rate_limit::pace_bulk_operation().await;
                    }
                    match crate::domain::ci_caches::delete_cache(&client, &project_path, cache.id)
                        .await
                    {
                        Ok(()) => {
                            freed_bytes += cache.size_in_bytes;
                            deleted_count += 1;
                        }
                        Err(e) => errors.push(format!("{}: {e}", cache.key)),
                    }
                }
                let _ = tx.send_unscoped(Event::CommandCompleted(
                    crate::tab::Tab::Cache,
                    Ok(CommandOutcome::Mutated),
                ));
                if deleted_count > 0 {
                    let noun = if deleted_count == 1 {
                        "cache"
                    } else {
                        "caches"
                    };
                    let _ = tx.send_unscoped(Event::Notice(format!(
                        "Deleted {deleted_count} {noun}, freed {}",
                        crate::domain::ci_caches::format_bytes(freed_bytes)
                    )));
                }
                if !errors.is_empty() {
                    let _ = tx.send_unscoped(Event::CommandCompleted(
                        crate::tab::Tab::Cache,
                        Err(format!("Failed to delete caches: {}", errors.join(", "))),
                    ));
                }
            });
        }
        crate::app::ConfirmAction::ClearRunnerCaches => {
            let Some(client) = app.gitlab_client.clone() else {
                return;
            };
            let tx = app.scoped_sender(tx);
            fx.spawn(async move {
                let result = crate::domain::ci_caches::clear_runner_caches(&client, &project_path)
                    .await
                    .map_err(|e| format!("Failed to clear runner caches: {e}"))
                    .map(|()| CommandOutcome::Mutated);
                let is_cleared = result.is_ok();
                let _ = tx.send_unscoped(Event::CommandCompleted(crate::tab::Tab::Cache, result));
                if is_cleared {
                    let _ =
                        tx.send_unscoped(Event::Notice("Cleared the runner caches".to_string()));
                }
            });
        }
        crate::app::ConfirmAction::StopEnvironment(environment) => {
            let Some(client) = app.gitlab_client.clone() else {
                return;
            };
            let tx = app.scoped_sender(tx);
            fx.spawn(async move {
                let result = crate::domain::deployments::stop_environment(
                    &client,
                    &project_path,
                    &environment,
                )
                .await;
                let _ = tx.send(Event::CommandCompleted(
                    crate::tab::Tab::Environments,
                    result
                        .map_err(|e| {
                            format!("Failed to stop environment {}: {e}", environment.name)
                        })
                        .map(|()| CommandOutcome::Mutated),
                ));
            });
        }
        crate::app::ConfirmAction::RollbackDeployment {
            environment,
            deployment,
        } => {
            let Some(client) = app.gitlab_client.clone() else {
                return;
            };
            let scope = app.scope.clone();
            let tx = app.scoped_sender(tx);
            fx.spawn(async move {
                let result = crate::domain::deployments::rollback_deployment(
                    &client,
                    &project_path,
                    &environment,
                    &deployment,
                )
                .await;
                if let Err(e) = result {
                    let _ = tx.send(Event::CommandCompleted(
                        crate::tab::Tab::Environments,
                        Err(format!("Failed to roll back {environment}: {e}")),
                    ));
                    return;
                }
                let _ = tx.send(Event::CommandCompleted(
                    crate::tab::Tab::Environments,
                    Ok(CommandOutcome::Mutated),
                ));
                match crate::domain::deployments::list_deployments(
                    &client,
                    &scope,
                    Some(&environment),
                )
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
    }
}

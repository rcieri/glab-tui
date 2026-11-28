mod bounded_output;
pub(crate) mod browser;
pub mod gh;
pub mod glab;
pub(crate) mod logged_command;
pub mod rate_limit;
pub mod subprocess;

use crate::domain::branches::Branch;
use crate::domain::contributions::FeedPage;
use crate::domain::deployments::{Deployment, Environment};
use crate::domain::issues::{Issue, RelatedMrRef};
use crate::domain::job_trace::{JobTrace, TraceCursor, TraceUpdate};
use crate::domain::milestones::Milestone;
use crate::domain::mr::{DiscussionNote, MergeRequest};
use crate::domain::notifications::{Notification, NotificationDetail};
use crate::domain::pipelines::{Job, Pipeline};
use crate::domain::releases::Release;
use crate::domain::review::{DraftComment, ReviewEvent};
use crate::domain::runners::Runner;
use crate::domain::state_query::StateQuery;
use crate::event::Event;
use crate::scope::Scope;
use anyhow::Result;
use async_trait::async_trait;
use std::collections::HashMap;
use tokio::sync::mpsc::UnboundedSender;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum BackendKind {
    GitLab,
    GitHub,
}

impl BackendKind {
    pub fn is_github(self) -> bool {
        matches!(self, BackendKind::GitHub)
    }

    pub fn is_gitlab(self) -> bool {
        matches!(self, BackendKind::GitLab)
    }

    pub fn mr_reference_prefix(self) -> &'static str {
        if self.is_github() { "#" } else { "!" }
    }

    /// Pausing, resuming and renaming runners. GitHub's runner API has no
    /// pause, resume or description endpoint, so only GitLab can do it.
    pub fn supports_runner_management(self) -> bool {
        self.is_gitlab()
    }

    pub fn term(self, key: &str) -> &'static str {
        match (self, key) {
            (BackendKind::GitLab, "mr") => "Merge Request",
            (BackendKind::GitHub, "mr") => "Pull Request",
            (BackendKind::GitLab, "mr_short") => "MR",
            (BackendKind::GitHub, "mr_short") => "PR",
            (BackendKind::GitLab, "mr_plural") => "Merge Requests",
            (BackendKind::GitHub, "mr_plural") => "Pull Requests",
            (BackendKind::GitLab, "pipeline") => "Pipeline",
            (BackendKind::GitHub, "pipeline") => "Action",
            (BackendKind::GitLab, "pipeline_plural") => "Pipelines",
            (BackendKind::GitHub, "pipeline_plural") => "Actions",
            (BackendKind::GitLab, "todo") => "Todo",
            (BackendKind::GitHub, "todo") => "Notification",
            (BackendKind::GitLab, "todo_plural") => "Todos",
            (BackendKind::GitHub, "todo_plural") => "Notifications",
            _ => "",
        }
    }
}

/// Fields of a new issue. Empty strings leave the field unset.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NewIssue<'a> {
    pub title: &'a str,
    pub description: &'a str,
    pub labels: &'a str,
    pub assignees: &'a str,
    pub milestone: &'a str,
    pub due_date: &'a str,
    pub weight: &'a str,
}

/// Fields of a new MR/PR. Empty strings leave the field unset; `issue_iid`
/// links the issue it closes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NewMr<'a> {
    pub title: &'a str,
    pub description: &'a str,
    pub source_branch: &'a str,
    pub target_branch: &'a str,
    pub labels: &'a str,
    pub assignees: &'a str,
    pub reviewers: &'a str,
    pub milestone: &'a str,
    pub issue_iid: Option<u64>,
    pub source_on_forge: bool,
}

/// How to merge an MR/PR.
///
/// `sha` is the head commit SHA of the source branch. Forwarded to GitLab as
/// `glab mr merge --sha=<sha>` to satisfy GitLab 19.2+ instances and repos
/// that require it for the merge API. GitLab-only: `GhBackend` ignores it.
/// `None` skips the flag and lets `glab` fall back to its own heuristic on
/// legacy installs (older GitLab returns 400 otherwise).
/// `sha` is never sent with `Rebase`, which replaces the head commit.
/// `squashes_every_merge` says the project squashes whatever is asked, so a
/// GitLab merge leaves the MR's squash flag alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MergeOptions<'a> {
    pub method: crate::domain::mr::MergeMethod,
    pub delete_branch: bool,
    pub auto_merge: bool,
    pub sha: Option<&'a str>,
    pub squashes_every_merge: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IssueUpdate {
    pub title: Option<String>,
    pub description: Option<String>,
    pub add_labels: Vec<String>,
    pub remove_labels: Vec<String>,
    pub add_assignees: Vec<String>,
    pub remove_assignees: Vec<String>,
    pub milestone: Option<String>,
    pub due_date: Option<String>,
    pub weight: Option<String>,
    pub confidential: Option<bool>,
}

impl IssueUpdate {
    pub fn is_empty(&self) -> bool {
        self.title.is_none()
            && self.description.is_none()
            && self.add_labels.is_empty()
            && self.remove_labels.is_empty()
            && self.add_assignees.is_empty()
            && self.remove_assignees.is_empty()
            && self.milestone.is_none()
            && self.due_date.is_none()
            && self.weight.is_none()
            && self.confidential.is_none()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MrUpdate {
    pub title: Option<String>,
    pub description: Option<String>,
    pub add_labels: Vec<String>,
    pub remove_labels: Vec<String>,
    pub add_assignees: Vec<String>,
    pub remove_assignees: Vec<String>,
    pub add_reviewers: Vec<String>,
    pub remove_reviewers: Vec<String>,
    pub milestone: Option<String>,
    pub target_branch: Option<String>,
    pub draft: Option<bool>,
}

impl MrUpdate {
    pub fn is_empty(&self) -> bool {
        self.title.is_none()
            && self.description.is_none()
            && self.add_labels.is_empty()
            && self.remove_labels.is_empty()
            && self.add_assignees.is_empty()
            && self.remove_assignees.is_empty()
            && self.add_reviewers.is_empty()
            && self.remove_reviewers.is_empty()
            && self.milestone.is_none()
            && self.target_branch.is_none()
            && self.draft.is_none()
    }
}

#[async_trait]
pub trait Backend: Send + Sync {
    fn kind(&self) -> BackendKind;
    fn program(&self) -> &'static str;

    fn set_tx(&mut self, tx: UnboundedSender<Event>);

    /// The states to list from the server for a tab whose State column
    /// filter shows `filtered`. Rows of other states are filtered out on the
    /// client, so a backend that cannot narrow lists every state.
    fn server_state_query(&self, _scope: &Scope, _filtered: StateQuery) -> StateQuery {
        StateQuery::All
    }

    /// The most rows one `list_issues` or `list_mrs` call returns for these
    /// arguments. A listing that long may have left older rows out.
    fn max_listed_rows(&self, scope: &Scope, page_size: usize, per_request: usize) -> usize;

    // ── Issues ──
    /// `page_size` is the total item budget across all pages; `per_request` is how many
    /// items each HTTP call asks for.  For `Scope::Group` the listing spans all projects
    /// in the group/org. A backend may return more states than `state` asks for.
    async fn list_issues(
        &self,
        scope: &Scope,
        state: StateQuery,
        page_size: usize,
        per_request: usize,
    ) -> Result<Vec<Issue>>;
    async fn get_issue(&self, project: &str, iid: u64) -> Result<Issue>;

    async fn close_issue(&self, project: &str, iid: u64) -> Result<()>;
    async fn reopen_issue(&self, project: &str, iid: u64) -> Result<()>;
    async fn delete_issue(&self, project: &str, iid: u64) -> Result<()>;
    /// Fetch MRs/PRs that close or otherwise reference an issue. Returns the
    /// closing relationship (GitLab `closed_by`, GitHub
    /// `closedByPullRequestsReferences`).
    async fn list_issue_related_mrs(
        &self,
        project: &str,
        issue_iid: u64,
        page_size: usize,
    ) -> Result<Vec<RelatedMrRef>>;
    async fn create_issue(&self, project: &str, issue: &NewIssue<'_>) -> Result<()>;
    async fn update_issue(&self, project: &str, iid: u64, update: &IssueUpdate) -> Result<()>;
    async fn update_issue_title(&self, project: &str, iid: u64, title: &str) -> Result<()> {
        self.update_issue(
            project,
            iid,
            &IssueUpdate {
                title: Some(title.to_string()),
                ..Default::default()
            },
        )
        .await
    }
    async fn update_issue_description(
        &self,
        project: &str,
        iid: u64,
        description: &str,
    ) -> Result<()> {
        self.update_issue(
            project,
            iid,
            &IssueUpdate {
                description: Some(description.to_string()),
                ..Default::default()
            },
        )
        .await
    }
    async fn update_issue_labels(
        &self,
        project: &str,
        iid: u64,
        add_labels: &[String],
        remove_labels: &[String],
    ) -> Result<()> {
        self.update_issue(
            project,
            iid,
            &IssueUpdate {
                add_labels: add_labels.to_vec(),
                remove_labels: remove_labels.to_vec(),
                ..Default::default()
            },
        )
        .await
    }
    async fn update_issue_assignees(
        &self,
        project: &str,
        iid: u64,
        add: &[String],
        remove: &[String],
    ) -> Result<()> {
        self.update_issue(
            project,
            iid,
            &IssueUpdate {
                add_assignees: add.to_vec(),
                remove_assignees: remove.to_vec(),
                ..Default::default()
            },
        )
        .await
    }
    async fn update_issue_milestone(&self, project: &str, iid: u64, milestone: &str) -> Result<()> {
        self.update_issue(
            project,
            iid,
            &IssueUpdate {
                milestone: Some(milestone.to_string()),
                ..Default::default()
            },
        )
        .await
    }
    async fn update_issue_due_date(&self, project: &str, iid: u64, due_date: &str) -> Result<()> {
        self.update_issue(
            project,
            iid,
            &IssueUpdate {
                due_date: Some(due_date.to_string()),
                ..Default::default()
            },
        )
        .await
    }
    async fn update_issue_weight(&self, project: &str, iid: u64, weight: &str) -> Result<()> {
        self.update_issue(
            project,
            iid,
            &IssueUpdate {
                weight: Some(weight.to_string()),
                ..Default::default()
            },
        )
        .await
    }
    async fn update_issue_confidential(
        &self,
        project: &str,
        iid: u64,
        confidential: bool,
    ) -> Result<()> {
        self.update_issue(
            project,
            iid,
            &IssueUpdate {
                confidential: Some(confidential),
                ..Default::default()
            },
        )
        .await
    }

    // ── Merge Requests ──
    /// `page_size` is the total item budget across all pages; `per_request` is how many
    /// items each HTTP call asks for.  For `Scope::Group` the listing spans all projects
    /// in the group/org. A backend may return more states than `state` asks for.
    async fn list_mrs(
        &self,
        scope: &Scope,
        state: StateQuery,
        page_size: usize,
        per_request: usize,
    ) -> Result<Vec<MergeRequest>>;
    async fn get_mr(&self, project: &str, iid: u64) -> Result<MergeRequest>;

    async fn get_mr_diff(&self, project: &str, iid: u64) -> Result<String>;
    async fn list_mr_notes(&self, project: &str, mr_iid: u64) -> Result<Vec<DiscussionNote>>;
    /// The viewer's "Viewed" state of every file of a pull request. GitHub
    /// only: GitLab keeps it in browser storage, out of reach of the API.
    async fn list_viewed_files(
        &self,
        project: &str,
        iid: u64,
    ) -> Result<crate::domain::viewed_files::PrViewedFiles>;
    /// Marks (`true`) or unmarks files as viewed in one request and returns
    /// the changes GitHub refused. `Err` when the reply carries no per-file
    /// result, whatever GitHub applied. GitHub only.
    async fn set_files_viewed(
        &self,
        pull_request_id: &str,
        changes: &[(String, bool)],
    ) -> Result<Vec<crate::domain::viewed_files::RejectedViewedPath>>;
    async fn close_mr(&self, project: &str, iid: u64) -> Result<()>;
    async fn reopen_mr(&self, project: &str, iid: u64) -> Result<()>;
    async fn delete_mr(&self, project: &str, iid: u64) -> Result<()>;
    async fn approve_mr(&self, project: &str, iid: u64) -> Result<()>;
    /// Revoke your own approval. GitLab only — see the GhBackend impl.
    async fn revoke_mr(&self, project: &str, iid: u64) -> Result<()>;
    /// Fetch issues closed or referenced by an MR/PR.
    async fn list_mr_related_issues(
        &self,
        project: &str,
        mr_iid: u64,
        page_size: usize,
    ) -> Result<Vec<crate::domain::mr::RelatedIssueRef>>;
    /// Rebase the source branch onto the target. Supported on both hosts.
    async fn rebase_mr(&self, project: &str, iid: u64) -> Result<()>;
    /// Merge the MR/PR.
    async fn merge_mr(&self, project: &str, iid: u64, options: &MergeOptions<'_>) -> Result<()>;
    /// The merge methods `project` accepts, read from its settings.
    async fn list_merge_methods(&self, project: &str) -> Result<crate::domain::mr::MergeMethods>;
    async fn toggle_mr_draft(&self, project: &str, iid: u64, is_draft: bool) -> Result<()>;
    async fn create_mr(&self, project: &str, mr: &NewMr<'_>) -> Result<()>;
    /// Posts `comments` and `body` as one review carrying `event`.
    async fn submit_review(
        &self,
        project: &str,
        iid: u64,
        event: ReviewEvent,
        body: &str,
        comments: &[DraftComment],
    ) -> Result<()>;
    /// `thread_id` is a GitLab discussion id, or the id of a GitHub thread's
    /// first review comment.
    async fn reply_to_thread(
        &self,
        project: &str,
        iid: u64,
        thread_id: &str,
        body: &str,
    ) -> Result<()>;
    /// Resolve or reopen a discussion. GitLab only — see the GhBackend impl.
    async fn set_thread_resolved(
        &self,
        project: &str,
        iid: u64,
        thread_id: &str,
        resolved: bool,
    ) -> Result<()>;
    async fn update_mr(&self, project: &str, iid: u64, update: &MrUpdate) -> Result<()>;
    async fn update_mr_title(&self, project: &str, iid: u64, title: &str) -> Result<()> {
        self.update_mr(
            project,
            iid,
            &MrUpdate {
                title: Some(title.to_string()),
                ..Default::default()
            },
        )
        .await
    }
    async fn update_mr_description(
        &self,
        project: &str,
        iid: u64,
        description: &str,
    ) -> Result<()> {
        self.update_mr(
            project,
            iid,
            &MrUpdate {
                description: Some(description.to_string()),
                ..Default::default()
            },
        )
        .await
    }
    async fn update_mr_labels(
        &self,
        project: &str,
        iid: u64,
        add_labels: &[String],
        remove_labels: &[String],
    ) -> Result<()> {
        self.update_mr(
            project,
            iid,
            &MrUpdate {
                add_labels: add_labels.to_vec(),
                remove_labels: remove_labels.to_vec(),
                ..Default::default()
            },
        )
        .await
    }
    async fn update_mr_assignees(
        &self,
        project: &str,
        iid: u64,
        add: &[String],
        remove: &[String],
    ) -> Result<()> {
        self.update_mr(
            project,
            iid,
            &MrUpdate {
                add_assignees: add.to_vec(),
                remove_assignees: remove.to_vec(),
                ..Default::default()
            },
        )
        .await
    }
    async fn update_mr_reviewers(
        &self,
        project: &str,
        iid: u64,
        add: &[String],
        remove: &[String],
    ) -> Result<()> {
        self.update_mr(
            project,
            iid,
            &MrUpdate {
                add_reviewers: add.to_vec(),
                remove_reviewers: remove.to_vec(),
                ..Default::default()
            },
        )
        .await
    }
    async fn update_mr_milestone(&self, project: &str, iid: u64, milestone: &str) -> Result<()> {
        self.update_mr(
            project,
            iid,
            &MrUpdate {
                milestone: Some(milestone.to_string()),
                ..Default::default()
            },
        )
        .await
    }
    async fn update_mr_target_branch(&self, project: &str, iid: u64, branch: &str) -> Result<()> {
        self.update_mr(
            project,
            iid,
            &MrUpdate {
                target_branch: Some(branch.to_string()),
                ..Default::default()
            },
        )
        .await
    }

    // ── Browser ──
    async fn open_in_browser(&self, project: &str, entity: &str, id: &str) -> Result<()>;
    async fn open_pipeline_in_browser(&self, project: &str, id: &str) -> Result<()>;
    async fn open_workflow_in_browser(&self, project: &str, workflow: &str) -> Result<()>;
    async fn open_milestone_in_browser(&self, project: &str, milestone: &Milestone) -> Result<()>;
    async fn open_runner_in_browser(&self, scope: &Scope, runner_id: u64) -> Result<()>;
    async fn open_branch_in_browser(&self, project: &str, branch: &str) -> Result<()>;
    async fn open_environment_in_browser(&self, project: &str, name: &str) -> Result<()>;

    // ── Pipelines ──
    /// `page_size` is the total item budget across all pages; `per_request` is how many
    /// items each HTTP call asks for. For `Scope::Group`, GitHub aggregates across the
    /// org's repositories and GitLab returns `Err`.
    async fn list_pipelines(
        &self,
        scope: &Scope,
        page_size: usize,
        per_request: usize,
    ) -> Result<Vec<Pipeline>>;

    /// Id of the newest pipeline built for `branch`, counting GitLab's
    /// merge-request pipelines (`refs/merge-requests/<iid>/head`) of the open
    /// MR whose source branch it is. `Ok(None)` when no pipeline exists.
    async fn find_branch_pipeline_id(&self, project: &str, branch: &str) -> Result<Option<u64>>;

    async fn list_pipeline_jobs(
        &self,
        project: &str,
        pipeline_id: u64,
        page_size: usize,
    ) -> Result<Vec<Job>>;
    /// The `trigger:` jobs of a pipeline. GitLab keeps these out of
    /// `list_pipeline_jobs` and serves them separately; backends without a
    /// bridge concept report none.
    async fn list_pipeline_bridges(
        &self,
        _project: &str,
        _pipeline_id: u64,
        _page_size: usize,
    ) -> Result<Vec<crate::domain::pipelines::Bridge>> {
        Ok(Vec::new())
    }
    /// The job's log from its start, read up to `JOB_TRACE_MAX_BYTES`.
    async fn get_job_trace(&self, project: &str, job_id: u64) -> Result<JobTrace>;
    /// What the job's log gained since `cursor` was read.
    async fn get_job_trace_since(
        &self,
        project: &str,
        job_id: u64,
        cursor: &TraceCursor,
    ) -> Result<TraceUpdate>;

    /// For GitHub stacked PRs (`gh stack`), fetch one PR's stack: its own
    /// position plus every entry. `Ok(None)` means the PR is not in a stack;
    /// backends without stacked PR support (GitLab) always return it.
    async fn get_pr_stack(
        &self,
        _project: &str,
        _pr_number: u64,
    ) -> Result<Option<crate::domain::mr::PrStack>> {
        Ok(None)
    }

    /// Stack position of each listed PR, in one query. A PR absent from the
    /// map is not in a stack. Backends without stacked PRs return an empty map.
    async fn list_pr_stack_summaries(
        &self,
        _project: &str,
        _pr_numbers: &[u64],
    ) -> Result<HashMap<u64, crate::domain::mr::StackInfo>> {
        Ok(HashMap::new())
    }

    /// Merge a stacked PR together with every open PR below it in its stack,
    /// all or nothing. On a base branch with a merge queue the PRs are queued
    /// instead, and the queue picks the merge method.
    async fn merge_pr_stack(
        &self,
        _project: &str,
        _pr_number: u64,
        _method: crate::domain::mr::MergeMethod,
    ) -> Result<()> {
        anyhow::bail!("stacked merge requests are GitHub-only")
    }

    // ── Pipeline / Job actions ──
    /// Reruns the pipeline: on GitLab its failed and canceled jobs, on GitHub the whole run.
    async fn retry_pipeline(&self, project: &str, pipeline_id: u64) -> Result<()>;
    /// Reruns only the jobs of `pipeline_id` that failed; errors when none did.
    async fn retry_failed_jobs(&self, project: &str, pipeline_id: u64) -> Result<()>;
    async fn cancel_pipeline(&self, project: &str, pipeline_id: u64) -> Result<()>;
    async fn retry_job(&self, project: &str, job_id: u64) -> Result<()>;
    async fn start_job(&self, project: &str, job_id: u64) -> Result<()>;
    async fn cancel_job(&self, project: &str, job_id: u64) -> Result<()>;
    async fn run_pipeline(
        &self,
        project: &str,
        branch: &str,
        mr: bool,
        variables: &[(String, String)],
        inputs: &[(String, String)],
        workflow_file: &str,
    ) -> Result<()>;
    async fn download_artifact(&self, project: &str, ref_name: &str, job_name: &str) -> Result<()>;

    // ── Runners ──
    async fn list_runners(&self, scope: &Scope, page_size: usize) -> Result<Vec<Runner>>;
    async fn pause_runner(&self, scope: &Scope, runner_id: u64) -> Result<()>;
    async fn resume_runner(&self, scope: &Scope, runner_id: u64) -> Result<()>;
    async fn update_runner_description(
        &self,
        scope: &Scope,
        runner_id: u64,
        description: &str,
    ) -> Result<()>;

    // ── Releases ──
    async fn list_releases(&self, scope: &Scope, page_size: usize) -> Result<Vec<Release>>;
    async fn create_release(
        &self,
        project: &str,
        tag: &str,
        name: &str,
        description: &str,
    ) -> Result<()>;
    async fn update_release(
        &self,
        project: &str,
        tag_name: &str,
        name: &str,
        description: &str,
    ) -> Result<()>;
    async fn delete_release(&self, project: &str, tag_name: &str) -> Result<()>;

    // ── Milestones ──
    async fn list_milestones(&self, scope: &Scope, page_size: usize) -> Result<Vec<Milestone>>;
    async fn list_milestone_issues(
        &self,
        project: &str,
        milestone_iid: u64,
        milestone_title: &str,
        page_size: usize,
    ) -> Result<Vec<Issue>>;
    async fn create_milestone(
        &self,
        project: &str,
        title: &str,
        description: &str,
        start_date: Option<&str>,
        due_date: Option<&str>,
    ) -> Result<()>;
    async fn update_milestone_state(
        &self,
        project: &str,
        milestone: &Milestone,
        close: bool,
    ) -> Result<()>;
    async fn update_milestone(
        &self,
        project: &str,
        milestone: &Milestone,
        title: &str,
        description: &str,
        start_date: Option<&str>,
        due_date: Option<&str>,
    ) -> Result<()>;
    async fn delete_milestone(&self, project: &str, milestone: &Milestone) -> Result<()>;

    // ── Notifications ──
    async fn list_notifications(&self, show_read: bool) -> Result<Vec<Notification>>;
    /// GitLab todos have no read state, so on GitLab this marks the todo done.
    async fn mark_notification_as_read(&self, id: &str) -> Result<()>;
    /// Removes the notification from the inbox (GitHub "done", GitLab todo done).
    async fn mark_notification_as_done(&self, id: &str) -> Result<()>;
    async fn mark_all_notifications_as_read(&self) -> Result<()>;
    /// Stops further notifications about the notification's issue, MR/PR or thread.
    async fn unsubscribe_from_notification(&self, notification: &Notification) -> Result<()>;
    /// The comment or description behind a notification, read from its
    /// `detail_api_path`. Only GitHub notifications need it: GitLab todos
    /// carry their body in the list.
    async fn get_notification_detail(&self, detail_api_path: &str) -> Result<NotificationDetail>;

    // ── Branches ──
    async fn list_branches(&self, scope: &Scope, page_size: usize) -> Result<Vec<Branch>>;
    async fn create_branch(&self, project: &str, branch_name: &str, ref_branch: &str)
    -> Result<()>;
    async fn delete_branch(&self, project: &str, branch_name: &str) -> Result<()>;

    // ── Environments / Deployments ──
    async fn list_environments(&self, scope: &Scope, page_size: usize) -> Result<Vec<Environment>>;
    async fn list_deployments(
        &self,
        scope: &Scope,
        page_size: usize,
        environment: Option<&str>,
    ) -> Result<Vec<Deployment>>;
    /// GitLab runs the environment's stop action. GitHub has no stop, so it
    /// marks the deployment serving the environment, the newest one whose
    /// latest status is `success`, inactive.
    async fn stop_environment(&self, project: &str, environment: &Environment) -> Result<()>;
    /// Deploys `deployment`'s commit to `environment` again: GitLab re-runs the
    /// deployment's job, GitHub records a new deployment of its SHA, which only
    /// deploys once a workflow running on the `deployment` event picks it up.
    async fn rollback_deployment(
        &self,
        project: &str,
        environment: &str,
        deployment: &Deployment,
    ) -> Result<()>;

    // ── Contributions ──
    /// Page `page` (from 1) of a repository's activity feed, newest first,
    /// `EVENTS_PER_PAGE` events a page. It may hold events older than
    /// `since`, which callers drop. Repository scope only.
    async fn list_contribution_page(
        &self,
        scope: &Scope,
        since: chrono::NaiveDate,
        page: usize,
    ) -> Result<FeedPage>;

    // ── Labels / Members / Misc ──
    async fn fetch_labels(
        &self,
        scope: &Scope,
        per_request: usize,
    ) -> Result<Vec<crate::domain::labels::Label>>;
    async fn fetch_members(&self, scope: &Scope) -> Result<Vec<String>>;
    async fn list_group_projects(
        &self,
        group: &str,
        page_size: usize,
        per_request: usize,
    ) -> Result<Vec<String>>;

    // ── MR review state (approval + mergeability) ──
    /// Bulk-fetch both readiness axes for the given MR iids.
    ///
    /// Returns a per-iid pair; either element may be `None`, meaning *unknown*.
    /// An absent map entry likewise means unknown for that MR.
    async fn list_mr_state(
        &self,
        project: &str,
        iids: &[u64],
    ) -> Result<
        HashMap<
            u64,
            (
                Option<crate::domain::mr_state::ApprovalState>,
                Option<crate::domain::mr_state::MergeabilityState>,
            ),
        >,
    >;

    // ── Raw API fallback ──
    async fn raw_api(
        &self,
        endpoint: &str,
        method: &str,
        body: Option<&str>,
        desc: &str,
    ) -> Result<String>;
}

pub fn create_backend(project_url_contains_github: bool) -> Box<dyn Backend> {
    if project_url_contains_github {
        Box::new(gh::GhBackend::new())
    } else {
        Box::new(glab::GlabBackend::new())
    }
}

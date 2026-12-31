use crate::backend::{
    Backend, BackendKind, Capabilities, IssueUpdate, MergeOptions, MrUpdate, NewIssue, NewMr,
    WebTarget,
};
use crate::config::Config;
use crate::domain::keys::{AccountKeys, KeyAddition, KeyMaterial, KeyTarget};
use crate::domain::milestones::Milestone;
use crate::domain::mr::DiscussionNote;
use crate::domain::review::{DraftComment, ReviewEvent, ReviewedRange};
use crate::scope::Scope;
use anyhow::{Context, Result};

pub struct GitlabClient {
    pub is_github: bool,
    pub backend: Box<dyn Backend>,
    pub tx: Option<crate::command_log::TerminalCommandSender>,
    pub page_size: usize,
    pub api_per_page: usize,
    /// Whether the Todos tab lists read (GitHub) or done (GitLab) items too.
    pub show_read_notifications: bool,
    /// The pipeline the Jobs tab shows instead of the checked-out branch's
    /// newest one, opened from the Pipelines tab or picked on the Jobs tab.
    pub opened_pipeline: Option<Box<OpenedPipeline>>,
}

/// A pipeline the user opened, and the project its jobs are fetched from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenedPipeline {
    pub id: u64,
    pub project: String,
    /// Its parent pipelines, outermost first, for the Jobs tab title.
    pub parents: Vec<u64>,
}

impl GitlabClient {
    pub fn kind(&self) -> BackendKind {
        self.backend.kind()
    }

    pub fn capabilities(&self, scope: &Scope) -> Capabilities {
        self.backend.capabilities(scope)
    }

    pub async fn new(config: &Config) -> Result<Self> {
        let is_github = match tokio::process::Command::new("git")
            .args(["remote", "get-url", "origin"])
            .output()
            .await
        {
            Ok(output) if output.status.success() => {
                let url = String::from_utf8_lossy(&output.stdout);
                crate::git_helpers::detect_backend(&url, config.backend)
                    .await
                    .is_github()
            }
            _ => crate::git_helpers::detect_backend_without_remote(config.backend)
                .await
                .is_github(),
        };
        let backend = crate::backend::create_backend(is_github);
        Ok(Self {
            is_github,
            backend,
            tx: None,
            page_size: config.page_size,
            api_per_page: config.api_per_page_clamped(),
            show_read_notifications: false,
            opened_pipeline: None,
        })
    }

    pub fn muted(mut self) -> Self {
        self.tx = None;
        self.backend = crate::backend::create_backend(self.is_github);
        self
    }

    pub async fn retry_pipeline(&self, project_path: &str, pipeline_id: u64) -> Result<()> {
        self.backend.retry_pipeline(project_path, pipeline_id).await
    }

    pub async fn retry_failed_jobs(&self, project_path: &str, pipeline_id: u64) -> Result<()> {
        self.backend
            .retry_failed_jobs(project_path, pipeline_id)
            .await
    }

    pub async fn cancel_pipeline(&self, project_path: &str, pipeline_id: u64) -> Result<()> {
        self.backend
            .cancel_pipeline(project_path, pipeline_id)
            .await
    }

    pub async fn retry_job(&self, project_path: &str, job_id: u64) -> Result<()> {
        self.backend.retry_job(project_path, job_id).await
    }

    pub async fn cancel_job(&self, project_path: &str, job_id: u64) -> Result<()> {
        self.backend.cancel_job(project_path, job_id).await
    }

    pub async fn start_job(&self, project_path: &str, job_id: u64) -> Result<()> {
        self.backend.start_job(project_path, job_id).await
    }

    pub async fn fetch_labels(
        &self,
        scope: &crate::scope::Scope,
    ) -> Result<Vec<crate::domain::labels::Label>> {
        self.backend.fetch_labels(scope, self.api_per_page).await
    }

    pub async fn fetch_members(&self, scope: &crate::scope::Scope) -> Result<Vec<String>> {
        self.backend.fetch_members(scope).await
    }

    pub async fn fetch_branches(&self, scope: &crate::scope::Scope) -> Result<Vec<String>> {
        let branches = self.backend.list_branches(scope, self.page_size).await?;
        Ok(branches.into_iter().map(|b| b.name).collect())
    }

    pub async fn fetch_milestones(&self, scope: &crate::scope::Scope) -> Result<Vec<String>> {
        let milestones = self.backend.list_milestones(scope, self.page_size).await?;
        Ok(milestones.into_iter().map(|m| m.title).collect())
    }

    pub async fn fetch_projects(&self, scope: &crate::scope::Scope) -> Result<Vec<String>> {
        match scope {
            crate::scope::Scope::Group(group) => {
                self.backend
                    .list_group_projects(group, self.page_size, self.api_per_page)
                    .await
            }
            crate::scope::Scope::Repository(project) => Ok(vec![project.clone()]),
        }
    }

    // ── Issue mutations ──
    pub async fn close_issue(&self, project: &str, iid: u64) -> Result<()> {
        self.backend.close_issue(project, iid).await
    }

    pub async fn reopen_issue(&self, project: &str, iid: u64) -> Result<()> {
        self.backend.reopen_issue(project, iid).await
    }

    pub async fn delete_issue(&self, project: &str, iid: u64) -> Result<()> {
        self.backend.delete_issue(project, iid).await
    }

    pub async fn create_issue(&self, project: &str, issue: &NewIssue<'_>) -> Result<()> {
        self.backend.create_issue(project, issue).await
    }

    // ── MR mutations ──
    pub async fn close_mr(&self, project: &str, iid: u64) -> Result<()> {
        self.backend.close_mr(project, iid).await
    }

    pub async fn reopen_mr(&self, project: &str, iid: u64) -> Result<()> {
        self.backend.reopen_mr(project, iid).await
    }

    pub async fn delete_mr(&self, project: &str, iid: u64) -> Result<()> {
        self.backend.delete_mr(project, iid).await
    }

    pub async fn approve_mr(&self, project: &str, iid: u64) -> Result<()> {
        self.backend.approve_mr(project, iid).await
    }

    pub async fn revoke_mr(&self, project: &str, iid: u64) -> Result<()> {
        self.backend.revoke_mr(project, iid).await
    }

    pub async fn rebase_mr(&self, project: &str, iid: u64) -> Result<()> {
        self.backend.rebase_mr(project, iid).await
    }

    pub async fn get_mr_diff(&self, project: &str, iid: u64) -> Result<String> {
        self.backend.get_mr_diff(project, iid).await
    }

    pub async fn get_mr_diff_between(
        &self,
        project: &str,
        iid: u64,
        range: &ReviewedRange,
    ) -> Result<String> {
        self.backend.get_mr_diff_between(project, iid, range).await
    }

    pub async fn get_mr_diff_at(
        &self,
        project: &str,
        iid: u64,
        range: &ReviewedRange,
    ) -> Result<String> {
        self.backend.get_mr_diff_at(project, iid, range).await
    }

    pub async fn check_out_mr_worktree(
        &self,
        project: &str,
        iid: u64,
        checkout: &str,
        worktree: &str,
    ) -> Result<crate::backend::WorktreeCheckout> {
        self.backend
            .check_out_mr_worktree(project, iid, checkout, worktree)
            .await
    }

    pub async fn get_pr_stack(
        &self,
        project: &str,
        pr_number: u64,
    ) -> Result<Option<crate::domain::mr::PrStack>> {
        self.backend.get_pr_stack(project, pr_number).await
    }

    pub async fn list_pr_stack_summaries(
        &self,
        project: &str,
        pr_numbers: &[u64],
    ) -> Result<std::collections::HashMap<u64, crate::domain::mr::StackInfo>> {
        self.backend
            .list_pr_stack_summaries(project, pr_numbers)
            .await
    }

    pub async fn merge_pr_stack(
        &self,
        project: &str,
        pr_number: u64,
        method: crate::domain::mr::MergeMethod,
    ) -> Result<()> {
        self.backend
            .merge_pr_stack(project, pr_number, method)
            .await
    }

    pub async fn list_merge_methods(
        &self,
        project: &str,
    ) -> Result<crate::domain::mr::MergeMethods> {
        self.backend.list_merge_methods(project).await
    }

    pub async fn list_mr_notes(
        &self,
        project: &str,
        mr_iid: u64,
    ) -> Result<Vec<crate::domain::mr::DiscussionNote>> {
        self.backend.list_mr_notes(project, mr_iid).await
    }

    pub async fn find_reviewed_range(
        &self,
        project: &str,
        iid: u64,
    ) -> Result<Option<ReviewedRange>> {
        self.backend.find_reviewed_range(project, iid).await
    }

    pub async fn list_viewed_files(
        &self,
        project: &str,
        iid: u64,
    ) -> Result<crate::domain::viewed_files::PrViewedFiles> {
        self.backend.list_viewed_files(project, iid).await
    }

    pub async fn set_files_viewed(
        &self,
        pull_request_id: &str,
        changes: &[(String, bool)],
    ) -> Result<Vec<crate::domain::viewed_files::RejectedViewedPath>> {
        self.backend
            .set_files_viewed(pull_request_id, changes)
            .await
    }

    pub async fn list_mr_state(
        &self,
        project: &str,
        iids: &[u64],
    ) -> Result<crate::backend::MrStateMap> {
        self.backend.list_mr_state(project, iids).await
    }

    pub async fn merge_mr(
        &self,
        project: &str,
        iid: u64,
        options: &MergeOptions<'_>,
    ) -> Result<()> {
        self.backend.merge_mr(project, iid, options).await
    }

    pub async fn toggle_mr_draft(&self, project: &str, iid: u64, is_draft: bool) -> Result<()> {
        self.backend.toggle_mr_draft(project, iid, is_draft).await
    }

    pub async fn create_mr(&self, project: &str, mr: &NewMr<'_>) -> Result<()> {
        self.backend.create_mr(project, mr).await
    }

    pub async fn submit_review(
        &self,
        project: &str,
        iid: u64,
        event: ReviewEvent,
        body: &str,
        comments: &[DraftComment],
    ) -> Result<()> {
        if let Some(comment) = comments
            .iter()
            .find(|c| c.line_num.is_none() && c.old_line_num.is_none())
        {
            anyhow::bail!("comment on {} has no diff line", comment.file_path);
        }
        self.backend
            .submit_review(project, iid, event, body, comments)
            .await
    }

    pub async fn reply_to_thread(
        &self,
        project: &str,
        iid: u64,
        thread_id: &str,
        body: &str,
    ) -> Result<()> {
        self.backend
            .reply_to_thread(project, iid, thread_id, body)
            .await
    }

    pub async fn set_thread_resolved(
        &self,
        project: &str,
        iid: u64,
        thread_id: &str,
        resolved: bool,
    ) -> Result<()> {
        self.backend
            .set_thread_resolved(project, iid, thread_id, resolved)
            .await
    }

    pub async fn edit_comment(
        &self,
        project: &str,
        mr_iid: u64,
        comment: &DiscussionNote,
        body: &str,
    ) -> Result<()> {
        self.backend
            .edit_comment(project, mr_iid, comment, body)
            .await
    }

    pub async fn delete_comment(
        &self,
        project: &str,
        mr_iid: u64,
        comment: &DiscussionNote,
    ) -> Result<()> {
        self.backend.delete_comment(project, mr_iid, comment).await
    }

    // ── Pipeline mutations ──
    pub async fn run_pipeline(
        &self,
        project: &str,
        branch: &str,
        mr: bool,
        variables: &[(String, String)],
        inputs: &[(String, String)],
        workflow_file: &str,
    ) -> Result<()> {
        self.backend
            .run_pipeline(project, branch, mr, variables, inputs, workflow_file)
            .await
    }

    pub async fn download_artifact(
        &self,
        project: &str,
        ref_name: &str,
        job_name: &str,
    ) -> Result<()> {
        self.backend
            .download_artifact(project, ref_name, job_name)
            .await
    }

    // ── Runner mutations ──
    pub async fn pause_runner(&self, scope: &Scope, runner_id: u64) -> Result<()> {
        self.backend.pause_runner(scope, runner_id).await
    }

    pub async fn resume_runner(&self, scope: &Scope, runner_id: u64) -> Result<()> {
        self.backend.resume_runner(scope, runner_id).await
    }

    pub async fn update_runner_description(
        &self,
        scope: &Scope,
        runner_id: u64,
        description: &str,
    ) -> Result<()> {
        self.backend
            .update_runner_description(scope, runner_id, description)
            .await
    }

    // ── Release mutations ──
    pub async fn create_release(
        &self,
        project: &str,
        tag: &str,
        name: &str,
        description: &str,
    ) -> Result<()> {
        self.backend
            .create_release(project, tag, name, description)
            .await
    }

    pub async fn delete_release(&self, project: &str, tag: &str) -> Result<()> {
        self.backend.delete_release(project, tag).await
    }

    // ── Milestone mutations ──
    pub async fn create_milestone(
        &self,
        project: &str,
        title: &str,
        description: &str,
        start_date: Option<&str>,
        due_date: Option<&str>,
    ) -> Result<()> {
        self.backend
            .create_milestone(project, title, description, start_date, due_date)
            .await
    }

    // ── Field updates ──
    pub async fn update_issue(&self, project: &str, iid: u64, update: &IssueUpdate) -> Result<()> {
        self.backend.update_issue(project, iid, update).await
    }
    pub async fn update_mr(&self, project: &str, iid: u64, update: &MrUpdate) -> Result<()> {
        self.backend.update_mr(project, iid, update).await
    }
    pub async fn update_issue_title(&self, project: &str, iid: u64, title: &str) -> Result<()> {
        self.backend.update_issue_title(project, iid, title).await
    }
    pub async fn update_issue_description(
        &self,
        project: &str,
        iid: u64,
        desc: &str,
    ) -> Result<()> {
        self.backend
            .update_issue_description(project, iid, desc)
            .await
    }
    pub async fn update_issue_labels(
        &self,
        project: &str,
        iid: u64,
        add: &[String],
        remove: &[String],
    ) -> Result<()> {
        self.backend
            .update_issue_labels(project, iid, add, remove)
            .await
    }
    pub async fn update_issue_assignees(
        &self,
        project: &str,
        iid: u64,
        add: &[String],
        remove: &[String],
    ) -> Result<()> {
        self.backend
            .update_issue_assignees(project, iid, add, remove)
            .await
    }
    pub async fn update_issue_milestone(
        &self,
        project: &str,
        iid: u64,
        milestone: &str,
    ) -> Result<()> {
        self.backend
            .update_issue_milestone(project, iid, milestone)
            .await
    }
    pub async fn update_issue_due_date(
        &self,
        project: &str,
        iid: u64,
        due_date: &str,
    ) -> Result<()> {
        self.backend
            .update_issue_due_date(project, iid, due_date)
            .await
    }
    pub async fn update_issue_weight(&self, project: &str, iid: u64, weight: &str) -> Result<()> {
        self.backend.update_issue_weight(project, iid, weight).await
    }
    pub async fn update_issue_confidential(
        &self,
        project: &str,
        iid: u64,
        confidential: bool,
    ) -> Result<()> {
        self.backend
            .update_issue_confidential(project, iid, confidential)
            .await
    }
    pub async fn update_mr_title(&self, project: &str, iid: u64, title: &str) -> Result<()> {
        self.backend.update_mr_title(project, iid, title).await
    }
    pub async fn update_mr_description(&self, project: &str, iid: u64, desc: &str) -> Result<()> {
        self.backend.update_mr_description(project, iid, desc).await
    }
    pub async fn update_mr_labels(
        &self,
        project: &str,
        iid: u64,
        add: &[String],
        remove: &[String],
    ) -> Result<()> {
        self.backend
            .update_mr_labels(project, iid, add, remove)
            .await
    }
    pub async fn update_mr_assignees(
        &self,
        project: &str,
        iid: u64,
        add: &[String],
        remove: &[String],
    ) -> Result<()> {
        self.backend
            .update_mr_assignees(project, iid, add, remove)
            .await
    }
    pub async fn update_mr_reviewers(
        &self,
        project: &str,
        iid: u64,
        add: &[String],
        remove: &[String],
    ) -> Result<()> {
        self.backend
            .update_mr_reviewers(project, iid, add, remove)
            .await
    }
    pub async fn update_mr_milestone(
        &self,
        project: &str,
        iid: u64,
        milestone: &str,
    ) -> Result<()> {
        self.backend
            .update_mr_milestone(project, iid, milestone)
            .await
    }
    pub async fn update_mr_target_branch(
        &self,
        project: &str,
        iid: u64,
        branch: &str,
    ) -> Result<()> {
        self.backend
            .update_mr_target_branch(project, iid, branch)
            .await
    }
    pub async fn create_branch(
        &self,
        project: &str,
        branch_name: &str,
        ref_branch: &str,
    ) -> Result<()> {
        self.backend
            .create_branch(project, branch_name, ref_branch)
            .await
    }

    pub async fn list_local_branches(&self) -> Result<Vec<String>> {
        self.backend.list_local_branches().await
    }

    pub async fn list_local_tags(&self) -> Result<Vec<String>> {
        self.backend.list_local_tags().await
    }

    /// Everything the Keys tab shows, read concurrently: the account, both
    /// server lists and the keys on this machine. A failed local `gpg` call
    /// leaves the local GPG list empty.
    pub async fn fetch_account_keys(&self) -> AccountKeys {
        let (identity, ssh, gpg, local_ssh, local_gpg) = tokio::join!(
            self.backend.account_identity(),
            self.backend.list_ssh_keys(),
            self.backend.list_gpg_keys(),
            crate::backend::local_keys::list_ssh_keys(crate::backend::local_keys::ssh_dir()),
            self.backend.list_local_gpg_keys(),
        );
        AccountKeys {
            identity: identity.ok(),
            ssh: ssh.map_err(|error| format!("{error:#}")),
            gpg: gpg.map_err(|error| format!("{error:#}")),
            local_ssh,
            local_gpg: local_gpg.unwrap_or_default(),
        }
    }

    pub async fn add_key(&self, addition: &KeyAddition) -> Result<()> {
        match addition {
            // `CliRunner` takes and logs its arguments as UTF-8.
            KeyAddition::SshFile { path, title } if path.to_str().is_none() => {
                let text = tokio::fs::read_to_string(path).await?;
                self.add_key_text(&text, Some(title)).await
            }
            KeyAddition::SshFile { path, title } => self.backend.add_ssh_key(path, title).await,
            KeyAddition::LocalGpg { fingerprint } => {
                // The Terminal log records what a command prints, here the key.
                let unlogged = self.clone().muted();
                let armored = unlogged.backend.export_local_gpg_key(fingerprint).await?;
                self.add_key_text(&armored, None).await
            }
            KeyAddition::Pasted {
                material: KeyMaterial::Ssh { line, .. },
                title,
            } => self.add_key_text(line, Some(title)).await,
            KeyAddition::Pasted {
                material: KeyMaterial::Gpg { armored },
                ..
            } => self.add_key_text(armored, None).await,
        }
    }

    /// Uploads key text held in memory through an owner-only temporary file:
    /// an SSH key when it has a `title`, else a GPG key.
    async fn add_key_text(&self, text: &str, title: Option<&str>) -> Result<()> {
        let file = crate::backend::local_keys::write_temp_key(text).await?;
        match title {
            Some(title) => self.backend.add_ssh_key(file.path(), title).await,
            None => self.backend.add_gpg_key(file.path()).await,
        }
    }

    pub async fn delete_key(&self, target: &KeyTarget) -> Result<()> {
        match target {
            KeyTarget::Ssh(key) => self.backend.delete_ssh_key(key).await,
            KeyTarget::Gpg(key) => self.backend.delete_gpg_key(key).await,
        }
    }

    pub async fn update_milestone(
        &self,
        project: &str,
        milestone: &Milestone,
        title: &str,
        description: &str,
        start_date: Option<&str>,
        due_date: Option<&str>,
    ) -> Result<()> {
        self.backend
            .update_milestone(project, milestone, title, description, start_date, due_date)
            .await
    }
    pub async fn open_in_browser(&self, target: WebTarget<'_>) -> Result<()> {
        self.backend.open_in_browser(target).await
    }

    pub async fn bulk_update_issues_labels(
        &self,
        project: &str,
        iids: &[u64],
        labels: &str,
    ) -> Result<()> {
        if labels.trim().is_empty() {
            return Ok(());
        }
        let add: Vec<String> = labels
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        for (i, &iid) in iids.iter().enumerate() {
            if i > 0 {
                crate::backend::rate_limit::pace_bulk_operation().await;
            }
            self.backend
                .update_issue_labels(project, iid, &add, &[])
                .await?;
        }
        Ok(())
    }

    pub async fn bulk_update_issues_assignees(
        &self,
        project: &str,
        iids: &[u64],
        assignees: &str,
    ) -> Result<()> {
        if assignees.trim().is_empty() {
            return Ok(());
        }
        let add: Vec<String> = assignees
            .split(',')
            .map(|s| s.trim().trim_start_matches('@').to_string())
            .filter(|s| !s.is_empty())
            .collect();
        for (i, &iid) in iids.iter().enumerate() {
            if i > 0 {
                crate::backend::rate_limit::pace_bulk_operation().await;
            }
            self.backend
                .update_issue_assignees(project, iid, &add, &[])
                .await?;
        }
        Ok(())
    }

    pub async fn bulk_update_issues_milestone(
        &self,
        project: &str,
        iids: &[u64],
        milestone: &str,
    ) -> Result<()> {
        let trimmed = milestone.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let target = if trimmed.eq_ignore_ascii_case("none") || trimmed == "0" {
            "--"
        } else {
            trimmed
        };
        for (i, &iid) in iids.iter().enumerate() {
            if i > 0 {
                crate::backend::rate_limit::pace_bulk_operation().await;
            }
            self.backend
                .update_issue_milestone(project, iid, target)
                .await?;
        }
        Ok(())
    }

    pub async fn bulk_update_mrs_labels(
        &self,
        project: &str,
        iids: &[u64],
        labels: &str,
    ) -> Result<()> {
        if labels.trim().is_empty() {
            return Ok(());
        }
        let add: Vec<String> = labels
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        for (i, &iid) in iids.iter().enumerate() {
            if i > 0 {
                crate::backend::rate_limit::pace_bulk_operation().await;
            }
            self.backend
                .update_mr_labels(project, iid, &add, &[])
                .await?;
        }
        Ok(())
    }

    pub async fn bulk_update_mrs_assignees(
        &self,
        project: &str,
        iids: &[u64],
        assignees: &str,
    ) -> Result<()> {
        if assignees.trim().is_empty() {
            return Ok(());
        }
        let add: Vec<String> = assignees
            .split(',')
            .map(|s| s.trim().trim_start_matches('@').to_string())
            .filter(|s| !s.is_empty())
            .collect();
        for (i, &iid) in iids.iter().enumerate() {
            if i > 0 {
                crate::backend::rate_limit::pace_bulk_operation().await;
            }
            self.backend
                .update_mr_assignees(project, iid, &add, &[])
                .await?;
        }
        Ok(())
    }

    pub async fn bulk_update_mrs_milestone(
        &self,
        project: &str,
        iids: &[u64],
        milestone: &str,
    ) -> Result<()> {
        let trimmed = milestone.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let target = if trimmed.eq_ignore_ascii_case("none") || trimmed == "0" {
            "--"
        } else {
            trimmed
        };
        for (i, &iid) in iids.iter().enumerate() {
            if i > 0 {
                crate::backend::rate_limit::pace_bulk_operation().await;
            }
            self.backend
                .update_mr_milestone(project, iid, target)
                .await?;
        }
        Ok(())
    }
}

impl Clone for GitlabClient {
    fn clone(&self) -> Self {
        let mut backend = crate::backend::create_backend(self.is_github);
        if let Some(ref tx) = self.tx {
            backend.set_tx(tx.clone());
        }
        Self {
            is_github: self.is_github,
            backend,
            tx: self.tx.clone(),
            page_size: self.page_size,
            api_per_page: self.api_per_page,
            show_read_notifications: self.show_read_notifications,
            opened_pipeline: self.opened_pipeline.clone(),
        }
    }
}

impl std::fmt::Debug for GitlabClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitlabClient")
            .field("is_github", &self.is_github)
            .field("page_size", &self.page_size)
            .finish()
    }
}

pub fn get_project_context() -> Result<String> {
    // An explicit `gh repo set-default` wins: in a fork it is the only signal
    // that says which repository the user actually works against.
    if let Some(project) = crate::git_helpers::gh_resolved_project() {
        return Ok(project);
    }

    let output = std::process::Command::new("git")
        .args(["remote", "get-url", "origin"])
        .output()
        .context("Failed to execute git command")?;

    if !output.status.success() {
        return Ok("unknown/unknown".to_string());
    }

    let url = String::from_utf8(output.stdout)?;

    Ok(crate::git_helpers::parse_project_path(&url)
        .unwrap_or_else(|| "unknown/unknown".to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command_log::TerminalCommandSender;

    #[tokio::test]
    async fn muted_clone_does_not_log_cli_calls() {
        let (entries, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let tx = TerminalCommandSender::new(move |entry| {
            let _ = entries.send(entry);
        });
        let mut backend = crate::backend::create_backend(false);
        backend.set_tx(tx.clone());
        let client = GitlabClient {
            is_github: false,
            backend,
            tx: Some(tx),
            page_size: 30,
            api_per_page: 30,
            show_read_notifications: false,
            opened_pipeline: None,
        };

        let _ = client.clone().muted().list_local_tags().await;

        assert!(rx.try_recv().is_err());
    }
}

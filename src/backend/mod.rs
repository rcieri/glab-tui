//! The backend and the domain layer it serves never depend on `crate::event`
//! or `crate::app`: CLI calls are reported through
//! `command_log::TerminalCommandSender`, which the caller builds.

mod bounded_output;
mod capabilities;
mod cli_args;
mod cli_runner;
pub mod gh;
pub mod glab;
mod local_git;
pub(crate) mod logged_command;
pub mod rate_limit;
pub mod subprocess;

pub use capabilities::Capabilities;
pub(crate) use local_git::is_linked_worktree_of;

use crate::command_log::TerminalCommandSender;
use crate::domain::branches::Branch;
use crate::domain::contributions::FeedPage;
use crate::domain::deployments::{Deployment, Environment};
use crate::domain::issues::{EpicRef, Issue, IssueType, RelatedMrRef, Severity};
use crate::domain::job_trace::{JobTrace, TraceCursor, TraceUpdate};
use crate::domain::milestones::Milestone;
use crate::domain::mr::{DiscussionNote, MergeRequest};
use crate::domain::notifications::{Notification, NotificationDetail};
use crate::domain::pipelines::{Job, Pipeline};
use crate::domain::releases::Release;
use crate::domain::review::{DraftComment, ReviewEvent, ReviewedRange};
use crate::domain::runners::Runner;
use crate::domain::state_query::StateQuery;
use crate::scope::Scope;
use anyhow::Result;
use async_trait::async_trait;
use std::collections::HashMap;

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

    /// How an epic is written: `&12` on GitLab, and on GitHub the parent
    /// issue's `#12`.
    pub fn epic_reference_prefix(self) -> char {
        if self.is_github() { '#' } else { '&' }
    }

    pub fn mr_reference_prefix(self) -> &'static str {
        if self.is_github() { "#" } else { "!" }
    }

    /// What this host's backend can do in `scope`, without building one.
    pub fn capabilities(self, scope: &Scope) -> Capabilities {
        match self {
            BackendKind::GitLab => glab::capabilities(scope),
            BackendKind::GitHub => gh::capabilities(scope),
        }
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

/// A change of one classification of an issue (type, severity or epic).
/// `from` is what the issue has now, `to` is `None` to clear it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reassign<T> {
    pub from: Option<T>,
    pub to: Option<T>,
}

impl<T: PartialEq> Reassign<T> {
    /// `None` when `from` and `to` are the same, so nothing is sent.
    pub fn between(from: Option<T>, to: Option<T>) -> Option<Self> {
        (from != to).then_some(Self { from, to })
    }
}

/// What checking an MR/PR head out into its worktree did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorktreeCheckout {
    /// The worktree was added.
    Added,
    /// The worktree existed and was moved to the head.
    Moved,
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
    /// `Some(None)` removes the weight.
    pub weight: Option<Option<u64>>,
    pub confidential: Option<bool>,
    pub issue_type: Option<Reassign<IssueType>>,
    pub severity: Option<Reassign<Severity>>,
    pub epic: Option<Reassign<EpicRef>>,
    /// The labels the issue has now. A host that keeps the type or severity
    /// in labels takes off every one standing for a value it changes. Not a
    /// change itself, so `is_empty` ignores it.
    pub current_labels: Vec<String>,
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
            && self.issue_type.is_none()
            && self.severity.is_none()
            && self.epic.is_none()
    }
    /// Writes this update into `issue` the way a `kind` host applies it, so
    /// the listed row shows the edit before the refetch replaces it. The
    /// weight and the confidentiality wait for that refetch.
    pub fn apply_to(&self, issue: &mut Issue, kind: BackendKind) {
        if let Some(title) = &self.title {
            issue.title = title.clone();
        }
        if let Some(description) = &self.description {
            issue.description = Some(description.clone());
        }
        apply_list_change(
            &mut issue.labels,
            &self.add_labels,
            &self.remove_labels,
            |label| label.as_str(),
            |label| label.to_string(),
        );
        apply_list_change(
            &mut issue.assignees,
            &self.add_assignees,
            &self.remove_assignees,
            |assignee| assignee.username.as_str(),
            |username| crate::domain::issues::Assignee {
                username: username.to_string(),
            },
        );
        if let Some(milestone) = &self.milestone {
            issue.milestone =
                milestone_title(milestone).map(|title| crate::domain::issues::Milestone {
                    title: title.to_string(),
                    iid: 0,
                    id: 0,
                    state: String::new(),
                });
        }
        if let Some(due_date) = &self.due_date {
            issue.due_date = Some(due_date.clone());
        }
        if let Some(change) = &self.issue_type {
            let cleared = kind.is_gitlab().then_some(IssueType::Issue);
            issue.issue_type = change.to.clone().or(cleared);
        }
        if let Some(change) = &self.severity {
            issue.severity = change.to;
        }
        if let Some(change) = &self.epic {
            issue.epic = change.to.clone();
        }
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
    /// Writes this update into `mr` the way the host applies it, so the
    /// listed row shows the edit before the refetch replaces it.
    pub fn apply_to(&self, mr: &mut MergeRequest) {
        if let Some(title) = &self.title {
            mr.title = title.clone();
        }
        if let Some(description) = &self.description {
            mr.description = Some(description.clone());
        }
        apply_list_change(
            &mut mr.labels,
            &self.add_labels,
            &self.remove_labels,
            |label| label.as_str(),
            |label| label.to_string(),
        );
        apply_list_change(
            &mut mr.assignees,
            &self.add_assignees,
            &self.remove_assignees,
            |assignee| assignee.username.as_str(),
            |username| crate::domain::mr::Assignee {
                username: username.to_string(),
            },
        );
        apply_list_change(
            &mut mr.reviewers,
            &self.add_reviewers,
            &self.remove_reviewers,
            |reviewer| reviewer.username.as_str(),
            |username| crate::domain::mr::Reviewer {
                username: username.to_string(),
                is_team: false,
            },
        );
        if let Some(milestone) = &self.milestone {
            mr.milestone = milestone_title(milestone).map(|title| crate::domain::mr::Milestone {
                title: title.to_string(),
            });
        }
        if let Some(target_branch) = &self.target_branch {
            mr.target_branch = target_branch.clone();
        }
        if let Some(draft) = self.draft {
            mr.draft = draft;
        }
    }
}

/// Removes the `remove` names from `items`, then appends each `add` name
/// not listed yet.
fn apply_list_change<T>(
    items: &mut Vec<T>,
    add: &[String],
    remove: &[String],
    name: impl Fn(&T) -> &str,
    make: impl Fn(&str) -> T,
) {
    items.retain(|item| !remove.iter().any(|r| r == name(item)));
    for added in add {
        if !items.iter().any(|item| name(item) == added) {
            items.push(make(added));
        }
    }
}

/// The milestone an edit sets: `None` for the empty and `--` values that
/// clear it.
fn milestone_title(value: &str) -> Option<&str> {
    (!value.is_empty() && value != "--").then_some(value)
}

/// What `WebTarget::View` opens. Each backend maps it to its CLI's
/// subcommand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewEntity {
    Issue,
    MergeRequest,
    Release,
}

/// A page `Backend::open_in_browser` opens.
#[derive(Clone, Copy, Debug)]
pub enum WebTarget<'a> {
    /// An issue, MR/PR or release, opened by the CLI's `view` subcommand.
    View {
        project: &'a str,
        entity: ViewEntity,
        id: &'a str,
    },
    Pipeline {
        project: &'a str,
        id: &'a str,
    },
    Workflow {
        project: &'a str,
        workflow: &'a str,
    },
    Milestone {
        project: &'a str,
        milestone: &'a Milestone,
    },
    Runner {
        scope: &'a Scope,
        runner_id: u64,
    },
    Branch {
        project: &'a str,
        branch: &'a str,
    },
    Environment {
        project: &'a str,
        name: &'a str,
    },
    /// A job's page, whose URL the host listed with the job.
    Job {
        web_url: &'a str,
    },
}

impl WebTarget<'_> {
    /// How the Terminal tab labels the call that opens it.
    pub fn log_label(&self) -> &'static str {
        match self {
            WebTarget::View { .. } => "Opening in Browser",
            WebTarget::Pipeline { .. } => "Opening Pipeline in Browser",
            WebTarget::Workflow { .. } => "Opening Workflow in Browser",
            WebTarget::Milestone { .. } => "Opening Milestone in Browser",
            WebTarget::Runner { .. } => "Opening Runner in Browser",
            WebTarget::Branch { .. } => "Opening Branch in Browser",
            WebTarget::Environment { .. } => "Opening Environment in Browser",
            WebTarget::Job { .. } => "Opening Job in Browser",
        }
    }
}

/// Everything one host's CLI can do. Each area is its own sub-trait, so a
/// feature adds methods to the area it belongs to.
#[async_trait]
pub trait Backend:
    IssueOps
    + MrOps
    + ReviewOps
    + CiOps
    + DeploymentOps
    + RunnerOps
    + ReleaseOps
    + MilestoneOps
    + NotificationOps
    + RepoOps
    + Send
    + Sync
{
    fn kind(&self) -> BackendKind;

    fn set_tx(&mut self, tx: TerminalCommandSender);

    /// What this backend can do in `scope`. A method outside it returns an
    /// error there.
    fn capabilities(&self, scope: &Scope) -> Capabilities;

    /// The states to list from the server for a tab whose State column
    /// filter shows `filtered`. Rows of other states are filtered out on the
    /// client, so a backend that cannot narrow lists every state.
    fn server_state_query(&self, _scope: &Scope, _filtered: StateQuery) -> StateQuery {
        StateQuery::All
    }

    /// The most rows one `list_issues` or `list_mrs` call returns for these
    /// arguments. A listing that long may have left older rows out.
    fn max_listed_rows(&self, scope: &Scope, page_size: usize, per_request: usize) -> usize;

    async fn open_in_browser(&self, target: WebTarget<'_>) -> Result<()>;
}

#[async_trait]
pub trait IssueOps: Send + Sync {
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
    /// The epics `project`'s issues can join (GitLab: those of its group and
    /// the groups above), or on GitHub the open issues that can be a parent.
    async fn list_epics(&self, project: &str) -> Result<Vec<EpicRef>>;
    /// The types an issue of `project` can have. On GitHub those of the
    /// repository's Issue Types, else the standard ones kept as labels.
    async fn list_issue_types(&self, project: &str) -> Result<Vec<IssueType>>;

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
    async fn update_issue_weight(
        &self,
        project: &str,
        iid: u64,
        weight: Option<u64>,
    ) -> Result<()> {
        self.update_issue(
            project,
            iid,
            &IssueUpdate {
                weight: Some(weight),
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
}

#[async_trait]
pub trait MrOps: Send + Sync {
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
    /// The unified diff from the reviewed commit to the head commit, built
    /// with git in a local clone of `project`.
    async fn get_mr_diff_between(
        &self,
        project: &str,
        iid: u64,
        range: &ReviewedRange,
    ) -> Result<String>;
    /// The whole MR/PR diff at the range's head, `base_sha...head_sha`, built
    /// with git in a local clone of `project`, so it describes the same head
    /// as `get_mr_diff_between`.
    async fn get_mr_diff_at(
        &self,
        project: &str,
        iid: u64,
        range: &ReviewedRange,
    ) -> Result<String>;
    /// Checks the head commit of MR/PR `iid` out detached at `worktree`,
    /// fetching that commit into `checkout` first when it lacks it. Adds the
    /// worktree when the path is free, else moves the existing one, which
    /// must be a worktree of `checkout`. Leaves the branch, index and working
    /// tree of `checkout` alone.
    async fn check_out_mr_worktree(
        &self,
        project: &str,
        iid: u64,
        checkout: &str,
        worktree: &str,
    ) -> Result<WorktreeCheckout>;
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

    // ── MR review state (approval + mergeability) ──
    /// Bulk-fetch both readiness axes, and on GitLab the head pipeline, for
    /// the given MR iids.
    ///
    /// Returns a per-iid triple; any element may be `None`, meaning *unknown*
    /// (for the head pipeline also: the MR has none). An absent map entry
    /// likewise means unknown for that MR.
    async fn list_mr_state(&self, project: &str, iids: &[u64]) -> Result<MrStateMap>;
}

#[async_trait]
pub trait ReviewOps: Send + Sync {
    async fn list_mr_notes(&self, project: &str, mr_iid: u64) -> Result<Vec<DiscussionNote>>;
    /// The head commit the viewer last reviewed and the current head commit.
    /// `None` when the viewer never reviewed it. On GitLab, which has no
    /// review object, the viewer's latest note or approval counts as the review.
    async fn find_reviewed_range(&self, project: &str, iid: u64) -> Result<Option<ReviewedRange>>;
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
    /// Replaces the body of a pushed comment of MR/PR `mr_iid`.
    async fn edit_comment(
        &self,
        project: &str,
        mr_iid: u64,
        comment: &DiscussionNote,
        body: &str,
    ) -> Result<()>;
    async fn delete_comment(
        &self,
        project: &str,
        mr_iid: u64,
        comment: &DiscussionNote,
    ) -> Result<()>;
}

#[async_trait]
pub trait CiOps: Send + Sync {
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

    /// The status of one pipeline, in GitLab's vocabulary (`running`,
    /// `success`, `canceled`, ...) like `list_pipelines` reports it.
    async fn get_pipeline_status(&self, project: &str, pipeline_id: u64) -> Result<String>;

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

    // ── Actions ──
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
}

#[async_trait]
pub trait RunnerOps: Send + Sync {
    async fn list_runners(&self, scope: &Scope, page_size: usize) -> Result<Vec<Runner>>;
    async fn pause_runner(&self, scope: &Scope, runner_id: u64) -> Result<()>;
    async fn resume_runner(&self, scope: &Scope, runner_id: u64) -> Result<()>;
    async fn update_runner_description(
        &self,
        scope: &Scope,
        runner_id: u64,
        description: &str,
    ) -> Result<()>;
}

#[async_trait]
pub trait ReleaseOps: Send + Sync {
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
}

#[async_trait]
pub trait MilestoneOps: Send + Sync {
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
}

#[async_trait]
pub trait NotificationOps: Send + Sync {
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
}

#[async_trait]
pub trait DeploymentOps: Send + Sync {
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
}

#[async_trait]
pub trait RepoOps: Send + Sync {
    /// Branches of the checkout glab-tui runs in, remote-tracking ones included.
    async fn list_local_branches(&self) -> Result<Vec<String>>;
    /// Tags of the checkout glab-tui runs in.
    async fn list_local_tags(&self) -> Result<Vec<String>>;

    async fn list_branches(&self, scope: &Scope, page_size: usize) -> Result<Vec<Branch>>;
    async fn create_branch(&self, project: &str, branch_name: &str, ref_branch: &str)
    -> Result<()>;
    async fn delete_branch(&self, project: &str, branch_name: &str) -> Result<()>;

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
}

/// Approval, mergeability, head pipeline and check status per MR/PR iid, each
/// `None` when unknown. Only GitLab reports a head pipeline, only GitHub a
/// check status, which is also `None` for a PR without checks.
pub type MrStateMap = HashMap<
    u64,
    (
        Option<crate::domain::mr_state::ApprovalState>,
        Option<crate::domain::mr_state::MergeabilityState>,
        Option<crate::domain::pipelines::Pipeline>,
        Option<crate::domain::mr_state::CheckStatus>,
    ),
>;

/// Merge indexed batch results, tolerating partial failure.
///
/// A failed batch shouldn't poison the batches that did succeed — the caller
/// (src/fetch.rs) already degrades a missing entry to "—" per row. But if every
/// batch failed, surface the error rather than returning a suspiciously-empty
/// `Ok(HashMap::new())`, which the caller cannot distinguish from "no MRs had
/// state". Sorting first keeps both which error surfaces and which duplicate
/// key wins tied to batch order rather than completion order.
pub(crate) fn merge_tolerating_partial_failure(
    mut results: Vec<(usize, Result<MrStateMap>)>,
) -> Result<MrStateMap> {
    results.sort_by_key(|(index, _)| *index);

    let mut merged = HashMap::new();
    let mut last_err = None;
    let mut any_batch_succeeded = false;

    for (_, result) in results {
        match result {
            Ok(state) => {
                any_batch_succeeded = true;
                merged.extend(state);
            }
            Err(e) => last_err = Some(e),
        }
    }

    if !any_batch_succeeded && let Some(e) = last_err {
        return Err(e);
    }

    Ok(merged)
}

pub fn create_backend(project_url_contains_github: bool) -> Box<dyn Backend> {
    if project_url_contains_github {
        Box::new(gh::GhBackend::new())
    } else {
        Box::new(glab::GlabBackend::new())
    }
}

/// Percent-encodes `s` for one URL path segment: every byte outside RFC 3986
/// unreserved characters, `/` included, becomes `%XX`.
pub(crate) fn encode_path_segment(s: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(s.len());
    for byte in s.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(char::from(HEX[usize::from(byte >> 4)]));
            encoded.push(char::from(HEX[usize::from(byte & 0x0F)]));
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_issue_update_shows_every_changed_field_on_the_issue() {
        let mut issue: Issue = serde_json::from_value(serde_json::json!({
            "iid": 7,
            "title": "Old",
            "state": "opened",
            "labels": ["bug", "ui"],
            "updated_at": "2026-01-01T00:00:00Z",
            "author": {"username": "ann"},
            "milestone": {"title": "v1"},
            "assignees": [{"username": "ann"}],
            "description": "old text"
        }))
        .unwrap();
        let update = IssueUpdate {
            title: Some("New".to_string()),
            description: Some("new text".to_string()),
            add_labels: vec!["docs".to_string(), "ui".to_string()],
            remove_labels: vec!["bug".to_string()],
            add_assignees: vec!["bob".to_string()],
            remove_assignees: vec!["ann".to_string()],
            milestone: Some("--".to_string()),
            due_date: Some("2026-12-24".to_string()),
            ..IssueUpdate::default()
        };

        update.apply_to(&mut issue, BackendKind::GitLab);

        assert_eq!(issue.title, "New");
        assert_eq!(issue.description.as_deref(), Some("new text"));
        assert_eq!(issue.labels, ["ui", "docs"]);
        let assignees: Vec<&str> = issue
            .assignees
            .iter()
            .map(|a| a.username.as_str())
            .collect();
        assert_eq!(assignees, ["bob"]);
        assert!(issue.milestone.is_none());
        assert_eq!(issue.due_date.as_deref(), Some("2026-12-24"));
    }

    #[test]
    fn an_issue_update_shows_its_classification_as_the_host_keeps_it() {
        let epic = |iid| EpicRef {
            id: iid,
            iid,
            title: "Auth".to_string(),
            url: String::new(),
        };
        let classified = |issue_type, severity, epic| {
            let mut issue: Issue = serde_json::from_value(serde_json::json!({
                "iid": 7,
                "title": "t",
                "state": "opened",
                "updated_at": "2026-01-01T00:00:00Z",
                "author": {"username": "ann"}
            }))
            .unwrap();
            issue.issue_type = issue_type;
            issue.severity = severity;
            issue.epic = epic;
            issue
        };
        let shown_after = |to: Issue, kind| {
            let mut issue = classified(Some(IssueType::Task), Some(Severity::S2), Some(epic(12)));
            let update = IssueUpdate {
                issue_type: Reassign::between(issue.issue_type.clone(), to.issue_type),
                severity: Reassign::between(issue.severity, to.severity),
                epic: Reassign::between(issue.epic.clone(), to.epic),
                ..IssueUpdate::default()
            };
            update.apply_to(&mut issue, kind);
            (issue.issue_type, issue.severity, issue.epic)
        };

        let changed = classified(
            Some(IssueType::Incident),
            Some(Severity::S1),
            Some(epic(15)),
        );
        assert_eq!(
            shown_after(changed, BackendKind::GitLab),
            (
                Some(IssueType::Incident),
                Some(Severity::S1),
                Some(epic(15))
            )
        );
        assert_eq!(
            shown_after(classified(None, None, None), BackendKind::GitLab),
            (Some(IssueType::Issue), None, None)
        );
        assert_eq!(
            shown_after(classified(None, None, None), BackendKind::GitHub),
            (None, None, None)
        );
    }

    #[test]
    fn an_mr_update_shows_every_changed_field_on_the_mr() {
        let mut mr: MergeRequest = serde_json::from_value(serde_json::json!({
            "iid": 2,
            "title": "Old",
            "state": "opened",
            "labels": ["bug"],
            "updated_at": "2026-01-01T00:00:00Z",
            "author": {"username": "ann"},
            "reviewers": [{"username": "carl"}],
            "target_branch": "main",
            "draft": true,
            "description": "old text"
        }))
        .unwrap();
        let update = MrUpdate {
            add_labels: vec!["ui".to_string()],
            add_assignees: vec!["ann".to_string()],
            add_reviewers: vec!["dora".to_string()],
            remove_reviewers: vec!["carl".to_string()],
            milestone: Some("v2".to_string()),
            target_branch: Some("release".to_string()),
            draft: Some(false),
            ..MrUpdate::default()
        };

        update.apply_to(&mut mr);

        assert_eq!(mr.title, "Old");
        assert_eq!(mr.description.as_deref(), Some("old text"));
        assert_eq!(mr.labels, ["bug", "ui"]);
        let assignees: Vec<&str> = mr.assignees.iter().map(|a| a.username.as_str()).collect();
        assert_eq!(assignees, ["ann"]);
        let reviewers: Vec<&str> = mr.reviewers.iter().map(|r| r.username.as_str()).collect();
        assert_eq!(reviewers, ["dora"]);
        assert_eq!(mr.milestone.map(|m| m.title).as_deref(), Some("v2"));
        assert_eq!(mr.target_branch, "release");
        assert!(!mr.draft);
    }

    #[test]
    fn path_segment_encoding_escapes_everything_but_unreserved_bytes() {
        assert_eq!(encode_path_segment("feat/x"), "feat%2Fx");
        assert_eq!(encode_path_segment("a b"), "a%20b");
        assert_eq!(encode_path_segment("fix#1"), "fix%231");
        assert_eq!(encode_path_segment("100%"), "100%25");
        assert_eq!(encode_path_segment("v1.2_x-y~z"), "v1.2_x-y~z");
        assert_eq!(encode_path_segment("é"), "%C3%A9");
    }

    // ── merging concurrently-fetched MR-state batches (tolerate partial) ──

    fn mr_state_for(iid: u64) -> MrStateMap {
        let mut state: MrStateMap = HashMap::new();
        state.insert(iid, (None, None, None, None));
        state
    }

    #[test]
    fn merge_tolerating_partial_failure_keeps_the_batches_that_succeeded() {
        // src/fetch.rs degrades a missing entry to "—" per row, so one bad
        // batch must not discard the state the others returned.
        let results: Vec<(usize, Result<MrStateMap>)> = vec![
            (1, Err(anyhow::anyhow!("batch 2 was truncated"))),
            (0, Ok(mr_state_for(7))),
            (2, Ok(mr_state_for(9))),
        ];

        let merged =
            merge_tolerating_partial_failure(results).expect("successful batches still count");

        assert_eq!(merged.len(), 2);
        assert!(merged.contains_key(&7));
        assert!(merged.contains_key(&9));
    }

    #[test]
    fn merge_tolerating_partial_failure_errors_when_every_batch_failed() {
        // An empty map here is indistinguishable from "no MRs had state".
        let results: Vec<(usize, Result<MrStateMap>)> = vec![
            (1, Err(anyhow::anyhow!("batch 2 was truncated"))),
            (0, Err(anyhow::anyhow!("batch 1 was truncated"))),
        ];

        let err = merge_tolerating_partial_failure(results)
            .expect_err("a total failure must not look like an empty result");

        // The last batch in batch order, not whichever finished last.
        assert!(err.to_string().contains("batch 2 was truncated"));
    }

    #[test]
    fn merge_tolerating_partial_failure_treats_an_empty_batch_as_a_success() {
        // An empty response is a successful batch, not a failure, so it must
        // not push the merge onto the "every batch failed" path.
        let results: Vec<(usize, Result<MrStateMap>)> = vec![(0, Ok(HashMap::new()))];

        let merged = merge_tolerating_partial_failure(results)
            .expect("an empty batch is a success, not a failure");

        assert!(merged.is_empty());
    }
}

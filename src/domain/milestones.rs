use crate::domain::client::GitlabClient;
use crate::domain::issues::Issue;
use anyhow::Result;
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize, Serialize, Clone, Default)]
pub struct Milestone {
    #[serde(default)]
    pub id: u64,
    #[serde(default)]
    pub iid: u64,
    #[serde(default)]
    pub title: String,
    pub description: Option<String>,
    #[serde(default)]
    pub state: String,
    pub start_date: Option<String>,
    pub due_date: Option<String>,
    #[serde(default)]
    pub created_at: String,
    /// Project context (`namespace/project`). Only meaningful in repository scope;
    /// in group scope this contains the group name and cannot be passed to
    /// per-project issue listing commands.
    #[serde(default)]
    pub project_path: String,
    /// The milestone's page as GitLab reports it. `None` on GitHub, whose
    /// milestone page `GhBackend` builds from the project and number.
    #[serde(default)]
    pub web_url: Option<String>,
    /// The milestone belongs to a group, not a project: GitLab reports a
    /// `group_id` for it. Its `project_path` is then the group path, which
    /// `glab milestone edit`/`delete` take as `--group`, not `-R`.
    #[serde(default)]
    pub group_milestone: bool,
}

pub async fn list_milestones(
    client: &GitlabClient,
    scope: &crate::scope::Scope,
) -> Result<Vec<Milestone>> {
    client
        .backend
        .list_milestones(scope, client.page_size)
        .await
}

pub async fn list_milestone_issues(
    client: &GitlabClient,
    project_path: &str,
    milestone_iid: u64,
    milestone_title: &str,
) -> Result<Vec<Issue>> {
    client
        .backend
        .list_milestone_issues(
            project_path,
            milestone_iid,
            milestone_title,
            client.page_size,
        )
        .await
}

pub async fn update_milestone_state(
    client: &GitlabClient,
    project_path: &str,
    milestone: &Milestone,
    close: bool,
) -> Result<()> {
    client
        .backend
        .update_milestone_state(project_path, milestone, close)
        .await
}

pub async fn update_milestone(
    client: &GitlabClient,
    project_path: &str,
    milestone: &Milestone,
    title: &str,
    description: &str,
    start_date: Option<&str>,
    due_date: Option<&str>,
) -> Result<()> {
    client
        .backend
        .update_milestone(
            project_path,
            milestone,
            title,
            description,
            start_date,
            due_date,
        )
        .await
}

pub async fn delete_milestone(
    client: &GitlabClient,
    project_path: &str,
    milestone: &Milestone,
) -> Result<()> {
    client
        .backend
        .delete_milestone(project_path, milestone)
        .await
}

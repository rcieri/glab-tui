//! Environments and deployments domain models, plus the Environments tab's
//! deployment view, rollback, and stop behavior.
//!
//! # Environments Tab
//!
//! - `view_deployments` (`Enter`) fetches the highlighted environment's
//!   deployments, and `Event::DeploymentsFetched` goes through
//!   `App::show_deployments`, which ignores an environment no longer
//!   highlighted and keeps the focus and the selected deployment (by id) when
//!   the shown environment is refetched. `App::discard_stale_deployments`
//!   drops them once another environment is highlighted.
//! - `EnvironmentDeployments::is_focused` decides where navigation goes:
//!   `handlers::tabs::handle_focused_deployments_key` takes
//!   `j`/`k`/arrows/`Home`/`End` and `Esc`/`Backspace` (unfocus) before the
//!   environment list sees them. Focus only counts while the detail pane is on
//!   screen (`detail_visible` and a `detail_rect` from the last frame), so
//!   hiding it with `q` or a terminal too short to stack it below the list
//!   hands the keys back to the environment list. `focus_deployments` defaults
//!   to `Tab`, which is also `global.configure`, so the event loop skips the
//!   configure check while `App::is_deployments_focus_key` holds (deployments
//!   listed on the Environments tab). `,` still opens the Configure View there.
//! - The detail pane shows the deployments table over
//!   `build_deployment_document` for the selected one. Without listed
//!   deployments it shows `build_environment_document`, whose content lists the
//!   configured action keys.
//! - `rollback_deployment` (`R`) and `stop_environment` (`d`) open
//!   `ConfirmAction::RollbackDeployment` / `StopEnvironment` (both default to
//!   Cancel). GitLab rolls back by re-running the deployment's job
//!   (`Deployment::job_id`), so a deployment without one is refused before the
//!   dialog opens. GitHub rolls back by creating a deployment of the commit,
//!   which deploys nothing by itself: it only takes effect once a workflow
//!   running `on: deployment` picks it up, and the dialog says so. A
//!   successful rollback refetches the environment list and its deployments.
//! - `view_deployment_log` (`e`) fetches the deployment job's trace and opens
//!   it in the editor from `Event::DeploymentLogFetched`. Like
//!   `pending_job_trace_editor` on the Jobs tab, `App::pending_deployment_log`
//!   records the request: a second `e` while it is in flight starts no second
//!   fetch, and `App::take_pending_deployment_log` opens the log only while
//!   that deployment is still selected on the Environments tab. GitHub
//!   deployments carry no job, so like `start_job` the action is not available
//!   there, and `build_environment_document`'s action list leaves it out.

use crate::domain::client::GitlabClient;
use anyhow::Result;
use serde::{Deserialize, Serialize};

const SHORT_SHA_LEN: usize = 8;

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct Environment {
    pub id: u64,
    pub name: String,
    pub state: String,
    #[serde(default)]
    pub external_url: Option<String>,
    #[serde(default)]
    pub last_deployment: Option<Deployment>,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct Deployment {
    pub id: u64,
    pub iid: u64,
    pub ref_name: String,
    pub tag: bool,
    pub sha: String,
    pub status: String,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub environment: Option<EnvironmentInfo>,
    #[serde(default)]
    pub deployable: Option<Deployable>,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub user: Option<DeploymentUser>,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct EnvironmentInfo {
    pub name: String,
    #[serde(default)]
    pub external_url: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct Deployable {
    pub id: u64,
    pub name: String,
    #[serde(default)]
    pub status: Option<String>,
    /// Whether the job ran for a tag. GitLab reports it on the deploy job,
    /// not on the deployment.
    #[serde(default)]
    pub tag: bool,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct DeploymentUser {
    pub username: String,
}

impl Deployment {
    /// The CI job that ran this deployment, the one a rollback re-runs on
    /// GitLab. GitHub deployments carry none.
    pub fn job_id(&self) -> Option<u64> {
        self.deployable.as_ref().map(|job| job.id)
    }

    /// The SHA abbreviated the way GitLab and GitHub show it.
    pub fn short_sha(&self) -> &str {
        self.sha.get(..SHORT_SHA_LEN).unwrap_or(&self.sha)
    }
}

pub async fn list_environments(
    client: &GitlabClient,
    scope: &crate::scope::Scope,
) -> Result<Vec<Environment>> {
    client
        .backend
        .list_environments(scope, client.page_size)
        .await
}

pub async fn list_deployments(
    client: &GitlabClient,
    scope: &crate::scope::Scope,
    environment: Option<&str>,
) -> Result<Vec<Deployment>> {
    client
        .backend
        .list_deployments(scope, client.page_size, environment)
        .await
}

pub async fn stop_environment(
    client: &GitlabClient,
    project: &str,
    environment: &Environment,
) -> Result<()> {
    client.backend.stop_environment(project, environment).await
}

pub async fn rollback_deployment(
    client: &GitlabClient,
    project: &str,
    environment: &str,
    deployment: &Deployment,
) -> Result<()> {
    client
        .backend
        .rollback_deployment(project, environment, deployment)
        .await
}

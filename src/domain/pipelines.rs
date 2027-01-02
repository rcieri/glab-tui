//! Pipelines, their jobs, and the child pipelines their trigger jobs start.
//!
//! `process_pipeline_jobs` turns the jobs an API lists into the rows shown: it
//! splits the matrix off a job's name, keeps only the newest run of each job and
//! orders them by stage.

use crate::domain::client::GitlabClient;
use crate::domain::job_trace::{JobTrace, TraceCursor, TraceUpdate};
use anyhow::Result;
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct Pipeline {
    pub id: u64,
    pub status: String,
    pub r#ref: String,
    pub updated_at: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub display_title: String,
    #[serde(default)]
    pub event: String,
    #[serde(default)]
    pub head_sha: String,
    #[serde(default)]
    pub actor_login: String,
    #[serde(default)]
    pub duration_seconds: Option<u64>,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub project_path: String,
    #[serde(default)]
    pub web_url: Option<String>,
    /// Filled when the API lists the commit with the pipeline (GitHub).
    /// GitLab reports it only with each job, see `triggering_commit`.
    #[serde(default)]
    pub commit: Option<CommitSummary>,
}

/// The commit a pipeline ran for, as far as the API reports it.
#[derive(Debug, Deserialize, Serialize, Clone, Default, PartialEq, Eq)]
pub struct CommitSummary {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub author_name: String,
}

impl Pipeline {
    pub fn id(&self) -> u64 {
        self.id
    }
    pub fn status(&self) -> &str {
        &self.status
    }
    pub fn ref_branch(&self) -> &str {
        &self.r#ref
    }
    pub fn updated_at(&self) -> &str {
        &self.updated_at
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn display_title(&self) -> &str {
        &self.display_title
    }
    pub fn event(&self) -> &str {
        &self.event
    }
    pub fn head_sha(&self) -> &str {
        &self.head_sha
    }
    pub fn actor_login(&self) -> &str {
        &self.actor_login
    }
    pub fn duration_seconds(&self) -> Option<u64> {
        self.duration_seconds
    }
    pub fn created_at(&self) -> Option<&str> {
        self.created_at.as_deref()
    }
    pub fn source(&self) -> Option<&str> {
        self.source.as_deref()
    }
    /// Whether `self` was read after `other`, comparing `updated_at`. A
    /// timestamp that does not parse is never the later one.
    pub fn is_updated_after(&self, other: &Pipeline) -> bool {
        use crate::utils::format::parse_rfc3339;
        match (
            parse_rfc3339(&self.updated_at),
            parse_rfc3339(&other.updated_at),
        ) {
            (Some(this), Some(other)) => this > other,
            (Some(_), None) => true,
            (None, _) => false,
        }
    }
    /// Whether this read of the pipeline left out its actor or duration.
    pub fn lacks_actor_or_duration(&self) -> bool {
        self.actor_login.is_empty() || self.duration_seconds.is_none()
    }
    /// Fills what this read of the pipeline left out from `other`, another
    /// read of it: the actor, and the duration while both have the same
    /// status.
    pub fn fill_missing_from(&mut self, other: &Pipeline) {
        if self.actor_login.is_empty() {
            self.actor_login = other.actor_login.clone();
        }
        if self.duration_seconds.is_none() && self.status == other.status {
            self.duration_seconds = other.duration_seconds;
        }
    }
}

#[derive(Debug, Default, Deserialize, Serialize, Clone)]
pub struct Job {
    pub id: u64,
    pub status: String,
    pub stage: String,
    pub name: String,
    /// The name the API reported, before `process_pipeline_jobs` splits a
    /// matrix job's name into `name` and `matrix`.
    #[serde(default)]
    pub api_name: String,
    #[serde(skip)]
    pub matrix: Option<String>,
    #[serde(default)]
    pub duration_seconds: Option<u64>,
    #[serde(default)]
    pub runner: Option<String>,
    #[serde(default)]
    pub needs: Vec<String>,
    #[serde(default)]
    pub web_url: Option<String>,
    #[serde(default)]
    pub queued_seconds: Option<u64>,
    /// Why a failed job failed, in words (`script failure`, `step "Test"
    /// failed`). `None` when it did not fail or the API gave no reason.
    #[serde(default)]
    pub failure_reason: Option<String>,
    #[serde(default)]
    pub artifact_file_types: Vec<String>,
    #[serde(default)]
    pub commit: Option<CommitSummary>,
    /// The steps of a GitHub job, in run order. GitLab jobs have none.
    #[serde(default)]
    pub steps: Vec<JobStep>,
}

/// One step of a GitHub Actions job.
#[derive(Debug, Default, Deserialize, Serialize, Clone, PartialEq, Eq)]
pub struct JobStep {
    pub name: String,
    /// Normalised like `Job::status` (`success`, `failed`, `running`, ...).
    pub status: String,
    #[serde(default)]
    pub duration_seconds: Option<u64>,
}

impl Job {
    pub fn id(&self) -> u64 {
        self.id
    }
    pub fn status(&self) -> &str {
        &self.status
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn stage(&self) -> &str {
        &self.stage
    }
    pub fn matrix(&self) -> Option<&str> {
        self.matrix.as_deref()
    }
    pub fn duration_seconds(&self) -> Option<u64> {
        self.duration_seconds
    }
    pub fn runner(&self) -> Option<&str> {
        self.runner.as_deref()
    }
    pub fn needs(&self) -> &[String] {
        &self.needs
    }
    pub fn is_failed(&self) -> bool {
        self.status == "failed"
    }
    /// Whether the job has started, so it has a log to read. A manual,
    /// skipped or still queued job has none, and neither has a GitHub job
    /// still running. On GitHub a finished job's log is also withheld until
    /// its whole run completes, which `App::selected_job_has_log` checks.
    pub fn has_log(&self, is_github: bool) -> bool {
        match self.status.as_str() {
            "success" | "failed" | "canceled" | "cancelled" => true,
            "running" => !is_github,
            _ => false,
        }
    }
    /// Whether the job is still queued or running.
    pub fn is_in_progress(&self) -> bool {
        matches!(self.status.as_str(), "running" | "pending")
    }
    pub fn set_name(&mut self, name: String) {
        self.name = name;
    }
    pub fn set_matrix(&mut self, matrix: Option<String>) {
        self.matrix = matrix;
    }
}

/// The job a pipeline opens on: the first failed one in the order the Jobs
/// tab lists them, or `None` when nothing failed.
pub fn first_failed_job<'a>(jobs: impl IntoIterator<Item = &'a Job>) -> Option<&'a Job> {
    jobs.into_iter().find(|job| job.is_failed())
}

/// What started a pipeline or run, in words. `source` is GitLab's pipeline
/// `source` or GitHub's run `event`. A merge request pipeline names its
/// merge request when `git_ref` is GitLab's `refs/merge-requests/<iid>/head`.
/// A source with no wording of its own is shown with its underscores spaced.
pub fn trigger_label(source: &str, git_ref: &str) -> String {
    let label = match source {
        "push" => "push",
        "web" | "workflow_dispatch" => "manual run",
        "trigger" => "trigger token",
        "schedule" => "schedule",
        "api" => "api",
        "pipeline" => "pipeline",
        "parent_pipeline" => "parent pipeline",
        "merge_request_event" => {
            return match merge_request_iid(git_ref) {
                Some(iid) => format!("merge request !{iid}"),
                None => "merge request".to_string(),
            };
        }
        "pull_request" | "pull_request_target" => "pull request",
        "merge_group" => "merge queue",
        "workflow_call" => "reusable workflow",
        "workflow_run" => "another workflow",
        other => return other.replace('_', " "),
    };
    label.to_string()
}

fn merge_request_iid(git_ref: &str) -> Option<u64> {
    git_ref
        .strip_prefix("refs/merge-requests/")?
        .split('/')
        .next()?
        .parse()
        .ok()
}

impl Pipeline {
    /// What started this pipeline, `None` when the host did not say.
    pub fn trigger(&self) -> Option<String> {
        self.source
            .as_deref()
            .filter(|source| !source.is_empty())
            .map(|source| trigger_label(source, &self.r#ref))
    }
}

/// A `trigger:` job in a parent pipeline. GitLab keeps these out of
/// `/pipelines/:id/jobs` and serves them from `/pipelines/:id/bridges`.
#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct Bridge {
    pub id: u64,
    pub status: String,
    pub name: String,
    /// `None` for a trigger that has not spawned a pipeline yet, e.g. a
    /// `manual` one still waiting on someone.
    #[serde(rename = "downstream_pipeline")]
    pub downstream: Option<Downstream>,
}

/// The pipeline a bridge points at. GitLab embeds only these fields here —
/// no `source`, no `duration`, no `user`.
#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct Downstream {
    pub id: u64,
    pub status: String,
    pub r#ref: String,
    pub sha: String,
    pub created_at: Option<String>,
    pub updated_at: String,
    /// Names the child's project, which a `trigger: project:` job puts in
    /// another project than the parent's.
    pub web_url: Option<String>,
}

/// One level of the descent: the child pipelines reached through a parent's
/// bridges, plus the triggers that have not spawned anything yet.
#[derive(Debug, Default, Clone)]
pub struct ChildLevel {
    pub children: Vec<Pipeline>,
    pub pending: Vec<PendingTrigger>,
}

/// A `trigger:` job that has not spawned its pipeline yet — `manual`, `created`,
/// or failed before it got there. There is nothing to navigate into, so it is
/// kept out of the pipeline rows and rendered after them.
#[derive(Debug, Clone)]
pub struct PendingTrigger {
    /// The bridge's own job id, which is what
    /// `POST /projects/:id/jobs/:job_id/play` takes to start it.
    pub bridge_id: u64,
    pub name: String,
    pub status: String,
}

/// The upper-case word a pipeline or job status is shown and filtered by
/// (`"success"` → `"SUCCESS"`, `"canceled"` → `"CANCEL"`); a status with no
/// word of its own is returned as it is.
pub fn status_display(raw: &str) -> &str {
    match raw {
        "success" => "SUCCESS",
        "failed" => "FAILED",
        "running" => "RUNNING",
        "canceled" | "cancelled" | "canceling" => "CANCEL",
        "pending" => "PENDING",
        "skipped" => "SKIP",
        "manual" => "MANUAL",
        "created" | "waiting_for_resource" | "waiting_for_callback" | "preparing" | "scheduled" => {
            "PENDING"
        }
        other => other,
    }
}

/// Split a parent pipeline's bridges into the two kinds of row its level shows.
/// A spawned bridge becomes its downstream pipeline, carrying the trigger job's
/// name so the row says which trigger produced it.
pub fn bridges_to_level(bridges: Vec<Bridge>) -> ChildLevel {
    let mut level = ChildLevel::default();
    for bridge in bridges {
        match bridge.downstream {
            Some(downstream) => level.children.push(Pipeline {
                id: downstream.id,
                status: downstream.status,
                r#ref: downstream.r#ref,
                updated_at: downstream.updated_at,
                name: bridge.name,
                display_title: String::new(),
                event: CHILD_SOURCE.to_string(),
                head_sha: downstream.sha,
                actor_login: String::new(),
                duration_seconds: None,
                created_at: downstream.created_at,
                source: Some(CHILD_SOURCE.to_string()),
                project_path: downstream
                    .web_url
                    .as_deref()
                    .and_then(crate::git_helpers::parse_project_path_from_web_url)
                    .unwrap_or_default(),
                web_url: downstream.web_url,
                commit: None,
            }),
            None => level.pending.push(PendingTrigger {
                bridge_id: bridge.id,
                name: bridge.name,
                status: bridge.status,
            }),
        }
    }
    level
}

/// What GitLab calls the source of a pipeline reached through a bridge.
const CHILD_SOURCE: &str = "parent_pipeline";

/// The commit `pipeline` ran for: GitHub lists it with the run, GitLab only
/// with each of the pipeline's jobs.
pub fn triggering_commit<'a>(pipeline: &'a Pipeline, jobs: &'a [Job]) -> Option<&'a CommitSummary> {
    pipeline
        .commit
        .as_ref()
        .or_else(|| jobs.iter().find_map(|job| job.commit.as_ref()))
}

pub fn process_pipeline_jobs(all_jobs: Vec<Job>) -> Vec<Job> {
    let all_jobs: Vec<Job> = all_jobs
        .into_iter()
        .map(|mut job_item| {
            let name = job_item.name.clone();
            if let (Some(bracket_start), Some(bracket_end)) = (name.rfind('['), name.rfind(']')) {
                if bracket_end == name.len() - 1 {
                    let matrix_content = name[bracket_start + 1..bracket_end].trim().to_string();
                    let base_name = name[..bracket_start].trim().to_string();
                    job_item.name = base_name;
                    job_item.matrix = Some(matrix_content);
                }
            } else if let (Some(paren_start), Some(paren_end)) = (name.rfind('('), name.rfind(')'))
                && paren_end == name.len() - 1
            {
                let matrix_content = name[paren_start + 1..paren_end].trim().to_string();
                let base_name = name[..paren_start].trim().to_string();
                job_item.name = base_name;
                job_item.matrix = Some(matrix_content);
            }
            job_item.api_name = name;
            job_item
        })
        .collect();

    let mut stage_min_id = std::collections::HashMap::new();
    for j in all_jobs.iter() {
        let stage = j.stage.clone();
        let entry = stage_min_id.entry(stage).or_insert(j.id);
        if j.id < *entry {
            *entry = j.id;
        }
    }

    let mut deduplicated: std::collections::HashMap<(String, Option<String>), Job> =
        std::collections::HashMap::new();
    for job in all_jobs {
        let key = (job.name.clone(), job.matrix.clone());
        let entry = deduplicated.entry(key).or_insert_with(|| job.clone());
        if job.id > entry.id {
            *entry = job;
        }
    }
    let mut all_jobs: Vec<Job> = deduplicated.into_values().collect();

    all_jobs.sort_by(|a, b| {
        let min_a = stage_min_id.get(&a.stage).cloned().unwrap_or(0);
        let min_b = stage_min_id.get(&b.stage).cloned().unwrap_or(0);
        if min_a != min_b {
            min_a.cmp(&min_b)
        } else if a.stage != b.stage {
            a.stage.cmp(&b.stage)
        } else {
            a.id.cmp(&b.id)
        }
    });

    all_jobs
}

pub async fn list_pipelines(
    client: &GitlabClient,
    scope: &crate::scope::Scope,
) -> Result<Vec<Pipeline>> {
    client
        .backend
        .list_pipelines(scope, client.page_size, client.api_per_page)
        .await
}

pub async fn find_branch_pipeline(
    client: &GitlabClient,
    project_path: &str,
    branch: &str,
) -> Result<Option<Pipeline>> {
    client
        .backend
        .find_branch_pipeline(project_path, branch)
        .await
}

pub async fn get_pipeline(
    client: &GitlabClient,
    project_path: &str,
    pipeline_id: u64,
) -> Result<Pipeline> {
    client.backend.get_pipeline(project_path, pipeline_id).await
}

pub async fn get_pipeline_status(
    client: &GitlabClient,
    project_path: &str,
    pipeline_id: u64,
) -> Result<String> {
    client
        .backend
        .get_pipeline_status(project_path, pipeline_id)
        .await
}

pub async fn list_pipeline_jobs(
    client: &GitlabClient,
    project_path: &str,
    pipeline_id: u64,
) -> Result<Vec<Job>> {
    client
        .backend
        .list_pipeline_jobs(project_path, pipeline_id, client.page_size)
        .await
}

pub async fn list_pipeline_bridges(
    client: &GitlabClient,
    project_path: &str,
    pipeline_id: u64,
) -> Result<Vec<Bridge>> {
    client
        .backend
        .list_pipeline_bridges(project_path, pipeline_id, client.page_size)
        .await
}

pub async fn get_job_trace(
    client: &GitlabClient,
    project_path: &str,
    job_id: u64,
) -> Result<JobTrace> {
    client.backend.get_job_trace(project_path, job_id).await
}

/// What a job's log gained since `cursor`, for follow mode.
pub async fn get_job_trace_since(
    client: &GitlabClient,
    project_path: &str,
    job_id: u64,
    cursor: &TraceCursor,
) -> Result<TraceUpdate> {
    client
        .backend
        .get_job_trace_since(project_path, job_id, cursor)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn normalize_github_status(status: &str, conclusion: Option<&str>) -> String {
        if status == "completed" {
            match conclusion {
                Some("success") => "success",
                Some("failure") => "failed",
                Some("cancelled") => "canceled",
                Some("skipped") => "skipped",
                _ => "failed",
            }
        } else if status == "in_progress" {
            "running"
        } else {
            "pending"
        }
        .to_string()
    }

    #[test]
    fn test_normalize_github_status() {
        assert_eq!(
            normalize_github_status("completed", Some("success")),
            "success"
        );
        assert_eq!(
            normalize_github_status("completed", Some("failure")),
            "failed"
        );
        assert_eq!(
            normalize_github_status("completed", Some("cancelled")),
            "canceled"
        );
        assert_eq!(
            normalize_github_status("completed", Some("skipped")),
            "skipped"
        );
        assert_eq!(normalize_github_status("in_progress", None), "running");
        assert_eq!(normalize_github_status("queued", None), "pending");
        assert_eq!(normalize_github_status("waiting", None), "pending");
    }

    fn jobs(json: serde_json::Value) -> Vec<Job> {
        serde_json::from_value(json).expect("jobs fixture")
    }

    #[test]
    fn the_first_failed_job_is_the_first_one_listed_not_the_lowest_id() {
        let listed = jobs(serde_json::json!([
            {"id": 9, "status": "success", "stage": "build", "name": "compile"},
            {"id": 7, "status": "failed", "stage": "test", "name": "unit"},
            {"id": 3, "status": "failed", "stage": "test", "name": "lint"}
        ]));
        assert_eq!(first_failed_job(&listed).map(|job| job.id), Some(7));
    }

    #[test]
    fn no_job_is_the_first_failed_one_when_nothing_failed() {
        let listed = jobs(serde_json::json!([
            {"id": 1, "status": "success", "stage": "build", "name": "compile"},
            {"id": 2, "status": "manual", "stage": "deploy", "name": "prod"}
        ]));
        assert!(first_failed_job(&listed).is_none());
    }

    #[test]
    fn only_a_started_job_has_a_log_and_a_running_github_job_has_none_yet() {
        let has_log = |status: &str, is_github: bool| {
            Job {
                status: status.to_string(),
                ..Default::default()
            }
            .has_log(is_github)
        };
        for status in ["success", "failed", "canceled"] {
            assert!(has_log(status, false), "{status}");
            assert!(has_log(status, true), "{status}");
        }
        assert!(has_log("running", false));
        assert!(!has_log("running", true));
        for status in ["manual", "skipped", "pending", "created"] {
            assert!(!has_log(status, false), "{status}");
        }
    }

    #[test]
    fn a_trigger_reads_in_words_and_a_merge_request_names_its_number() {
        let label = |source, git_ref| trigger_label(source, git_ref);
        assert_eq!(label("push", "main"), "push");
        assert_eq!(label("schedule", "main"), "schedule");
        assert_eq!(label("workflow_dispatch", "main"), "manual run");
        assert_eq!(label("web", "main"), "manual run");
        assert_eq!(label("parent_pipeline", "main"), "parent pipeline");
        assert_eq!(
            label("merge_request_event", "refs/merge-requests/12/head"),
            "merge request !12"
        );
        assert_eq!(label("merge_request_event", "feature"), "merge request");
        assert_eq!(label("pull_request", "feature"), "pull request");
        assert_eq!(label("repository_dispatch", "main"), "repository dispatch");
    }

    #[test]
    fn a_pipeline_without_a_reported_source_has_no_trigger() {
        let pipeline = |source: Option<&str>| -> Pipeline {
            serde_json::from_value(serde_json::json!({
                "id": 1, "status": "success", "ref": "main", "updated_at": "",
                "source": source
            }))
            .expect("pipeline fixture")
        };
        assert_eq!(
            pipeline(Some("schedule")).trigger().as_deref(),
            Some("schedule")
        );
        assert_eq!(pipeline(Some("")).trigger(), None);
        assert_eq!(pipeline(None).trigger(), None);
    }

    #[test]
    fn test_process_pipeline_jobs() {
        let input_jobs = vec![
            Job {
                id: 101,
                status: "success".into(),
                stage: "build".into(),
                name: "compile-code".into(),
                matrix: None,
                duration_seconds: None,
                runner: None,
                ..Default::default()
            },
            Job {
                id: 102,
                status: "failed".into(),
                stage: "test".into(),
                name: "run-tests".into(),
                matrix: None,
                duration_seconds: None,
                runner: None,
                ..Default::default()
            },
            Job {
                id: 103,
                status: "success".into(),
                stage: "test".into(),
                name: "run-tests".into(),
                matrix: None,
                duration_seconds: None,
                runner: None,
                ..Default::default()
            },
            Job {
                id: 104,
                status: "running".into(),
                stage: "build".into(),
                name: "compile-code".into(),
                matrix: None,
                duration_seconds: None,
                runner: None,
                ..Default::default()
            },
        ];

        let processed = process_pipeline_jobs(input_jobs);

        assert_eq!(processed.len(), 2);
        let build_job = processed.iter().find(|j| j.name == "compile-code").unwrap();
        assert_eq!(build_job.id, 104);
        assert_eq!(build_job.status, "running");

        let test_job = processed.iter().find(|j| j.name == "run-tests").unwrap();
        assert_eq!(test_job.id, 103);
        assert_eq!(test_job.status, "success");

        assert_eq!(processed[0].stage, "build");
        assert_eq!(processed[1].stage, "test");
    }

    #[test]
    fn test_process_pipeline_jobs_matrix_parsing() {
        let input_jobs = vec![
            Job {
                id: 201,
                status: "success".into(),
                stage: "test".into(),
                name: "run-tests [ubuntu, unit]".into(),
                matrix: None,
                duration_seconds: None,
                runner: None,
                ..Default::default()
            },
            Job {
                id: 202,
                status: "failed".into(),
                stage: "test".into(),
                name: "run-tests [windows, integration]".into(),
                matrix: None,
                duration_seconds: None,
                runner: None,
                ..Default::default()
            },
            Job {
                id: 203,
                status: "running".into(),
                stage: "test".into(),
                name: "run-tests [ubuntu, unit]".into(),
                matrix: None,
                duration_seconds: None,
                runner: None,
                ..Default::default()
            },
            Job {
                id: 204,
                status: "success".into(),
                stage: "test".into(),
                name: "lint".into(),
                matrix: None,
                duration_seconds: None,
                runner: None,
                ..Default::default()
            },
        ];

        let processed = process_pipeline_jobs(input_jobs);
        assert_eq!(processed.len(), 3);

        let ubuntu = processed
            .iter()
            .find(|j| j.matrix.as_deref() == Some("ubuntu, unit"))
            .unwrap();
        assert_eq!(ubuntu.name, "run-tests");
        assert_eq!(ubuntu.api_name, "run-tests [ubuntu, unit]");
        assert_eq!(ubuntu.id, 203);

        let windows = processed
            .iter()
            .find(|j| j.matrix.as_deref() == Some("windows, integration"))
            .unwrap();
        assert_eq!(windows.name, "run-tests");
        assert_eq!(windows.id, 202);
    }

    #[test]
    fn test_process_pipeline_jobs_github_matrix_parsing() {
        let input_jobs = vec![Job {
            id: 301,
            status: "completed".into(),
            stage: "build".into(),
            name: "test-matrix (ubuntu-latest, 20)".into(),
            matrix: None,
            duration_seconds: None,
            runner: None,
            ..Default::default()
        }];
        let processed = process_pipeline_jobs(input_jobs);
        assert_eq!(processed.len(), 1);
        assert_eq!(processed[0].name, "test-matrix");
        assert_eq!(processed[0].matrix.as_deref(), Some("ubuntu-latest, 20"));
        assert_eq!(processed[0].api_name, "test-matrix (ubuntu-latest, 20)");
    }

    #[test]
    fn test_deserialize_bridges_spawned_and_pending() {
        let raw = r#"[
            {
                "id": 91,
                "name": "trigger:build",
                "stage": "triggers",
                "status": "success",
                "downstream_pipeline": {
                    "id": 2001,
                    "sha": "f62a4b2fb89754372a346f24659212eb8da13601",
                    "ref": "main",
                    "status": "running",
                    "created_at": "2026-09-05T10:00:00.000Z",
                    "updated_at": "2026-09-05T10:05:00.000Z",
                    "web_url": "https://example.com/diaspora/pipelines/2001"
                }
            },
            {
                "id": 92,
                "name": "trigger:deploy",
                "stage": "triggers",
                "status": "manual",
                "downstream_pipeline": null
            }
        ]"#;

        let bridges: Vec<Bridge> = serde_json::from_str(raw).expect("bridges response");

        assert_eq!(bridges.len(), 2);

        assert_eq!(bridges[0].name, "trigger:build");
        let downstream = bridges[0]
            .downstream
            .as_ref()
            .expect("spawned bridge carries a downstream pipeline");
        assert_eq!(downstream.id, 2001);
        assert_eq!(downstream.status, "running");
        assert_eq!(downstream.r#ref, "main");

        assert_eq!(bridges[1].name, "trigger:deploy");
        assert_eq!(bridges[1].status, "manual");
        assert!(
            bridges[1].downstream.is_none(),
            "a trigger that never spawned has no downstream pipeline"
        );
    }

    #[test]
    fn a_child_is_in_the_project_its_web_url_names() {
        let bridges: Vec<Bridge> = serde_json::from_value(serde_json::json!([{
            "id": 91, "status": "success", "name": "trigger:deploy",
            "downstream_pipeline": {
                "id": 2001, "status": "running", "ref": "main", "sha": "f62a4b2",
                "created_at": null, "updated_at": "2026-09-05T10:05:00.000Z",
                "web_url": "https://gitlab.example.com/ops/deploy/-/pipelines/2001"
            }
        }]))
        .expect("bridges fixture");

        let child = &bridges_to_level(bridges).children[0];

        assert_eq!(child.project_path, "ops/deploy");
        assert_eq!(
            child.web_url.as_deref(),
            Some("https://gitlab.example.com/ops/deploy/-/pipelines/2001")
        );
    }

    #[test]
    fn test_bridges_split_into_children_and_pending_triggers() {
        let bridges = vec![
            Bridge {
                id: 91,
                status: "success".into(),
                name: "trigger:build".into(),
                downstream: Some(Downstream {
                    id: 2001,
                    status: "running".into(),
                    r#ref: "main".into(),
                    sha: "f62a4b2".into(),
                    created_at: Some("2026-09-05T10:00:00.000Z".into()),
                    updated_at: "2026-09-05T10:05:00.000Z".into(),
                    web_url: None,
                }),
            },
            Bridge {
                id: 92,
                status: "manual".into(),
                name: "trigger:deploy".into(),
                downstream: None,
            },
        ];

        let level = bridges_to_level(bridges);

        assert_eq!(
            level.children.len(),
            1,
            "only bridges that spawned a pipeline become navigable rows"
        );
        let child = &level.children[0];
        assert_eq!(
            child.id, 2001,
            "row identity comes from the downstream pipeline"
        );
        assert_eq!(child.status, "running");
        assert_eq!(child.r#ref, "main");
        assert_eq!(child.head_sha, "f62a4b2");
        assert_eq!(
            child.name, "trigger:build",
            "the trigger job name is what identifies a child in the list"
        );
        assert_eq!(child.source.as_deref(), Some("parent_pipeline"));
        assert_eq!(
            child.duration_seconds, None,
            "GitLab does not embed a duration in downstream_pipeline"
        );

        assert_eq!(level.pending.len(), 1);
        let pending = &level.pending[0];
        assert_eq!(
            pending.bridge_id, 92,
            "the bridge's own job id is what POST /jobs/:id/play needs"
        );
        assert_eq!(pending.name, "trigger:deploy");
        assert_eq!(pending.status, "manual");
    }
}

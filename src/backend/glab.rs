use super::bounded_output::CapturedStdout;
use super::cli_args::{normalize_labels, strip_ats};
use super::cli_runner::CliRunner;
use super::local_git;
use super::{
    Backend, Capabilities, CiOps, DeploymentOps, IssueOps, MilestoneOps, MrOps, MrStateMap,
    NotificationOps, ReleaseOps, RepoOps, ReviewOps, RunnerOps, ViewEntity, WebTarget,
    merge_tolerating_partial_failure,
};
use crate::command_log::{Program, TerminalCommandSender};
use crate::domain::branches::Branch;
use crate::domain::contributions::FeedPage;
use crate::domain::deployments::{Deployment, Environment};
use crate::domain::issues::{Issue, RelatedMrRef};
use crate::domain::job_trace::{JOB_TRACE_MAX_BYTES, JobTrace, TraceCursor, TraceUpdate};
use crate::domain::labels::Label;
use crate::domain::milestones::Milestone;
use crate::domain::mr::{
    DiscussionNote, MR_DIFF_MAX_BYTES, MergeMethod, MergeMethods, MergeRequest, PlainMerge,
    ensure_complete_diff,
};
use crate::domain::notifications::{Notification, NotificationDetail, NotificationTarget};
use crate::domain::pipelines::{Job, Pipeline};
use crate::domain::releases::Release;
use crate::domain::review::{DraftComment, ReviewEvent, ReviewedRange};
use crate::domain::runners::{Runner, RunnerType};
use crate::domain::state_query::StateQuery;
use crate::scope::Scope;
use anyhow::{Context, Result};
use async_trait::async_trait;
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex};

/// GitLab rejects a job log `byte_limit` above 500 KiB.
const GITLAB_TRACE_RANGE_MAX_BYTES: usize = 500 * 1024;

/// GitLab caps `per_page` at 100.
const GITLAB_MAX_PER_PAGE: usize = 100;

fn parse_glab_issue(raw: &str) -> Result<Issue> {
    Ok(serde_json::from_str(raw)?)
}

fn parse_glab_issues(raw: &str) -> Result<Vec<Issue>> {
    Ok(serde_json::from_str(raw)?)
}

/// Number of `--per-page per_request` calls needed to cover a `page_size` item budget.
fn page_count(page_size: usize, per_request: usize) -> usize {
    page_size.div_ceil(per_request.max(1)).max(1)
}

/// GitLab's `mergeRequests(iids: [...])` GraphQL connection caps results at
/// 100 nodes when no `first:` argument is given. `page_size` (src/config.rs)
/// is user-configurable above that, so a single query can silently drop MRs
/// past the 100th — they'd render "—" on both axes with no error. Chunk so
/// no single query can exceed the cap.
const MR_STATE_QUERY_BATCH_SIZE: usize = 100;

/// Split `iids` into batches of at most `batch_size`, preserving order.
fn chunk_iids(iids: &[u64], batch_size: usize) -> Vec<&[u64]> {
    if batch_size == 0 {
        return vec![iids];
    }
    iids.chunks(batch_size).collect()
}

/// The project path originates from `git remote get-url` and is interpolated
/// into a GraphQL query string, so it must be constrained before use.
/// Permits only the characters that legitimately appear in a GitLab path.
pub fn validate_project_path(path: &str) -> anyhow::Result<()> {
    if path.is_empty() {
        anyhow::bail!("empty project path");
    }
    let ok = path
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '-' | '_' | '.'));
    if !ok {
        anyhow::bail!("project path contains unsupported characters: {path}");
    }
    let segments: Vec<&str> = path.split('/').collect();
    if segments.len() < 2 || segments.iter().any(|s| s.is_empty()) {
        anyhow::bail!("expected a project path of the form owner/project: {path}");
    }
    Ok(())
}

#[derive(Deserialize)]
struct GiProject {
    path_with_namespace: String,
}

pub fn parse_group_projects(raw: &str) -> anyhow::Result<Vec<String>> {
    let projects: Vec<GiProject> = serde_json::from_str(raw)?;
    Ok(projects
        .into_iter()
        .map(|p| p.path_with_namespace)
        .collect())
}

/// The `status` of the pipeline `GET /projects/{id}/pipelines/{pipeline_id}`
/// returns.
fn parse_pipeline_status(raw: &str) -> Result<String> {
    #[derive(Deserialize)]
    struct PipelineStatus {
        status: String,
    }
    let pipeline: PipelineStatus =
        serde_json::from_str(raw).context("parsing the pipeline status")?;
    Ok(pipeline.status)
}

/// `merge_method` of a GitLab project: whether a plain merge writes a merge
/// commit, and whether the branch must be rebased onto its target first.
#[derive(Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum ProjectMergeMethod {
    Merge,
    RebaseMerge,
    Ff,
}

/// `squash_option` of a GitLab project. glab prints `""` for a server that
/// does not report it, which squashes only when asked, as `default_off` does.
#[derive(Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum SquashOption {
    Never,
    Always,
    DefaultOn,
    #[serde(alias = "")]
    DefaultOff,
}

/// GitLab picks merge commit vs. fast-forward per project (`merge_method`),
/// and lets each merge squash unless `squash_option` forbids or forces it.
/// `Merge` is `glab mr merge` without a method flag, a fast-forward on `ff`
/// projects. `Rebase` stands for `glab mr merge --rebase`, which projects
/// requiring a linear history (`ff`, `rebase_merge`) need for a branch
/// behind its target, so it stays offered when the project always squashes.
fn parse_project_merge_methods(raw: &str) -> Result<MergeMethods> {
    #[derive(Deserialize)]
    struct ProjectMergeSettings {
        merge_method: ProjectMergeMethod,
        squash_option: SquashOption,
    }
    let settings: ProjectMergeSettings =
        serde_json::from_str(raw.trim()).context("parsing `glab repo view` merge settings")?;
    let merge_method = settings.merge_method;
    let allows_rebase = match merge_method {
        ProjectMergeMethod::Merge => false,
        ProjectMergeMethod::RebaseMerge | ProjectMergeMethod::Ff => true,
    };
    let squash_option = settings.squash_option;
    let squashes_always = squash_option == SquashOption::Always;
    let allowed: Vec<MergeMethod> = [
        (MergeMethod::Merge, !squashes_always),
        (MergeMethod::Squash, squash_option != SquashOption::Never),
        (MergeMethod::Rebase, allows_rebase),
    ]
    .into_iter()
    .filter_map(|(method, is_allowed)| is_allowed.then_some(method))
    .collect();
    let preferred = match squash_option {
        SquashOption::Always | SquashOption::DefaultOn => MergeMethod::Squash,
        SquashOption::Never | SquashOption::DefaultOff => MergeMethod::Merge,
    };
    let plain_merge = match merge_method {
        ProjectMergeMethod::Ff => PlainMerge::FastForward,
        ProjectMergeMethod::Merge | ProjectMergeMethod::RebaseMerge => PlainMerge::MergeCommit,
    };
    let methods = MergeMethods::new(&allowed, Some(preferred))
        .ok_or_else(|| anyhow::anyhow!("the project allows no merge method"))?
        .with_plain_merge(plain_merge);
    Ok(if squashes_always {
        methods.squashing_every_merge()
    } else {
        methods
    })
}

/// One runner's details from the bulk GraphQL query: its tags, when it was
/// last contacted, and the version and IP of its most recently contacted
/// manager. An absent manager value stays `None`, never `Some("")`.
#[derive(Debug, Default, Deserialize, Clone)]
struct GiRunnerDetails {
    #[serde(default)]
    tag_list: Vec<String>,
    contacted_at: Option<String>,
    #[serde(default)]
    version: Option<String>,
    ip_address: Option<String>,
}

/// Parse the runner-details GraphQL response into runner id -> details.
///
/// GraphQL is all-or-nothing: a top-level `errors` array or a missing
/// `data.project` shape yields `None`, and every runner keeps unknown
/// details rather than a half-parsed set. A malformed runner id or a
/// manager without a contact time drops only that runner's extras.
fn parse_runner_details_response(json: &str) -> Option<HashMap<u64, GiRunnerDetails>> {
    let root: serde_json::Value = serde_json::from_str(json).ok()?;
    if root.get("errors").and_then(|e| e.as_array()).is_some() {
        return None;
    }
    let nodes = root
        .get("data")?
        .get("project")?
        .get("runners")?
        .get("nodes")?
        .as_array()?
        .clone();

    let mut details = HashMap::new();
    for node in nodes {
        let Some(id) = node
            .get("id")
            .and_then(|v| v.as_str())
            .and_then(parse_gid_number)
        else {
            continue;
        };
        let tag_list = node
            .get("tagList")
            .and_then(|t| t.as_array())
            .map(|tags| {
                tags.iter()
                    .filter_map(|tag| tag.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        let contacted_at = node
            .get("contactedAt")
            .and_then(|c| c.as_str())
            .filter(|c| !c.is_empty())
            .map(String::from);

        // The most recently contacted manager names the runner's version and
        // IP; GitLab deprecated the runner's own fields in 17.0.
        let newest_manager = node
            .get("managers")
            .and_then(|m| m.get("nodes"))
            .and_then(|n| n.as_array())
            .and_then(|managers| {
                managers
                    .iter()
                    .filter_map(|m| {
                        m.get("contactedAt")
                            .and_then(|c| c.as_str())
                            .map(|contacted_at| (contacted_at, m))
                    })
                    .max_by(|(left, _), (right, _)| left.cmp(right))
                    .map(|(_, m)| m)
            });
        let version = newest_manager
            .and_then(|m| m.get("version"))
            .and_then(|v| v.as_str())
            .filter(|v| !v.is_empty())
            .map(String::from);
        let ip_address = newest_manager
            .and_then(|m| m.get("ipAddress"))
            .and_then(|v| v.as_str())
            .filter(|v| !v.is_empty())
            .map(String::from);

        details.insert(
            id,
            GiRunnerDetails {
                tag_list,
                contacted_at,
                version,
                ip_address,
            },
        );
    }
    Some(details)
}

/// The numeric id at the end of any GraphQL global id
/// (`gid://gitlab/Ci::Runner/9876` -> `9876`).
fn parse_gid_number(gid: &str) -> Option<u64> {
    gid.rsplit('/').next()?.parse().ok()
}

/// GitLab refuses more than 20 ids in one `pipelines(ids:)` argument.
const PIPELINE_IDS_PER_ALIAS: usize = 20;

/// Aliased `pipelines(ids:)` fields per query: 5 × 20 covers one page of 100.
const PIPELINE_ALIASES_PER_QUERY: usize = 5;

const PIPELINE_DETAILS_QUERY_BATCH_SIZE: usize =
    PIPELINE_IDS_PER_ALIAS * PIPELINE_ALIASES_PER_QUERY;

/// A pipeline's duration and the user who ran it, both missing from
/// `GET /projects/:id/pipelines`. `duration` is null until a pipeline finishes.
#[derive(Debug, Default, Clone, PartialEq)]
struct GiPipelineDetails {
    duration_seconds: Option<u64>,
    actor: Option<String>,
}

/// The GraphQL query reading duration and user for `ids` (at most
/// `PIPELINE_DETAILS_QUERY_BATCH_SIZE`), one alias `p<N>` per 20 ids.
fn pipeline_details_query(project: &str, ids: &[u64]) -> String {
    let aliases = ids
        .chunks(PIPELINE_IDS_PER_ALIAS)
        .enumerate()
        .map(|(alias, chunk)| {
            let gids = chunk
                .iter()
                .map(|id| format!("\"gid://gitlab/Ci::Pipeline/{id}\""))
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "p{alias}: pipelines(ids: [{gids}]) {{ nodes {{ id duration user {{ username name }} }} }}"
            )
        })
        .collect::<Vec<_>>()
        .join(" ");
    format!("query {{ project(fullPath: \"{project}\") {{ {aliases} }} }}")
}

/// Parse the pipeline-details GraphQL response into pipeline id -> details.
///
/// A top-level `errors` array or a missing `data.project` yields `None`, so
/// every pipeline keeps unknown details. A malformed pipeline id drops only
/// that node.
fn parse_pipeline_details_response(json: &str) -> Option<HashMap<u64, GiPipelineDetails>> {
    let root: serde_json::Value = serde_json::from_str(json).ok()?;
    if root.get("errors").and_then(|e| e.as_array()).is_some() {
        return None;
    }
    let project = root.get("data")?.get("project")?.as_object()?;

    let mut details = HashMap::new();
    let nodes = project
        .values()
        .filter_map(|alias| alias.get("nodes").and_then(|n| n.as_array()))
        .flatten();
    for node in nodes {
        let Some(id) = node
            .get("id")
            .and_then(|v| v.as_str())
            .and_then(parse_gid_number)
        else {
            continue;
        };
        let duration_seconds = node
            .get("duration")
            .and_then(|d| d.as_f64())
            .map(|d| d.max(0.0) as u64);
        let user = node.get("user");
        let actor = ["username", "name"]
            .iter()
            .find_map(|field| {
                user.and_then(|u| u.get(field))
                    .and_then(|v| v.as_str())
                    .filter(|v| !v.is_empty())
            })
            .map(String::from);
        details.insert(
            id,
            GiPipelineDetails {
                duration_seconds,
                actor,
            },
        );
    }
    Some(details)
}

/// Parse the bulk MR-state GraphQL response.
///
/// A top-level `errors` array is a hard error: GraphQL is all-or-nothing, so a
/// single unknown field yields no data at all, and that must not be mistaken
/// for "this project has no approval state".
pub fn parse_mr_state_response(json: &str) -> anyhow::Result<MrStateMap> {
    use crate::domain::mr_state::{
        ApprovalState, MergeabilityState, derive_awaiting_you, is_transient_merge_status,
    };

    let root: serde_json::Value = serde_json::from_str(json)?;

    if let Some(errors) = root.get("errors").and_then(|e| e.as_array()) {
        let first = errors
            .first()
            .and_then(|e| e.get("message"))
            .and_then(|m| m.as_str())
            .unwrap_or("unknown GraphQL error");
        anyhow::bail!("GraphQL error: {first}");
    }

    let data = root
        .get("data")
        .ok_or_else(|| anyhow::anyhow!("GraphQL response has no data"))?;

    let current_user = data
        .get("currentUser")
        .and_then(|u| u.get("username"))
        .and_then(|u| u.as_str())
        .unwrap_or_default()
        .to_string();

    let nodes = data
        .get("project")
        .and_then(|p| p.get("mergeRequests"))
        .and_then(|m| m.get("nodes"))
        .and_then(|n| n.as_array())
        .cloned()
        .unwrap_or_default();

    let mut out = HashMap::new();
    for node in nodes {
        // GraphQL returns iid as a string. A malformed one drops that row only.
        let Some(iid) = node
            .get("iid")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<u64>().ok())
        else {
            continue;
        };

        let approved = node
            .get("approved")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let approved_by: Vec<String> = node
            .get("approvedBy")
            .and_then(|a| a.get("nodes"))
            .and_then(|n| n.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|u| u.get("username")?.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();

        let can_approve = node
            .get("userPermissions")
            .and_then(|p| p.get("canApprove"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        // Per-reviewer reviewState, NOT detailedMergeStatus: the latter is
        // precedence-ordered and masks this.
        let changes_requested = node
            .get("reviewers")
            .and_then(|r| r.get("nodes"))
            .and_then(|n| n.as_array())
            .map(|arr| {
                arr.iter().any(|r| {
                    r.get("mergeRequestInteraction")
                        .and_then(|i| i.get("reviewState"))
                        .and_then(|s| s.as_str())
                        .map(|s| s.eq_ignore_ascii_case("REQUESTED_CHANGES"))
                        .unwrap_or(false)
                })
            })
            .unwrap_or(false);

        let you_approved = !current_user.is_empty() && approved_by.contains(&current_user);

        // Your own review state, matched by username. Someone else having
        // reviewed must not set this.
        let you_reviewed = !current_user.is_empty()
            && (approved_by.contains(&current_user)
                || node
                    .get("reviewers")
                    .and_then(|r| r.get("nodes"))
                    .and_then(|n| n.as_array())
                    .map(|arr| {
                        arr.iter().any(|r| {
                            let is_me = r
                                .get("username")
                                .and_then(|u| u.as_str())
                                .map(|u| u == current_user)
                                .unwrap_or(false);
                            let reviewed = r
                                .get("mergeRequestInteraction")
                                .and_then(|i| i.get("reviewState"))
                                .and_then(|s| s.as_str())
                                .map(|s| !s.eq_ignore_ascii_case("UNREVIEWED"))
                                .unwrap_or(false);
                            is_me && reviewed
                        })
                    })
                    .unwrap_or(false));

        let approval = ApprovalState {
            approved,
            approvals_left: node
                .get("approvalsLeft")
                .and_then(|v| v.as_u64())
                .map(|v| v as u32),
            approvals_required: node
                .get("approvalsRequired")
                .and_then(|v| v.as_u64())
                .map(|v| v as u32),
            approved_by,
            changes_requested,
            you_approved,
            awaiting_you: derive_awaiting_you(can_approve, you_approved, approved),
            current_user: if current_user.is_empty() {
                None
            } else {
                Some(current_user.clone())
            },
            you_reviewed,
        };

        let raw_status = node
            .get("detailedMergeStatus")
            .and_then(|v| v.as_str())
            .unwrap_or_default();

        let mergeability = MergeabilityState {
            conflicts: node
                .get("conflicts")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            needs_rebase: node
                .get("shouldBeRebased")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            computing: is_transient_merge_status(raw_status),
        };

        let head_pipeline = node.get("headPipeline").and_then(parse_head_pipeline);

        out.insert(
            iid,
            (Some(approval), Some(mergeability), head_pipeline, None),
        );
    }
    Ok(out)
}

/// An MR's `headPipeline` in the shape `GET /projects/:id/merge_requests/:iid`
/// gives `head_pipeline`: the numeric id from the global id
/// (`gid://gitlab/Ci::Pipeline/12345`) and the status enum in lower case.
/// `None` for `null` or a node missing its id, status or update time.
fn parse_head_pipeline(node: &serde_json::Value) -> Option<Pipeline> {
    let text = |field: &str| node.get(field)?.as_str();
    Some(Pipeline {
        id: parse_gid_number(text("id")?)?,
        status: text("status")?.to_ascii_lowercase(),
        r#ref: text("ref").unwrap_or_default().to_string(),
        updated_at: text("updatedAt")?.to_string(),
        name: String::new(),
        display_title: String::new(),
        event: String::new(),
        head_sha: String::new(),
        actor_login: String::new(),
        duration_seconds: None,
        created_at: None,
        source: None,
        project_path: String::new(),
        web_url: None,
        commit: None,
    })
}

/// Assemble indexed responses into index order, failing on the first error.
///
/// Mirrors the `?` the sequential page loops used: one failed page fails the
/// whole fetch, because rendering a silently truncated list is worse than an
/// error. Sorting first means the surfaced error is the lowest-indexed
/// failure, not whichever task happened to lose the race.
fn ordered_or_first_error<T>(mut results: Vec<(usize, Result<T>)>) -> Result<Vec<T>> {
    results.sort_by_key(|(index, _)| *index);
    let mut ordered = Vec::with_capacity(results.len());
    for (_, result) in results {
        ordered.push(result?);
    }
    Ok(ordered)
}

/// First element of the JSON array a `glab … --output json` list printed.
/// `glab` is written in Go, where an empty nil slice marshals to `null`.
fn first_listed<T: serde::de::DeserializeOwned>(raw: &str) -> Result<Option<T>> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    let items: Option<Vec<T>> = serde_json::from_str(raw)?;
    Ok(items.and_then(|items| items.into_iter().next()))
}

fn parse_gitlab_todos(raw: &str) -> Result<Vec<Notification>> {
    #[derive(Deserialize)]
    struct GiTodo {
        id: serde_json::Value,
        project: GiTodoProject,
        target: GiTodoTarget,
        target_type: String,
        state: String,
        updated_at: String,
        #[serde(default)]
        author: Option<GiTodoAuthor>,
        #[serde(default)]
        action_name: Option<String>,
        #[serde(default)]
        target_url: Option<String>,
        #[serde(default)]
        body: Option<String>,
    }
    #[derive(Deserialize)]
    struct GiTodoProject {
        path_with_namespace: String,
    }
    #[derive(Deserialize)]
    struct GiTodoTarget {
        title: String,
        iid: u64,
        #[serde(default)]
        description: Option<String>,
    }
    #[derive(Deserialize)]
    struct GiTodoAuthor {
        username: String,
    }
    let todos: Vec<GiTodo> = serde_json::from_str(raw)?;
    Ok(todos
        .into_iter()
        .map(|item| {
            let id = match item.id {
                serde_json::Value::Number(n) => n.to_string(),
                serde_json::Value::String(s) => s,
                _ => String::new(),
            };
            // GitLab fills `body` with the note text for mentions and with
            // the target title for every other action.
            let body = item
                .body
                .filter(|body| !body.trim().is_empty() && *body != item.target.title)
                .or(item.target.description)
                .unwrap_or_default();
            Notification {
                id,
                project_path: item.project.path_with_namespace,
                title: item.target.title,
                target_type: item.target_type,
                target_iid: item.target.iid,
                state: item.state,
                updated_at: item.updated_at,
                author: item.author.map(|a| a.username).unwrap_or_default(),
                reason: item.action_name.unwrap_or_default(),
                web_url: item.target_url.unwrap_or_default(),
                body: Some(body),
                detail_api_path: None,
            }
        })
        .collect())
}

pub struct GlabBackend {
    cli: CliRunner,
}

/// Projects whose GitLab answered a ranged job log read with the whole log:
/// it predates `byte_offset`/`byte_limit` and ignores them. Process-wide
/// because every `GitlabClient` clone builds a fresh backend.
static PROJECTS_IGNORING_TRACE_RANGES: LazyLock<Mutex<HashSet<String>>> =
    LazyLock::new(Mutex::default);

fn ignores_trace_ranges(project: &str) -> bool {
    PROJECTS_IGNORING_TRACE_RANGES
        .lock()
        .is_ok_and(|projects| projects.contains(project))
}

fn remember_ignored_trace_ranges(project: &str) {
    if let Ok(mut projects) = PROJECTS_IGNORING_TRACE_RANGES.lock() {
        projects.insert(project.to_string());
    }
}

/// How one reply to a ranged job log read relates to the part already read.
#[derive(Debug, PartialEq)]
enum RangedReply<'a> {
    /// The requested range, filling `byte_limit`: the log may hold more.
    Chunk(&'a [u8]),
    /// The requested range, ending before `byte_limit`.
    Last(&'a [u8]),
    /// The whole log, which the server sent ignoring the range: what follows
    /// the read part.
    WholeLog(&'a [u8]),
    /// More than `byte_limit`, which a server honouring it never sends.
    Oversized,
    /// Lines up with the read part neither way: the log was rewritten.
    Misaligned,
}

/// Classifies `reply` to a read of at most `limit` bytes from
/// `read_to.resume_offset()`.
fn classify_ranged_reply<'a>(
    read_to: &TraceCursor,
    reply: &'a CapturedStdout,
    limit: usize,
) -> RangedReply<'a> {
    if reply.is_truncated {
        return RangedReply::Oversized;
    }
    if let Some(chunk) = read_to.new_bytes_in_resumed_read(&reply.bytes) {
        return if reply.bytes.len() < limit {
            RangedReply::Last(chunk)
        } else {
            RangedReply::Chunk(chunk)
        };
    }
    match read_to.new_bytes_in_full_read(&reply.bytes) {
        Some(rest) => RangedReply::WholeLog(rest),
        None => RangedReply::Misaligned,
    }
}

impl GlabBackend {
    pub fn new() -> Self {
        Self {
            cli: CliRunner::new(Program::Glab),
        }
    }

    fn encode_path(project: &str) -> String {
        project.replace('/', "%2F")
    }

    /// Fill tags, version, last contact and IP from one GraphQL query over the
    /// project's runners, the same bulk read that fills the Approval and
    /// Mergeable columns. A runner the query does not return (a group or
    /// project runner the token cannot read details of, which needs
    /// Maintainer on its owning group or project) still lists, with those
    /// fields unknown. GitLab stopped reporting a runner's own `ip_address`
    /// and deprecated its `version` in 17.0 in favour of the runner managers,
    /// so both come from the most recently contacted manager.
    async fn fill_runner_details(&self, project: &str, runners: &mut [Runner]) {
        if runners.is_empty() || validate_project_path(project).is_err() {
            return;
        }
        let first = runners.len().min(RUNNER_DETAILS_QUERY_MAX).to_string();
        let query = format!(
            "query {{ project(fullPath: \"{project}\") {{ runners(first: {first}) {{ nodes {{ \
             id tagList contactedAt managers {{ nodes {{ version ipAddress contactedAt }} }} \
             }} }} }} }}"
        );
        let raw = self
            .cli
            .run(
                &["api", "graphql", "-f", &format!("query={query}")],
                "Fetching Runner Details",
            )
            .await;
        let Ok(raw) = raw else {
            return;
        };
        let Some(details) = parse_runner_details_response(&raw) else {
            return;
        };
        for runner in runners.iter_mut() {
            let Some(details) = details.get(&runner.id) else {
                continue;
            };
            runner.tags = details.tag_list.clone();
            runner.contacted_at = details.contacted_at.clone();
            runner.version = details.version.clone();
            runner.ip_address = details.ip_address.clone();
        }
    }

    /// Fill duration and actor, which the pipeline list does not return, from
    /// GraphQL queries over the listed ids, 100 per query. A query that fails
    /// leaves its pipelines' fields unknown.
    async fn fill_pipeline_details(&self, project: &str, pipelines: &mut [Pipeline]) {
        if pipelines.is_empty() || validate_project_path(project).is_err() {
            return;
        }
        let ids: Vec<u64> = pipelines.iter().map(|p| p.id).collect();
        let requests: Vec<Vec<String>> = chunk_iids(&ids, PIPELINE_DETAILS_QUERY_BATCH_SIZE)
            .into_iter()
            .map(|batch| {
                vec![
                    "api".to_string(),
                    "graphql".to_string(),
                    "-f".to_string(),
                    format!("query={}", pipeline_details_query(project, batch)),
                ]
            })
            .collect();
        let responses = self
            .cli
            .run_concurrent(requests, "Fetching Pipeline Details")
            .await;

        let details: HashMap<u64, GiPipelineDetails> = responses
            .into_iter()
            .filter_map(|(_, raw)| raw.ok())
            .filter_map(|raw| parse_pipeline_details_response(&raw))
            .flatten()
            .collect();
        for pipeline in pipelines.iter_mut() {
            let Some(details) = details.get(&pipeline.id) else {
                continue;
            };
            pipeline.duration_seconds = details.duration_seconds;
            if let Some(actor) = &details.actor {
                pipeline.actor_login = actor.clone();
            }
        }
    }

    /// Newest pipeline built for `git_ref`. `glab ci list` orders by id,
    /// newest first, so the first row is the one wanted.
    async fn find_latest_pipeline_id(&self, project: &str, git_ref: &str) -> Result<Option<u64>> {
        #[derive(Deserialize)]
        struct ListedPipeline {
            id: u64,
        }
        let raw = self
            .cli
            .run(
                &[
                    "ci",
                    "list",
                    "--output",
                    "json",
                    "-R",
                    project,
                    "--ref",
                    git_ref,
                    "--per-page",
                    "1",
                ],
                "Finding Branch Pipeline",
            )
            .await?;
        let pipeline: Option<ListedPipeline> =
            first_listed(&raw).context("parsing `glab ci list` output")?;
        Ok(pipeline.map(|p| p.id))
    }

    async fn find_open_mr_iid(&self, project: &str, source_branch: &str) -> Result<Option<u64>> {
        #[derive(Deserialize)]
        struct ListedMr {
            iid: u64,
        }
        let raw = self
            .cli
            .run(
                &[
                    "mr",
                    "list",
                    "--output",
                    "json",
                    "-R",
                    project,
                    "--source-branch",
                    source_branch,
                    "--per-page",
                    "1",
                ],
                "Finding Branch MR",
            )
            .await?;
        let mr: Option<ListedMr> = first_listed(&raw).context("parsing `glab mr list` output")?;
        Ok(mr.map(|m| m.iid))
    }

    fn job_trace_endpoint(project: &str, job_id: u64) -> String {
        format!(
            "/projects/{}/jobs/{}/trace",
            Self::encode_path(project),
            job_id
        )
    }

    async fn read_job_trace(&self, endpoint: &str) -> Result<CapturedStdout> {
        self.cli
            .run_capped(&["api", endpoint], "Fetching Job Log", JOB_TRACE_MAX_BYTES)
            .await
    }

    /// Reads what the log gained since `cursor` with `byte_offset` and
    /// `byte_limit`, one chunk of at most `GITLAB_TRACE_RANGE_MAX_BYTES` per
    /// request. `None` when the replies do not line up with `cursor` and a full
    /// read has to settle it: the log was rewritten, or the server ignores the
    /// range and its whole log did not fit in one reply.
    async fn read_job_trace_ranges(
        &self,
        project: &str,
        endpoint: &str,
        cursor: &TraceCursor,
    ) -> Result<Option<TraceUpdate>> {
        let mut read_to = cursor.clone();
        let mut new_bytes = Vec::new();
        loop {
            let remaining = read_to.remaining_bytes();
            if remaining == 0 {
                return Ok(Some(cursor.append_update(new_bytes, true)));
            }
            let limit = (read_to.overlap_len() + remaining).min(GITLAB_TRACE_RANGE_MAX_BYTES);
            let ranged = format!(
                "{endpoint}?byte_offset={}&byte_limit={limit}",
                read_to.resume_offset()
            );
            let reply = self
                .cli
                .run_capped(&["api", &ranged], "Following Job Log", limit)
                .await?;
            match classify_ranged_reply(&read_to, &reply, limit) {
                RangedReply::Chunk(chunk) => {
                    new_bytes.extend_from_slice(chunk);
                    read_to.advance(chunk);
                }
                RangedReply::Last(chunk) => {
                    new_bytes.extend_from_slice(chunk);
                    return Ok(Some(cursor.append_update(new_bytes, false)));
                }
                RangedReply::WholeLog(rest) => {
                    remember_ignored_trace_ranges(project);
                    new_bytes.extend_from_slice(rest);
                    return Ok(Some(cursor.append_update(new_bytes, false)));
                }
                RangedReply::Oversized => {
                    remember_ignored_trace_ranges(project);
                    return Ok(None);
                }
                RangedReply::Misaligned => return Ok(None),
            }
        }
    }

    /// Build the `glab` arguments that fetch approval/mergeability state for
    /// one batch of iids (at most `MR_STATE_QUERY_BATCH_SIZE`, to stay under
    /// GitLab's 100-node connection cap — see `list_mr_state`).
    fn mr_state_batch_args(project: &str, iids: &[u64]) -> Vec<String> {
        // Query the exact iids the list returned, so there is no pagination drift.
        let iid_list = iids
            .iter()
            .map(|i| format!("\"{i}\""))
            .collect::<Vec<_>>()
            .join(", ");

        // Only fields verified present on the reference instance. GraphQL is
        // all-or-nothing: one unknown field blanks both axes.
        let query = format!(
            "query {{ currentUser {{ username }} \
             project(fullPath: \"{project}\") {{ \
             mergeRequests(iids: [{iid_list}]) {{ nodes {{ \
             iid approved approvalsLeft approvalsRequired \
             userPermissions {{ canApprove }} \
             approvedBy {{ nodes {{ username }} }} \
             reviewers {{ nodes {{ username mergeRequestInteraction {{ reviewState }} }} }} \
             conflicts shouldBeRebased detailedMergeStatus \
             headPipeline {{ id status ref updatedAt }} \
             }} }} }} }}"
        );

        vec![
            "api".to_string(),
            "graphql".to_string(),
            "-f".to_string(),
            format!("query={}", query),
        ]
    }

    /// `<flag>=+user` per added and `<flag>=!user` per removed user. glab
    /// replaces the whole list for a name without a prefix.
    fn people_args(flag: &str, add: &[String], remove: &[String]) -> Vec<String> {
        let added = add.iter().map(|u| format!("{flag}=+{u}"));
        let removed = remove.iter().map(|u| format!("{flag}=!{u}"));
        added.chain(removed).collect()
    }

    fn merge_args(
        project: &str,
        iid: u64,
        method: MergeMethod,
        delete_branch: bool,
        auto_merge: bool,
        sha: Option<&str>,
    ) -> Vec<String> {
        let mut args = vec![
            "mr".into(),
            "merge".into(),
            iid.to_string(),
            "-R".into(),
            project.into(),
        ];
        if method == MergeMethod::Squash {
            args.push("--squash".into());
        }
        if delete_branch {
            args.push("--remove-source-branch".into());
        }
        if method == MergeMethod::Rebase {
            args.push("--rebase".into());
        }
        if auto_merge {
            args.push("--auto-merge=true".into());
        }
        // When auto_merge is false we intentionally omit the flag and let
        // `glab` decide: it defaults to --auto-merge when a pipeline is
        // running, and merges immediately when the pipeline is absent/done.
        // Passing --auto-merge=false forces an immediate merge attempt which
        // causes glab to exhaust its internal retry loop ("All attempts fail")
        // whenever a pipeline is still in progress (#372).
        // GitLab 19.2+ and any repo with the group "Require a commit SHA
        // when merging" setting reject merges without --sha
        // (`400 SHA must be provided when merging`). A rebase replaces the
        // head commit, so the SHA check would refuse every rebase that was
        // needed, and glab rejects `--sha` together with `--rebase`.
        if let Some(sha) = sha.filter(|_| method != MergeMethod::Rebase) {
            args.push(format!("--sha={sha}"));
        }
        args.push("--yes".into());
        args
    }

    /// Ref and job names come from pipeline data anyone who can push a branch
    /// or edit `.gitlab-ci.yml` controls, so they follow `--` and a name like
    /// `--help` or `-R` stays a positional argument instead of a glab flag.
    fn download_artifact_args(project: &str, ref_name: &str, job_name: &str) -> Vec<String> {
        let mut args: Vec<String> = vec!["job".into(), "artifact".into()];
        if !project.is_empty() {
            args.push("-R".into());
            args.push(project.into());
        }
        args.push("--".into());
        args.push(ref_name.into());
        args.push(job_name.into());
        args
    }

    async fn mr_diff_refs(&self, project: &str, iid: u64) -> Result<GiDiffRefs> {
        #[derive(Deserialize)]
        struct GiMr {
            diff_refs: Option<GiDiffRefs>,
        }
        let raw = self
            .cli
            .run(
                &[
                    "mr",
                    "view",
                    &iid.to_string(),
                    "--output",
                    "json",
                    "-R",
                    project,
                ],
                "FETCHING MR DIFF REFS",
            )
            .await?;
        serde_json::from_str::<GiMr>(&raw)
            .context("Failed to parse glab mr view output")?
            .diff_refs
            .with_context(|| format!("!{iid} has no diff refs to anchor comments on"))
    }

    /// The MR's own squash flag, which GitLab follows on merge unless the
    /// project always or never squashes.
    async fn mr_squash_flag(&self, project: &str, iid: u64) -> Result<bool> {
        #[derive(Deserialize)]
        struct GiMr {
            squash: bool,
        }
        let raw = self
            .cli
            .run(
                &[
                    "mr",
                    "view",
                    &iid.to_string(),
                    "--output",
                    "json",
                    "-R",
                    project,
                ],
                "READING MR SQUASH",
            )
            .await?;
        Ok(serde_json::from_str::<GiMr>(&raw)
            .context("parsing the squash flag of `glab mr view`")?
            .squash)
    }

    /// Flips the MR's squash flag: glab's `--squash-before-merge` toggles it
    /// and cannot set a value.
    async fn toggle_mr_squash(&self, project: &str, iid: u64, label: &str) -> Result<()> {
        self.cli
            .run(
                &[
                    "mr",
                    "update",
                    &iid.to_string(),
                    "--squash-before-merge",
                    "-R",
                    project,
                ],
                label,
            )
            .await
            .map(drop)
    }

    /// Creates one draft note per comment, then publishes them. `created`
    /// collects the notes this attempt posted, so a failure after some were
    /// created can delete them again.
    async fn publish_draft_notes(
        &self,
        endpoint: &str,
        comments: &[DraftComment],
        diff_refs: &GiDiffRefs,
        created: &mut Vec<u64>,
    ) -> Result<()> {
        #[derive(Deserialize)]
        struct GiDraftNote {
            id: u64,
        }
        for comment in comments {
            let payload = gitlab_draft_note_payload(comment, diff_refs).to_string();
            let id = self
                .cli
                .raw_api(endpoint, "POST", Some(&payload), "CREATING DRAFT NOTE")
                .await
                .and_then(|out| Ok(serde_json::from_str::<GiDraftNote>(&out)?.id))
                .with_context(|| format!("draft note on {} failed", comment.file_path))?;
            created.push(id);
        }
        self.cli
            .raw_api(
                &format!("{endpoint}/bulk_publish"),
                "POST",
                None,
                "PUBLISHING DRAFT NOTES",
            )
            .await?;
        Ok(())
    }

    /// Deletes the draft notes of a review that failed before they were
    /// published. `bulk_publish` publishes every pending draft note of the
    /// user, so a retry would otherwise post these twice. Returns how many
    /// could not be deleted.
    async fn delete_draft_notes(&self, endpoint: &str, ids: &[u64]) -> usize {
        let mut undeleted = 0;
        for id in ids {
            let deleted = self
                .cli
                .raw_api(
                    &format!("{endpoint}/{id}"),
                    "DELETE",
                    None,
                    "DISCARDING DRAFT NOTE",
                )
                .await;
            if deleted.is_err() {
                undeleted += 1;
            }
        }
        undeleted
    }
}

/// Serde shape returned by the GitLab `/closed_by` endpoint.
/// Shared between the production parser and its tests.
#[derive(Deserialize)]
struct GiClosedBy {
    iid: u64,
    title: String,
    state: String,
}

/// The commits a merge request's diff is computed between; GitLab needs all
/// three in every diff note position.
#[derive(Deserialize)]
struct GiDiffRefs {
    base_sha: String,
    start_sha: String,
    head_sha: String,
}

/// Body of `POST .../draft_notes` for one review comment.
fn gitlab_draft_note_payload(comment: &DraftComment, diff_refs: &GiDiffRefs) -> serde_json::Value {
    let mut position = serde_json::json!({
        "position_type": "text",
        "new_path": comment.file_path,
        "base_sha": diff_refs.base_sha,
        "start_sha": diff_refs.start_sha,
        "head_sha": diff_refs.head_sha,
    });
    if let Some(line) = comment.line_num {
        position["new_line"] = serde_json::json!(line);
    }
    if let Some(old_line) = comment.old_line_num {
        position["old_line"] = serde_json::json!(old_line);
        position["old_path"] = serde_json::json!(comment.file_path);
    }
    let range = match (comment.line_num, comment.end_line_num) {
        (Some(start), Some(end)) => Some(("new_line", start, end)),
        _ => match (comment.old_line_num, comment.end_old_line_num) {
            (Some(start), Some(end)) if comment.end_line_num.is_none() => {
                Some(("old_line", start, end))
            }
            _ => None,
        },
    };
    if let Some((line_type, start, end)) = range.filter(|&(_, start, end)| start != end) {
        position["line_range"] = serde_json::json!({
            "start": { "line_code": "", "type": line_type, line_type: start.min(end) },
            "end": { "line_code": "", "type": line_type, line_type: start.max(end) },
        });
    }
    serde_json::json!({ "note": comment.body, "position": position })
}

/// One element of `glab mr note list --output json`: a discussion with its
/// notes. GitLab does not repeat the discussion id on its notes.
#[derive(Deserialize)]
struct GiDiscussion {
    id: String,
    notes: Vec<GiNote>,
}

#[derive(Deserialize)]
struct GiNote {
    id: u64,
    body: String,
    author: GiNoteAuthor,
    created_at: String,
    system: bool,
    #[serde(default)]
    position: Option<GiNotePosition>,
    #[serde(default)]
    resolved: Option<bool>,
    #[serde(default)]
    resolvable: Option<bool>,
}

#[derive(Deserialize)]
struct GiNoteAuthor {
    username: String,
}

#[derive(Deserialize)]
struct GiNotePosition {
    #[serde(default)]
    new_path: Option<String>,
    #[serde(default)]
    old_path: Option<String>,
    #[serde(default)]
    new_line: Option<u64>,
    #[serde(default)]
    old_line: Option<u64>,
    #[serde(default)]
    start_line: Option<u64>,
    #[serde(default)]
    line_range: Option<serde_json::Value>,
}

/// Flattens the discussions `glab mr note list` prints into notes, each
/// tagged with the id of the discussion it belongs to.
fn parse_mr_discussions(raw: &str) -> Result<Vec<DiscussionNote>> {
    let discussions: Vec<GiDiscussion> =
        serde_json::from_str(raw).context("parsing MR discussions")?;
    Ok(discussions
        .into_iter()
        .flat_map(|discussion| {
            let discussion_id = discussion.id;
            discussion
                .notes
                .into_iter()
                .map(move |note| DiscussionNote {
                    id: Some(note.id),
                    body: note.body,
                    author: crate::domain::mr::Author {
                        username: note.author.username,
                    },
                    created_at: note.created_at,
                    system: note.system,
                    position: note.position.map(|p| crate::domain::mr::NotePosition {
                        new_path: p.new_path,
                        old_path: p.old_path,
                        new_line: p.new_line,
                        old_line: p.old_line,
                        start_line: p.start_line,
                        line_range: p.line_range,
                    }),
                    discussion_id: Some(discussion_id.clone()),
                    resolved: note.resolved,
                    resolvable: note.resolvable,
                    kind: crate::domain::mr::NoteKind::Discussion,
                })
        })
        .collect())
}

#[async_trait]
impl IssueOps for GlabBackend {
    async fn list_issues(
        &self,
        scope: &Scope,
        state: StateQuery,
        page_size: usize,
        per_request: usize,
    ) -> Result<Vec<Issue>> {
        // Only open-only listings are narrowed here. Closed and merged rows
        // come with every state and the State column filter hides the rest.
        let show_closed = state != StateQuery::Open;
        match scope {
            Scope::Repository(project) => {
                let pages = page_count(page_size, per_request);
                let requests: Vec<Vec<String>> = (1..=pages)
                    .map(|page| {
                        let mut args: Vec<String> = vec![
                            "issue".to_string(),
                            "list".to_string(),
                            "--output".to_string(),
                            "json".to_string(),
                            "-R".to_string(),
                            project.to_string(),
                        ];
                        if show_closed {
                            args.push("--all".to_string());
                        }
                        args.push("--page".to_string());
                        args.push(page.to_string());
                        args.push("--per-page".to_string());
                        args.push(per_request.to_string());
                        args
                    })
                    .collect();
                let responses = ordered_or_first_error(
                    self.cli.run_concurrent(requests, "Fetching Issues").await,
                )?;

                let mut all: Vec<Issue> = Vec::new();
                for raw in responses {
                    let mut issues = parse_glab_issues(&raw).unwrap_or_default();
                    for issue in &mut issues {
                        if issue.project_path.is_empty() {
                            issue.project_path = project.to_string();
                        }
                    }
                    all.extend(issues);
                }
                Ok(all)
            }
            Scope::Group(group) => {
                let pages = page_count(page_size, per_request);
                let encoded_group = group.replace('/', "%2F");
                let state = if show_closed { "all" } else { "opened" };
                let requests: Vec<Vec<String>> = (1..=pages)
                    .map(|page| {
                        vec![
                            "api".to_string(),
                            format!(
                                "groups/{encoded_group}/issues?state={state}&per_page={per_request}&page={page}"
                            ),
                        ]
                    })
                    .collect();
                let responses = ordered_or_first_error(
                    self.cli
                        .run_concurrent(requests, "FETCHING GROUP ISSUES")
                        .await,
                )?;

                let mut all: Vec<Issue> = Vec::new();
                for raw in responses {
                    let mut issues: Vec<Issue> = serde_json::from_str(&raw).unwrap_or_default();
                    for issue in &mut issues {
                        if issue.project_path.is_empty() {
                            issue.project_path =
                                crate::git_helpers::parse_project_path_from_web_url(&issue.web_url)
                                    .unwrap_or_else(|| group.clone());
                        }
                    }
                    all.extend(issues);
                }
                Ok(all)
            }
            Scope::RepoGroup { repos, .. } => {
                if repos.is_empty() {
                    return Ok(vec![]);
                }
                let pages = page_count(page_size, per_request);
                let per_page = per_request.clamp(1, GITLAB_MAX_PER_PAGE);
                let mut repo_pages = Vec::with_capacity(repos.len() * pages);
                let mut requests = Vec::with_capacity(repos.len() * pages);
                for repo in repos {
                    for page in 1..=pages {
                        let mut args = vec![
                            "issue".to_string(),
                            "list".to_string(),
                            "--output".to_string(),
                            "json".to_string(),
                            "-R".to_string(),
                            repo.clone(),
                            "--order".to_string(),
                            "updated_at".to_string(),
                            "--sort".to_string(),
                            "desc".to_string(),
                        ];
                        if show_closed {
                            args.push("--all".to_string());
                        }
                        args.push("--page".to_string());
                        args.push(page.to_string());
                        args.push("--per-page".to_string());
                        args.push(per_page.to_string());
                        repo_pages.push(repo.clone());
                        requests.push(args);
                    }
                }
                let responses = ordered_or_first_error(
                    self.cli
                        .run_concurrent(requests, "FETCHING GROUP ISSUES")
                        .await,
                )?;

                let mut all: Vec<Issue> = Vec::new();
                for (repo, raw) in repo_pages.into_iter().zip(responses) {
                    let mut issues = parse_glab_issues(&raw)?;
                    for issue in &mut issues {
                        if issue.project_path.is_empty() {
                            issue.project_path = repo.clone();
                        }
                    }
                    all.extend(issues);
                }
                all.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
                all.truncate(page_size);
                Ok(all)
            }
        }
    }

    async fn get_issue(&self, project: &str, iid: u64) -> Result<Issue> {
        let raw = self
            .cli
            .run(
                &[
                    "issue",
                    "view",
                    &iid.to_string(),
                    "--output",
                    "json",
                    "-R",
                    project,
                ],
                "Fetching Issue",
            )
            .await?;
        parse_glab_issue(&raw)
    }

    async fn close_issue(&self, project: &str, iid: u64) -> Result<()> {
        self.cli
            .run(
                &["issue", "close", &iid.to_string(), "-R", project],
                "CLOSING ISSUE",
            )
            .await?;
        Ok(())
    }

    async fn reopen_issue(&self, project: &str, iid: u64) -> Result<()> {
        self.cli
            .run(
                &["issue", "reopen", &iid.to_string(), "-R", project],
                "REOPENING ISSUE",
            )
            .await?;
        Ok(())
    }

    async fn delete_issue(&self, project: &str, iid: u64) -> Result<()> {
        self.cli
            .run(
                &["issue", "delete", &iid.to_string(), "-R", project, "-y"],
                "DELETING ISSUE",
            )
            .await?;
        Ok(())
    }

    async fn list_issue_related_mrs(
        &self,
        project: &str,
        issue_iid: u64,
        page_size: usize,
    ) -> Result<Vec<RelatedMrRef>> {
        let encoded = Self::encode_path(project);
        let endpoint =
            format!("/projects/{encoded}/issues/{issue_iid}/closed_by?per_page={page_size}");
        let raw = self
            .cli
            .raw_api(&endpoint, "GET", None, "Fetching Related MRs")
            .await?;
        let items: Vec<GiClosedBy> = serde_json::from_str(&raw)?;
        Ok(items
            .into_iter()
            .map(|m| RelatedMrRef {
                iid: m.iid,
                title: m.title,
                state: m.state,
                project_path: Some(project.to_string()),
            })
            .collect())
    }

    async fn create_issue(&self, project: &str, issue: &super::NewIssue<'_>) -> Result<()> {
        let super::NewIssue {
            title,
            description,
            labels,
            assignees,
            milestone,
            due_date,
            weight,
        } = *issue;
        let mut args: Vec<String> = vec!["issue".into(), "create".into(), "-y".into()];
        if !project.is_empty() {
            args.push("-R".into());
            args.push(project.into());
        }
        args.extend(["--title".into(), title.into()]);
        if !description.is_empty() {
            args.push("--description".into());
            args.push(description.into());
        }
        if !labels.is_empty() {
            args.push("--label".into());
            args.push(normalize_labels(labels));
        }
        if !assignees.is_empty() {
            args.push("--assignee".into());
            args.push(strip_ats(assignees));
        }
        if !milestone.is_empty() {
            args.push("--milestone".into());
            args.push(milestone.into());
        }
        if !due_date.is_empty() {
            args.push("--due-date".into());
            args.push(due_date.into());
        }
        if !weight.is_empty() {
            args.push("--weight".into());
            args.push(weight.into());
        }
        let args_refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        self.cli.run(&args_refs, "CREATING ISSUE").await?;
        Ok(())
    }

    async fn update_issue(
        &self,
        project: &str,
        iid: u64,
        update: &super::IssueUpdate,
    ) -> Result<()> {
        if update.is_empty() {
            return Ok(());
        }
        let iid_str = iid.to_string();
        let mut args: Vec<String> = vec!["issue".into(), "update".into(), iid_str];
        if !project.is_empty() {
            args.extend(["-R".into(), project.into()]);
        }
        if let Some(ref title) = update.title {
            args.extend(["--title".into(), title.clone()]);
        }
        if let Some(ref desc) = update.description {
            args.extend(["-d".into(), desc.clone()]);
        }
        for label in &update.add_labels {
            args.extend(["--label".into(), label.clone()]);
        }
        for label in &update.remove_labels {
            args.extend(["--unlabel".into(), label.clone()]);
        }
        args.extend(Self::people_args(
            "--assignee",
            &update.add_assignees,
            &update.remove_assignees,
        ));
        if let Some(ref milestone) = update.milestone {
            let val = if milestone == "--" || milestone.is_empty() {
                "0"
            } else {
                milestone.as_str()
            };
            args.extend(["--milestone".into(), val.to_string()]);
        }
        if let Some(ref due_date) = update.due_date
            && !due_date.is_empty()
            && due_date != "YYYY-MM-DD"
        {
            args.extend(["--due-date".into(), due_date.clone()]);
        }
        if let Some(ref weight) = update.weight
            && !weight.is_empty()
        {
            args.extend(["--weight".into(), weight.clone()]);
        }
        if let Some(confidential) = update.confidential {
            if confidential {
                args.push("--confidential".into());
            } else {
                args.push("--public".into());
            }
        }
        let args_refs: Vec<&str> = args.iter().map(AsRef::as_ref).collect();
        self.cli.run(&args_refs, "UPDATING ISSUE").await?;
        Ok(())
    }
}

#[async_trait]
impl MrOps for GlabBackend {
    async fn list_mrs(
        &self,
        scope: &Scope,
        state: StateQuery,
        page_size: usize,
        per_request: usize,
    ) -> Result<Vec<MergeRequest>> {
        // Only open-only listings are narrowed here. Closed and merged rows
        // come with every state and the State column filter hides the rest.
        let show_closed = state != StateQuery::Open;
        match scope {
            Scope::Repository(project) => {
                let pages = page_count(page_size, per_request);
                let requests: Vec<Vec<String>> = (1..=pages)
                    .map(|page| {
                        let mut args: Vec<String> = vec![
                            "mr".to_string(),
                            "list".to_string(),
                            "--output".to_string(),
                            "json".to_string(),
                            "-R".to_string(),
                            project.to_string(),
                        ];
                        if show_closed {
                            args.push("--all".to_string());
                        }
                        args.push("--page".to_string());
                        args.push(page.to_string());
                        args.push("--per-page".to_string());
                        args.push(per_request.to_string());
                        args
                    })
                    .collect();
                let responses = ordered_or_first_error(
                    self.cli.run_concurrent(requests, "Fetching MRs").await,
                )?;

                let mut all: Vec<MergeRequest> = Vec::new();
                for raw in responses {
                    #[derive(Deserialize)]
                    struct GiMr {
                        iid: u64,
                        title: String,
                        state: String,
                        #[serde(default)]
                        labels: Vec<String>,
                        updated_at: String,
                        author: GiAuthor,
                        milestone: Option<GiMilestone>,
                        #[serde(default)]
                        assignees: Vec<GiAssignee>,
                        #[serde(default)]
                        reviewers: Vec<GiReviewer>,
                        target_branch: String,
                        #[serde(default)]
                        source_branch: String,
                        #[serde(default)]
                        sha: Option<String>,
                        draft: bool,
                        #[serde(default)]
                        squash: bool,
                        description: Option<String>,
                        #[serde(default)]
                        head_pipeline: Option<GiPipeline>,
                        #[serde(default)]
                        blocking_discussions_resolved: Option<bool>,
                        #[serde(default)]
                        web_url: Option<String>,
                    }
                    #[derive(Deserialize)]
                    struct GiAuthor {
                        username: String,
                    }
                    #[derive(Deserialize)]
                    struct GiMilestone {
                        title: String,
                    }
                    #[derive(Deserialize)]
                    struct GiAssignee {
                        username: String,
                    }
                    #[derive(Deserialize)]
                    struct GiReviewer {
                        username: String,
                    }
                    #[derive(Deserialize)]
                    struct GiPipeline {
                        id: u64,
                        status: String,
                        #[serde(rename = "ref")]
                        pipe_ref: String,
                        updated_at: String,
                        #[serde(default)]
                        web_url: Option<String>,
                    }
                    let mrs: Vec<GiMr> = serde_json::from_str(&raw).unwrap_or_default();
                    all.extend(mrs.into_iter().map(|m| {
                        MergeRequest {
                            iid: m.iid,
                            title: m.title,
                            state: m.state,
                            labels: m.labels,
                            updated_at: m.updated_at,
                            author: crate::domain::mr::Author {
                                username: m.author.username,
                            },
                            milestone: m
                                .milestone
                                .map(|ms| crate::domain::mr::Milestone { title: ms.title }),
                            assignees: m
                                .assignees
                                .into_iter()
                                .map(|a| crate::domain::mr::Assignee {
                                    username: a.username,
                                })
                                .collect(),
                            reviewers: m
                                .reviewers
                                .into_iter()
                                .map(|r| crate::domain::mr::Reviewer {
                                    username: r.username,
                                    is_team: false,
                                })
                                .collect(),
                            target_branch: m.target_branch,
                            source_branch: m.source_branch,
                            sha: m.sha,
                            draft: m.draft,
                            squash: m.squash,
                            description: m.description,
                            head_pipeline: m.head_pipeline.map(|p| Pipeline {
                                id: p.id,
                                status: p.status,
                                r#ref: p.pipe_ref,
                                updated_at: p.updated_at,
                                name: String::new(),
                                display_title: String::new(),
                                event: String::new(),
                                head_sha: String::new(),
                                actor_login: String::new(),
                                duration_seconds: None,
                                created_at: None,
                                source: None,
                                project_path: String::new(),
                                web_url: p.web_url,
                                commit: None,
                            }),
                            blocking_discussions_resolved: m.blocking_discussions_resolved,
                            approval: None,
                            mergeability: None,
                            check_status: None,
                            workflow: None,
                            project_path: String::new(),
                            web_url: m.web_url,
                            related_issues: None,
                            stack: None,
                            stack_entries: None,
                        }
                    }));
                }
                for mr in &mut all {
                    if mr.project_path.is_empty() {
                        mr.project_path = project.to_string();
                    }
                }
                Ok(all)
            }
            Scope::Group(group) => {
                let pages = page_count(page_size, per_request);
                let encoded_group = group.replace('/', "%2F");
                let state = if show_closed { "all" } else { "opened" };
                let requests: Vec<Vec<String>> = (1..=pages)
                    .map(|page| {
                        vec![
                            "api".to_string(),
                            format!(
                                "groups/{}/merge_requests?state={}&per_page={}&page={}",
                                encoded_group, state, per_request, page
                            ),
                        ]
                    })
                    .collect();
                let responses = ordered_or_first_error(
                    self.cli
                        .run_concurrent(requests, "FETCHING GROUP MERGE REQUESTS")
                        .await,
                )?;

                let mut all: Vec<MergeRequest> = Vec::new();
                for raw in responses {
                    let mut mrs: Vec<MergeRequest> = serde_json::from_str(&raw).unwrap_or_default();
                    for mr in &mut mrs {
                        if mr.project_path.is_empty() {
                            mr.project_path = mr
                                .web_url
                                .as_deref()
                                .and_then(crate::git_helpers::parse_project_path_from_web_url)
                                .unwrap_or_else(|| group.clone());
                        }
                    }
                    all.extend(mrs);
                }
                Ok(all)
            }
            Scope::RepoGroup { repos, .. } => {
                if repos.is_empty() {
                    return Ok(vec![]);
                }
                let pages = page_count(page_size, per_request);
                let per_page = per_request.clamp(1, GITLAB_MAX_PER_PAGE);
                let mut repo_pages = Vec::with_capacity(repos.len() * pages);
                let mut requests = Vec::with_capacity(repos.len() * pages);
                for repo in repos {
                    for page in 1..=pages {
                        let mut args = vec![
                            "mr".to_string(),
                            "list".to_string(),
                            "--output".to_string(),
                            "json".to_string(),
                            "-R".to_string(),
                            repo.clone(),
                            "--order".to_string(),
                            "updated_at".to_string(),
                            "--sort".to_string(),
                            "desc".to_string(),
                        ];
                        if show_closed {
                            args.push("--all".to_string());
                        }
                        args.push("--page".to_string());
                        args.push(page.to_string());
                        args.push("--per-page".to_string());
                        args.push(per_page.to_string());
                        repo_pages.push(repo.clone());
                        requests.push(args);
                    }
                }
                let responses = ordered_or_first_error(
                    self.cli
                        .run_concurrent(requests, "FETCHING GROUP MERGE REQUESTS")
                        .await,
                )?;

                let mut all: Vec<MergeRequest> = Vec::new();
                for (repo, raw) in repo_pages.into_iter().zip(responses) {
                    let mut mrs: Vec<MergeRequest> = serde_json::from_str(&raw)?;
                    for mr in &mut mrs {
                        if mr.project_path.is_empty() {
                            mr.project_path = mr
                                .web_url
                                .as_deref()
                                .and_then(crate::git_helpers::parse_project_path_from_web_url)
                                .unwrap_or_else(|| repo.clone());
                        }
                    }
                    all.extend(mrs);
                }
                all.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
                all.truncate(page_size);
                Ok(all)
            }
        }
    }

    async fn get_mr(&self, project: &str, iid: u64) -> Result<MergeRequest> {
        let raw = self
            .cli
            .run(
                &[
                    "mr",
                    "view",
                    &iid.to_string(),
                    "--output",
                    "json",
                    "-R",
                    project,
                ],
                "Fetching MR",
            )
            .await?;
        #[derive(Deserialize)]
        struct GiMr {
            iid: u64,
            title: String,
            state: String,
            #[serde(default)]
            labels: Vec<String>,
            updated_at: String,
            author: GiAuthor,
            milestone: Option<GiMilestone>,
            #[serde(default)]
            assignees: Vec<GiAssignee>,
            #[serde(default)]
            reviewers: Vec<GiReviewer>,
            target_branch: String,
            #[serde(default)]
            source_branch: String,
            #[serde(default)]
            sha: Option<String>,
            draft: bool,
            #[serde(default)]
            squash: bool,
            #[serde(default)]
            description: Option<String>,
            #[serde(default)]
            head_pipeline: Option<GiPipeline>,
            #[serde(default)]
            blocking_discussions_resolved: Option<bool>,
            #[serde(default)]
            web_url: Option<String>,
        }
        #[derive(Deserialize)]
        struct GiAuthor {
            username: String,
        }
        #[derive(Deserialize)]
        struct GiMilestone {
            title: String,
        }
        #[derive(Deserialize)]
        struct GiAssignee {
            username: String,
        }
        #[derive(Deserialize)]
        struct GiReviewer {
            username: String,
        }
        #[derive(Deserialize)]
        struct GiPipeline {
            id: u64,
            status: String,
            #[serde(rename = "ref")]
            pipe_ref: String,
            updated_at: String,
            #[serde(default)]
            web_url: Option<String>,
        }
        let m: GiMr = serde_json::from_str(&raw)?;
        Ok(MergeRequest {
            iid: m.iid,
            title: m.title,
            state: m.state,
            labels: m.labels,
            updated_at: m.updated_at,
            author: crate::domain::mr::Author {
                username: m.author.username,
            },
            milestone: m
                .milestone
                .map(|ms| crate::domain::mr::Milestone { title: ms.title }),
            assignees: m
                .assignees
                .into_iter()
                .map(|a| crate::domain::mr::Assignee {
                    username: a.username,
                })
                .collect(),
            reviewers: m
                .reviewers
                .into_iter()
                .map(|r| crate::domain::mr::Reviewer {
                    username: r.username,
                    is_team: false,
                })
                .collect(),
            target_branch: m.target_branch,
            source_branch: m.source_branch,
            sha: m.sha,
            draft: m.draft,
            squash: m.squash,
            description: m.description,
            head_pipeline: m.head_pipeline.map(|p| Pipeline {
                id: p.id,
                status: p.status,
                r#ref: p.pipe_ref,
                updated_at: p.updated_at,
                name: String::new(),
                display_title: String::new(),
                event: String::new(),
                head_sha: String::new(),
                actor_login: String::new(),
                duration_seconds: None,
                created_at: None,
                source: None,
                project_path: String::new(),
                web_url: p.web_url,
                commit: None,
            }),
            blocking_discussions_resolved: m.blocking_discussions_resolved,
            approval: None,
            mergeability: None,
            check_status: None,
            workflow: None,
            project_path: String::new(),
            web_url: m.web_url,
            related_issues: None,
            stack: None,
            stack_entries: None,
        })
    }

    async fn get_mr_diff(&self, project: &str, iid: u64) -> Result<String> {
        let diff = self
            .cli
            .run_capped(
                &["mr", "diff", &iid.to_string(), "-R", project],
                "Fetching MR Diff",
                MR_DIFF_MAX_BYTES,
            )
            .await?;
        ensure_complete_diff(diff.is_truncated, &format!("MR !{iid}"))?;
        Ok(String::from_utf8(diff.bytes)?)
    }

    async fn get_mr_diff_between(
        &self,
        project: &str,
        iid: u64,
        range: &ReviewedRange,
    ) -> Result<String> {
        let checkout = since_review_checkout(project, iid).await?;
        local_git::diff_commits(
            self.cli.tx(),
            &checkout,
            &local_git::CommitDiff {
                base: &range.reviewed_sha,
                head: &range.head_sha,
                range: local_git::DiffRange::Between,
                head_ref: &format!("refs/merge-requests/{iid}/head"),
                subject: &format!("MR !{iid} since your last review"),
                fetch_label: "Fetching MR Commits",
                diff_label: "Diffing Since Last Review",
            },
        )
        .await
    }

    async fn get_mr_diff_at(
        &self,
        project: &str,
        iid: u64,
        range: &ReviewedRange,
    ) -> Result<String> {
        let checkout = since_review_checkout(project, iid).await?;
        local_git::diff_commits(
            self.cli.tx(),
            &checkout,
            &local_git::CommitDiff {
                base: &range.base_sha,
                head: &range.head_sha,
                range: local_git::DiffRange::SinceMergeBase,
                head_ref: &format!("refs/merge-requests/{iid}/head"),
                subject: &format!("MR !{iid}"),
                fetch_label: "Fetching MR Commits",
                diff_label: "Diffing Whole MR",
            },
        )
        .await
    }

    async fn check_out_mr_worktree(
        &self,
        project: &str,
        iid: u64,
        checkout: &str,
        worktree: &str,
    ) -> Result<super::WorktreeCheckout> {
        let head = self.mr_diff_refs(project, iid).await?.head_sha;
        super::local_git::check_out_detached_worktree(
            self.cli.tx(),
            checkout,
            project,
            &format!("refs/merge-requests/{iid}/head"),
            &head,
            worktree,
        )
        .await
    }

    async fn close_mr(&self, project: &str, iid: u64) -> Result<()> {
        self.cli
            .run(
                &["mr", "close", &iid.to_string(), "-R", project],
                "CLOSING MR",
            )
            .await?;
        Ok(())
    }

    async fn reopen_mr(&self, project: &str, iid: u64) -> Result<()> {
        self.cli
            .run(
                &["mr", "reopen", &iid.to_string(), "-R", project],
                "REOPENING MR",
            )
            .await?;
        Ok(())
    }

    async fn delete_mr(&self, project: &str, iid: u64) -> Result<()> {
        self.cli
            .run(
                &["mr", "delete", &iid.to_string(), "-R", project, "-y"],
                "DELETING MR",
            )
            .await?;
        Ok(())
    }

    async fn approve_mr(&self, project: &str, iid: u64) -> Result<()> {
        self.cli
            .run(
                &["mr", "approve", &iid.to_string(), "-R", project],
                "APPROVING MR",
            )
            .await?;
        Ok(())
    }

    async fn revoke_mr(&self, project: &str, iid: u64) -> Result<()> {
        self.cli
            .run(
                &["mr", "revoke", &iid.to_string(), "-R", project],
                "REVOKING MR APPROVAL",
            )
            .await?;
        Ok(())
    }

    async fn list_mr_related_issues(
        &self,
        project: &str,
        mr_iid: u64,
        page_size: usize,
    ) -> Result<Vec<crate::domain::mr::RelatedIssueRef>> {
        let encoded = Self::encode_path(project);
        let endpoint = format!(
            "/projects/{encoded}/merge_requests/{mr_iid}/closes_issues?per_page={page_size}"
        );
        let raw = self
            .cli
            .raw_api(&endpoint, "GET", None, "Fetching Related Issues")
            .await?;
        #[derive(Deserialize)]
        struct GiClosesIssue {
            iid: u64,
            title: String,
            state: String,
        }
        let items: Vec<GiClosesIssue> = serde_json::from_str(&raw)?;
        Ok(items
            .into_iter()
            .map(|i| crate::domain::mr::RelatedIssueRef {
                iid: i.iid,
                title: i.title,
                state: i.state,
                project_path: Some(project.to_string()),
            })
            .collect())
    }

    async fn rebase_mr(&self, project: &str, iid: u64) -> Result<()> {
        self.cli
            .run(
                &["mr", "rebase", &iid.to_string(), "-R", project],
                "REBASING MR",
            )
            .await?;
        Ok(())
    }

    async fn list_mr_state(&self, project: &str, iids: &[u64]) -> Result<MrStateMap> {
        if iids.is_empty() {
            return Ok(HashMap::new());
        }
        validate_project_path(project)?;

        let requests: Vec<Vec<String>> = chunk_iids(iids, MR_STATE_QUERY_BATCH_SIZE)
            .into_iter()
            .map(|batch| Self::mr_state_batch_args(project, batch))
            .collect();

        let parsed: Vec<(usize, Result<MrStateMap>)> = self
            .cli
            .run_concurrent(requests, "FETCHING MR STATE")
            .await
            .into_iter()
            .map(|(index, raw)| (index, raw.and_then(|r| parse_mr_state_response(&r))))
            .collect();

        // Unlike the paged list fetches, a single failed batch must not fail
        // the whole call — see `merge_tolerating_partial_failure`.
        merge_tolerating_partial_failure(parsed)
    }

    async fn merge_mr(
        &self,
        project: &str,
        iid: u64,
        options: &super::MergeOptions<'_>,
    ) -> Result<()> {
        let super::MergeOptions {
            method,
            delete_branch,
            auto_merge,
            sha,
            squashes_every_merge,
        } = *options;
        // GitLab squashes whenever the MR's own squash flag is set (the
        // default on `default_on` projects), and its merge endpoint can only
        // turn the flag on, so a merge that must not squash clears it first,
        // and sets it again when the merge fails so the MR is left as it was.
        let clears_squash = method != MergeMethod::Squash
            && !squashes_every_merge
            && self.mr_squash_flag(project, iid).await?;
        if clears_squash {
            self.toggle_mr_squash(project, iid, "CLEARING MR SQUASH")
                .await?;
        }
        let args = Self::merge_args(project, iid, method, delete_branch, auto_merge, sha);
        let args_refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        if let Err(merge_error) = self.cli.run(&args_refs, "MERGING MR").await {
            if clears_squash
                && let Err(restore_error) = self
                    .toggle_mr_squash(project, iid, "RESTORING MR SQUASH")
                    .await
            {
                return Err(anyhow::anyhow!(
                    "restoring the squash flag of !{iid} failed ({restore_error:#}), so it stays cleared. The merge failed: {merge_error:#}"
                ));
            }
            return Err(merge_error);
        }
        Ok(())
    }

    async fn list_merge_methods(&self, project: &str) -> Result<MergeMethods> {
        let raw = self
            .cli
            .run(
                &["repo", "view", "--output", "json", "--", project],
                "Reading Merge Settings",
            )
            .await?;
        parse_project_merge_methods(&raw)
    }

    async fn toggle_mr_draft(&self, project: &str, iid: u64, is_draft: bool) -> Result<()> {
        let flag = if is_draft { "--draft" } else { "--ready" };
        let label = if is_draft {
            "DRAFTING MR"
        } else {
            "MARKING MR READY"
        };
        let mut args: Vec<String> =
            vec!["mr".into(), "update".into(), iid.to_string(), flag.into()];
        if !project.is_empty() {
            args.extend(["-R".into(), project.into()]);
        }
        let args_refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        self.cli.run(&args_refs, label).await?;
        Ok(())
    }

    async fn create_mr(&self, project: &str, mr: &super::NewMr<'_>) -> Result<()> {
        let super::NewMr {
            title,
            description,
            source_branch,
            target_branch,
            labels,
            assignees,
            reviewers,
            milestone,
            issue_iid,
            source_on_forge: _,
        } = *mr;
        let mut args: Vec<String> = vec!["mr".into(), "create".into(), "-y".into()];
        if !project.is_empty() {
            args.push("-R".into());
            args.push(project.into());
        }
        args.extend(["--title".into(), title.into()]);
        if !source_branch.is_empty() {
            args.push("--source-branch".into());
            args.push(source_branch.into());
        }
        if !target_branch.is_empty() {
            args.push("--target-branch".into());
            args.push(target_branch.into());
        }
        if !description.is_empty() {
            args.push("-d".into());
            args.push(description.into());
        }
        if !labels.is_empty() {
            args.push("--label".into());
            args.push(normalize_labels(labels));
        }
        if !assignees.is_empty() {
            args.push("--assignee".into());
            args.push(strip_ats(assignees));
        }
        if !reviewers.is_empty() {
            args.push("--reviewer".into());
            args.push(strip_ats(reviewers));
        }
        if !milestone.is_empty() {
            args.push("--milestone".into());
            args.push(milestone.into());
        }
        if let Some(iid) = issue_iid {
            args.push("--related-issue".into());
            args.push(iid.to_string());
        }
        let args_refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        self.cli.run(&args_refs, "CREATING MR").await?;
        Ok(())
    }

    async fn update_mr(&self, project: &str, iid: u64, update: &super::MrUpdate) -> Result<()> {
        if update.is_empty() {
            return Ok(());
        }
        let iid_str = iid.to_string();
        let mut args: Vec<String> = vec!["mr".into(), "update".into(), iid_str];
        if !project.is_empty() {
            args.extend(["-R".into(), project.into()]);
        }
        if let Some(ref title) = update.title {
            args.extend(["--title".into(), title.clone()]);
        }
        if let Some(ref desc) = update.description {
            args.extend(["-d".into(), desc.clone()]);
        }
        for label in &update.add_labels {
            args.extend(["--label".into(), label.clone()]);
        }
        for label in &update.remove_labels {
            args.extend(["--unlabel".into(), label.clone()]);
        }
        args.extend(Self::people_args(
            "--assignee",
            &update.add_assignees,
            &update.remove_assignees,
        ));
        args.extend(Self::people_args(
            "--reviewer",
            &update.add_reviewers,
            &update.remove_reviewers,
        ));
        if let Some(ref milestone) = update.milestone {
            let val = if milestone == "--" || milestone.is_empty() {
                "0"
            } else {
                milestone.as_str()
            };
            args.extend(["--milestone".into(), val.to_string()]);
        }
        if let Some(ref target_branch) = update.target_branch {
            args.extend(["--target-branch".into(), target_branch.clone()]);
        }
        if let Some(draft) = update.draft {
            if draft {
                args.push("--draft".into());
            } else {
                args.push("--ready".into());
            }
        }
        let args_refs: Vec<&str> = args.iter().map(AsRef::as_ref).collect();
        self.cli.run(&args_refs, "UPDATING MR").await?;
        Ok(())
    }
}

/// The clone a since-review diff of MR `iid` is built in.
async fn since_review_checkout(project: &str, iid: u64) -> Result<String> {
    local_git::find_checkout(project).await?.ok_or_else(|| {
        anyhow::anyhow!(
            "the diff of MR !{iid} since your last review needs a local clone of \
             {project}; run glab-tui in a clone of {project} once, then retry"
        )
    })
}

/// One entry of `GET /projects/:id/merge_requests/:iid/versions`: the head
/// commit the MR had after a push, and the merge base its diff starts from.
/// GitLab's API description lets every field be null, so a field only fails
/// the read where `viewer_reviewed_range` uses it.
#[derive(Deserialize)]
struct GiMrVersion {
    head_commit_sha: Option<String>,
    base_commit_sha: Option<String>,
    created_at: Option<String>,
}

#[derive(Deserialize)]
struct GiCurrentUserReply {
    data: GiCurrentUserData,
}

#[derive(Deserialize)]
struct GiCurrentUserData {
    #[serde(rename = "currentUser")]
    current_user: Option<GiCurrentUser>,
}

#[derive(Deserialize)]
struct GiCurrentUser {
    username: String,
}

const CURRENT_USER_QUERY: &str = "query { currentUser { username } }";

fn parse_current_username(raw: &str) -> Result<String> {
    let reply: GiCurrentUserReply =
        serde_json::from_str(raw).context("parsing the current GitLab user")?;
    reply
        .data
        .current_user
        .map(|user| user.username)
        .ok_or_else(|| anyhow::anyhow!("could not read your GitLab username from `currentUser`"))
}

/// The system note GitLab writes for the approver when an MR is approved.
const APPROVAL_NOTE_BODY: &str = "approved this merge request";

/// How many of an MR's newest versions `find_reviewed_range` reads.
const MR_VERSIONS_PER_PAGE: usize = 100;

/// GitLab has no review object, so the viewer's latest note or approval stands
/// for one: the reviewed commit is the head the MR had when it was written.
/// `versions` are the newest `MR_VERSIONS_PER_PAGE` versions, newest first as
/// GitLab lists them, so the first one is the MR's head whatever its date. A
/// review older than all of them, or a version newer than the reviewed one
/// whose date cannot be read (it may be the one current at the review), is an
/// error rather than a guess.
fn viewer_reviewed_range(
    viewer: &str,
    notes: &[DiscussionNote],
    versions: &[GiMrVersion],
) -> Result<Option<ReviewedRange>> {
    use crate::utils::format::parse_rfc3339;
    let Some(reviewed_at) = notes
        .iter()
        .filter(|note| {
            note.author.username.eq_ignore_ascii_case(viewer)
                && (!note.system || note.body == APPROVAL_NOTE_BODY)
        })
        .filter_map(|note| parse_rfc3339(&note.created_at))
        .max()
    else {
        return Ok(None);
    };
    let Some(newest) = versions.first() else {
        anyhow::bail!("the MR has no version to compare your last note or approval against");
    };
    let mut reviewed = None;
    for version in versions {
        let Some(created_at) = version.created_at.as_deref().and_then(parse_rfc3339) else {
            anyhow::bail!(
                "a version of the MR has no readable date, so the one current at your last note or approval is unknown"
            );
        };
        if created_at <= reviewed_at {
            reviewed = Some(version);
            break;
        }
    }
    let Some(reviewed) = reviewed else {
        anyhow::bail!(
            "your last note or approval predates the {MR_VERSIONS_PER_PAGE} newest versions of the MR, the most glab-tui reads"
        );
    };
    Ok(Some(ReviewedRange {
        reviewed_sha: reviewed
            .head_commit_sha
            .clone()
            .context("the MR version current at your last note or approval has no head commit")?,
        head_sha: newest
            .head_commit_sha
            .clone()
            .context("the newest version of the MR has no head commit")?,
        base_sha: newest
            .base_commit_sha
            .clone()
            .context("the newest version of the MR has no base commit")?,
    }))
}

#[async_trait]
impl ReviewOps for GlabBackend {
    async fn find_reviewed_range(&self, project: &str, iid: u64) -> Result<Option<ReviewedRange>> {
        let versions_endpoint = format!(
            "/projects/{}/merge_requests/{iid}/versions?per_page={MR_VERSIONS_PER_PAGE}",
            Self::encode_path(project)
        );
        let user_query = format!("query={CURRENT_USER_QUERY}");
        let user_args = ["api", "graphql", "-f", user_query.as_str()];
        let (notes, viewer_reply, versions_reply) = tokio::try_join!(
            self.list_mr_notes(project, iid),
            self.cli.run(&user_args, "Fetching GitLab User"),
            self.cli
                .raw_api(&versions_endpoint, "GET", None, "Fetching MR Versions"),
        )?;
        let viewer = parse_current_username(&viewer_reply)?;
        let versions: Vec<GiMrVersion> = serde_json::from_str(&versions_reply)
            .with_context(|| format!("parsing the versions of MR !{iid}"))?;
        viewer_reviewed_range(&viewer, &notes, &versions)
    }

    async fn list_mr_notes(&self, project: &str, mr_iid: u64) -> Result<Vec<DiscussionNote>> {
        let raw = self
            .cli
            .run(
                &[
                    "mr",
                    "note",
                    "list",
                    &mr_iid.to_string(),
                    "--output",
                    "json",
                    "-R",
                    project,
                ],
                "Fetching MR Notes",
            )
            .await?;
        parse_mr_discussions(&raw)
    }

    async fn list_viewed_files(
        &self,
        _project: &str,
        _iid: u64,
    ) -> Result<crate::domain::viewed_files::PrViewedFiles> {
        // GitLab keeps "Viewed" checkboxes in browser localStorage only; no
        // API exposes them.
        anyhow::bail!("GitLab has no server-side viewed-file state")
    }

    async fn set_files_viewed(
        &self,
        _pull_request_id: &str,
        _changes: &[(String, bool)],
    ) -> Result<Vec<crate::domain::viewed_files::RejectedViewedPath>> {
        anyhow::bail!("GitLab has no server-side viewed-file state")
    }

    async fn submit_review(
        &self,
        project: &str,
        iid: u64,
        event: ReviewEvent,
        body: &str,
        comments: &[DraftComment],
    ) -> Result<()> {
        if !comments.is_empty() {
            let diff_refs = self.mr_diff_refs(project, iid).await?;
            let endpoint = format!(
                "/projects/{}/merge_requests/{}/draft_notes",
                Self::encode_path(project),
                iid
            );
            let mut created = Vec::with_capacity(comments.len());
            if let Err(error) = self
                .publish_draft_notes(&endpoint, comments, &diff_refs, &mut created)
                .await
            {
                return Err(match self.delete_draft_notes(&endpoint, &created).await {
                    0 => error,
                    undeleted => error.context(format!(
                        "{undeleted} draft note(s) of this review could not be deleted from !{iid}"
                    )),
                });
            }
        }
        if event == ReviewEvent::Approve {
            self.approve_mr(project, iid).await?;
        }
        if !body.trim().is_empty() {
            self.cli
                .run(
                    &[
                        "mr",
                        "note",
                        "create",
                        &iid.to_string(),
                        "-R",
                        project,
                        "-m",
                        body,
                    ],
                    "ADDING REVIEW SUMMARY",
                )
                .await?;
        }
        Ok(())
    }

    async fn reply_to_thread(
        &self,
        project: &str,
        iid: u64,
        thread_id: &str,
        body: &str,
    ) -> Result<()> {
        self.cli
            .run(
                &[
                    "mr",
                    "note",
                    "create",
                    &iid.to_string(),
                    "-R",
                    project,
                    "--reply",
                    thread_id,
                    "-m",
                    body,
                ],
                "REPLYING TO THREAD",
            )
            .await?;
        Ok(())
    }

    async fn set_thread_resolved(
        &self,
        project: &str,
        iid: u64,
        thread_id: &str,
        resolved: bool,
    ) -> Result<()> {
        let (action, desc) = if resolved {
            ("resolve", "RESOLVING THREAD")
        } else {
            ("reopen", "REOPENING THREAD")
        };
        self.cli
            .run(
                &[
                    "mr",
                    "note",
                    action,
                    &iid.to_string(),
                    thread_id,
                    "-R",
                    project,
                ],
                desc,
            )
            .await?;
        Ok(())
    }

    async fn edit_comment(
        &self,
        project: &str,
        mr_iid: u64,
        comment: &DiscussionNote,
        body: &str,
    ) -> Result<()> {
        let endpoint = gitlab_note_endpoint(project, mr_iid, comment)?;
        let payload = serde_json::json!({ "body": body }).to_string();
        self.cli
            .raw_api(&endpoint, "PUT", Some(&payload), "Editing Comment")
            .await
            .map(|_| ())
    }

    async fn delete_comment(
        &self,
        project: &str,
        mr_iid: u64,
        comment: &DiscussionNote,
    ) -> Result<()> {
        let endpoint = gitlab_note_endpoint(project, mr_iid, comment)?;
        self.cli
            .raw_api(&endpoint, "DELETE", None, "Deleting Comment")
            .await
            .map(|_| ())
    }
}

#[async_trait]
impl CiOps for GlabBackend {
    async fn list_pipelines(
        &self,
        scope: &Scope,
        page_size: usize,
        per_request: usize,
    ) -> Result<Vec<Pipeline>> {
        match scope {
            Scope::Repository(project) => {
                let pages = page_count(page_size, per_request);
                let encoded = Self::encode_path(project);

                let requests: Vec<Vec<String>> = (1..=pages)
                    .map(|page| {
                        vec![
                            "api".to_string(),
                            format!(
                                "/projects/{encoded}/pipelines?per_page={per_request}&page={page}"
                            ),
                        ]
                    })
                    .collect();
                let responses = ordered_or_first_error(
                    self.cli
                        .run_concurrent(requests, "Fetching Pipelines")
                        .await,
                )?;

                #[derive(Deserialize)]
                struct GiPipe {
                    id: u64,
                    status: String,
                    #[serde(rename = "ref")]
                    pipe_ref: String,
                    updated_at: String,
                    created_at: Option<String>,
                    source: Option<String>,
                    sha: Option<String>,
                    #[serde(default)]
                    web_url: Option<String>,
                }

                let mut all: Vec<Pipeline> = Vec::new();
                for raw in responses {
                    let pipes: Vec<GiPipe> = serde_json::from_str(&raw)?;
                    all.extend(pipes.into_iter().map(|p| Pipeline {
                        id: p.id,
                        status: p.status,
                        r#ref: p.pipe_ref,
                        updated_at: p.updated_at,
                        name: String::new(),
                        display_title: String::new(),
                        event: p.source.clone().unwrap_or_default(),
                        head_sha: p.sha.unwrap_or_default(),
                        actor_login: String::new(),
                        duration_seconds: None,
                        created_at: p.created_at,
                        source: p.source,
                        project_path: project.to_string(),
                        web_url: p.web_url,
                        commit: None,
                    }));
                }
                self.fill_pipeline_details(project, &mut all).await;
                Ok(all)
            }
            Scope::Group(_) => Err(anyhow::anyhow!("Group-level pipelines not supported")),
            Scope::RepoGroup { repos, .. } => {
                if repos.is_empty() {
                    return Ok(vec![]);
                }
                let pages = page_count(page_size, per_request);
                let per_page = per_request.clamp(1, GITLAB_MAX_PER_PAGE);
                let mut repo_pages = Vec::with_capacity(repos.len() * pages);
                let mut requests = Vec::with_capacity(repos.len() * pages);
                for repo in repos {
                    let encoded = Self::encode_path(repo);
                    for page in 1..=pages {
                        repo_pages.push(repo.clone());
                        requests.push(vec![
                            "api".to_string(),
                            format!(
                                "/projects/{encoded}/pipelines?per_page={per_page}&page={page}&order_by=updated_at&sort=desc"
                            ),
                        ]);
                    }
                }
                let responses = ordered_or_first_error(
                    self.cli
                        .run_concurrent(requests, "Fetching Group Pipelines")
                        .await,
                )?;

                #[derive(Deserialize)]
                struct GiPipe {
                    id: u64,
                    status: String,
                    #[serde(rename = "ref")]
                    pipe_ref: String,
                    updated_at: String,
                    created_at: Option<String>,
                    source: Option<String>,
                    sha: Option<String>,
                    #[serde(default)]
                    web_url: Option<String>,
                }

                let mut all: Vec<Pipeline> = Vec::new();
                for (repo, raw) in repo_pages.into_iter().zip(responses) {
                    let pipes: Vec<GiPipe> = serde_json::from_str(&raw)?;
                    all.extend(pipes.into_iter().map(|p| Pipeline {
                        id: p.id,
                        status: p.status,
                        r#ref: p.pipe_ref,
                        updated_at: p.updated_at,
                        name: String::new(),
                        display_title: String::new(),
                        event: p.source.clone().unwrap_or_default(),
                        head_sha: p.sha.unwrap_or_default(),
                        actor_login: String::new(),
                        duration_seconds: None,
                        created_at: p.created_at,
                        source: p.source,
                        project_path: repo.clone(),
                        web_url: p.web_url,
                        commit: None,
                    }));
                }
                all.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
                all.truncate(page_size);
                for repo in repos {
                    let mut subset: Vec<Pipeline> = all
                        .iter()
                        .filter(|p| p.project_path == *repo)
                        .cloned()
                        .collect();
                    if !subset.is_empty() {
                        self.fill_pipeline_details(repo, &mut subset).await;
                        let by_id: HashMap<u64, Pipeline> =
                            subset.into_iter().map(|p| (p.id, p)).collect();
                        for p in &mut all {
                            if p.project_path == *repo
                                && let Some(enriched) = by_id.get(&p.id)
                            {
                                p.duration_seconds = enriched.duration_seconds;
                                p.actor_login = enriched.actor_login.clone();
                            }
                        }
                    }
                }
                Ok(all)
            }
        }
    }

    async fn find_branch_pipeline_id(&self, project: &str, branch: &str) -> Result<Option<u64>> {
        let (branch_pipeline, mr_iid) = tokio::try_join!(
            self.find_latest_pipeline_id(project, branch),
            self.find_open_mr_iid(project, branch),
        )?;
        let mr_pipeline = match mr_iid {
            Some(iid) => {
                let mr_head_ref = format!("refs/merge-requests/{iid}/head");
                self.find_latest_pipeline_id(project, &mr_head_ref).await?
            }
            None => None,
        };
        Ok(branch_pipeline.max(mr_pipeline))
    }

    async fn get_pipeline_status(&self, project: &str, pipeline_id: u64) -> Result<String> {
        let encoded = Self::encode_path(project);
        let endpoint = format!("/projects/{encoded}/pipelines/{pipeline_id}");
        let raw = self
            .cli
            .raw_api(&endpoint, "GET", None, "Fetching Pipeline Status")
            .await?;
        parse_pipeline_status(&raw)
    }

    async fn list_pipeline_jobs(
        &self,
        project: &str,
        pipeline_id: u64,
        page_size: usize,
    ) -> Result<Vec<Job>> {
        let encoded = Self::encode_path(project);
        let endpoint =
            format!("/projects/{encoded}/pipelines/{pipeline_id}/jobs?per_page={page_size}");
        let raw = self
            .cli
            .raw_api(&endpoint, "GET", None, "Fetching Jobs")
            .await?;
        #[derive(Deserialize)]
        struct GiJob {
            id: u64,
            status: String,
            stage: String,
            name: String,
            #[serde(default)]
            duration: Option<f64>,
            #[serde(default)]
            queued_duration: Option<f64>,
            #[serde(default)]
            runner: Option<GiRunner>,
            #[serde(default)]
            web_url: Option<String>,
            #[serde(default)]
            failure_reason: Option<String>,
            #[serde(default)]
            artifacts: Option<Vec<GiArtifact>>,
            #[serde(default)]
            commit: Option<crate::domain::pipelines::CommitSummary>,
        }
        #[derive(Deserialize)]
        struct GiRunner {
            #[serde(default)]
            description: Option<String>,
        }
        #[derive(Deserialize)]
        struct GiArtifact {
            file_type: String,
        }
        let jobs: Vec<GiJob> = serde_json::from_str(&raw)?;
        let all_jobs: Vec<Job> = jobs
            .into_iter()
            .map(|j| Job {
                failure_reason: j
                    .failure_reason
                    .filter(|_| j.status == "failed")
                    .map(|reason| reason.replace('_', " ")),
                id: j.id,
                status: j.status,
                stage: j.stage,
                name: j.name,
                api_name: String::new(),
                matrix: None,
                duration_seconds: j.duration.map(|seconds| seconds.max(0.0) as u64),
                runner: j.runner.and_then(|runner| runner.description),
                needs: Vec::new(),
                web_url: j.web_url,
                queued_seconds: j.queued_duration.map(|seconds| seconds.max(0.0) as u64),
                artifact_file_types: j
                    .artifacts
                    .into_iter()
                    .flatten()
                    .map(|artifact| artifact.file_type)
                    // GitLab lists every finished job's own log as a `trace` artifact.
                    .filter(|file_type| file_type != "trace")
                    .collect(),
                commit: j.commit,
            })
            .collect();
        Ok(crate::domain::pipelines::process_pipeline_jobs(all_jobs))
    }

    async fn list_pipeline_bridges(
        &self,
        project: &str,
        pipeline_id: u64,
        page_size: usize,
    ) -> Result<Vec<crate::domain::pipelines::Bridge>> {
        let encoded = Self::encode_path(project);
        let endpoint =
            format!("/projects/{encoded}/pipelines/{pipeline_id}/bridges?per_page={page_size}");
        let raw = self
            .cli
            .raw_api(&endpoint, "GET", None, "Fetching Bridges")
            .await?;
        Ok(serde_json::from_str(&raw)?)
    }

    async fn get_job_trace(&self, project: &str, job_id: u64) -> Result<JobTrace> {
        let log = self
            .read_job_trace(&Self::job_trace_endpoint(project, job_id))
            .await?;
        Ok(JobTrace::from_read(&log.bytes, log.is_truncated))
    }

    async fn get_job_trace_since(
        &self,
        project: &str,
        job_id: u64,
        cursor: &TraceCursor,
    ) -> Result<TraceUpdate> {
        let endpoint = Self::job_trace_endpoint(project, job_id);
        if !ignores_trace_ranges(project)
            && let Some(update) = self
                .read_job_trace_ranges(project, &endpoint, cursor)
                .await?
        {
            return Ok(update);
        }
        let log = self.read_job_trace(&endpoint).await?;
        Ok(match cursor.new_bytes_in_full_read(&log.bytes) {
            Some(new_bytes) => cursor.append_update(new_bytes.to_vec(), log.is_truncated),
            None => cursor.restart_update(JobTrace::from_read(&log.bytes, log.is_truncated)),
        })
    }

    async fn retry_pipeline(&self, project: &str, pipeline_id: u64) -> Result<()> {
        let encoded = Self::encode_path(project);
        let endpoint = format!("/projects/{encoded}/pipelines/{pipeline_id}/retry");
        self.cli
            .raw_api(&endpoint, "POST", None, "Retrying Pipeline")
            .await?;
        Ok(())
    }

    /// Retries each failed job on its own: GitLab's pipeline retry endpoint
    /// also reruns canceled jobs. Without `include_retried` the listing holds
    /// only the latest attempt of each job, so a retried job leaves it and
    /// shifts the pages after it: every page is read before the first retry.
    async fn retry_failed_jobs(&self, project: &str, pipeline_id: u64) -> Result<()> {
        #[derive(Deserialize)]
        struct FailedJob {
            id: u64,
        }
        let encoded = Self::encode_path(project);
        let mut failed: Vec<FailedJob> = Vec::new();
        for page in 1.. {
            let endpoint = format!(
                "/projects/{encoded}/pipelines/{pipeline_id}/jobs?scope[]=failed&per_page={GITLAB_MAX_PER_PAGE}&page={page}"
            );
            let raw = self
                .cli
                .raw_api(&endpoint, "GET", None, "Fetching Failed Jobs")
                .await?;
            let batch: Vec<FailedJob> =
                serde_json::from_str(&raw).context("parsing the failed jobs of a pipeline")?;
            let is_last_page = batch.len() < GITLAB_MAX_PER_PAGE;
            failed.extend(batch);
            if is_last_page {
                break;
            }
        }
        if failed.is_empty() {
            anyhow::bail!("pipeline #{pipeline_id} has no failed jobs to retry");
        }
        let mut errors = Vec::new();
        for (i, job) in failed.iter().enumerate() {
            if i > 0 {
                crate::backend::rate_limit::pace_bulk_operation().await;
            }
            if let Err(error) = self.retry_job(project, job.id).await {
                errors.push(format!("job #{}: {error}", job.id));
            }
        }
        if !errors.is_empty() {
            anyhow::bail!(
                "retried {} of {} failed jobs: {}",
                failed.len() - errors.len(),
                failed.len(),
                errors.join("; ")
            );
        }
        Ok(())
    }

    async fn cancel_pipeline(&self, project: &str, pipeline_id: u64) -> Result<()> {
        self.cli
            .run(
                &[
                    "ci",
                    "cancel",
                    "pipeline",
                    &pipeline_id.to_string(),
                    "-R",
                    project,
                ],
                "Cancelling Pipeline",
            )
            .await?;
        Ok(())
    }

    async fn retry_job(&self, project: &str, job_id: u64) -> Result<()> {
        self.cli
            .run(
                &["ci", "retry", &job_id.to_string(), "-R", project],
                "Retrying Job",
            )
            .await?;
        Ok(())
    }

    async fn cancel_job(&self, project: &str, job_id: u64) -> Result<()> {
        self.cli
            .run(
                &["ci", "cancel", "job", &job_id.to_string(), "-R", project],
                "Cancelling Job",
            )
            .await?;
        Ok(())
    }

    async fn start_job(&self, project: &str, job_id: u64) -> Result<()> {
        let encoded = Self::encode_path(project);
        let endpoint = format!("/projects/{encoded}/jobs/{job_id}/play");
        self.cli
            .raw_api(&endpoint, "POST", None, "Starting Job")
            .await?;
        Ok(())
    }

    async fn run_pipeline(
        &self,
        project: &str,
        branch: &str,
        mr: bool,
        variables: &[(String, String)],
        inputs: &[(String, String)],
        _workflow_file: &str,
    ) -> Result<()> {
        let mut args: Vec<String> = vec!["ci".into(), "run".into()];
        if !project.is_empty() {
            args.push("-R".into());
            args.push(project.into());
        }
        if !branch.is_empty() {
            args.push("--branch".into());
            args.push(branch.into());
        }
        if mr && variables.is_empty() && inputs.is_empty() {
            args.push("--mr".into());
        }
        for (k, v) in variables {
            args.push("--variables".into());
            args.push(format!("{k}:{v}"));
        }
        for (k, v) in inputs {
            args.push("--input".into());
            args.push(format!("{k}:{v}"));
        }
        let args_refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        self.cli.run(&args_refs, "RUNNING PIPELINE").await?;
        Ok(())
    }

    async fn download_artifact(&self, project: &str, ref_name: &str, job_name: &str) -> Result<()> {
        let args = Self::download_artifact_args(project, ref_name, job_name);
        let args_refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        self.cli.run(&args_refs, "DOWNLOADING ARTIFACT").await?;
        Ok(())
    }
}

#[async_trait]
impl RunnerOps for GlabBackend {
    async fn list_runners(&self, scope: &Scope, page_size: usize) -> Result<Vec<Runner>> {
        let project = match scope {
            Scope::Repository(p) => p,
            Scope::Group(_) | Scope::RepoGroup { .. } => {
                return Err(anyhow::anyhow!("Group-level runners not supported"));
            }
        };
        let raw = self
            .cli
            .run(
                &[
                    "runner",
                    "list",
                    "--output",
                    "json",
                    "-R",
                    project,
                    "--per-page",
                    &page_size.to_string(),
                ],
                "Fetching Runners",
            )
            .await?;
        #[derive(Deserialize)]
        struct GiRunner {
            id: u64,
            description: Option<String>,
            status: String,
            active: Option<bool>,
            paused: Option<bool>,
            runner_type: Option<RunnerType>,
        }
        let listed: Vec<GiRunner> = serde_json::from_str(&raw)?;
        let host = tokio::task::spawn_blocking(gitlab_host_or_default)
            .await
            .unwrap_or_else(|_| DEFAULT_GITLAB_HOST.to_string());
        let mut runners: Vec<Runner> = listed
            .into_iter()
            .map(|r| Runner {
                id: r.id,
                description: r.description,
                status: r.status,
                active: r.paused.map(|paused| !paused).or(r.active).unwrap_or(true),
                runner_type: r.runner_type,
                web_url: Some(gitlab_runner_url(&host, scope, r.id)),
                ..Runner::default()
            })
            .collect();
        self.fill_runner_details(project, &mut runners).await;
        Ok(runners)
    }

    async fn pause_runner(&self, scope: &Scope, runner_id: u64) -> Result<()> {
        let runner_str = runner_id.to_string();
        let mut args = vec!["runner", "update", &runner_str, "--pause"];
        let proj;
        if let Scope::Repository(p) = scope
            && !p.is_empty()
        {
            proj = p.as_str();
            args.push("-R");
            args.push(proj);
        }
        self.cli.run(&args, "PAUSING RUNNER").await?;
        Ok(())
    }

    async fn resume_runner(&self, scope: &Scope, runner_id: u64) -> Result<()> {
        let runner_str = runner_id.to_string();
        let mut args = vec!["runner", "update", &runner_str, "--unpause"];
        let proj;
        if let Scope::Repository(p) = scope
            && !p.is_empty()
        {
            proj = p.as_str();
            args.push("-R");
            args.push(proj);
        }
        self.cli.run(&args, "RESUMING RUNNER").await?;
        Ok(())
    }

    async fn update_runner_description(
        &self,
        _scope: &Scope,
        runner_id: u64,
        description: &str,
    ) -> Result<()> {
        let endpoint = format!("runners/{runner_id}");
        let body = serde_json::json!({ "description": description }).to_string();
        self.cli
            .raw_api(&endpoint, "PUT", Some(&body), "UPDATING RUNNER DESCRIPTION")
            .await?;
        Ok(())
    }
}

#[async_trait]
impl ReleaseOps for GlabBackend {
    async fn list_releases(&self, scope: &Scope, page_size: usize) -> Result<Vec<Release>> {
        let project = match scope {
            Scope::Repository(p) => p,
            Scope::Group(_) | Scope::RepoGroup { .. } => {
                return Err(anyhow::anyhow!("Group-level releases not supported"));
            }
        };
        let raw = self
            .cli
            .run(
                &[
                    "release",
                    "list",
                    "--output",
                    "json",
                    "-R",
                    project,
                    "--per-page",
                    &page_size.to_string(),
                ],
                "Fetching Releases",
            )
            .await?;
        #[derive(Deserialize)]
        struct GiRel {
            #[serde(default)]
            name: Option<String>,
            tag_name: String,
            released_at: String,
            #[serde(default)]
            description: Option<String>,
            #[serde(default)]
            author_name: Option<String>,
            #[serde(default)]
            commit: Option<GiRelCommit>,
            #[serde(default)]
            assets_link: Option<String>,
        }
        #[derive(Deserialize)]
        struct GiRelCommit {
            #[serde(default)]
            id: Option<String>,
            #[serde(default)]
            title: Option<String>,
        }
        let rels: Vec<GiRel> = serde_json::from_str(&raw)?;
        Ok(rels
            .into_iter()
            .map(|r| {
                let name = r.name.unwrap_or_else(|| r.tag_name.clone());
                let (commit_id, commit_title) = match r.commit {
                    Some(c) => (c.id, c.title),
                    None => (None, None),
                };
                Release {
                    name,
                    tag_name: r.tag_name,
                    released_at: r.released_at,
                    description: r.description,
                    author_name: r.author_name,
                    commit_id,
                    commit_title,
                    assets_link: r.assets_link,
                    project_path: project.clone(),
                }
            })
            .collect())
    }

    async fn create_release(
        &self,
        project: &str,
        tag: &str,
        name: &str,
        description: &str,
    ) -> Result<()> {
        self.cli
            .run(
                &[
                    "release",
                    "create",
                    tag,
                    "-R",
                    project,
                    "-n",
                    name,
                    "-N",
                    description,
                ],
                "CREATING RELEASE",
            )
            .await?;
        Ok(())
    }

    async fn update_release(
        &self,
        project: &str,
        tag_name: &str,
        name: &str,
        description: &str,
    ) -> Result<()> {
        self.cli
            .run(
                &[
                    "release",
                    "create",
                    tag_name,
                    "-R",
                    project,
                    "-n",
                    name,
                    "-N",
                    description,
                ],
                "Updating Release",
            )
            .await?;
        Ok(())
    }

    async fn delete_release(&self, project: &str, tag_name: &str) -> Result<()> {
        self.cli
            .run(
                &["release", "delete", tag_name, "-R", project, "-y"],
                "Deleting Release",
            )
            .await?;
        Ok(())
    }
}

/// Milestones from a project's `glab milestone list --output json` or a
/// group's `groups/:id/milestones` reply, each given `project_path`.
fn parse_glab_milestones(raw: &str, project_path: &str) -> Result<Vec<Milestone>> {
    #[derive(Deserialize, Default)]
    struct GiMs {
        #[serde(default)]
        id: u64,
        #[serde(default)]
        iid: u64,
        #[serde(default)]
        title: String,
        pub description: Option<String>,
        #[serde(default)]
        state: String,
        start_date: Option<String>,
        due_date: Option<String>,
        #[serde(default)]
        created_at: String,
        web_url: Option<String>,
        group_id: Option<u64>,
    }
    let milestones: Vec<GiMs> = serde_json::from_str(raw)?;
    Ok(milestones
        .into_iter()
        .map(|m| Milestone {
            id: m.id,
            iid: m.iid,
            title: m.title,
            description: m.description,
            state: m.state,
            start_date: m.start_date,
            due_date: m.due_date,
            created_at: m.created_at,
            project_path: project_path.to_string(),
            web_url: m.web_url,
            // glab's `milestone list --output json` writes `"group_id": 0`
            // for a project milestone.
            group_milestone: m.group_id.is_some_and(|id| id != 0),
        })
        .collect())
}

/// Where `glab milestone edit`/`delete` find `milestone`: `--group <path>` for
/// a group milestone (glab rejects a group path given to `-R`), `-R <path>` for
/// a project milestone.
fn milestone_target_args(path: &str, milestone: &Milestone) -> [String; 2] {
    let flag = if milestone.group_milestone {
        "--group"
    } else {
        "-R"
    };
    [flag.to_string(), path.to_string()]
}

/// Arguments that close (`state = "close"`) or reopen (`"activate"`) a milestone.
fn milestone_state_args(path: &str, milestone: &Milestone, state: &str) -> Vec<String> {
    let mut args = vec![
        "milestone".into(),
        "edit".into(),
        milestone.id.to_string(),
        "--state".into(),
        state.into(),
    ];
    args.extend(milestone_target_args(path, milestone));
    args
}

/// Arguments that edit a milestone's title, description and dates.
fn milestone_update_args(
    path: &str,
    milestone: &Milestone,
    title: &str,
    description: &str,
    start_date: Option<&str>,
    due_date: Option<&str>,
) -> Vec<String> {
    let mut args: Vec<String> = vec!["milestone".into(), "edit".into(), milestone.id.to_string()];
    args.extend(milestone_target_args(path, milestone));
    args.extend(["--title".into(), title.into()]);
    if !description.is_empty() {
        args.push("--description".into());
        args.push(description.into());
    }
    if let Some(start) = start_date
        && !start.is_empty()
    {
        args.push("--start-date".into());
        args.push(start.into());
    }
    if let Some(due) = due_date
        && !due.is_empty()
    {
        args.push("--due-date".into());
        args.push(due.into());
    }
    args
}

/// The `PUT` endpoint that clears the description of `milestone`, when the edit
/// form erased one it had. `glab milestone edit` cannot clear it: an empty
/// `--description` is never passed, so the old text would stay.
fn milestone_description_clear_endpoint(
    path: &str,
    milestone: &Milestone,
    description: &str,
) -> Option<String> {
    let had_description = milestone
        .description
        .as_deref()
        .is_some_and(|d| !d.is_empty());
    if !description.is_empty() || !had_description {
        return None;
    }
    let owner = if milestone.group_milestone {
        "groups"
    } else {
        "projects"
    };
    Some(format!(
        "{owner}/{}/milestones/{}",
        GlabBackend::encode_path(path),
        milestone.id
    ))
}

/// Arguments that delete a milestone.
fn milestone_delete_args(path: &str, milestone: &Milestone) -> Vec<String> {
    let mut args = vec![
        "milestone".into(),
        "delete".into(),
        milestone.id.to_string(),
    ];
    args.extend(milestone_target_args(path, milestone));
    args
}

#[async_trait]
impl MilestoneOps for GlabBackend {
    async fn list_milestones(&self, scope: &Scope, page_size: usize) -> Result<Vec<Milestone>> {
        if let Scope::RepoGroup { repos, .. } = scope {
            if repos.is_empty() {
                return Ok(vec![]);
            }
            let per_page = page_size.clamp(1, GITLAB_MAX_PER_PAGE);
            let pages = page_size.max(1).div_ceil(GITLAB_MAX_PER_PAGE);
            let mut repo_pages = Vec::with_capacity(repos.len() * pages);
            let mut requests = Vec::with_capacity(repos.len() * pages);
            for repo in repos {
                for page in 1..=pages {
                    repo_pages.push(repo.clone());
                    requests.push(vec![
                        "milestone".to_string(),
                        "list".to_string(),
                        "--output".to_string(),
                        "json".to_string(),
                        "--project".to_string(),
                        repo.clone(),
                        "--page".to_string(),
                        page.to_string(),
                        "--per-page".to_string(),
                        per_page.to_string(),
                    ]);
                }
            }
            let responses = ordered_or_first_error(
                self.cli
                    .run_concurrent(requests, "Fetching Group Milestones")
                    .await,
            )?;
            let mut all = Vec::new();
            for (repo, raw) in repo_pages.into_iter().zip(responses) {
                all.extend(parse_glab_milestones(&raw, &repo)?);
            }
            all.truncate(page_size);
            return Ok(all);
        }

        let raw = match scope {
            Scope::Repository(project) => {
                self.cli
                    .run(
                        &[
                            "milestone",
                            "list",
                            "--output",
                            "json",
                            "--project",
                            project,
                            "--per-page",
                            &page_size.to_string(),
                        ],
                        "Fetching Milestones",
                    )
                    .await?
            }
            Scope::Group(group) => {
                let encoded_group = group.replace('/', "%2F");
                self.cli
                    .run(
                        &[
                            "api",
                            &format!("groups/{encoded_group}/milestones?per_page={page_size}"),
                        ],
                        "Fetching Group Milestones",
                    )
                    .await?
            }
            Scope::RepoGroup { .. } => unreachable!(),
        };
        parse_glab_milestones(&raw, scope.as_str())
    }

    async fn list_milestone_issues(
        &self,
        project: &str,
        _milestone_iid: u64,
        milestone_title: &str,
        page_size: usize,
    ) -> Result<Vec<Issue>> {
        // `glab issue list --milestone` filters by milestone **title**, not
        // iid/id — passing the iid silently returns an empty list, which made
        // milestone progress render as 0%. The title is resolved at the call
        // site and passed through the domain layer.
        let raw = self
            .cli
            .run(
                &[
                    "issue",
                    "list",
                    "--milestone",
                    milestone_title,
                    "--all",
                    "--output",
                    "json",
                    "-R",
                    project,
                    "--per-page",
                    &page_size.to_string(),
                ],
                "Fetching Milestone Issues",
            )
            .await?;
        parse_glab_issues(&raw)
    }

    async fn create_milestone(
        &self,
        project: &str,
        title: &str,
        description: &str,
        start_date: Option<&str>,
        due_date: Option<&str>,
    ) -> Result<()> {
        let encoded = Self::encode_path(project);
        let endpoint = format!("projects/{encoded}/milestones");
        let mut body_val = serde_json::json!({
            "title": title,
        });
        if !description.is_empty() {
            body_val["description"] = serde_json::Value::String(description.to_string());
        }
        if let Some(sd) = start_date
            && !sd.is_empty()
        {
            body_val["start_date"] = serde_json::Value::String(sd.to_string());
        }
        if let Some(dd) = due_date
            && !dd.is_empty()
        {
            body_val["due_date"] = serde_json::Value::String(dd.to_string());
        }
        let body = body_val.to_string();
        self.cli
            .raw_api(&endpoint, "POST", Some(&body), "CREATING MILESTONE")
            .await?;
        Ok(())
    }

    async fn update_milestone_state(
        &self,
        project: &str,
        milestone: &Milestone,
        close: bool,
    ) -> Result<()> {
        let state = if close { "close" } else { "activate" };
        let desc = if close {
            "CLOSING MILESTONE"
        } else {
            "REOPENING MILESTONE"
        };
        let args = milestone_state_args(project, milestone, state);
        let args_refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        self.cli.run(&args_refs, desc).await?;
        Ok(())
    }

    async fn update_milestone(
        &self,
        project: &str,
        milestone: &Milestone,
        title: &str,
        description: &str,
        start_date: Option<&str>,
        due_date: Option<&str>,
    ) -> Result<()> {
        let args =
            milestone_update_args(project, milestone, title, description, start_date, due_date);
        let args_refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        self.cli.run(&args_refs, "Updating Milestone").await?;
        if let Some(endpoint) =
            milestone_description_clear_endpoint(project, milestone, description)
        {
            let body = serde_json::json!({ "description": "" }).to_string();
            self.cli
                .raw_api(
                    &endpoint,
                    "PUT",
                    Some(&body),
                    "CLEARING MILESTONE DESCRIPTION",
                )
                .await?;
        }
        Ok(())
    }

    async fn delete_milestone(&self, project: &str, milestone: &Milestone) -> Result<()> {
        let args = milestone_delete_args(project, milestone);
        let args_refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        self.cli.run(&args_refs, "Deleting Milestone").await?;
        Ok(())
    }
}

#[async_trait]
impl NotificationOps for GlabBackend {
    async fn list_notifications(&self, show_read: bool) -> Result<Vec<Notification>> {
        // glab todo list does active todos; for "done" we use glab api
        let raw = self
            .cli
            .run(&["todo", "list", "--output=json"], "Fetching Todos")
            .await?;
        let mut list = parse_gitlab_todos(&raw)?;
        if show_read {
            let endpoint = "todos?state=done";
            let raw = self
                .cli
                .raw_api(endpoint, "GET", None, "Fetching Done Todos")
                .await?;
            list.extend(parse_gitlab_todos(&raw).unwrap_or_default());
        }
        Ok(list)
    }

    async fn get_notification_detail(&self, _detail_api_path: &str) -> Result<NotificationDetail> {
        anyhow::bail!("GitLab todos carry their body in the todo list")
    }

    async fn mark_notification_as_read(&self, id: &str) -> Result<()> {
        self.cli
            .run(&["todo", "done", id], "Marking Todo Done")
            .await?;
        Ok(())
    }

    async fn mark_notification_as_done(&self, id: &str) -> Result<()> {
        self.mark_notification_as_read(id).await
    }

    async fn mark_all_notifications_as_read(&self) -> Result<()> {
        self.cli
            .run(&["todo", "done", "--all"], "Marking All Todos Done")
            .await?;
        Ok(())
    }

    async fn unsubscribe_from_notification(&self, notification: &Notification) -> Result<()> {
        let entity = match notification.target() {
            Some(NotificationTarget::Issue) => "issue",
            Some(NotificationTarget::MergeRequest) => "mr",
            None => anyhow::bail!(
                "unsubscribing from a {} todo is not supported on GitLab",
                notification.target_type
            ),
        };
        let iid = notification.target_iid.to_string();
        self.cli
            .run(
                &[
                    entity,
                    "unsubscribe",
                    &iid,
                    "-R",
                    &notification.project_path,
                ],
                "Unsubscribing",
            )
            .await?;
        Ok(())
    }
}

#[async_trait]
impl DeploymentOps for GlabBackend {
    async fn list_environments(&self, scope: &Scope, page_size: usize) -> Result<Vec<Environment>> {
        let project = match scope {
            Scope::Repository(p) => p,
            Scope::Group(_) | Scope::RepoGroup { .. } => {
                return Err(anyhow::anyhow!("Group-level environments not supported"));
            }
        };
        let encoded = Self::encode_path(project);
        let endpoint = format!("/projects/{encoded}/environments?per_page={page_size}");
        let raw = self
            .cli
            .raw_api(&endpoint, "GET", None, "Fetching Environments")
            .await?;
        #[derive(Deserialize)]
        struct GiEnv {
            id: u64,
            name: String,
            state: String,
            #[serde(default)]
            external_url: Option<String>,
        }
        let envs: Vec<GiEnv> = serde_json::from_str(&raw)?;
        // GitLab's environment list carries no `last_deployment`, so it is
        // read from the project's newest deployments. An environment whose
        // deployments are not among them has none, and so has every
        // environment when that call fails.
        let deployments = self
            .list_deployments(scope, page_size.clamp(1, GITLAB_MAX_PER_PAGE), None)
            .await
            .unwrap_or_default();
        Ok(envs
            .into_iter()
            .map(|e| Environment {
                last_deployment: newest_deployment_of(&deployments, &e.name),
                id: e.id,
                name: e.name,
                state: e.state,
                external_url: e.external_url,
            })
            .collect())
    }

    async fn list_deployments(
        &self,
        scope: &Scope,
        page_size: usize,
        environment: Option<&str>,
    ) -> Result<Vec<Deployment>> {
        let project = match scope {
            Scope::Repository(p) => p,
            Scope::Group(_) | Scope::RepoGroup { .. } => {
                return Err(anyhow::anyhow!("Group-level deployments not supported"));
            }
        };
        let encoded = Self::encode_path(project);
        let mut endpoint =
            format!("/projects/{encoded}/deployments?per_page={page_size}&order_by=id&sort=desc");
        if let Some(env) = environment {
            endpoint.push_str(&format!("&environment={env}"));
        }
        let raw = self
            .cli
            .raw_api(&endpoint, "GET", None, "Fetching Deployments")
            .await?;
        #[derive(Deserialize)]
        struct GiDeploy {
            id: u64,
            iid: u64,
            #[serde(rename = "ref")]
            ref_name: String,
            sha: String,
            status: String,
            created_at: String,
            updated_at: String,
            #[serde(default)]
            environment: Option<crate::domain::deployments::EnvironmentInfo>,
            #[serde(default)]
            deployable: Option<crate::domain::deployments::Deployable>,
            #[serde(default)]
            description: String,
            #[serde(default)]
            user: Option<crate::domain::deployments::DeploymentUser>,
        }
        let deploys: Vec<GiDeploy> = serde_json::from_str(&raw)?;
        Ok(deploys
            .into_iter()
            .map(|d| Deployment {
                id: d.id,
                iid: d.iid,
                ref_name: d.ref_name,
                tag: d.deployable.as_ref().is_some_and(|job| job.tag),
                sha: d.sha,
                status: d.status,
                created_at: d.created_at,
                updated_at: d.updated_at,
                environment: d.environment,
                deployable: d.deployable,
                description: d.description,
                user: d.user,
            })
            .collect())
    }

    async fn stop_environment(&self, project: &str, environment: &Environment) -> Result<()> {
        let encoded = Self::encode_path(project);
        let endpoint = format!("/projects/{encoded}/environments/{}/stop", environment.id);
        self.cli
            .raw_api(&endpoint, "POST", None, "Stopping Environment")
            .await
            .map(|_| ())
    }

    async fn rollback_deployment(
        &self,
        project: &str,
        _environment: &str,
        deployment: &Deployment,
    ) -> Result<()> {
        let job_id = deployment.job_id().ok_or_else(|| {
            anyhow::anyhow!("deployment #{} has no deploy job to re-run", deployment.iid)
        })?;
        self.cli
            .run(
                &["ci", "retry", &job_id.to_string(), "-R", project],
                "Rolling Back Deployment",
            )
            .await
            .map(|_| ())
    }
}

#[async_trait]
impl RepoOps for GlabBackend {
    async fn list_local_branches(&self) -> Result<Vec<String>> {
        super::local_git::list_branches(&self.cli).await
    }

    async fn list_local_tags(&self) -> Result<Vec<String>> {
        super::local_git::list_tags(&self.cli).await
    }

    async fn list_branches(&self, scope: &Scope, page_size: usize) -> Result<Vec<Branch>> {
        let project = match scope {
            Scope::Repository(p) => p,
            Scope::Group(_) | Scope::RepoGroup { .. } => {
                return Err(anyhow::anyhow!("Group-level branches not supported"));
            }
        };
        let encoded = Self::encode_path(project);
        let endpoint = format!("/projects/{encoded}/repository/branches?per_page={page_size}");
        let raw = self
            .cli
            .raw_api(&endpoint, "GET", None, "Fetching Branches")
            .await?;
        #[derive(Deserialize)]
        struct GiBr {
            name: String,
            #[serde(default)]
            default: Option<bool>,
            #[serde(default)]
            protected: Option<bool>,
            #[serde(default)]
            web_url: Option<String>,
            #[serde(default)]
            can_push: Option<bool>,
            commit: Option<GiBrCommit>,
        }
        #[derive(Deserialize)]
        struct GiBrCommit {
            id: String,
            #[serde(default)]
            title: Option<String>,
            #[serde(default)]
            message: Option<String>,
            #[serde(default)]
            author_name: Option<String>,
            #[serde(default)]
            author_email: Option<String>,
            #[serde(default)]
            authored_date: Option<String>,
            #[serde(default)]
            committed_date: Option<String>,
        }
        let gl_branches: Vec<GiBr> = serde_json::from_str(&raw)?;
        let mut branches: Vec<Branch> = gl_branches
            .into_iter()
            .map(|b| {
                let (commit_sha, commit_message, author_name, author_email, commit_date) =
                    if let Some(c) = b.commit {
                        let msg = c.message.filter(|m| !m.is_empty()).or(c.title);
                        let date = c.committed_date.or(c.authored_date);
                        (c.id, msg, c.author_name, c.author_email, date)
                    } else {
                        (String::new(), None, None, None, None)
                    };
                Branch {
                    name: b.name,
                    default: b.default.unwrap_or(false),
                    protected: b.protected.unwrap_or(false),
                    web_url: b.web_url.unwrap_or_default(),
                    can_push: b.can_push.unwrap_or(false),
                    commit_sha,
                    commit_message,
                    author_name,
                    author_email,
                    commit_date,
                    ahead_behind: None,
                }
            })
            .collect();

        // Ensure the default branch is included so ahead/behind calculation has a base SHA.
        if !branches.iter().any(|b| b.default) {
            #[derive(serde::Deserialize)]
            struct GiProj {
                default_branch: Option<String>,
            }
            let proj_endpoint = format!("/projects/{encoded}");
            if let Ok(proj_raw) = self
                .cli
                .raw_api(&proj_endpoint, "GET", None, "Fetching Project Info")
                .await
                && let Ok(proj) = serde_json::from_str::<GiProj>(&proj_raw)
                && let Some(def) = proj.default_branch
            {
                let br_endpoint = branch_endpoint(project, &def);
                if let Ok(br_raw) = self
                    .cli
                    .raw_api(&br_endpoint, "GET", None, "Fetching Default Branch")
                    .await
                    && let Ok(b) = serde_json::from_str::<GiBr>(&br_raw)
                {
                    let (commit_sha, commit_message, author_name, author_email, commit_date) =
                        if let Some(c) = b.commit {
                            let msg = c.message.filter(|m| !m.is_empty()).or(c.title);
                            let date = c.committed_date.or(c.authored_date);
                            (c.id, msg, c.author_name, c.author_email, date)
                        } else {
                            (String::new(), None, None, None, None)
                        };
                    branches.push(Branch {
                        name: b.name,
                        default: true,
                        protected: b.protected.unwrap_or(false),
                        web_url: b.web_url.unwrap_or_default(),
                        can_push: b.can_push.unwrap_or(false),
                        commit_sha,
                        commit_message,
                        author_name,
                        author_email,
                        commit_date,
                        ahead_behind: None,
                    });
                }
            }
        }
        Ok(branches)
    }

    async fn create_branch(
        &self,
        project: &str,
        branch_name: &str,
        ref_branch: &str,
    ) -> Result<()> {
        let endpoint = create_branch_endpoint(project, branch_name, ref_branch);
        self.cli
            .raw_api(&endpoint, "POST", None, "Creating Branch")
            .await?;
        Ok(())
    }

    async fn delete_branch(&self, project: &str, branch_name: &str) -> Result<()> {
        let endpoint = branch_endpoint(project, branch_name);
        self.cli
            .raw_api(&endpoint, "DELETE", None, "Deleting Branch")
            .await?;
        Ok(())
    }

    // ── Contributions ──

    async fn list_contribution_page(
        &self,
        scope: &Scope,
        since: chrono::NaiveDate,
        page: usize,
    ) -> Result<FeedPage> {
        let Scope::Repository(project) = scope else {
            return Err(anyhow::anyhow!("Group-level activity not supported"));
        };
        let encoded = Self::encode_path(project);
        // GitLab keeps events after the end of the `after` day, which it may
        // read in the instance's time zone. Two days back covers any UTC
        // offset, and `add_page` drops what predates `since`.
        let after = since
            .checked_sub_days(chrono::Days::new(2))
            .unwrap_or(since);
        let endpoint = format!(
            "/projects/{encoded}/events?after={after}&per_page={}&page={page}",
            crate::domain::contributions::EVENTS_PER_PAGE
        );
        let raw = self
            .cli
            .raw_api(&endpoint, "GET", None, "Fetching Activity")
            .await?;
        crate::domain::contributions::parse_gitlab_events(&raw)
    }

    // ── Labels / Members / Misc ──

    async fn fetch_labels(&self, scope: &Scope, per_request: usize) -> Result<Vec<Label>> {
        let raw = match scope {
            Scope::Repository(project) => {
                self.cli
                    .run(
                        &[
                            "label",
                            "list",
                            "--output",
                            "json",
                            "-R",
                            project,
                            "--per-page",
                            &per_request.to_string(),
                        ],
                        "Fetching Labels",
                    )
                    .await?
            }
            Scope::Group(group) => {
                let encoded = Self::encode_path(group);
                self.cli
                    .run(
                        &[
                            "api",
                            &format!("groups/{encoded}/labels?per_page={per_request}"),
                        ],
                        "Fetching Group Labels",
                    )
                    .await?
            }
            Scope::RepoGroup { .. } => return Ok(vec![]),
        };
        #[derive(Deserialize)]
        struct GiLabel {
            name: String,
            color: Option<String>,
        }
        let labels: Vec<GiLabel> = serde_json::from_str(&raw)?;
        Ok(labels
            .into_iter()
            .map(|l| Label {
                name: l.name,
                color: l.color.map(|c| c.trim_start_matches('#').to_string()),
            })
            .collect())
    }

    async fn fetch_members(&self, scope: &Scope) -> Result<Vec<String>> {
        #[derive(Deserialize)]
        struct GiMember {
            username: String,
        }
        if let Scope::RepoGroup { repos, .. } = scope {
            let mut seen = std::collections::HashSet::new();
            let mut out = Vec::new();
            for repo in repos {
                let encoded = Self::encode_path(repo);
                let endpoint = format!("/projects/{encoded}/members/all?per_page=100");
                if let Ok(raw) = self
                    .cli
                    .raw_api(&endpoint, "GET", None, "Fetching Members")
                    .await
                    && let Ok(members) = serde_json::from_str::<Vec<GiMember>>(&raw)
                {
                    for m in members {
                        let handle = format!("@{}", m.username);
                        if seen.insert(handle.clone()) {
                            out.push(handle);
                        }
                    }
                }
            }
            return Ok(out);
        }
        let endpoint = match scope {
            Scope::Repository(project) => {
                let encoded = Self::encode_path(project);
                format!("/projects/{encoded}/members/all?per_page=100")
            }
            Scope::Group(group) => {
                let encoded = Self::encode_path(group);
                format!("/groups/{encoded}/members/all?per_page=100")
            }
            Scope::RepoGroup { .. } => unreachable!(),
        };
        let raw = self
            .cli
            .raw_api(&endpoint, "GET", None, "Fetching Members")
            .await?;
        let members: Vec<GiMember> = serde_json::from_str(&raw)?;
        Ok(members
            .into_iter()
            .map(|m| format!("@{}", m.username))
            .collect())
    }

    async fn list_group_projects(
        &self,
        group: &str,
        page_size: usize,
        per_request: usize,
    ) -> Result<Vec<String>> {
        let encoded = Self::encode_path(group);
        let per = per_request.clamp(1, 100);
        let pages = page_size.div_ceil(per);
        let mut out = Vec::new();
        for page in 1..=pages {
            let endpoint = format!(
                "groups/{encoded}/projects?include_subgroups=true&per_page={per}&page={page}&archived=false"
            );
            let raw = self
                .cli
                .raw_api(&endpoint, "GET", None, "Fetching Group Projects")
                .await?;
            let batch = parse_group_projects(&raw)?;
            let n = batch.len();
            out.extend(batch);
            if out.len() >= page_size || n < per {
                break;
            }
        }
        out.truncate(page_size);
        Ok(out)
    }
}

#[async_trait]
impl Backend for GlabBackend {
    fn kind(&self) -> super::BackendKind {
        super::BackendKind::GitLab
    }

    fn set_tx(&mut self, tx: TerminalCommandSender) {
        self.cli.set_tx(tx);
    }

    fn capabilities(&self, scope: &Scope) -> Capabilities {
        capabilities(scope)
    }

    fn max_listed_rows(&self, scope: &Scope, page_size: usize, per_request: usize) -> usize {
        match scope {
            Scope::RepoGroup { .. } => page_size,
            Scope::Repository(_) | Scope::Group(_) => {
                page_count(page_size, per_request) * per_request.max(1)
            }
        }
    }

    async fn open_in_browser(&self, target: WebTarget<'_>) -> Result<()> {
        let label = target.log_label();
        let url = match target {
            WebTarget::View {
                project,
                entity,
                id,
            } => {
                return self
                    .cli
                    .open_with_cli(&[view_subcommand(entity), "view", id], project, label)
                    .await;
            }
            // Opened by URL: `glab ci view` refuses to run without a
            // terminal, even with `-w`.
            WebTarget::Pipeline { project, id } => {
                if project.is_empty() {
                    anyhow::bail!("project path required to open pipeline in browser");
                }
                format!(
                    "https://{}/{project}/-/pipelines/{id}",
                    gitlab_host_or_default()
                )
            }
            WebTarget::Workflow { project, workflow } => {
                return self
                    .cli
                    .open_with_cli(&["ci", "view", workflow], project, label)
                    .await;
            }
            WebTarget::Milestone { milestone, .. } => milestone
                .web_url
                .clone()
                .filter(|url| !url.is_empty())
                .ok_or_else(|| {
                    anyhow::anyhow!("Milestone URL unavailable; refresh the Milestones tab")
                })?,
            WebTarget::Runner { scope, runner_id } => {
                gitlab_runner_url(&gitlab_host_or_default(), scope, runner_id)
            }
            WebTarget::Branch { project, branch } => {
                if project.is_empty() {
                    anyhow::bail!("project path required to open branch in browser");
                }
                format!(
                    "https://{}/{project}/-/tree/{}",
                    gitlab_host_or_default(),
                    super::encode_path_segment(branch),
                )
            }
            WebTarget::Environment { project, name } => {
                if project.is_empty() {
                    anyhow::bail!("project path required to open environment in browser");
                }
                format!(
                    "https://{}/{project}/-/environments/{}",
                    gitlab_host_or_default(),
                    super::encode_path_segment(name),
                )
            }
            WebTarget::Job { web_url } => web_url.to_string(),
        };
        self.cli.open_url(&url, label).await
    }
}

fn view_subcommand(entity: ViewEntity) -> &'static str {
    match entity {
        ViewEntity::Issue => "issue",
        ViewEntity::MergeRequest => "mr",
        ViewEntity::Release => "release",
    }
}

/// Every listing works in a project. A group lists its milestones (plus
/// issues, MRs, labels and members, which need no capability): GitLab has no
/// group endpoint for the other lists glab-tui shows.
pub(crate) fn capabilities(scope: &Scope) -> Capabilities {
    match scope {
        Scope::Repository(_) => Capabilities::all(),
        Scope::Group(_) => Capabilities::LIST_MILESTONES,
        Scope::RepoGroup { .. } => Capabilities::LIST_PIPELINES | Capabilities::LIST_MILESTONES,
    }
}

/// The REST path of a comment on MR `mr_iid`.
fn gitlab_note_endpoint(project: &str, mr_iid: u64, comment: &DiscussionNote) -> Result<String> {
    let id = comment
        .id
        .ok_or_else(|| anyhow::anyhow!("the comment has no REST id to address it by"))?;
    Ok(format!(
        "projects/{}/merge_requests/{mr_iid}/notes/{id}",
        GlabBackend::encode_path(project)
    ))
}

/// The GitLab instance assumed when `git remote get-url origin` cannot name
/// one: no remote is configured, or its URL has no host.
const DEFAULT_GITLAB_HOST: &str = "gitlab.com";

/// At most this many runners per GraphQL details query, matching the single
/// `glab runner list --per-page <page_size>` call it follows.
const RUNNER_DETAILS_QUERY_MAX: usize = 100;

/// The newest of `deployments` made to the environment `name`, whatever its
/// status.
fn newest_deployment_of(deployments: &[Deployment], name: &str) -> Option<Deployment> {
    deployments
        .iter()
        .filter(|d| d.environment.as_ref().is_some_and(|env| env.name == name))
        .max_by_key(|d| d.id)
        .cloned()
}

/// Resolve the GitLab host (e.g. `gitlab.com`, `gitlab.example.com`) by
/// reading `git remote get-url origin` and stripping the path, falling back
/// to `DEFAULT_GITLAB_HOST` when there is no remote to read. Used to
/// construct browser URLs for entities whose `glab` subcommand doesn't
/// ship a `-w` flag.
fn gitlab_host_or_default() -> String {
    crate::git_helpers::remote_host("origin").unwrap_or_else(|| DEFAULT_GITLAB_HOST.to_string())
}

/// The repository branch endpoint of `branch` in `project`, with the
/// branch name percent-encoded as one path segment.
fn branch_endpoint(project: &str, branch: &str) -> String {
    format!(
        "/projects/{}/repository/branches/{}",
        GlabBackend::encode_path(project),
        super::encode_path_segment(branch)
    )
}

/// The endpoint creating `branch` from `ref_branch` in `project`. GitLab
/// reads both names from the query string.
fn create_branch_endpoint(project: &str, branch: &str, ref_branch: &str) -> String {
    format!(
        "/projects/{}/repository/branches?branch={}&ref={}",
        GlabBackend::encode_path(project),
        super::encode_path_segment(branch),
        super::encode_path_segment(ref_branch)
    )
}

/// The runner's settings page on `host`, under the project or group that
/// `scope` names.
fn gitlab_runner_url(host: &str, scope: &Scope, runner_id: u64) -> String {
    match scope {
        Scope::Repository(project) => format!("https://{host}/{project}/-/runners/{runner_id}"),
        Scope::Group(group) | Scope::RepoGroup { name: group, .. } => {
            format!("https://{host}/groups/{group}/-/runners/{runner_id}")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deployment_to(id: u64, environment: &str, status: &str) -> Deployment {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "iid": id,
            "ref_name": "main",
            "tag": false,
            "sha": "f00dcafe",
            "status": status,
            "created_at": "2026-07-06T10:00:00Z",
            "updated_at": "2026-07-06T10:05:00Z",
            "environment": {"name": environment},
        }))
        .expect("a valid deployment")
    }

    #[test]
    fn pipeline_status_is_read_from_the_pipeline() {
        let raw = r#"{"id": 12345, "iid": 3, "project_id": 1, "status": "running",
            "ref": "main", "sha": "abc123", "web_url": "https://gitlab.com/p/-/pipelines/12345"}"#;
        assert_eq!(parse_pipeline_status(raw).unwrap(), "running");
    }

    #[test]
    fn last_deployment_is_the_newest_of_its_environment_whatever_its_status() {
        let deployments = [
            deployment_to(7, "production", "success"),
            deployment_to(9, "staging", "success"),
            deployment_to(8, "production", "failed"),
        ];
        let last = newest_deployment_of(&deployments, "production").map(|d| (d.id, d.status));
        assert_eq!(last, Some((8, "failed".to_string())));
        assert!(newest_deployment_of(&deployments, "review/x").is_none());
    }

    fn gitlab_todo(action: &str, body: &str, description: Option<&str>) -> serde_json::Value {
        serde_json::json!({
            "id": 7,
            "project": {"path_with_namespace": "acme/api"},
            "author": {"username": "alice"},
            "action_name": action,
            "target_type": "MergeRequest",
            "target": {"title": "Add retries", "iid": 4, "description": description},
            "target_url": "https://gitlab.example/acme/api/-/merge_requests/4",
            "body": body,
            "state": "pending",
            "updated_at": "2026-07-06T12:00:00Z"
        })
    }

    #[test]
    fn a_gitlab_todo_shows_the_mention_or_else_the_target_description() {
        let raw = serde_json::json!([
            gitlab_todo(
                "mentioned",
                "@bob can you **check** this?",
                Some("Retry flaky calls")
            ),
            gitlab_todo("assigned", "Add retries", Some("Retry flaky calls")),
            gitlab_todo("review_requested", "Add retries", None),
        ])
        .to_string();

        let todos = parse_gitlab_todos(&raw).unwrap();

        let bodies: Vec<Option<&str>> = todos.iter().map(|t| t.body.as_deref()).collect();
        assert_eq!(
            bodies,
            vec![
                Some("@bob can you **check** this?"),
                Some("Retry flaky calls"),
                Some(""),
            ]
        );
        let first = &todos[0];
        assert_eq!(first.id, "7");
        assert_eq!(first.author, "alice");
        assert_eq!(first.reason, "mentioned");
        assert_eq!(
            first.web_url,
            "https://gitlab.example/acme/api/-/merge_requests/4"
        );
        assert_eq!(first.detail_api_path, None);
    }

    fn diff_refs() -> GiDiffRefs {
        GiDiffRefs {
            base_sha: "base".to_string(),
            start_sha: "start".to_string(),
            head_sha: "head".to_string(),
        }
    }

    fn draft(
        line: Option<u32>,
        old: Option<u32>,
        end: Option<u32>,
        end_old: Option<u32>,
    ) -> DraftComment {
        DraftComment {
            file_path: "src/lib.rs".to_string(),
            line_num: line,
            old_line_num: old,
            end_line_num: end,
            end_old_line_num: end_old,
            body: "note".to_string(),
        }
    }

    #[test]
    fn draft_note_on_unchanged_line_carries_both_lines() {
        let payload =
            gitlab_draft_note_payload(&draft(Some(12), Some(10), None, None), &diff_refs());
        let position = &payload["position"];
        assert_eq!(
            (position["new_line"].as_u64(), position["old_line"].as_u64()),
            (Some(12), Some(10))
        );
        assert_eq!(position["head_sha"], "head");
        assert!(position.get("line_range").is_none());
    }

    #[test]
    fn draft_note_range_on_old_side_uses_old_line_range() {
        let payload = gitlab_draft_note_payload(&draft(None, Some(9), None, Some(5)), &diff_refs());
        let range = &payload["position"]["line_range"];
        assert_eq!(range["start"]["type"], "old_line");
        assert_eq!(
            (
                range["start"]["old_line"].as_u64(),
                range["end"]["old_line"].as_u64()
            ),
            (Some(5), Some(9))
        );
    }

    #[test]
    fn branch_endpoint_encodes_the_branch_name_as_one_path_segment() {
        assert_eq!(
            branch_endpoint("group/repo", "main"),
            "/projects/group%2Frepo/repository/branches/main"
        );
        assert_eq!(
            branch_endpoint("group/repo", "feature/foo"),
            "/projects/group%2Frepo/repository/branches/feature%2Ffoo"
        );
        assert_eq!(
            branch_endpoint("group/repo", "fix#1"),
            "/projects/group%2Frepo/repository/branches/fix%231"
        );
        assert_eq!(
            branch_endpoint("group/repo", "50%off"),
            "/projects/group%2Frepo/repository/branches/50%25off"
        );
    }

    #[test]
    fn create_branch_endpoint_encodes_both_names_as_query_values() {
        assert_eq!(
            create_branch_endpoint("group/repo", "feature/foo", "main"),
            "/projects/group%2Frepo/repository/branches?branch=feature%2Ffoo&ref=main"
        );
        assert_eq!(
            create_branch_endpoint("group/repo", "fix#1", "a&b"),
            "/projects/group%2Frepo/repository/branches?branch=fix%231&ref=a%26b"
        );
    }

    #[test]
    fn gitlab_host_without_origin_remote_falls_back_to_gitlab_com() {
        let _config = crate::config::isolate_config();
        assert_eq!(gitlab_host_or_default(), "gitlab.com");
    }

    #[test]
    fn gitlab_issue_json_produces_a_copyable_reference() {
        let raw = r#"{
            "iid": 42,
            "title": "Fix parser",
            "state": "opened",
            "labels": ["bug"],
            "updated_at": "2026-08-29T11:00:00Z",
            "created_at": "2026-08-29T10:00:00Z",
            "closed_at": null,
            "author": {"username": "octocat"},
            "milestone": null,
            "assignees": [],
            "description": "Details",
            "due_date": null,
            "web_url": "https://gitlab.com/acme/project/-/issues/42"
        }"#;

        let issue = parse_glab_issue(raw).unwrap();

        assert_eq!(
            issue.markdown_reference(),
            "[#42: Fix parser](https://gitlab.com/acme/project/-/issues/42)"
        );
    }

    #[test]
    fn gitlab_issue_list_json_keeps_each_copyable_url() {
        let raw = r#"[{
            "iid": 42,
            "title": "Fix parser",
            "state": "opened",
            "labels": [],
            "updated_at": "2026-08-29T11:00:00Z",
            "created_at": "2026-08-29T10:00:00Z",
            "closed_at": null,
            "author": {"username": "octocat"},
            "milestone": null,
            "assignees": [],
            "description": null,
            "due_date": null,
            "web_url": "https://gitlab.com/acme/project/-/issues/42"
        }]"#;

        let issues = parse_glab_issues(raw).unwrap();

        assert_eq!(issues.len(), 1);
        assert_eq!(
            issues[0].markdown_reference(),
            "[#42: Fix parser](https://gitlab.com/acme/project/-/issues/42)"
        );
    }

    #[test]
    fn parse_closed_by_mr_refs() {
        let raw = r#"[
            { "iid": 1471, "title": "wire up webhooks", "state": "opened" },
            { "iid": 1502, "title": "fix closing flow",   "state": "merged" }
        ]"#;
        let parsed: Vec<GiClosedBy> = serde_json::from_str(raw).unwrap();
        let refs: Vec<RelatedMrRef> = parsed
            .into_iter()
            .map(|m| RelatedMrRef {
                iid: m.iid,
                title: m.title,
                state: m.state,
                project_path: None,
            })
            .collect();
        assert_eq!(
            refs,
            vec![
                RelatedMrRef {
                    iid: 1471,
                    title: "wire up webhooks".into(),
                    state: "opened".into(),
                    project_path: None,
                },
                RelatedMrRef {
                    iid: 1502,
                    title: "fix closing flow".into(),
                    state: "merged".into(),
                    project_path: None,
                },
            ]
        );
    }

    #[test]
    fn parse_empty_closed_by_returns_empty_vec() {
        let raw = "[]";
        let parsed: Vec<GiClosedBy> = serde_json::from_str(raw).unwrap();
        let refs: Vec<RelatedMrRef> = parsed
            .into_iter()
            .map(|m| RelatedMrRef {
                iid: m.iid,
                title: m.title,
                state: m.state,
                project_path: None,
            })
            .collect();
        assert!(refs.is_empty());
    }

    #[test]
    fn people_args_prefix_added_and_removed_users() {
        let add = vec!["a".to_string(), "b".to_string()];
        let remove = vec!["c".to_string()];
        assert_eq!(
            GlabBackend::people_args("--reviewer", &add, &remove),
            ["--reviewer=+a", "--reviewer=+b", "--reviewer=!c"]
        );
    }

    #[test]
    fn people_args_without_changes_is_empty() {
        assert!(GlabBackend::people_args("--assignee", &[], &[]).is_empty());
    }

    #[test]
    fn merge_args_skip_confirmation_prompt() {
        let args =
            GlabBackend::merge_args("group/project", 42, MergeMethod::Squash, true, false, None);

        assert_eq!(
            args,
            vec![
                "mr",
                "merge",
                "42",
                "-R",
                "group/project",
                "--squash",
                "--remove-source-branch",
                // No --auto-merge flag when auto_merge=false; glab decides based on
                // pipeline state, avoiding "All attempts fail" for in-progress pipelines.
                "--yes",
            ]
        );
        // Explicitly verify --auto-merge=false is never injected.
        assert!(!args.contains(&"--auto-merge=false".to_string()));
    }

    #[test]
    fn merge_args_auto_merge_true_adds_flag() {
        let args =
            GlabBackend::merge_args("group/project", 42, MergeMethod::Merge, false, true, None);
        assert!(args.contains(&"--auto-merge=true".to_string()));
        assert!(!args.contains(&"--auto-merge=false".to_string()));
    }

    #[test]
    fn merge_args_auto_merge_false_omits_flag() {
        // When the user does not check "Auto-merge", we must not pass
        // --auto-merge=false because that forces glab to attempt an immediate
        // merge even when a pipeline is still running, causing it to exhaust
        // its internal retry loop with "All attempts fail" (#372).
        let args =
            GlabBackend::merge_args("group/project", 42, MergeMethod::Merge, false, false, None);
        assert!(!args.iter().any(|a| a.starts_with("--auto-merge")));
    }

    #[test]
    fn merge_args_rebase_strategy_adds_rebase_flag() {
        let args =
            GlabBackend::merge_args("group/project", 42, MergeMethod::Rebase, false, false, None);
        assert!(args.contains(&"--rebase".to_string()));
        assert!(!args.contains(&"--squash".to_string()));
    }

    #[test]
    fn merge_args_merge_commit_passes_no_method_flag() {
        let args =
            GlabBackend::merge_args("group/project", 42, MergeMethod::Merge, false, false, None);
        assert!(!args.contains(&"--rebase".to_string()));
        assert!(!args.contains(&"--squash".to_string()));
    }

    #[test]
    fn merge_args_passes_sha_when_provided() {
        // GitLab 19.2+ and any group with the "Require a commit SHA when
        // merging" setting reject merges without --sha
        // (`400 SHA must be provided when merging`). The flag must be present
        // and carry the exact SHA the caller supplied (#470).
        let args = GlabBackend::merge_args(
            "group/project",
            42,
            MergeMethod::Merge,
            false,
            false,
            Some("b968d3bc753974a475d5475b7ca46639f9ec3cba"),
        );
        assert!(args.contains(&"--sha=b968d3bc753974a475d5475b7ca46639f9ec3cba".to_string()));
    }

    #[test]
    fn merge_args_omits_sha_flag_when_none() {
        // Cached MRs that pre-date this field deserialize without a SHA.
        // We must not invent or pass an empty --sha; instead omit the flag
        // and let glab behave as it did pre-19.2.
        let args =
            GlabBackend::merge_args("group/project", 42, MergeMethod::Merge, false, false, None);
        assert!(!args.iter().any(|a| a.starts_with("--sha")));
    }

    #[test]
    fn merge_args_never_pair_a_rebase_with_the_sha() {
        let args = GlabBackend::merge_args(
            "group/project",
            42,
            MergeMethod::Rebase,
            false,
            false,
            Some("b968d3bc753974a475d5475b7ca46639f9ec3cba"),
        );
        assert_eq!(
            args,
            vec![
                "mr",
                "merge",
                "42",
                "-R",
                "group/project",
                "--rebase",
                "--yes"
            ]
        );
    }

    fn merge_settings(merge_method: &str, squash_option: &str) -> MergeMethods {
        parse_project_merge_methods(&format!(
            r#"{{"id":1,"merge_method":"{merge_method}","squash_option":"{squash_option}"}}"#
        ))
        .unwrap()
    }

    #[test]
    fn project_merge_settings_map_onto_the_methods_a_merge_may_pick() {
        use MergeMethod::{Merge, Rebase, Squash};
        let cases: &[(&str, &str, &[MergeMethod], MergeMethod)] = &[
            ("merge", "default_off", &[Merge, Squash], Merge),
            ("merge", "default_on", &[Merge, Squash], Squash),
            ("merge", "never", &[Merge], Merge),
            (
                "rebase_merge",
                "default_off",
                &[Merge, Squash, Rebase],
                Merge,
            ),
            ("ff", "default_off", &[Merge, Squash, Rebase], Merge),
            ("ff", "never", &[Merge, Rebase], Merge),
            ("ff", "always", &[Squash, Rebase], Squash),
            ("rebase_merge", "always", &[Squash, Rebase], Squash),
        ];
        for &(merge_method, squash_option, allowed, preferred) in cases {
            let methods = merge_settings(merge_method, squash_option);
            assert_eq!(
                (methods.allowed(), methods.preferred()),
                (allowed, preferred),
                "merge_method={merge_method} squash_option={squash_option}"
            );
        }
    }

    #[test]
    fn a_plain_merge_on_a_fast_forward_project_is_named_fast_forward() {
        let fast_forward = merge_settings("ff", "default_off");
        let merge_commit = merge_settings("rebase_merge", "default_off");
        assert_eq!(fast_forward.label(MergeMethod::Merge), "Fast-forward");
        assert_eq!(merge_commit.label(MergeMethod::Merge), "Merge commit");
        assert_eq!(
            fast_forward
                .intersect(&merge_commit)
                .map(|shared| shared.label(MergeMethod::Merge)),
            Some("Merge commit or fast-forward")
        );
    }

    #[test]
    fn a_rebase_on_a_project_that_always_squashes_is_named_rebase_and_squash() {
        let always = merge_settings("ff", "always");
        let encouraged = merge_settings("ff", "default_on");
        assert_eq!(always.label(MergeMethod::Rebase), "Rebase and squash");
        assert_eq!(encouraged.label(MergeMethod::Rebase), "Rebase");
        assert_eq!(
            always
                .intersect(&encouraged)
                .map(|shared| shared.label(MergeMethod::Rebase)),
            Some("Rebase")
        );
    }

    #[test]
    fn an_unknown_squash_option_is_an_error_naming_it() {
        let error = parse_project_merge_methods(
            r#"{"id":1,"merge_method":"merge","squash_option":"sometimes"}"#,
        )
        .unwrap_err();
        assert_eq!(
            format!("{error:#}"),
            "parsing `glab repo view` merge settings: unknown variant `sometimes`, \
             expected one of `never`, `always`, `default_on`, ``, `default_off` at line 1 column 58"
        );
    }

    #[test]
    fn a_squash_option_glab_prints_empty_squashes_only_when_asked() {
        use MergeMethod::{Merge, Squash};
        let methods = merge_settings("merge", "");
        assert_eq!(
            (methods.allowed(), methods.preferred()),
            (&[Merge, Squash][..], Merge)
        );
    }

    #[test]
    fn download_artifact_args_keep_dash_prefixed_ref_and_job_names_positional() {
        let args = GlabBackend::download_artifact_args("group/project", "-R", "--help");
        assert_eq!(
            args,
            vec![
                "job",
                "artifact",
                "-R",
                "group/project",
                "--",
                "-R",
                "--help"
            ]
        );
    }

    #[test]
    fn download_artifact_args_without_project_still_end_options_before_names() {
        let args = GlabBackend::download_artifact_args("", "--repo=evil/project", "-p");
        assert_eq!(
            args,
            vec!["job", "artifact", "--", "--repo=evil/project", "-p"]
        );
    }

    // ── iid batching (GraphQL 100-node connection cap) ──

    #[test]
    fn chunk_iids_splits_250_into_100_100_50() {
        let iids: Vec<u64> = (1..=250).collect();
        let batches = chunk_iids(&iids, 100);
        assert_eq!(batches.len(), 3);
        assert_eq!(batches[0].len(), 100);
        assert_eq!(batches[1].len(), 100);
        assert_eq!(batches[2].len(), 50);
        // Order and identity are preserved across the split.
        assert_eq!(batches[0][0], 1);
        assert_eq!(batches[2][49], 250);
    }

    #[test]
    fn chunk_iids_keeps_exactly_100_as_a_single_batch() {
        let iids: Vec<u64> = (1..=100).collect();
        let batches = chunk_iids(&iids, 100);
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0].len(), 100);
    }

    // ── assembling concurrently-fetched pages (fail-fast) ──

    #[test]
    fn ordered_or_first_error_assembles_out_of_order_completions_by_index() {
        // JoinSet yields completions in arbitrary order, but the MR table's
        // row order is page order, so assembly must re-sort.
        let results: Vec<(usize, Result<&str>)> =
            vec![(2, Ok("page 3")), (0, Ok("page 1")), (1, Ok("page 2"))];

        let ordered = ordered_or_first_error(results).expect("every page succeeded");

        assert_eq!(ordered, vec!["page 1", "page 2", "page 3"]);
    }

    #[test]
    fn ordered_or_first_error_fails_when_one_page_fails() {
        // Rendering a subset of MRs as though it were complete is worse than
        // an error, so a single failure fails the whole fetch.
        let results: Vec<(usize, Result<&str>)> = vec![
            (0, Ok("page 1")),
            (1, Err(anyhow::anyhow!("page 2 was truncated"))),
            (2, Ok("page 3")),
        ];

        let err = ordered_or_first_error(results).expect_err("a failed page fails the fetch");

        assert!(err.to_string().contains("page 2 was truncated"));
    }

    #[test]
    fn ordered_or_first_error_reports_the_lowest_indexed_failure() {
        // Which error surfaces must not depend on which request lost the race.
        let results: Vec<(usize, Result<&str>)> = vec![
            (2, Err(anyhow::anyhow!("page 3 was truncated"))),
            (1, Err(anyhow::anyhow!("page 2 was truncated"))),
            (0, Ok("page 1")),
        ];

        let err = ordered_or_first_error(results).expect_err("a failed page fails the fetch");

        assert!(err.to_string().contains("page 2 was truncated"));
    }

    #[test]
    fn ordered_or_first_error_merges_empty_and_short_pages_in_index_order() {
        // Requesting all pages unconditionally means trailing pages can come
        // back empty; they must merge without erroring or duplicating.
        let results: Vec<(usize, Result<Vec<u64>>)> =
            vec![(2, Ok(vec![])), (1, Ok(vec![4])), (0, Ok(vec![1, 2, 3]))];

        let merged: Vec<u64> = ordered_or_first_error(results)
            .expect("empty pages are successful responses")
            .into_iter()
            .flatten()
            .collect();

        assert_eq!(merged, vec![1, 2, 3, 4]);
    }

    #[test]
    fn test_page_count_arithmetic() {
        // page_count() is what list_issues, list_mrs, and list_pipelines call to decide
        // how many `--per-page per_request` requests to issue for a given total item
        // budget. Exercising it directly (rather than re-deriving the formula inline)
        // means a regression to the hard-coded `div_ceil(100)` this replaced would fail
        // this test.
        assert_eq!(page_count(100, 20), 5);
        assert_eq!(page_count(100, 100), 1);
        assert_eq!(page_count(250, 100), 3);
        // value already clamped to 1..=100 by Config::api_per_page_clamped(),
        // but the max(1) guard in page_count() ensures division safety.
        assert_eq!(page_count(100, 1), 100);
    }

    // ── project path validation (GraphQL injection guard) ──

    #[test]
    fn accepts_normal_project_paths() {
        assert!(validate_project_path("excalibur/mvp").is_ok());
        assert!(validate_project_path("dev/cbr/salesforce/salesforce").is_ok());
        assert!(validate_project_path("group/sub-group/pro_ject.42").is_ok());
    }

    #[test]
    fn rejects_graphql_significant_characters() {
        // The path comes from `git remote get-url`, so it is untrusted input
        // interpolated into a query string.
        for bad in [
            "a\"b",
            "a{b",
            "a}b",
            "a\\b",
            "a\nb",
            "a b",
            "",
            "singlegroup",
            "group/",
            "/project",
            "group//project",
            "a/b/c/",
        ] {
            assert!(
                validate_project_path(bad).is_err(),
                "{bad:?} should be rejected"
            );
        }
    }

    // ── GraphQL response parsing ──

    /// Captured from the live instance: dev/cbr/salesforce/salesforce.
    const GRAPHQL_OK: &str = r#"{
      "data": {
        "currentUser": { "username": "chandler.anderson" },
        "project": { "mergeRequests": { "nodes": [
          {
            "iid": "5281",
            "approved": true,
            "approvalsLeft": 0,
            "approvalsRequired": 0,
            "userPermissions": { "canApprove": true },
            "approvedBy": { "nodes": [ { "username": "julien.carmignani" } ] },
            "reviewers": { "nodes": [ { "username": "julien.carmignani",
                "mergeRequestInteraction": { "reviewState": "APPROVED" } } ] },
            "conflicts": false,
            "shouldBeRebased": false,
            "detailedMergeStatus": "UNCHECKED"
          },
          {
            "iid": "5279",
            "approved": false,
            "approvalsLeft": 1,
            "approvalsRequired": 1,
            "userPermissions": { "canApprove": false },
            "approvedBy": { "nodes": [] },
            "reviewers": { "nodes": [ { "username": "julien.carmignani",
                "mergeRequestInteraction": { "reviewState": "REQUESTED_CHANGES" } } ] },
            "conflicts": false,
            "shouldBeRebased": false,
            "detailedMergeStatus": "REQUESTED_CHANGES"
          },
          {
            "iid": "1448",
            "approved": true,
            "approvalsLeft": 0,
            "approvalsRequired": 1,
            "userPermissions": { "canApprove": false },
            "approvedBy": { "nodes": [ { "username": "ozgur.gurkan" },
                                       { "username": "chandler.anderson" } ] },
            "reviewers": { "nodes": [] },
            "conflicts": true,
            "shouldBeRebased": false,
            "detailedMergeStatus": "CONFLICT"
          },
          {
            "iid": "402",
            "approved": true,
            "approvalsLeft": 0,
            "approvalsRequired": 0,
            "userPermissions": { "canApprove": false },
            "approvedBy": { "nodes": [ { "username": "chandler.anderson" } ] },
            "reviewers": { "nodes": [] },
            "conflicts": false,
            "shouldBeRebased": true,
            "detailedMergeStatus": "NEED_REBASE"
          }
        ] } }
      }
    }"#;

    #[test]
    fn parses_approval_counts_and_approvers() {
        let map = parse_mr_state_response(GRAPHQL_OK).unwrap();
        let (approval, ..) = map.get(&1448).unwrap();
        let a = approval.as_ref().unwrap();
        assert!(a.approved);
        assert_eq!(a.approvals_required, Some(1));
        assert_eq!(a.approved_by.len(), 2);
    }

    #[test]
    fn derives_you_approved_from_current_user() {
        let map = parse_mr_state_response(GRAPHQL_OK).unwrap();
        // chandler.anderson is in !1448's approvedBy.
        assert!(map.get(&1448).unwrap().0.as_ref().unwrap().you_approved);
        // ...and not in !5281's.
        assert!(!map.get(&5281).unwrap().0.as_ref().unwrap().you_approved);
    }

    #[test]
    fn awaiting_you_is_false_for_satisfied_mr_you_can_still_approve() {
        // !5281: canApprove true, you_approved false, but approved true.
        let map = parse_mr_state_response(GRAPHQL_OK).unwrap();
        assert!(!map.get(&5281).unwrap().0.as_ref().unwrap().awaiting_you);
    }

    #[test]
    fn changes_requested_comes_from_reviewer_review_state() {
        let map = parse_mr_state_response(GRAPHQL_OK).unwrap();
        assert!(
            map.get(&5279)
                .unwrap()
                .0
                .as_ref()
                .unwrap()
                .changes_requested
        );
        assert!(
            !map.get(&1448)
                .unwrap()
                .0
                .as_ref()
                .unwrap()
                .changes_requested
        );
    }

    #[test]
    fn conflicts_are_read_from_the_boolean_not_the_merge_status() {
        // !1448 is approved AND conflicted — the two axes must not interfere.
        let map = parse_mr_state_response(GRAPHQL_OK).unwrap();
        let (approval, merge, ..) = map.get(&1448).unwrap();
        assert!(merge.as_ref().unwrap().conflicts);
        assert!(approval.as_ref().unwrap().approved);
    }

    #[test]
    fn needs_rebase_is_read_from_the_boolean_not_the_merge_status() {
        // !402 is approved AND needs rebase — detailedMergeStatus: NEED_REBASE
        // must not suppress the approval, mirroring the conflicts case above.
        let map = parse_mr_state_response(GRAPHQL_OK).unwrap();
        let (approval, merge, ..) = map.get(&402).unwrap();
        assert!(merge.as_ref().unwrap().needs_rebase);
        assert!(approval.as_ref().unwrap().approved);
    }

    #[test]
    fn transient_merge_status_sets_computing() {
        // !5281 reports UNCHECKED.
        let map = parse_mr_state_response(GRAPHQL_OK).unwrap();
        assert!(map.get(&5281).unwrap().1.as_ref().unwrap().computing);
        assert!(!map.get(&1448).unwrap().1.as_ref().unwrap().computing);
    }

    #[test]
    fn head_pipeline_is_read_with_its_numeric_id_and_lower_case_status() {
        let body = r#"{
          "data": {
            "currentUser": { "username": "chandler.anderson" },
            "project": { "mergeRequests": { "nodes": [
              {
                "iid": "7",
                "detailedMergeStatus": "MERGEABLE",
                "headPipeline": {
                  "id": "gid://gitlab/Ci::Pipeline/12345",
                  "status": "WAITING_FOR_RESOURCE",
                  "ref": "refs/merge-requests/7/head",
                  "updatedAt": "2026-11-30T10:00:00Z"
                }
              },
              { "iid": "8", "detailedMergeStatus": "MERGEABLE", "headPipeline": null }
            ] } }
          }
        }"#;
        let map = parse_mr_state_response(body).unwrap();

        let pipeline = map.get(&7).unwrap().2.as_ref().unwrap();
        assert_eq!(pipeline.id, 12345);
        assert_eq!(pipeline.status, "waiting_for_resource");
        assert_eq!(pipeline.r#ref, "refs/merge-requests/7/head");
        assert_eq!(pipeline.updated_at, "2026-11-30T10:00:00Z");
        assert!(map.get(&8).unwrap().2.is_none());
    }

    #[test]
    fn graphql_errors_response_is_an_error_not_empty_data() {
        // One unknown field fails the whole query; must not look like "no state".
        let body = r#"{"errors":[{"message":"Field 'x' doesn't exist on type 'MergeRequest'"}]}"#;
        assert!(parse_mr_state_response(body).is_err());
    }

    #[test]
    fn runner_details_come_from_the_newest_manager() {
        let body = r#"{"data":{"project":{"runners":{"nodes":[
            {"id":"gid://gitlab/Ci::Runner/9876","tagList":["docker","linux"],
             "contactedAt":"2026-01-02T03:04:05.000Z",
             "managers":{"nodes":[
                {"version":"17.3.1","ipAddress":"10.0.0.8","contactedAt":"2025-12-31T00:00:00.000Z"},
                {"version":"17.4.0","ipAddress":"10.0.0.7","contactedAt":"2026-01-02T03:04:05.000Z"}]}},
            {"id":"gid://gitlab/Ci::Runner/9877","tagList":["macos"],
             "contactedAt":null,
             "managers":{"nodes":[{"version":"","ipAddress":"","contactedAt":null}]}}
        ]}}}}"#;
        let details = parse_runner_details_response(body).unwrap();

        let first = details.get(&9876).unwrap();
        assert_eq!(first.tag_list, ["docker", "linux"]);
        assert_eq!(
            first.contacted_at.as_deref(),
            Some("2026-01-02T03:04:05.000Z")
        );
        assert_eq!(first.version.as_deref(), Some("17.4.0"));
        assert_eq!(first.ip_address.as_deref(), Some("10.0.0.7"));

        let second = details.get(&9877).unwrap();
        assert_eq!(second.tag_list, ["macos"]);
        assert_eq!(second.contacted_at, None);
        assert_eq!(second.version, None);
        assert_eq!(second.ip_address, None);
    }

    #[test]
    fn runner_details_graphql_errors_and_a_malformed_gid_yield_none_or_skip() {
        let errors = r#"{"errors":[{"message":"Field 'managers' doesn't exist"}]}"#;
        assert!(parse_runner_details_response(errors).is_none());

        let malformed = r#"{"data":{"project":{"runners":{"nodes":[
            {"id":"not-a-gid","tagList":[]},
            {"id":"gid://gitlab/Ci::Runner/9876","tagList":["docker"]}
        ]}}}}"#;
        let details = parse_runner_details_response(malformed).unwrap();
        assert!(!details.contains_key(&0));
        assert_eq!(details.get(&9876).unwrap().tag_list, ["docker"]);
    }

    #[test]
    fn pipeline_details_are_read_from_every_alias_by_global_id() {
        let body = r#"{"data":{"project":{
            "p0":{"nodes":[
                {"id":"gid://gitlab/Ci::Pipeline/12345","duration":125,
                 "user":{"username":"grace","name":"Grace Hopper"}},
                {"id":"gid://gitlab/Ci::Pipeline/12346","duration":null,"user":null}]},
            "p1":{"nodes":[
                {"id":"gid://gitlab/Ci::Pipeline/12399","duration":7,
                 "user":{"username":null,"name":"Ada Lovelace"}},
                {"id":"not-a-gid","duration":3,"user":null}]}
        }}}"#;
        let details = parse_pipeline_details_response(body).unwrap();

        let first = details.get(&12345).unwrap();
        assert_eq!(first.duration_seconds, Some(125));
        assert_eq!(first.actor.as_deref(), Some("grace"));

        let running = details.get(&12346).unwrap();
        assert_eq!(running.duration_seconds, None);
        assert_eq!(running.actor, None);

        let other_alias = details.get(&12399).unwrap();
        assert_eq!(other_alias.duration_seconds, Some(7));
        assert_eq!(other_alias.actor.as_deref(), Some("Ada Lovelace"));

        assert_eq!(details.len(), 3, "a malformed id is skipped");
    }

    #[test]
    fn pipeline_details_graphql_errors_yield_none() {
        let errors =
            r#"{"errors":[{"message":"Cannot query more than 20 pipelines by ID at once."}]}"#;
        assert!(parse_pipeline_details_response(errors).is_none());
    }

    #[test]
    fn pipeline_details_query_puts_at_most_twenty_ids_under_each_alias() {
        let ids: Vec<u64> = (1..=41).collect();
        let query = pipeline_details_query("group/project", &ids);

        assert!(query.contains("project(fullPath: \"group/project\")"));
        assert!(query.contains("p0: pipelines(ids: [\"gid://gitlab/Ci::Pipeline/1\""));
        assert!(query.contains("p1: pipelines(ids: [\"gid://gitlab/Ci::Pipeline/21\""));
        assert!(query.contains("p2: pipelines(ids: [\"gid://gitlab/Ci::Pipeline/41\"]"));
        assert!(!query.contains("p3:"));
        assert!(query.contains("nodes { id duration user { username name } }"));
    }

    #[test]
    fn unparseable_iid_skips_that_row_only() {
        let body = GRAPHQL_OK.replace("\"iid\": \"5279\"", "\"iid\": \"not-a-number\"");
        let map = parse_mr_state_response(&body).unwrap();
        assert!(!map.contains_key(&5279));
        assert!(map.contains_key(&1448), "other rows must survive");
    }

    #[test]
    fn parses_current_user_onto_every_state() {
        let map = parse_mr_state_response(GRAPHQL_OK).unwrap();
        let (approval, ..) = map.get(&1448).unwrap();
        assert_eq!(
            approval.as_ref().unwrap().current_user.as_deref(),
            Some("chandler.anderson")
        );
    }

    #[test]
    fn you_reviewed_is_true_when_your_review_state_is_present() {
        // !1448's approvedBy contains chandler.anderson, so you reviewed it.
        let map = parse_mr_state_response(GRAPHQL_OK).unwrap();
        assert!(map.get(&1448).unwrap().0.as_ref().unwrap().you_reviewed);
    }

    #[test]
    fn you_reviewed_is_false_when_you_are_an_unreviewed_reviewer() {
        // A reviewer entry for the current user with reviewState UNREVIEWED.
        let body = r#"{
          "data": {
            "currentUser": { "username": "chandler.anderson" },
            "project": { "mergeRequests": { "nodes": [
              {
                "iid": "9001",
                "approved": false,
                "approvalsLeft": 1,
                "approvalsRequired": 1,
                "userPermissions": { "canApprove": true },
                "approvedBy": { "nodes": [] },
                "reviewers": { "nodes": [
                  { "username": "chandler.anderson",
                    "mergeRequestInteraction": { "reviewState": "UNREVIEWED" } }
                ] },
                "conflicts": false,
                "shouldBeRebased": false,
                "detailedMergeStatus": "NOT_APPROVED"
              }
            ] } }
          }
        }"#;
        let map = parse_mr_state_response(body).unwrap();
        assert!(!map.get(&9001).unwrap().0.as_ref().unwrap().you_reviewed);
    }

    #[test]
    fn you_reviewed_ignores_other_peoples_review_state() {
        // Regression guard for restoring `username` in the reviewers
        // subselection: someone ELSE having reviewed must not set your flag.
        let body = r#"{
          "data": {
            "currentUser": { "username": "chandler.anderson" },
            "project": { "mergeRequests": { "nodes": [
              {
                "iid": "9002",
                "approved": false,
                "approvalsLeft": 1,
                "approvalsRequired": 1,
                "userPermissions": { "canApprove": true },
                "approvedBy": { "nodes": [] },
                "reviewers": { "nodes": [
                  { "username": "someone.else",
                    "mergeRequestInteraction": { "reviewState": "REQUESTED_CHANGES" } }
                ] },
                "conflicts": false,
                "shouldBeRebased": false,
                "detailedMergeStatus": "NOT_APPROVED"
              }
            ] } }
          }
        }"#;
        let map = parse_mr_state_response(body).unwrap();
        assert!(!map.get(&9002).unwrap().0.as_ref().unwrap().you_reviewed);
    }

    #[test]
    fn absent_current_user_is_none_not_an_empty_string() {
        // An empty string would make every downstream username comparison
        // silently false, rendering a confident "not yours" instead of the
        // honest "unknown" the cascade expects.
        let body = r#"{
          "data": {
            "currentUser": {},
            "project": { "mergeRequests": { "nodes": [
              {
                "iid": "9003",
                "approved": true,
                "approvalsLeft": 0,
                "approvalsRequired": 1,
                "userPermissions": { "canApprove": false },
                "approvedBy": { "nodes": [ { "username": "someone.else" } ] },
                "reviewers": { "nodes": [
                  { "username": "someone.else",
                    "mergeRequestInteraction": { "reviewState": "APPROVED" } }
                ] },
                "conflicts": false,
                "shouldBeRebased": false,
                "detailedMergeStatus": "MERGEABLE"
              }
            ] } }
          }
        }"#;
        let map = parse_mr_state_response(body).unwrap();
        let a = map.get(&9003).unwrap().0.as_ref().unwrap();
        assert_eq!(a.current_user, None, "must be None, never Some(\"\")");
        assert!(
            !a.you_approved,
            "cannot have approved when the user is unknown"
        );
        assert!(
            !a.you_reviewed,
            "cannot have reviewed when the user is unknown"
        );
    }

    #[test]
    fn test_parse_group_projects() {
        let json = r#"[
            {"path_with_namespace": "mygroup/proj1"},
            {"path_with_namespace": "mygroup/subgroup/proj2"}
        ]"#;
        let paths = parse_group_projects(json).unwrap();
        assert_eq!(paths, vec!["mygroup/proj1", "mygroup/subgroup/proj2"]);

        // Empty array
        let empty_paths = parse_group_projects("[]").unwrap();
        assert!(empty_paths.is_empty());

        // Malformed / missing field
        assert!(parse_group_projects(r#"[{"id": 1}]"#).is_err());
    }

    /// `len` bytes of numbered lines, so no two stretches of it are equal.
    fn log_of(len: usize) -> Vec<u8> {
        (0..)
            .flat_map(|line: usize| format!("{line:07}\n").into_bytes())
            .take(len)
            .collect()
    }

    fn reply(bytes: &[u8], is_truncated: bool) -> CapturedStdout {
        CapturedStdout {
            bytes: bytes.to_vec(),
            is_truncated,
        }
    }

    /// A 5000-byte log, read up to byte 3000, and where a resumed read starts.
    fn log_read_to_3000() -> (Vec<u8>, TraceCursor, usize) {
        let log = log_of(5000);
        let cursor = JobTrace::from_read(&log[..3000], false).cursor().clone();
        let resume = cursor.resume_offset();
        (log, cursor, resume)
    }

    #[test]
    fn honoured_reply_filling_the_limit_is_a_chunk_with_more_to_follow() {
        let (log, cursor, resume) = log_read_to_3000();
        let reply = reply(&log[resume..resume + 1500], false);

        assert_eq!(
            classify_ranged_reply(&cursor, &reply, 1500),
            RangedReply::Chunk(&log[3000..resume + 1500])
        );
    }

    #[test]
    fn honoured_reply_short_of_the_limit_is_the_last_chunk() {
        let (log, cursor, resume) = log_read_to_3000();
        let reply = reply(&log[resume..], false);

        assert_eq!(
            classify_ranged_reply(&cursor, &reply, GITLAB_TRACE_RANGE_MAX_BYTES),
            RangedReply::Last(&log[3000..])
        );
    }

    #[test]
    fn honoured_reply_holding_only_the_overlap_is_an_empty_last_chunk() {
        let (log, cursor, resume) = log_read_to_3000();
        let reply = reply(&log[resume..3000], false);

        assert_eq!(
            classify_ranged_reply(&cursor, &reply, GITLAB_TRACE_RANGE_MAX_BYTES),
            RangedReply::Last(&[])
        );
    }

    #[test]
    fn whole_log_sent_for_a_ranged_read_yields_what_follows_the_read_part() {
        let (log, cursor, _) = log_read_to_3000();
        let reply = reply(&log, false);

        assert_eq!(
            classify_ranged_reply(&cursor, &reply, GITLAB_TRACE_RANGE_MAX_BYTES),
            RangedReply::WholeLog(&log[3000..])
        );
    }

    #[test]
    fn reply_over_the_limit_is_oversized_even_when_it_lines_up() {
        let (log, cursor, resume) = log_read_to_3000();
        let reply = reply(&log[resume..resume + 1500], true);

        assert_eq!(
            classify_ranged_reply(&cursor, &reply, 1500),
            RangedReply::Oversized
        );
    }

    #[test]
    fn reply_matching_neither_read_is_misaligned() {
        let (_, cursor, _) = log_read_to_3000();
        let reply = reply(&[b'z'; 5000], false);

        assert_eq!(
            classify_ranged_reply(&cursor, &reply, GITLAB_TRACE_RANGE_MAX_BYTES),
            RangedReply::Misaligned
        );
    }

    #[test]
    fn empty_reply_after_the_log_shrank_is_misaligned() {
        let (_, cursor, _) = log_read_to_3000();
        let reply = reply(b"", false);

        assert_eq!(
            classify_ranged_reply(&cursor, &reply, GITLAB_TRACE_RANGE_MAX_BYTES),
            RangedReply::Misaligned
        );
    }

    #[test]
    fn mr_discussions_flatten_into_notes_tagged_with_their_discussion() {
        let raw = r#"[
            {"id":"6a9c1750","individual_note":false,"notes":[
                {"id":1,"type":"DiffNote","body":"Rename this","author":{"id":7,"username":"alice"},
                 "created_at":"2026-07-06T09:00:00.000Z","system":false,
                 "position":{"position_type":"text","new_path":"src/a.rs","old_path":"src/a.rs","new_line":12},
                 "resolvable":true,"resolved":true},
                {"id":2,"type":"DiffNote","body":"Done","author":{"id":8,"username":"bob"},
                 "created_at":"2026-07-06T10:00:00.000Z","system":false,
                 "position":{"position_type":"text","new_path":"src/a.rs","old_path":"src/a.rs","new_line":12},
                 "resolvable":true,"resolved":true}
            ]},
            {"id":"f00dfeed","individual_note":true,"notes":[
                {"id":3,"type":null,"body":"added 1 commit","author":{"id":8,"username":"bob"},
                 "created_at":"2026-07-06T11:00:00.000Z","system":true,"position":null,
                 "resolvable":false,"resolved":false}
            ]}
        ]"#;
        let notes = parse_mr_discussions(raw).unwrap();
        let summary: Vec<_> = notes
            .iter()
            .map(|n| {
                (
                    n.id,
                    n.discussion_id.as_deref(),
                    n.author.username.as_str(),
                    n.system,
                    n.position.as_ref().and_then(|p| p.new_line),
                    n.resolved,
                )
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                (
                    Some(1),
                    Some("6a9c1750"),
                    "alice",
                    false,
                    Some(12),
                    Some(true)
                ),
                (
                    Some(2),
                    Some("6a9c1750"),
                    "bob",
                    false,
                    Some(12),
                    Some(true)
                ),
                (Some(3), Some("f00dfeed"), "bob", true, None, Some(false)),
            ]
        );
    }

    #[tokio::test]
    async fn a_milestone_without_a_web_url_is_not_opened() {
        let milestone = Milestone {
            iid: 3,
            project_path: "test-group".to_string(),
            ..Milestone::default()
        };
        let error = GlabBackend::new()
            .open_in_browser(WebTarget::Milestone {
                project: "test-group",
                milestone: &milestone,
            })
            .await
            .expect_err("a milestone without a web_url has no page to open");
        assert_eq!(
            error.to_string(),
            "Milestone URL unavailable; refresh the Milestones tab"
        );
    }

    fn reviewed_note(author: &str, system: bool, created_at: &str) -> DiscussionNote {
        serde_json::from_value(serde_json::json!({
            "id": 1,
            "body": "note",
            "author": { "username": author },
            "created_at": created_at,
            "system": system,
        }))
        .expect("valid note")
    }

    fn mr_versions(json: &str) -> Vec<GiMrVersion> {
        serde_json::from_str(json).expect("valid versions")
    }

    const MR_VERSIONS: &str = r#"[
        {"head_commit_sha": "cccc", "base_commit_sha": "0003", "created_at": "2026-07-03T09:00:00.000Z"},
        {"head_commit_sha": "bbbb", "base_commit_sha": "0002", "created_at": "2026-07-02T09:00:00.000Z"},
        {"head_commit_sha": "aaaa", "base_commit_sha": "0001", "created_at": "2026-07-01T09:00:00.000Z"}
    ]"#;

    #[test]
    fn viewer_reviewed_range_pairs_the_version_current_at_the_latest_note_with_the_newest() {
        let notes = [
            reviewed_note("test-user", false, "2026-07-01T10:00:00Z"),
            reviewed_note("test-user", false, "2026-07-02T10:00:00Z"),
        ];
        assert_eq!(
            viewer_reviewed_range("test-user", &notes, &mr_versions(MR_VERSIONS)).unwrap(),
            Some(ReviewedRange {
                reviewed_sha: "bbbb".to_string(),
                head_sha: "cccc".to_string(),
                base_sha: "0003".to_string(),
            })
        );
    }

    #[test]
    fn viewer_reviewed_range_ignores_system_notes_and_other_authors() {
        let notes = [
            reviewed_note("test-user", true, "2026-07-03T10:00:00Z"),
            reviewed_note("reviewer-user", false, "2026-07-03T10:00:00Z"),
            reviewed_note("test-user", false, "2026-07-01T10:00:00Z"),
        ];
        assert_eq!(
            viewer_reviewed_range("test-user", &notes, &mr_versions(MR_VERSIONS))
                .unwrap()
                .map(|range| range.reviewed_sha),
            Some("aaaa".to_string())
        );
    }

    #[test]
    fn viewer_reviewed_range_counts_the_approval_of_the_viewer_as_a_review() {
        let approval: DiscussionNote = serde_json::from_value(serde_json::json!({
            "id": 2,
            "body": APPROVAL_NOTE_BODY,
            "author": { "username": "test-user" },
            "created_at": "2026-07-02T10:00:00Z",
            "system": true,
        }))
        .expect("valid note");
        let notes = [
            reviewed_note("test-user", false, "2026-07-01T10:00:00Z"),
            approval,
        ];
        assert_eq!(
            viewer_reviewed_range("test-user", &notes, &mr_versions(MR_VERSIONS))
                .unwrap()
                .map(|range| range.reviewed_sha),
            Some("bbbb".to_string())
        );
    }

    #[test]
    fn viewer_reviewed_range_is_none_without_a_note_of_the_viewer() {
        let notes = [reviewed_note(
            "reviewer-user",
            false,
            "2026-07-02T10:00:00Z",
        )];
        assert_eq!(
            viewer_reviewed_range("test-user", &notes, &mr_versions(MR_VERSIONS)).unwrap(),
            None
        );
    }

    #[test]
    fn viewer_reviewed_range_fails_when_the_note_predates_every_version_read() {
        let notes = [reviewed_note("test-user", false, "2026-06-30T10:00:00Z")];
        let error =
            viewer_reviewed_range("test-user", &notes, &mr_versions(MR_VERSIONS)).unwrap_err();
        assert_eq!(
            error.to_string(),
            "your last note or approval predates the 100 newest versions of the MR, the most glab-tui reads"
        );
    }

    #[test]
    fn viewer_reviewed_range_fails_when_the_mr_has_no_version() {
        let notes = [reviewed_note("test-user", false, "2026-07-02T10:00:00Z")];
        let error = viewer_reviewed_range("test-user", &notes, &mr_versions("[]")).unwrap_err();
        assert_eq!(
            error.to_string(),
            "the MR has no version to compare your last note or approval against"
        );
    }

    #[test]
    fn viewer_reviewed_range_fails_when_a_version_newer_than_the_reviewed_one_has_no_readable_date()
    {
        let notes = [reviewed_note("test-user", false, "2026-07-02T10:00:00Z")];
        for head_date in ["\"not a date\"", "null"] {
            let versions = format!(
                r#"[
                    {{"head_commit_sha": "cccc", "base_commit_sha": "0003", "created_at": {head_date}}},
                    {{"head_commit_sha": "bbbb", "base_commit_sha": "0002", "created_at": "2026-07-01T09:00:00.000Z"}}
                ]"#
            );
            let error =
                viewer_reviewed_range("test-user", &notes, &mr_versions(&versions)).unwrap_err();
            assert_eq!(
                error.to_string(),
                "a version of the MR has no readable date, so the one current at your last note or approval is unknown"
            );
        }
    }

    #[test]
    fn viewer_reviewed_range_reads_past_null_fields_of_versions_it_does_not_use() {
        let notes = [reviewed_note("test-user", false, "2026-07-02T10:00:00Z")];
        let versions = r#"[
            {"head_commit_sha": "cccc", "base_commit_sha": "0003", "created_at": "2026-07-03T09:00:00.000Z"},
            {"head_commit_sha": "bbbb", "base_commit_sha": null, "created_at": "2026-07-02T09:00:00.000Z"},
            {"head_commit_sha": null, "base_commit_sha": null, "created_at": null}
        ]"#;
        assert_eq!(
            viewer_reviewed_range("test-user", &notes, &mr_versions(versions)).unwrap(),
            Some(ReviewedRange {
                reviewed_sha: "bbbb".to_string(),
                head_sha: "cccc".to_string(),
                base_sha: "0003".to_string(),
            })
        );
    }

    #[test]
    fn viewer_reviewed_range_fails_when_the_newest_version_has_no_base_commit() {
        let notes = [reviewed_note("test-user", false, "2026-07-02T10:00:00Z")];
        let versions = r#"[
            {"head_commit_sha": "cccc", "base_commit_sha": null, "created_at": "2026-07-03T09:00:00.000Z"},
            {"head_commit_sha": "bbbb", "base_commit_sha": "0002", "created_at": "2026-07-02T09:00:00.000Z"}
        ]"#;
        let error = viewer_reviewed_range("test-user", &notes, &mr_versions(versions)).unwrap_err();
        assert_eq!(
            error.to_string(),
            "the newest version of the MR has no base commit"
        );
    }

    #[test]
    fn parse_current_username_reads_the_graphql_reply() {
        assert_eq!(
            parse_current_username(r#"{"data":{"currentUser":{"username":"test-user"}}}"#).unwrap(),
            "test-user"
        );
    }

    #[test]
    fn parse_current_username_without_a_user_names_the_failed_lookup() {
        assert_eq!(
            parse_current_username(r#"{"data":{"currentUser":null}}"#)
                .unwrap_err()
                .to_string(),
            "could not read your GitLab username from `currentUser`"
        );
    }

    fn milestone_with(group_milestone: bool) -> Milestone {
        Milestone {
            id: 301,
            iid: 3,
            group_milestone,
            ..Default::default()
        }
    }

    fn strs(args: &[String]) -> Vec<&str> {
        args.iter().map(String::as_str).collect()
    }

    #[test]
    fn closing_a_project_milestone_targets_its_project() {
        let args = milestone_state_args("test-group/alpha", &milestone_with(false), "close");
        assert_eq!(
            strs(&args),
            [
                "milestone",
                "edit",
                "301",
                "--state",
                "close",
                "-R",
                "test-group/alpha"
            ]
        );
    }

    #[test]
    fn reopening_a_group_milestone_targets_its_group() {
        let args = milestone_state_args("test-group/sub", &milestone_with(true), "activate");
        assert_eq!(
            strs(&args),
            [
                "milestone",
                "edit",
                "301",
                "--state",
                "activate",
                "--group",
                "test-group/sub"
            ]
        );
    }

    #[test]
    fn editing_a_project_milestone_targets_its_project() {
        let args = milestone_update_args(
            "test-owner/test-repo",
            &milestone_with(false),
            "v2.0",
            "",
            None,
            Some(""),
        );
        assert_eq!(
            strs(&args),
            [
                "milestone",
                "edit",
                "301",
                "-R",
                "test-owner/test-repo",
                "--title",
                "v2.0"
            ]
        );
    }

    #[test]
    fn editing_a_group_milestone_targets_its_group() {
        let args = milestone_update_args(
            "test-group",
            &milestone_with(true),
            "Group Roadmap",
            "Group-wide release",
            Some("2026-09-01"),
            Some("2026-09-30"),
        );
        assert_eq!(
            strs(&args),
            [
                "milestone",
                "edit",
                "301",
                "--group",
                "test-group",
                "--title",
                "Group Roadmap",
                "--description",
                "Group-wide release",
                "--start-date",
                "2026-09-01",
                "--due-date",
                "2026-09-30"
            ]
        );
    }

    #[test]
    fn deleting_a_milestone_targets_its_project_or_group() {
        assert_eq!(
            strs(&milestone_delete_args(
                "test-owner/test-repo",
                &milestone_with(false)
            )),
            ["milestone", "delete", "301", "-R", "test-owner/test-repo"]
        );
        assert_eq!(
            strs(&milestone_delete_args("test-group", &milestone_with(true))),
            ["milestone", "delete", "301", "--group", "test-group"]
        );
    }

    #[test]
    fn erasing_a_milestone_description_clears_it_in_its_project_or_group() {
        let described = |group_milestone| Milestone {
            description: Some("Next release".into()),
            ..milestone_with(group_milestone)
        };
        assert_eq!(
            milestone_description_clear_endpoint("test-owner/test-repo", &described(false), "")
                .as_deref(),
            Some("projects/test-owner%2Ftest-repo/milestones/301")
        );
        assert_eq!(
            milestone_description_clear_endpoint("test-group/sub", &described(true), "").as_deref(),
            Some("groups/test-group%2Fsub/milestones/301")
        );
        // A new description goes to `--description`; nothing to clear.
        assert_eq!(
            milestone_description_clear_endpoint("test-group", &described(true), "New"),
            None
        );
        // No description before, none after: nothing to clear.
        assert_eq!(
            milestone_description_clear_endpoint("test-group", &milestone_with(true), ""),
            None
        );
    }

    #[test]
    fn parse_glab_milestones_marks_only_milestones_with_a_group_id() {
        let raw = r#"[
            {"id": 301, "iid": 3, "title": "Group", "group_id": 77},
            {"id": 101, "iid": 1, "title": "Project", "project_id": 12},
            {"id": 102, "iid": 2, "title": "Zero", "project_id": 12, "group_id": 0},
            {"id": 103, "iid": 4, "title": "Null", "project_id": 12, "group_id": null}
        ]"#;
        let milestones = parse_glab_milestones(raw, "test-group").expect("valid milestones");
        let marks: Vec<(&str, bool)> = milestones
            .iter()
            .map(|m| (m.title.as_str(), m.group_milestone))
            .collect();
        assert_eq!(
            marks,
            [
                ("Group", true),
                ("Project", false),
                ("Zero", false),
                ("Null", false)
            ]
        );
        assert!(milestones.iter().all(|m| m.project_path == "test-group"));
    }
}

use super::cli_args::{csv_field, normalize_labels, strip_ats};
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
use crate::domain::issues::{
    EpicRef, Issue, IssueType, RelatedMrRef, SEVERITY_LABEL_PREFIX, Severity, TYPE_LABEL_PREFIX,
    label_scope_value, scoped_label_values,
};
use crate::domain::job_trace::{JOB_TRACE_MAX_BYTES, JobTrace, TraceCursor, TraceUpdate};
use crate::domain::labels::Label;
use crate::domain::milestones::Milestone;
use crate::domain::mr::{
    DiscussionNote, MR_DIFF_MAX_BYTES, MergeMethod, MergeMethods, MergeRequest, NoteKind,
    NotePosition, ReviewState, ensure_complete_diff,
};
use crate::domain::mr_state::CheckStatus;
use crate::domain::notifications::{Notification, NotificationDetail};
use crate::domain::pipelines::{CommitSummary, Job, Pipeline};
use crate::domain::releases::Release;
use crate::domain::review::{DraftComment, ReviewEvent, ReviewedRange};
use crate::domain::runners::Runner;
use crate::domain::state_query::StateQuery;
use crate::scope::Scope;
use anyhow::{Context, Result};
use async_trait::async_trait;
use serde::Deserialize;
use std::collections::HashMap;

#[derive(Deserialize)]
struct GhRepo {
    full_name: String,
}

pub fn parse_group_projects(raw: &str) -> Result<Vec<String>> {
    let repos: Vec<GhRepo> = serde_json::from_str(raw)?;
    Ok(repos.into_iter().map(|r| r.full_name).collect())
}

#[derive(Deserialize)]
struct GhIssueJson {
    number: u64,
    title: String,
    state: String,
    url: String,
    #[serde(default)]
    labels: Vec<serde_json::Value>,
    author: Option<GhIssueLogin>,
    body: Option<String>,
    #[serde(rename = "createdAt")]
    created_at: String,
    #[serde(rename = "updatedAt")]
    updated_at: String,
    #[serde(rename = "closedAt")]
    closed_at: Option<String>,
    milestone: Option<GhIssueMilestone>,
    #[serde(default)]
    assignees: Vec<GhIssueLogin>,
    #[serde(rename = "closedByPullRequestsReferences", default)]
    closed_by_pull_requests_references: Option<Vec<GhIssuePrRef>>,
    #[serde(rename = "issueType", default)]
    issue_type: Option<GhIssueTypeName>,
    #[serde(default)]
    parent: Option<GhIssueParent>,
}

#[derive(Deserialize)]
struct GhIssueTypeName {
    name: String,
}

#[derive(Deserialize)]
struct GhIssueParent {
    number: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    url: String,
}

#[derive(Deserialize)]
struct GhIssueRepoRef {
    name: String,
    owner: GhIssueLogin,
}

#[derive(Deserialize)]
struct GhIssuePrRef {
    number: u64,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    repository: Option<GhIssueRepoRef>,
}

#[derive(Deserialize)]
struct GhIssueLogin {
    login: String,
}

#[derive(Deserialize)]
struct GhIssueMilestone {
    title: String,
    number: u64,
    #[serde(default)]
    state: Option<String>,
}

fn issue_from_gh_json(issue: GhIssueJson) -> Issue {
    let state = if issue.state == "OPEN" {
        "opened"
    } else {
        "closed"
    }
    .to_string();
    let labels: Vec<String> = issue
        .labels
        .iter()
        .filter_map(|value| value.get("name")?.as_str().map(String::from))
        .collect();

    let related_mrs = issue.closed_by_pull_requests_references.map(|refs| {
        if refs.is_empty() {
            crate::domain::issues::RelatedMrsState::Empty
        } else {
            crate::domain::issues::RelatedMrsState::Items(
                refs.into_iter()
                    .map(|pr| {
                        let project_path = pr
                            .repository
                            .map(|r| format!("{}/{}", r.owner.login, r.name));
                        crate::domain::issues::RelatedMrRef {
                            iid: pr.number,
                            title: pr.title.unwrap_or_default(),
                            state: pr.state.unwrap_or_default(),
                            project_path,
                        }
                    })
                    .collect(),
            )
        }
    });

    let issue_type = classify_gh_issue_type(issue.issue_type.map(|t| t.name), &labels);
    let severity = classify_gh_severity(&labels);
    let epic = issue.parent.map(|parent| EpicRef {
        id: 0,
        iid: parent.number,
        title: parent.title,
        url: parent.url,
    });

    Issue {
        iid: issue.number,
        title: issue.title,
        state,
        labels,
        updated_at: issue.updated_at,
        created_at: Some(issue.created_at),
        closed_at: issue.closed_at,
        author: crate::domain::issues::Author {
            username: issue.author.map(|author| author.login).unwrap_or_default(),
        },
        milestone: issue
            .milestone
            .map(|milestone| crate::domain::issues::Milestone {
                title: milestone.title,
                iid: milestone.number,
                id: 0,
                state: milestone.state.unwrap_or_default(),
            }),
        assignees: issue
            .assignees
            .into_iter()
            .map(|assignee| crate::domain::issues::Assignee {
                username: assignee.login,
            })
            .collect(),
        description: issue.body,
        due_date: None,
        web_url: issue.url,
        project_path: String::new(),
        related_mrs,
        issue_type,
        severity,
        weight: None,
        epic,
    }
}

/// The repository's Issue Type, else the `type::` label standing in for it.
fn classify_gh_issue_type(issue_type_name: Option<String>, labels: &[String]) -> Option<IssueType> {
    issue_type_name
        .or_else(|| {
            scoped_label_values(labels, TYPE_LABEL_PREFIX)
                .find(|value| !value.is_empty())
                .map(String::from)
        })
        .map(IssueType::from)
}

/// Only `severity::S1` to `severity::S4` are read, and an update takes off
/// exactly the labels read as a severity, so any other spelling is left alone.
fn classify_gh_severity(labels: &[String]) -> Option<Severity> {
    labels.iter().find_map(|label| severity_of_label(label))
}

fn severity_of_label(label: &str) -> Option<Severity> {
    let value = label_scope_value(label, SEVERITY_LABEL_PREFIX)?;
    Severity::ALL
        .into_iter()
        .find(|severity| value.eq_ignore_ascii_case(severity.label()))
}

fn is_type_label(label: &str) -> bool {
    label_scope_value(label, TYPE_LABEL_PREFIX).is_some_and(|value| !value.is_empty())
}

/// Issue Types listed for the Type selector. GitHub allows 50 per repository.
const ISSUE_TYPES_MAX: usize = 50;
/// Open issues offered as a parent by the Epic selector.
const PARENT_CHOICES_MAX: &str = "100";
/// Grey, the color GitHub gives a label made without one.
const SCOPED_LABEL_COLOR: &str = "ededed";

fn scoped_label_description(name: &str) -> &'static str {
    if name.starts_with(SEVERITY_LABEL_PREFIX) {
        "Severity of an incident, S1 being the worst"
    } else {
        "Type of an issue"
    }
}

/// The labels to take off an issue whose value was `from`: every one it is
/// listed with, and `from` itself when none of them reads as it, which is a
/// value saved after the labels were listed.
fn outdated_labels<'a>(from: Option<&'a str>, on_issue: &[&'a str], prefix: &str) -> Vec<&'a str> {
    let value = |label: &str| label_scope_value(label, prefix).map(str::to_lowercase);
    let unlisted = from.filter(|from| !on_issue.iter().any(|label| value(label) == value(from)));
    unlisted
        .into_iter()
        .chain(on_issue.iter().copied())
        .collect()
}

/// `--remove-label` for each of `on_issue` but `to`, then `--add-label to`,
/// for the labels that stand in for a classification the host has no field
/// for. An issue can carry several, and each one left on would be read back.
fn label_swap_args<'a>(
    on_issue: impl IntoIterator<Item = &'a str>,
    to: Option<String>,
) -> Vec<String> {
    let mut args = Vec::new();
    let mut removed: Vec<&str> = Vec::new();
    for label in on_issue {
        let is_kept = to
            .as_deref()
            .is_some_and(|to| to.eq_ignore_ascii_case(label));
        if !is_kept && !removed.iter().any(|done| done.eq_ignore_ascii_case(label)) {
            removed.push(label);
            args.extend(["--remove-label".into(), csv_field(label)]);
        }
    }
    if let Some(to) = to {
        args.extend(["--add-label".into(), csv_field(&to)]);
    }
    args
}

fn issue_types_graphql_query(owner: &str, repo: &str) -> String {
    let owner = owner.replace('\\', "\\\\").replace('"', "\\\"");
    let repo = repo.replace('\\', "\\\\").replace('"', "\\\"");
    format!(
        "{{ repository(owner:\"{owner}\",name:\"{repo}\") {{ \
         issueTypes(first:{ISSUE_TYPES_MAX}) {{ nodes {{ name }} }} }} }}"
    )
}

fn parse_issue_type_names(raw: &str) -> Result<Vec<String>> {
    #[derive(Deserialize)]
    struct Reply {
        data: Option<Data>,
    }
    #[derive(Deserialize)]
    struct Data {
        repository: Option<Repository>,
    }
    #[derive(Deserialize)]
    struct Repository {
        #[serde(rename = "issueTypes")]
        issue_types: Option<Connection>,
    }
    #[derive(Deserialize)]
    struct Connection {
        #[serde(default)]
        nodes: Vec<GhIssueTypeName>,
    }
    let reply: Reply = serde_json::from_str(raw)?;
    let repository = reply
        .data
        .and_then(|data| data.repository)
        .ok_or_else(|| anyhow::anyhow!("the repository's issue types could not be read"))?;
    Ok(repository
        .issue_types
        .map(|connection| connection.nodes.into_iter().map(|node| node.name).collect())
        .unwrap_or_default())
}

fn parse_gh_issue(raw: &str) -> Result<Issue> {
    Ok(issue_from_gh_json(serde_json::from_str(raw)?))
}

fn parse_gh_issues(raw: &str) -> Result<Vec<Issue>> {
    Ok(serde_json::from_str::<Vec<GhIssueJson>>(raw)?
        .into_iter()
        .map(issue_from_gh_json)
        .collect())
}

fn normalize_gh_search_state(raw: &str) -> String {
    let lower = raw.to_lowercase();
    if lower == "open" {
        "opened".to_string()
    } else {
        lower
    }
}

fn parse_gh_search_issues(raw: &str) -> Result<Vec<Issue>> {
    #[derive(Deserialize)]
    struct GhSearchIssueUser {
        login: String,
    }
    #[derive(Deserialize)]
    struct GhSearchIssueMs {
        title: String,
        number: u64,
        #[serde(default)]
        state: Option<String>,
    }
    #[derive(Deserialize)]
    struct GhSearchIssueLabel {
        name: String,
    }
    #[derive(Deserialize)]
    struct GhSearchIssueItem {
        number: u64,
        title: String,
        state: String,
        #[serde(default)]
        labels: Vec<GhSearchIssueLabel>,
        user: Option<GhSearchIssueUser>,
        body: Option<String>,
        created_at: Option<String>,
        updated_at: String,
        closed_at: Option<String>,
        milestone: Option<GhSearchIssueMs>,
        #[serde(default)]
        assignees: Vec<GhSearchIssueUser>,
        html_url: Option<String>,
        repository_url: Option<String>,
        #[serde(default)]
        pull_request: Option<serde_json::Value>,
        #[serde(rename = "type", default)]
        issue_type: Option<GhIssueTypeName>,
    }
    #[derive(Deserialize)]
    struct GhSearchResponse {
        items: Vec<GhSearchIssueItem>,
    }

    let resp: GhSearchResponse = serde_json::from_str(raw)?;
    let issues = resp
        .items
        .into_iter()
        .filter(|item| item.pull_request.is_none())
        .map(|item| {
            let project_path = item
                .repository_url
                .as_deref()
                .and_then(|url| url.strip_prefix("https://api.github.com/repos/"))
                .map(String::from)
                .or_else(|| {
                    item.html_url.as_deref().and_then(|url| {
                        let parts: Vec<&str> = url.split('/').collect();
                        if parts.len() >= 5 {
                            Some(format!("{}/{}", parts[3], parts[4]))
                        } else {
                            None
                        }
                    })
                })
                .unwrap_or_default();

            let labels: Vec<String> = item.labels.into_iter().map(|l| l.name).collect();
            Issue {
                iid: item.number,
                title: item.title,
                state: normalize_gh_search_state(&item.state),
                issue_type: classify_gh_issue_type(item.issue_type.map(|t| t.name), &labels),
                severity: classify_gh_severity(&labels),
                weight: None,
                epic: None,
                labels,
                updated_at: item.updated_at,
                created_at: item.created_at,
                closed_at: item.closed_at,
                author: crate::domain::issues::Author {
                    username: item.user.map(|u| u.login).unwrap_or_default(),
                },
                milestone: item.milestone.map(|m| crate::domain::issues::Milestone {
                    title: m.title,
                    iid: m.number,
                    id: 0,
                    state: m.state.unwrap_or_default(),
                }),
                assignees: item
                    .assignees
                    .into_iter()
                    .map(|a| crate::domain::issues::Assignee { username: a.login })
                    .collect(),
                description: item.body,
                due_date: None,
                web_url: item.html_url.unwrap_or_default(),
                project_path,
                related_mrs: None,
            }
        })
        .collect();
    Ok(issues)
}

/// Qualifies a PR head ref as `owner:branch` when the target repository is not
/// the one `origin` points at, which is what GitHub requires for a pull request
/// opened from a fork. Anything it cannot qualify is passed through untouched.
fn qualify_head_ref(local_project: &str, target_project: &str, branch: &str) -> String {
    if branch.contains(':') || local_project == target_project {
        return branch.to_string();
    }
    match local_project.split_once('/') {
        Some((owner, _)) if !owner.is_empty() => format!("{owner}:{branch}"),
        _ => branch.to_string(),
    }
}

/// `None` for anything that is not a usable login, so an unknown user can
/// never be mistaken for a known one. Never returns `Some("")`.
fn parse_gh_login(raw: &str) -> Option<String> {
    let login = raw.trim();
    if login.is_empty() {
        None
    } else {
        Some(login.to_string())
    }
}

/// The `repos/…` path of a GitHub API URL. GitHub Enterprise serves the API
/// under `/api/v3`, so the host part is dropped rather than parsed.
fn github_api_path(url: &str) -> Option<String> {
    url.find("/repos/")
        .map(|start| url[start + 1..].to_string())
}

/// The `gh issue view` / `gh pr view` arguments that read the issue or PR an
/// API path names. Comments, releases, discussions and commits have no
/// native command.
fn native_detail_args(detail_api_path: &str) -> Option<[&str; 7]> {
    let path = detail_api_path.strip_prefix("repos/")?;
    let mut parts = path.split('/');
    let owner = parts.next()?;
    let name = parts.next()?;
    let command = match parts.next()? {
        "issues" => "issue",
        "pulls" => "pr",
        _ => return None,
    };
    let number = parts.next()?;
    if parts.next().is_some() || number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let repo = &path[..owner.len() + 1 + name.len()];
    Some([command, "view", number, "-R", repo, "--json", "body,author"])
}

fn parse_github_notifications(raw: &str) -> Result<Vec<Notification>> {
    #[derive(Deserialize)]
    struct GhNotif {
        id: String,
        repository: GhNotifRepo,
        subject: GhNotifSubject,
        unread: bool,
        updated_at: String,
        #[serde(default)]
        reason: Option<String>,
    }
    #[derive(Deserialize)]
    struct GhNotifRepo {
        full_name: String,
        #[serde(default)]
        html_url: Option<String>,
    }
    #[derive(Deserialize)]
    struct GhNotifSubject {
        title: String,
        r#type: String,
        #[serde(default)]
        url: Option<String>,
        #[serde(default)]
        latest_comment_url: Option<String>,
    }
    let gh_notifs: Vec<GhNotif> = serde_json::from_str(raw)?;
    Ok(gh_notifs
        .into_iter()
        .map(|item| {
            let subject_url = item.subject.url.unwrap_or_default();
            let target_iid = subject_url
                .split('/')
                .next_back()
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
            let repo_url = item
                .repository
                .html_url
                .unwrap_or_else(|| format!("https://github.com/{}", item.repository.full_name));
            let (target_type, web_url) = match item.subject.r#type.as_str() {
                "PullRequest" => (
                    "MergeRequest".to_string(),
                    format!("{repo_url}/pull/{target_iid}"),
                ),
                "Issue" => (
                    "Issue".to_string(),
                    format!("{repo_url}/issues/{target_iid}"),
                ),
                _ => (item.subject.r#type, repo_url),
            };
            let detail_api_path = item
                .subject
                .latest_comment_url
                .as_deref()
                .and_then(github_api_path)
                .or_else(|| github_api_path(&subject_url));
            let state = if item.unread { "unread" } else { "read" };
            Notification {
                id: item.id,
                project_path: item.repository.full_name,
                title: item.subject.title,
                target_type,
                target_iid,
                state: state.to_string(),
                updated_at: item.updated_at,
                author: String::new(),
                reason: item.reason.unwrap_or_default(),
                web_url,
                body: None,
                detail_api_path,
            }
        })
        .collect())
}

/// Reads the comment, issue, PR or release a notification's
/// `detail_api_path` points at. The API names a comment's author `user`,
/// a release's `author`, and `gh issue view` / `gh pr view` use `author`.
fn parse_github_notification_detail(raw: &str) -> Result<NotificationDetail> {
    #[derive(Deserialize)]
    struct GhUser {
        login: String,
    }
    #[derive(Deserialize)]
    struct GhDetail {
        #[serde(default)]
        body: Option<String>,
        #[serde(default)]
        user: Option<GhUser>,
        #[serde(default)]
        author: Option<GhUser>,
    }
    let detail: GhDetail = serde_json::from_str(raw).context("parsing notification detail")?;
    Ok(NotificationDetail {
        author: detail
            .user
            .or(detail.author)
            .map(|user| user.login)
            .unwrap_or_default(),
        body: detail.body.unwrap_or_default(),
    })
}

fn deserialize_needs<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    match value {
        Some(serde_json::Value::Array(items)) => Ok(items
            .into_iter()
            .filter_map(|item| item.as_str().map(ToString::to_string))
            .collect()),
        Some(serde_json::Value::String(item)) => Ok(vec![item]),
        _ => Ok(Vec::new()),
    }
}

/// Review summary for a GitHub pull request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LatestReviews {
    /// Authors of every review (approvals, rejections, and comments).
    pub authors: Vec<String>,
    /// Authors whose latest opinionated review is `APPROVED`.
    pub approvers: Vec<String>,
    /// True when any reviewer's latest opinionated review is `CHANGES_REQUESTED`.
    pub has_changes_requested: bool,
}

/// One entry of `gh pr list --json reviewRequests`: a user by login, a team
/// by its name, since a team has none.
fn requested_reviewer(request: &serde_json::Value) -> Option<crate::domain::mr::Reviewer> {
    let name = request
        .get("login")
        .or_else(|| request.get("name"))?
        .as_str()?;
    Some(crate::domain::mr::Reviewer {
        username: name.to_string(),
        is_team: request
            .get("__typename")
            .and_then(serde_json::Value::as_str)
            == Some("Team"),
    })
}

/// Summarizes PR reviews into unique reviewers, current approvers, and
/// whether any reviewer currently requests changes.
///
/// `opinionated` holds each author's latest opinionated review (`APPROVED`,
/// `CHANGES_REQUESTED` or `DISMISSED`, GitHub's `latestOpinionatedReviews`),
/// so a later `COMMENTED` review does not clear an approval or a change
/// request. `latest` holds each author's latest review of any kind
/// (`latestReviews`), comment-only reviews included.
fn split_review_authors(
    opinionated: &[pr_state_types::GhReviewNode],
    latest: &[pr_state_types::GhReviewNode],
) -> LatestReviews {
    let mut authors: Vec<String> = Vec::new();
    for author in latest.iter().filter_map(|review| review.author.as_ref()) {
        if !authors.contains(&author.login) {
            authors.push(author.login.clone());
        }
    }

    let mut approvers = Vec::new();
    let mut has_changes_requested = false;
    for review in opinionated {
        let Some(author) = &review.author else {
            continue;
        };
        match review.state.as_deref() {
            Some("APPROVED") => approvers.push(author.login.clone()),
            Some("CHANGES_REQUESTED") => has_changes_requested = true,
            _ => {}
        }
    }

    LatestReviews {
        authors,
        approvers,
        has_changes_requested,
    }
}

/// Map GitHub's PR `state` JSON field onto the host-neutral state string.
///
/// GitHub's `gh pr list --state all` returns `"OPEN"`, `"CLOSED"`, or
/// `"MERGED"`. Only `"OPEN"` and `"MERGED"` map onto themselves; everything
/// else collapses to `"closed"`. Without the `"MERGED"` arm, the
/// downstream MRs table — and the State column filter — would render a
/// merged PR as CLOSED, hiding the badge `src/ui/tabs.rs:406` already
/// draws for `m.state == "merged"`.
pub(crate) fn map_gh_pr_state(raw: &str) -> &'static str {
    match raw {
        "OPEN" => "opened",
        "MERGED" => "merged",
        _ => "closed",
    }
}

/// The rows one issue or PR listing returns at most: `gh issue list` and
/// `gh pr list` take a total `--limit`, while an organization listing is one
/// search page, which GitHub caps at 100 rows.
fn gh_max_listed_rows(scope: &Scope, page_size: usize) -> usize {
    match scope {
        Scope::Repository(_) => page_size * 10,
        Scope::Group(_) => (page_size * 10).clamp(1, 100),
    }
}

/// `gh issue list --state` value. Issues are never merged, so a merged query
/// lists every state and leaves the State column filter to the client.
fn gh_issue_state_flag(state: StateQuery) -> &'static str {
    match state {
        StateQuery::Open => "open",
        StateQuery::Closed => "closed",
        StateQuery::Merged | StateQuery::All => "all",
    }
}

/// `gh pr list --state` value. GitHub's `closed` also returns merged PRs
/// (only `merged` returns a single state), so a CLOSED listing still relies
/// on the State column filter to hide them.
fn gh_pr_state_flag(state: StateQuery) -> &'static str {
    match state {
        StateQuery::Open => "open",
        StateQuery::Closed => "closed",
        StateQuery::Merged => "merged",
        StateQuery::All => "all",
    }
}

/// Map GitHub's PR review and merge fields onto the host-neutral state structs.
///
/// `mergeStateStatus == "BLOCKED"` means blocked by branch protection, NOT a
/// merge conflict — conflicts come only from `mergeable == "CONFLICTING"`.
pub fn gh_state_from_fields(
    review_decision: Option<&str>,
    mergeable: Option<&str>,
    merge_state_status: Option<&str>,
    reviews: &LatestReviews,
    current_user: Option<&str>,
) -> (
    Option<crate::domain::mr_state::ApprovalState>,
    Option<crate::domain::mr_state::MergeabilityState>,
) {
    use crate::domain::mr_state::{ApprovalState, MergeabilityState};

    // `reviewDecision` is null when the branch requires no reviews. The latest
    // reviews then decide the way GitHub would: one reviewer requesting
    // changes outweighs every approval.
    let decision = review_decision.filter(|d| !d.is_empty());
    let (approved, changes_requested) = match decision {
        Some(d) => (
            d.eq_ignore_ascii_case("APPROVED"),
            d.eq_ignore_ascii_case("CHANGES_REQUESTED"),
        ),
        None => (
            !reviews.approvers.is_empty() && !reviews.has_changes_requested,
            reviews.has_changes_requested,
        ),
    };

    let you_reviewed = current_user
        .map(|me| reviews.authors.iter().any(|a| a == me))
        .unwrap_or(false);

    // `reviews.approvers` (unlike `reviews.authors`, which includes
    // rejections and comments) is the approvals-only list, so this is the
    // one place the workflow cascade's `you_approved` input can be derived
    // correctly. Without it, this stayed hard-coded `false` and the cascade
    // could never reach `ApprovedByYou` on GitHub — see the regression this
    // guards in the tests below.
    let you_approved = current_user
        .map(|me| reviews.approvers.iter().any(|a| a == me))
        .unwrap_or(false);

    let approval = ApprovalState {
        approved,
        // GitHub exposes no approval counts.
        approvals_left: None,
        approvals_required: None,
        approved_by: if approved {
            reviews.approvers.clone()
        } else {
            Vec::new()
        },
        changes_requested,
        you_approved,
        // Needs canApprove, which the PR state query does not ask for.
        awaiting_you: false,
        current_user: current_user.map(|s| s.to_string()),
        you_reviewed,
    };

    let merge_raw = mergeable.unwrap_or("UNKNOWN");
    let state_raw = merge_state_status.unwrap_or("UNKNOWN");
    let mergeability = MergeabilityState {
        conflicts: merge_raw.eq_ignore_ascii_case("CONFLICTING"),
        needs_rebase: state_raw.eq_ignore_ascii_case("BEHIND"),
        computing: merge_raw.eq_ignore_ascii_case("UNKNOWN"),
    };

    (Some(approval), Some(mergeability))
}

/// GitHub drops a reviewer from `reviewRequests` once they review and adds
/// them back when the author asks again, so being listed there means a
/// review is owed now, whatever reviews they left before.
pub(crate) fn reopen_requested_review(
    approval: Option<&mut crate::domain::mr_state::ApprovalState>,
    reviewers: &[crate::domain::mr::Reviewer],
) {
    let Some(approval) = approval else {
        return;
    };
    let is_requested = approval
        .current_user
        .as_deref()
        .is_some_and(|me| reviewers.iter().any(|r| !r.is_team && r.username == me));
    if is_requested {
        approval.you_reviewed = false;
    }
}

/// The authenticated GitHub login, resolved at most once per process.
///
/// Process-global rather than a field on `GhBackend`: `GitlabClient::clone`
/// rebuilds the backend from scratch (`create_backend`, see
/// `domain::client`'s `Clone` impl), and every refresh clones the client
/// (`spawn_refresh_active_tab`), so a per-instance cell would start empty on
/// every single refresh and never serve a hit. Holds `Option` rather than
/// `String` so a *failed* lookup is cached too — `get_or_try_init` leaves the
/// cell uninitialised on error and would retry on every refresh, which is the
/// per-refresh request the design forbids.
static GH_CURRENT_USER: tokio::sync::OnceCell<Option<String>> = tokio::sync::OnceCell::const_new();

#[derive(Clone)]
pub struct GhBackend {
    cli: CliRunner,
}

impl GhBackend {
    pub fn new() -> Self {
        Self {
            cli: CliRunner::new(Program::Gh),
        }
    }

    /// Percent-encode every `/` in `name` so a branch like `feature/foo`
    /// becomes `feature%2Ffoo` in the URL path. GitHub's `/git/refs/heads/{}`
    /// endpoint treats `/` as a path separator, so a literal slash in the
    /// branch name produces a malformed URL and a 404/422 from the API.
    /// Mirrors `GlabBackend::encode_path` (`src/backend/glab.rs:412`).
    fn encode_branch(name: &str) -> String {
        name.replace('/', "%2F")
    }

    /// The names of the repository's Issue Types, none when it has them
    /// switched off.
    async fn repository_issue_type_names(&self, project: &str) -> Result<Vec<String>> {
        let (owner, repo) = project.split_once('/').ok_or_else(|| {
            anyhow::anyhow!("expected a repository of the form owner/repo: {project}")
        })?;
        let query = issue_types_graphql_query(owner, repo);
        let raw = self
            .cli
            .run(
                &["api", "graphql", "-f", &format!("query={query}")],
                "Fetching Issue Types",
            )
            .await?;
        parse_issue_type_names(&raw)
    }

    async fn repository_has_issue_types(&self, project: &str) -> Result<bool> {
        Ok(!self.repository_issue_type_names(project).await?.is_empty())
    }

    /// Creates the scoped labels `names` that `project` lacks, so that
    /// `gh issue edit --add-label` finds them.
    async fn ensure_labels_exist(&self, project: &str, names: &[String]) -> Result<()> {
        #[derive(Deserialize)]
        struct ListedLabel {
            name: String,
        }
        for name in names {
            let raw = self
                .cli
                .run(
                    &[
                        "label", "list", "--json", "name", "-R", project, "--search", name,
                        "--limit", "100",
                    ],
                    "Checking Label",
                )
                .await?;
            let listed: Vec<ListedLabel> = serde_json::from_str(&raw)?;
            if listed
                .iter()
                .any(|label| label.name.eq_ignore_ascii_case(name))
            {
                continue;
            }
            self.cli
                .run(
                    &[
                        "label",
                        "create",
                        name,
                        "-R",
                        project,
                        "--color",
                        SCOPED_LABEL_COLOR,
                        "--description",
                        scoped_label_description(name),
                    ],
                    "Creating Label",
                )
                .await?;
        }
        Ok(())
    }

    /// The method is always passed explicitly so `gh pr merge` never falls
    /// back to the repository's default.
    pub(crate) fn merge_args(
        project: &str,
        iid: u64,
        method: MergeMethod,
        delete_branch: bool,
        auto_merge: bool,
    ) -> Vec<String> {
        let mut args: Vec<String> = vec![
            "pr".into(),
            "merge".into(),
            iid.to_string(),
            "-R".into(),
            project.into(),
        ];
        args.push(
            match method {
                MergeMethod::Merge => "--merge",
                MergeMethod::Squash => "--squash",
                MergeMethod::Rebase => "--rebase",
            }
            .into(),
        );
        if delete_branch {
            args.push("--delete-branch".into());
        }
        if auto_merge {
            args.push("--auto".into());
        }
        args
    }

    /// `None` if the lookup fails — an unknown user must yield an unknown
    /// workflow status, never a wrong one. The failure itself is cached
    /// alongside a success, so this never re-issues the `gh api user` call
    /// after the first attempt, whatever the outcome — and because the cache
    /// is the process-global `GH_CURRENT_USER`, that holds across cloned
    /// clients too, not just repeated calls on one instance.
    async fn current_user(&self) -> Option<&str> {
        GH_CURRENT_USER
            .get_or_init(|| async {
                let raw = self
                    .cli
                    .run(&["api", "user", "--jq", ".login"], "FETCHING GH USER")
                    .await
                    .ok()?;
                parse_gh_login(&raw)
            })
            .await
            .as_deref()
    }

    /// The REST deployment list, which carries no status.
    async fn list_rest_deployments(
        &self,
        project: &str,
        page_size: usize,
        environment: Option<&str>,
    ) -> Result<Vec<Deployment>> {
        let mut endpoint = format!("/repos/{project}/deployments?per_page={page_size}");
        if let Some(env) = environment {
            endpoint.push_str(&format!("&environment={env}"));
        }
        let raw = self
            .cli
            .raw_api(&endpoint, "GET", None, "Fetching Deployments")
            .await?;
        #[derive(Deserialize)]
        struct GhDeploy {
            id: u64,
            sha: String,
            #[serde(rename = "ref")]
            ref_name: String,
            #[serde(default)]
            description: Option<String>,
            environment: Option<String>,
            created_at: String,
            updated_at: String,
            #[serde(default)]
            creator: Option<GhCreator>,
        }
        #[derive(Deserialize)]
        struct GhCreator {
            login: String,
        }
        let deploys: Vec<GhDeploy> = serde_json::from_str(&raw)?;
        Ok(deploys
            .into_iter()
            .map(|d| Deployment {
                id: d.id,
                iid: d.id,
                ref_name: d.ref_name,
                tag: false,
                sha: d.sha,
                status: String::new(),
                created_at: d.created_at,
                updated_at: d.updated_at,
                environment: d
                    .environment
                    .map(|e| crate::domain::deployments::EnvironmentInfo {
                        name: e,
                        external_url: None,
                    }),
                deployable: None,
                description: d.description.unwrap_or_default(),
                user: d
                    .creator
                    .map(|c| crate::domain::deployments::DeploymentUser { username: c.login }),
            })
            .collect())
    }

    /// Builds the diff GitHub refuses to serve (over 20,000 lines) with git,
    /// in the recently used clone whose `origin` is `project`.
    async fn diff_pr_locally(&self, project: &str, pr_number: u64) -> Result<String> {
        let checkout = local_git::find_checkout(project).await?.ok_or_else(|| {
            anyhow::anyhow!(
                "the diff of PR #{pr_number} is over GitHub's 20,000-line limit and needs a \
                 local clone of {project}; run glab-tui in a clone of {project} once, then retry"
            )
        })?;
        let raw = self
            .cli
            .run(
                &[
                    "pr",
                    "view",
                    &pr_number.to_string(),
                    "-R",
                    project,
                    "--json",
                    "baseRefOid,headRefOid",
                ],
                "Fetching PR Commit IDs",
            )
            .await?;
        let commits: PrDiffCommits = serde_json::from_str(&raw)
            .with_context(|| format!("parsing the commit ids of PR #{pr_number}"))?;
        local_git::diff_commits(
            self.cli.tx(),
            &checkout,
            &local_git::CommitDiff {
                base: &commits.base,
                head: &commits.head,
                range: local_git::DiffRange::SinceMergeBase,
                head_ref: &pr_head_ref(pr_number),
                subject: &format!("PR #{pr_number}"),
                fetch_label: "Fetching PR Commits",
                diff_label: "Diffing PR Locally",
            },
        )
        .await
    }
}

/// The clone a since-review diff of PR `pr_number` is built in.
async fn since_review_checkout(project: &str, pr_number: u64) -> Result<String> {
    local_git::find_checkout(project).await?.ok_or_else(|| {
        anyhow::anyhow!(
            "the diff of PR #{pr_number} since your last review needs a local clone of \
             {project}; run glab-tui in a clone of {project} once, then retry"
        )
    })
}

/// Marker GitHub puts in the error when a PR's diff exceeds the 20,000 lines
/// it serves (`PullRequest.diff too_large`, HTTP 406).
const PR_DIFF_TOO_LARGE_MARKER: &str = "too_large";

fn is_pr_diff_too_large(err: &anyhow::Error) -> bool {
    format!("{err:#}").contains(PR_DIFF_TOO_LARGE_MARKER)
}

/// A review comment lives under `pulls/comments`, a conversation comment
/// under `issues/comments`.
fn github_comment_endpoint(project: &str, comment: &DiscussionNote) -> Result<String> {
    let id = comment
        .id
        .ok_or_else(|| anyhow::anyhow!("the comment has no REST id to address it by"))?;
    let kind = if comment.position.is_some() {
        "pulls"
    } else {
        "issues"
    };
    Ok(format!("repos/{project}/{kind}/comments/{id}"))
}

#[derive(Deserialize)]
struct PrDiffCommits {
    #[serde(rename = "baseRefOid")]
    base: String,
    #[serde(rename = "headRefOid")]
    head: String,
}

/// The ref GitHub keeps every PR's head commit under, forks included.
fn pr_head_ref(pr_number: u64) -> String {
    format!("pull/{pr_number}/head")
}

/// Build the GraphQL query that finds the PRs which close (or closed) an issue.
/// The template is a regular string so the `\`-newline continuations are real
/// line continuations — a raw string would emit literal backslashes and the
/// query would fail to parse server-side.
fn related_prs_graphql_query(owner: &str, repo: &str, issue_number: u64, first: usize) -> String {
    let owner = owner.replace('\\', "\\\\").replace('"', "\\\"");
    let repo = repo.replace('\\', "\\\\").replace('"', "\\\"");
    format!(
        "{{ repository(owner:\"{owner}\",name:\"{repo}\") {{ issue(number:{issue_number}) {{ \
         closedByPullRequestsReferences(first:{first}) {{ \
         nodes {{ number title state }} }} }} }} }}",
    )
}

/// Serde shape returned by the `closedByPullRequestsReferences` GraphQL field.
/// Shared between the production parser and its tests so both stay in sync.
mod related_prs_types {
    use serde::Deserialize;

    #[derive(Deserialize)]
    pub(super) struct GhResponse {
        pub(super) data: Option<GhData>,
    }
    #[derive(Deserialize)]
    pub(super) struct GhData {
        pub(super) repository: Option<GhRepo>,
    }
    #[derive(Deserialize)]
    pub(super) struct GhRepo {
        pub(super) issue: Option<GhIssue>,
    }
    #[derive(Deserialize)]
    pub(super) struct GhIssue {
        #[serde(default, rename = "closedByPullRequestsReferences")]
        pub(super) closed_by_pull_requests_references: GhConn,
    }
    #[derive(Deserialize, Default)]
    pub(super) struct GhConn {
        #[serde(default)]
        pub(super) nodes: Vec<GhPrRef>,
    }
    #[derive(Deserialize)]
    pub(super) struct GhPrRef {
        pub(super) number: u64,
        pub(super) title: String,
        pub(super) state: String,
    }
}

/// Build a GraphQL query to fetch stack info for a batch of PR numbers.
fn pr_stack_graphql_query(owner: &str, repo: &str, pr_numbers: &[u64]) -> String {
    let owner = owner.replace('\\', "\\\\").replace('"', "\\\"");
    let repo = repo.replace('\\', "\\\\").replace('"', "\\\"");
    let mut fields = String::new();
    for &num in pr_numbers {
        fields.push_str(&format!(
            "pr_{num}: pullRequest(number: {num}) {{ \
             number \
             stack {{ number size }} \
             stackEntry {{ position }} \
             }} "
        ));
    }
    format!("{{ repository(owner:\"{owner}\",name:\"{repo}\") {{ {fields} }} }}")
}

mod pr_stack_types {
    use super::*;

    #[derive(Deserialize)]
    pub(super) struct GhStackBatchResponse {
        pub(super) data: Option<GhStackBatchData>,
    }

    #[derive(Deserialize)]
    pub(super) struct GhStackBatchData {
        pub(super) repository: Option<std::collections::HashMap<String, Option<GhPrStackNode>>>,
    }

    #[derive(Deserialize)]
    pub(super) struct GhPrStackNode {
        pub(super) number: Option<u64>,
        pub(super) stack: Option<GhPrStackObj>,
        #[serde(rename = "stackEntry")]
        pub(super) stack_entry: Option<GhPrStackEntryObj>,
    }

    #[derive(Deserialize)]
    pub(super) struct GhPrStackObj {
        pub(super) number: u64,
        pub(super) size: usize,
    }

    #[derive(Deserialize)]
    pub(super) struct GhPrStackEntryObj {
        pub(super) position: usize,
    }
}

fn parse_pr_stacks_response(
    raw: &str,
) -> std::collections::HashMap<u64, crate::domain::mr::StackInfo> {
    let mut map = std::collections::HashMap::new();
    let Ok(resp) = serde_json::from_str::<pr_stack_types::GhStackBatchResponse>(raw) else {
        return map;
    };
    let Some(data) = resp.data else {
        return map;
    };
    let Some(repo) = data.repository else {
        return map;
    };
    for (key, node_opt) in repo {
        if let Some(node) = node_opt {
            let pr_num = node
                .number
                .or_else(|| key.strip_prefix("pr_").and_then(|s| s.parse::<u64>().ok()));
            if let (Some(pr_num), Some(stk), Some(entry)) = (pr_num, node.stack, node.stack_entry) {
                map.insert(
                    pr_num,
                    crate::domain::mr::StackInfo {
                        number: stk.number,
                        size: stk.size,
                        position: entry.position,
                    },
                );
            }
        }
    }
    map
}

/// Most PRs one state query asks for: 50 PRs times two review connections of
/// 100 and one commit stays inside GitHub's node limit.
const PR_STATE_QUERY_BATCH_SIZE: usize = 50;

/// Build a GraphQL query to fetch the review, merge and check state of a batch
/// of PR numbers, one `pr_<number>` alias per PR.
fn pr_state_graphql_query(owner: &str, repo: &str, pr_numbers: &[u64]) -> String {
    let owner = owner.replace('\\', "\\\\").replace('"', "\\\"");
    let repo = repo.replace('\\', "\\\\").replace('"', "\\\"");
    let mut fields = String::new();
    for &num in pr_numbers {
        fields.push_str(&format!(
            "pr_{num}: pullRequest(number: {num}) {{ \
             number \
             reviewDecision \
             mergeable \
             mergeStateStatus \
             latestOpinionatedReviews(first: 100) {{ nodes {{ author {{ login }} state }} }} \
             latestReviews(first: 100) {{ nodes {{ author {{ login }} }} }} \
             commits(last: 1) {{ nodes {{ commit {{ statusCheckRollup {{ state }} }} }} }} \
             }} "
        ));
    }
    format!("{{ repository(owner:\"{owner}\",name:\"{repo}\") {{ {fields} }} }}")
}

/// One state query per batch of at most `PR_STATE_QUERY_BATCH_SIZE` PRs.
fn pr_state_queries(owner: &str, repo: &str, pr_numbers: &[u64]) -> Vec<String> {
    pr_numbers
        .chunks(PR_STATE_QUERY_BATCH_SIZE)
        .map(|batch| pr_state_graphql_query(owner, repo, batch))
        .collect()
}

mod pr_state_types {
    use super::*;

    #[derive(Deserialize)]
    pub(super) struct GhStateBatchResponse {
        pub(super) data: Option<GhStateBatchData>,
    }

    #[derive(Deserialize)]
    pub(super) struct GhStateBatchData {
        pub(super) repository: Option<HashMap<String, Option<GhPrStateNode>>>,
    }

    #[derive(Deserialize)]
    pub(super) struct GhPrStateNode {
        pub(super) number: u64,
        #[serde(rename = "reviewDecision")]
        pub(super) review_decision: Option<String>,
        pub(super) mergeable: Option<String>,
        #[serde(rename = "mergeStateStatus")]
        pub(super) merge_state_status: Option<String>,
        #[serde(rename = "latestOpinionatedReviews")]
        pub(super) latest_opinionated_reviews: Option<GhReviewConnection>,
        #[serde(rename = "latestReviews")]
        pub(super) latest_reviews: Option<GhReviewConnection>,
        pub(super) commits: Option<GhCommitConnection>,
    }

    impl GhPrStateNode {
        /// The combined status of the head commit's checks, `None` for a PR
        /// without checks, an unresolved head commit and a state this version
        /// does not know.
        pub(super) fn check_status(&self) -> Option<CheckStatus> {
            let head = self.commits.as_ref()?.nodes.as_ref()?.last()?.as_ref()?;
            match head.commit.status_check_rollup.as_ref()?.state.as_str() {
                "SUCCESS" => Some(CheckStatus::Success),
                "FAILURE" | "ERROR" => Some(CheckStatus::Failed),
                "PENDING" | "EXPECTED" => Some(CheckStatus::Pending),
                _ => None,
            }
        }
    }

    /// A PR's commits, cut to the head commit by `last: 1`. The schema allows
    /// `null` for the list, and for a commit GitHub could not resolve.
    #[derive(Deserialize)]
    pub(super) struct GhCommitConnection {
        pub(super) nodes: Option<Vec<Option<GhCommitNode>>>,
    }

    #[derive(Deserialize)]
    pub(super) struct GhCommitNode {
        pub(super) commit: GhCommit,
    }

    #[derive(Deserialize)]
    pub(super) struct GhCommit {
        #[serde(rename = "statusCheckRollup")]
        pub(super) status_check_rollup: Option<GhStatusCheckRollup>,
    }

    #[derive(Deserialize)]
    pub(super) struct GhStatusCheckRollup {
        pub(super) state: String,
    }

    #[derive(Deserialize)]
    pub(super) struct GhReviewConnection {
        #[serde(default)]
        pub(super) nodes: Vec<GhReviewNode>,
    }

    /// A review, its author `None` for a deleted account. `state` is selected
    /// only from `latestOpinionatedReviews`.
    #[derive(Deserialize)]
    pub(super) struct GhReviewNode {
        pub(super) author: Option<GhReviewAuthor>,
        pub(super) state: Option<String>,
    }

    #[derive(Deserialize)]
    pub(super) struct GhReviewAuthor {
        pub(super) login: String,
    }
}

/// The review, merge and check state of each PR a state query reply resolved. A
/// null alias (a PR GitHub could not resolve) is left out of the map.
fn parse_pr_state_response(raw: &str, current_user: Option<&str>) -> Result<MrStateMap> {
    let resp: pr_state_types::GhStateBatchResponse =
        serde_json::from_str(raw).context("unreadable PR state reply")?;
    let repository = resp
        .data
        .and_then(|data| data.repository)
        .context("PR state reply holds no repository")?;
    fn nodes(
        connection: &Option<pr_state_types::GhReviewConnection>,
    ) -> &[pr_state_types::GhReviewNode] {
        connection.as_ref().map_or(&[], |c| &c.nodes)
    }
    let mut map = HashMap::new();
    for node in repository.into_values().flatten() {
        let reviews = split_review_authors(
            nodes(&node.latest_opinionated_reviews),
            nodes(&node.latest_reviews),
        );
        let (approval, mergeability) = gh_state_from_fields(
            node.review_decision.as_deref(),
            node.mergeable.as_deref(),
            node.merge_state_status.as_deref(),
            &reviews,
            current_user,
        );
        map.insert(
            node.number,
            (approval, mergeability, None, node.check_status()),
        );
    }
    Ok(map)
}

/// Build a GraphQL query to fetch a PR's stack position and all its entries.
fn pr_stack_entries_graphql_query(owner: &str, repo: &str, pr_number: u64, first: usize) -> String {
    let owner = owner.replace('\\', "\\\\").replace('"', "\\\"");
    let repo = repo.replace('\\', "\\\\").replace('"', "\\\"");
    format!(
        "{{ repository(owner:\"{owner}\",name:\"{repo}\") {{ \
         pullRequest(number:{pr_number}) {{ \
         stackEntry {{ position }} \
         stack {{ \
           number \
           size \
           entries(first:{first}) {{ \
             nodes {{ \
               position \
               pullRequest {{ number title state isDraft }} \
             }} \
           }} \
         }} \
         }} }} }}"
    )
}

mod pr_stack_entries_types {
    use super::*;

    #[derive(Deserialize)]
    pub(super) struct GhStackEntriesResp {
        pub(super) data: Option<GhStackEntriesData>,
    }

    #[derive(Deserialize)]
    pub(super) struct GhStackEntriesData {
        pub(super) repository: Option<GhStackEntriesRepo>,
    }

    #[derive(Deserialize)]
    pub(super) struct GhStackEntriesRepo {
        #[serde(rename = "pullRequest")]
        pub(super) pull_request: Option<GhStackEntriesPr>,
    }

    #[derive(Deserialize)]
    pub(super) struct GhStackEntriesPr {
        #[serde(rename = "stackEntry")]
        pub(super) stack_entry: Option<pr_stack_types::GhPrStackEntryObj>,
        pub(super) stack: Option<GhStackEntriesStackObj>,
    }

    #[derive(Deserialize)]
    pub(super) struct GhStackEntriesStackObj {
        pub(super) number: u64,
        pub(super) size: usize,
        pub(super) entries: Option<GhStackEntriesNodes>,
    }

    #[derive(Deserialize)]
    pub(super) struct GhStackEntriesNodes {
        #[serde(default)]
        pub(super) nodes: Vec<GhStackEntryNode>,
    }

    #[derive(Deserialize)]
    pub(super) struct GhStackEntryNode {
        pub(super) position: usize,
        #[serde(rename = "pullRequest")]
        pub(super) pull_request: Option<GhStackEntryPrDetails>,
    }

    #[derive(Deserialize)]
    pub(super) struct GhStackEntryPrDetails {
        pub(super) number: u64,
        pub(super) title: String,
        pub(super) state: String,
        #[serde(rename = "isDraft", default)]
        pub(super) is_draft: bool,
    }
}

fn parse_pr_stack_entries_response(raw: &str) -> Result<Option<crate::domain::mr::PrStack>> {
    let Ok(resp) = serde_json::from_str::<pr_stack_entries_types::GhStackEntriesResp>(raw) else {
        return Ok(None);
    };
    let Some(data) = resp.data else {
        return Ok(None);
    };
    let Some(repo) = data.repository else {
        return Ok(None);
    };
    let Some(pr) = repo.pull_request else {
        return Ok(None);
    };
    let (Some(stack), Some(own_entry)) = (pr.stack, pr.stack_entry) else {
        return Ok(None);
    };
    let mut entries: Vec<crate::domain::mr::StackEntry> = stack
        .entries
        .map(|e| e.nodes)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|node| {
            let pr_details = node.pull_request?;
            Some(crate::domain::mr::StackEntry {
                position: node.position,
                number: pr_details.number,
                title: pr_details.title,
                state: pr_details.state.to_lowercase(),
                is_draft: pr_details.is_draft,
            })
        })
        .collect();
    entries.sort_by_key(|e| e.position);
    Ok(Some(crate::domain::mr::PrStack {
        info: crate::domain::mr::StackInfo {
            number: stack.number,
            size: stack.size,
            position: own_entry.position,
        },
        entries,
    }))
}

/// How long to wait between polls of a pending asynchronous merge, and how
/// many polls to make before reporting it as still running.
const ASYNC_MERGE_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);
const ASYNC_MERGE_MAX_POLLS: u32 = 90;

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum AsyncMergeStatus {
    Pending,
    Merged,
    Enqueued,
    Failed,
}

#[derive(Deserialize)]
struct AsyncMergeResult {
    status: AsyncMergeStatus,
    #[serde(default)]
    details: AsyncMergeDetails,
}

#[derive(Deserialize, Default)]
struct AsyncMergeDetails {
    message: Option<String>,
    uuid: Option<String>,
}

/// Where an asynchronous merge stands. A merge queue takes over an enqueued
/// PR, so being enqueued settles the request as much as being merged does.
#[derive(Debug, PartialEq, Eq)]
enum AsyncMergeProgress {
    Settled,
    Pending { uuid: String },
}

fn parse_async_merge_result(raw: &str) -> Result<AsyncMergeProgress> {
    let result: AsyncMergeResult =
        serde_json::from_str(raw).context("parsing GitHub's asynchronous merge result")?;
    match result.status {
        AsyncMergeStatus::Merged | AsyncMergeStatus::Enqueued => Ok(AsyncMergeProgress::Settled),
        AsyncMergeStatus::Failed => {
            let message = result
                .details
                .message
                .unwrap_or_else(|| "GitHub reported the merge as failed".to_string());
            anyhow::bail!("{message}")
        }
        AsyncMergeStatus::Pending => result
            .details
            .uuid
            .map(|uuid| AsyncMergeProgress::Pending { uuid })
            .ok_or_else(|| anyhow::anyhow!("GitHub reported a pending merge without its uuid")),
    }
}

/// `viewerDefaultMergeMethod` of a GitHub repository. A method this build
/// does not know leaves the dialog without a preselection instead of failing.
#[derive(Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum ViewerDefaultMergeMethod {
    Merge,
    Squash,
    Rebase,
    #[serde(other)]
    Unknown,
}

fn parse_repo_merge_methods(raw: &str) -> Result<MergeMethods> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct RepoMergeSettings {
        merge_commit_allowed: bool,
        squash_merge_allowed: bool,
        rebase_merge_allowed: bool,
        #[serde(default)]
        viewer_default_merge_method: Option<ViewerDefaultMergeMethod>,
    }
    let settings: RepoMergeSettings =
        serde_json::from_str(raw.trim()).context("parsing `gh repo view` merge settings")?;
    let allowed: Vec<MergeMethod> = [
        (MergeMethod::Merge, settings.merge_commit_allowed),
        (MergeMethod::Squash, settings.squash_merge_allowed),
        (MergeMethod::Rebase, settings.rebase_merge_allowed),
    ]
    .into_iter()
    .filter_map(|(method, is_allowed)| is_allowed.then_some(method))
    .collect();
    let preferred = settings
        .viewer_default_merge_method
        .and_then(|method| match method {
            ViewerDefaultMergeMethod::Merge => Some(MergeMethod::Merge),
            ViewerDefaultMergeMethod::Squash => Some(MergeMethod::Squash),
            ViewerDefaultMergeMethod::Rebase => Some(MergeMethod::Rebase),
            ViewerDefaultMergeMethod::Unknown => None,
        });
    MergeMethods::new(&allowed, preferred)
        .ok_or_else(|| anyhow::anyhow!("the repository allows no merge method"))
}

/// How many of an environment's newest deployments a stop searches for the
/// one GitHub still serves.
const STOP_DEPLOYMENT_LOOKBACK: usize = 30;

/// State of a deployment's newest status (GitHub lists them newest first),
/// `None` while it has no status yet.
fn parse_latest_deployment_state(raw: &str) -> Result<Option<String>> {
    #[derive(Deserialize)]
    struct GhDeploymentStatus {
        state: String,
    }
    let statuses: Vec<GhDeploymentStatus> =
        serde_json::from_str(raw).context("parsing GitHub deployment statuses")?;
    Ok(statuses.into_iter().next().map(|status| status.state))
}

/// Most nodes a GraphQL connection returns per page.
const GRAPHQL_MAX_PAGE: usize = 100;

/// GraphQL query for the latest status of the newest deployments, which the
/// REST deployment list does not carry. Ordered newest first like the REST
/// list, so both cover the same deployments up to `GRAPHQL_MAX_PAGE`.
fn deployment_states_graphql_query(
    owner: &str,
    repo: &str,
    environment: Option<&str>,
    first: usize,
) -> String {
    let escape = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let owner = escape(owner);
    let repo = escape(repo);
    let environments = environment
        .map(|env| format!("environments:[\"{}\"],", escape(env)))
        .unwrap_or_default();
    let first = first.min(GRAPHQL_MAX_PAGE);
    format!(
        "{{ repository(owner:\"{owner}\",name:\"{repo}\") {{ \
         deployments({environments}first:{first},orderBy:{{field:CREATED_AT,direction:DESC}}) {{ \
         nodes {{ databaseId latestStatus {{ state }} }} }} }} }}"
    )
}

/// Latest status per deployment id (`databaseId`, the REST id) in
/// glab-tui's status words. A deployment without a status is left out, and
/// a reply that does not parse gives no statuses at all.
fn parse_deployment_states(raw: &str) -> HashMap<u64, String> {
    #[derive(Deserialize)]
    struct Response {
        data: Option<Data>,
    }
    #[derive(Deserialize)]
    struct Data {
        repository: Option<Repository>,
    }
    #[derive(Deserialize)]
    struct Repository {
        deployments: Connection,
    }
    #[derive(Deserialize)]
    struct Connection {
        nodes: Vec<Option<Node>>,
    }
    #[derive(Deserialize)]
    struct Node {
        #[serde(rename = "databaseId")]
        database_id: Option<u64>,
        #[serde(rename = "latestStatus")]
        latest_status: Option<Status>,
    }
    #[derive(Deserialize)]
    struct Status {
        state: String,
    }
    let Ok(Response {
        data: Some(Data {
            repository: Some(repository),
        }),
    }) = serde_json::from_str::<Response>(raw)
    else {
        return HashMap::new();
    };
    repository
        .deployments
        .nodes
        .into_iter()
        .flatten()
        .filter_map(|node| {
            Some((
                node.database_id?,
                github_deployment_status(&node.latest_status?.state),
            ))
        })
        .collect()
}

/// A GitHub `DeploymentStatusState` in the words GitLab's deployment statuses
/// use where one means the same, as GitHub run statuses are mapped.
fn github_deployment_status(state: &str) -> String {
    match state.to_ascii_uppercase().as_str() {
        "SUCCESS" => "success".to_string(),
        "FAILURE" => "failed".to_string(),
        "IN_PROGRESS" => "running".to_string(),
        "QUEUED" | "PENDING" | "WAITING" => "pending".to_string(),
        _ => state.to_ascii_lowercase(),
    }
}

/// Build the GraphQL query that finds the issues which a PR closes.
fn related_issues_graphql_query(owner: &str, repo: &str, pr_number: u64, first: usize) -> String {
    let owner = owner.replace('\\', "\\\\").replace('"', "\\\"");
    let repo = repo.replace('\\', "\\\\").replace('"', "\\\"");
    format!(
        "{{ repository(owner:\"{owner}\",name:\"{repo}\") {{ pullRequest(number:{pr_number}) {{ \
         closingIssuesReferences(first:{first}) {{ \
         nodes {{ number title state }} }} }} }} }}",
    )
}

mod related_issues_types {
    use serde::Deserialize;

    #[derive(Deserialize)]
    pub(super) struct GhResponse {
        pub(super) data: Option<GhData>,
    }
    #[derive(Deserialize)]
    pub(super) struct GhData {
        pub(super) repository: Option<GhRepo>,
    }
    #[derive(Deserialize)]
    pub(super) struct GhRepo {
        #[serde(rename = "pullRequest")]
        pub(super) pull_request: Option<GhPr>,
    }
    #[derive(Deserialize)]
    pub(super) struct GhPr {
        #[serde(default, rename = "closingIssuesReferences")]
        pub(super) closing_issues_references: GhConn,
    }
    #[derive(Deserialize, Default)]
    pub(super) struct GhConn {
        #[serde(default)]
        pub(super) nodes: Vec<GhIssueRef>,
    }
    #[derive(Deserialize)]
    pub(super) struct GhIssueRef {
        pub(super) number: u64,
        pub(super) title: String,
        pub(super) state: String,
    }
}

/// The REST review-comments endpoint carries no resolution state; only the
/// GraphQL `reviewThreads` connection exposes `isResolved`. A comment's REST
/// `id` is its GraphQL `fullDatabaseId`, and every REST reply names its thread's
/// first comment in `in_reply_to_id`, so that first comment is enough to
/// resolve the whole thread. `gh api graphql --paginate` feeds `$endCursor`
/// back in until `pageInfo.hasNextPage` is false.
fn review_thread_resolution_graphql_query(owner: &str, repo: &str, pr_number: u64) -> String {
    let owner = owner.replace('\\', "\\\\").replace('"', "\\\"");
    let repo = repo.replace('\\', "\\\\").replace('"', "\\\"");
    format!(
        "query($endCursor: String) {{ repository(owner:\"{owner}\",name:\"{repo}\") {{ \
         pullRequest(number:{pr_number}) {{ reviewThreads(first:100, after:$endCursor) {{ \
         pageInfo {{ hasNextPage endCursor }} \
         nodes {{ isResolved comments(first:1) {{ nodes {{ fullDatabaseId }} }} }} }} }} }} }}"
    )
}

/// Maps the first comment of every review thread to the thread's resolution
/// state, across every page `gh api graphql --paginate` printed (one JSON
/// object per page, back to back).
fn parse_review_thread_resolution(raw: &str) -> Result<HashMap<u64, bool>> {
    use review_threads_types::*;
    let mut resolution = HashMap::new();
    for page in serde_json::Deserializer::from_str(raw).into_iter::<GhResponse>() {
        let page = page.context("parsing review threads")?;
        first_graphql_error(&page.errors)?;
        let threads = page
            .data
            .and_then(|d| d.repository)
            .and_then(|r| r.pull_request)
            .map(|pr| pr.review_threads.nodes)
            .unwrap_or_default();
        resolution.extend(threads.into_iter().filter_map(|thread| {
            let first = thread.comments.nodes.first()?;
            Some((first.database_id, thread.is_resolved))
        }));
    }
    Ok(resolution)
}

#[derive(Deserialize)]
struct GhReviewComment {
    id: u64,
    body: String,
    user: Option<GhReviewCommentUser>,
    created_at: String,
    path: Option<String>,
    line: Option<u64>,
    #[serde(default = "default_review_comment_side")]
    side: String,
    start_line: Option<u64>,
    in_reply_to_id: Option<u64>,
}

#[derive(Deserialize)]
struct GhReviewCommentUser {
    login: String,
}

fn default_review_comment_side() -> String {
    "RIGHT".to_string()
}

/// Builds the notes of a PR from its REST review comments, reading every
/// array `gh api --paginate` printed: it may print one array per page instead
/// of a single merged one. A comment takes the resolution state of its
/// thread, which `resolution` keys by the thread's first comment.
fn parse_pr_review_comments(
    raw: &str,
    resolution: &HashMap<u64, bool>,
) -> Result<Vec<DiscussionNote>> {
    let mut notes = Vec::new();
    for page in serde_json::Deserializer::from_str(raw).into_iter::<Vec<GhReviewComment>>() {
        let page = page.context("parsing PR review comments")?;
        notes.extend(
            page.into_iter()
                .map(|comment| review_comment_note(comment, resolution)),
        );
    }
    Ok(notes)
}

fn review_comment_note(
    comment: GhReviewComment,
    resolution: &HashMap<u64, bool>,
) -> DiscussionNote {
    let position = comment.path.map(|path| {
        let (new_line, old_line) = if comment.side == "LEFT" {
            (None, comment.line)
        } else {
            (comment.line, None)
        };
        NotePosition {
            new_path: Some(path.clone()),
            old_path: Some(path),
            new_line,
            old_line,
            start_line: comment.start_line,
            line_range: None,
        }
    });
    let thread_id = comment.in_reply_to_id.unwrap_or(comment.id);
    let resolved = resolution.get(&thread_id).copied();
    DiscussionNote {
        id: Some(comment.id),
        body: comment.body,
        author: crate::domain::mr::Author {
            username: comment.user.map(|u| u.login).unwrap_or_default(),
        },
        created_at: comment.created_at,
        system: false,
        position,
        discussion_id: Some(thread_id.to_string()),
        resolved,
        // A comment GraphQL does not list under any thread has no known
        // state; it is shown as a plain note rather than as open.
        resolvable: Some(resolved.is_some()),
        kind: NoteKind::Discussion,
    }
}

/// `gh pr view --json comments,reviews`. Both lists carry GraphQL node ids.
#[derive(Deserialize)]
struct GhPrConversation {
    #[serde(default)]
    comments: Vec<GhConversationComment>,
    #[serde(default)]
    reviews: Vec<GhPrReview>,
}

#[derive(Deserialize)]
struct GhConversationComment {
    id: String,
    author: Option<GhIssueLogin>,
    body: String,
    #[serde(rename = "createdAt")]
    created_at: String,
    #[serde(default)]
    url: String,
}

#[derive(Deserialize)]
struct GhPrReview {
    id: String,
    author: Option<GhIssueLogin>,
    body: String,
    #[serde(rename = "submittedAt")]
    submitted_at: Option<String>,
    state: GhReviewState,
}

#[derive(Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum GhReviewState {
    Approved,
    ChangesRequested,
    Commented,
    Dismissed,
    Pending,
}

impl GhReviewState {
    /// `None` for a pending review: a draft only its author can see.
    fn submitted(self) -> Option<ReviewState> {
        match self {
            Self::Approved => Some(ReviewState::Approved),
            Self::ChangesRequested => Some(ReviewState::ChangesRequested),
            Self::Commented => Some(ReviewState::Commented),
            Self::Dismissed => Some(ReviewState::Dismissed),
            Self::Pending => None,
        }
    }
}

/// The REST id of a conversation comment, which `gh pr view` only gives as
/// the `#issuecomment-<id>` fragment of the comment's URL.
fn issue_comment_id(url: &str) -> Option<u64> {
    url.rsplit_once("#issuecomment-")?.1.parse().ok()
}

impl GhConversationComment {
    fn into_note(self) -> DiscussionNote {
        DiscussionNote {
            id: issue_comment_id(&self.url),
            body: self.body,
            author: crate::domain::mr::Author {
                username: self.author.map(|a| a.login).unwrap_or_default(),
            },
            created_at: self.created_at,
            system: false,
            position: None,
            discussion_id: Some(self.id),
            resolved: None,
            resolvable: Some(false),
            kind: NoteKind::Conversation,
        }
    }
}

impl GhPrReview {
    /// `None` for a pending review and for a review submitted without a
    /// body, which is only a verdict.
    fn into_summary_note(self) -> Option<DiscussionNote> {
        let state = self.state.submitted()?;
        if self.body.trim().is_empty() {
            return None;
        }
        Some(DiscussionNote {
            id: None,
            body: self.body,
            author: crate::domain::mr::Author {
                username: self.author.map(|a| a.login).unwrap_or_default(),
            },
            created_at: self.submitted_at?,
            system: false,
            position: None,
            discussion_id: Some(self.id),
            resolved: None,
            resolvable: Some(false),
            kind: NoteKind::ReviewSummary(state),
        })
    }
}

/// `gh pr view --json reviews,headRefOid,baseRefOid`.
#[derive(Deserialize)]
struct GhPrReviewedCommits {
    #[serde(default)]
    reviews: Vec<GhReviewedCommit>,
    #[serde(rename = "headRefOid")]
    head: String,
    #[serde(rename = "baseRefOid")]
    base: String,
}

#[derive(Deserialize)]
struct GhReviewedCommit {
    author: Option<GhIssueLogin>,
    #[serde(rename = "submittedAt")]
    submitted_at: Option<String>,
    state: GhReviewState,
    commit: Option<GhReviewOid>,
}

#[derive(Deserialize)]
struct GhReviewOid {
    oid: String,
}

/// The commit of the viewer's latest submitted review. A pending review is a
/// draft nobody has seen, so it never counts.
fn viewer_reviewed_range(viewer: &str, pr: GhPrReviewedCommits) -> Option<ReviewedRange> {
    let (_, reviewed_sha) = pr
        .reviews
        .into_iter()
        .filter(|review| {
            !matches!(review.state, GhReviewState::Pending)
                && review
                    .author
                    .as_ref()
                    .is_some_and(|author| author.login.eq_ignore_ascii_case(viewer))
        })
        .filter_map(|review| {
            let submitted_at = crate::utils::format::parse_rfc3339(&review.submitted_at?)?;
            Some((submitted_at, review.commit?.oid))
        })
        .max_by_key(|(submitted_at, _)| *submitted_at)?;
    Some(ReviewedRange {
        reviewed_sha,
        head_sha: pr.head,
        base_sha: pr.base,
    })
}

/// Builds a PR's conversation comments and review summaries as notes with no
/// position, so they group as general threads keyed by their node id.
fn parse_pr_conversation(raw: &str) -> Result<Vec<DiscussionNote>> {
    let conversation: GhPrConversation =
        serde_json::from_str(raw).context("parsing PR conversation")?;
    let comments = conversation
        .comments
        .into_iter()
        .map(GhConversationComment::into_note);
    let summaries = conversation
        .reviews
        .into_iter()
        .filter_map(GhPrReview::into_summary_note);
    Ok(comments.chain(summaries).collect())
}

/// Review comment threads are keyed by the numeric id of their first comment,
/// conversation comments and review summaries by a GraphQL node id.
fn review_comment_thread_root(thread_id: &str) -> Option<u64> {
    thread_id.parse().ok()
}

mod review_threads_types {
    use serde::Deserialize;

    #[derive(Deserialize)]
    pub(super) struct GhResponse {
        pub(super) data: Option<GhData>,
        #[serde(default)]
        pub(super) errors: Vec<super::GraphqlError>,
    }
    #[derive(Deserialize)]
    pub(super) struct GhData {
        pub(super) repository: Option<GhRepo>,
    }
    #[derive(Deserialize)]
    pub(super) struct GhRepo {
        #[serde(rename = "pullRequest")]
        pub(super) pull_request: Option<GhPr>,
    }
    #[derive(Deserialize)]
    pub(super) struct GhPr {
        #[serde(rename = "reviewThreads")]
        pub(super) review_threads: GhConn<GhThread>,
    }
    #[derive(Deserialize)]
    pub(super) struct GhConn<T> {
        pub(super) nodes: Vec<T>,
    }
    #[derive(Deserialize)]
    pub(super) struct GhThread {
        #[serde(rename = "isResolved")]
        pub(super) is_resolved: bool,
        pub(super) comments: GhConn<GhComment>,
    }
    #[derive(Deserialize)]
    pub(super) struct GhComment {
        /// A `BigInt`, which GraphQL sends as a string.
        #[serde(rename = "fullDatabaseId", deserialize_with = "u64_from_string")]
        pub(super) database_id: u64,
    }

    fn u64_from_string<'de, D>(deserializer: D) -> Result<u64, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(|_| {
            serde::de::Error::invalid_value(serde::de::Unexpected::Str(&text), &"a decimal u64")
        })
    }
}

/// Values travel as GraphQL variables (`gh api graphql -f name=value`), so
/// paths and repository names need no escaping. 100 is the connection's
/// page-size cap. `gh api graphql --paginate` feeds `$endCursor` back in until
/// `pageInfo.hasNextPage` is false.
const VIEWED_FILES_QUERY: &str = "query($owner:String!,$name:String!,$number:Int!,$endCursor:String){\
     repository(owner:$owner,name:$name){pullRequest(number:$number){id \
     files(first:100,after:$endCursor){pageInfo{hasNextPage endCursor} \
     nodes{path viewerViewedState}}}}}";

/// The pull request's node id and every file's viewed state, across every page
/// `gh api graphql --paginate` printed (one JSON object per page, back to back).
fn parse_viewed_files(raw: &str) -> Result<crate::domain::viewed_files::PrViewedFiles> {
    use viewed_files_types::*;
    let mut viewed = crate::domain::viewed_files::PrViewedFiles::default();
    for page in serde_json::Deserializer::from_str(raw).into_iter::<GhResponse>() {
        let page = page.context("parsing viewed files")?;
        first_graphql_error(&page.errors)?;
        let pr = page
            .data
            .and_then(|d| d.repository)
            .and_then(|r| r.pull_request)
            .context("pull request not found")?;
        viewed.pull_request_id = pr.id;
        viewed.files.extend(
            pr.files
                .unwrap_or_default()
                .nodes
                .into_iter()
                .map(|f| (f.path, f.viewer_viewed_state)),
        );
    }
    anyhow::ensure!(!viewed.pull_request_id.is_empty(), "pull request not found");
    Ok(viewed)
}

/// One aliased mutation per file, `markFileAsViewed` or `unmarkFileAsViewed`,
/// all in a single request. `$pr` is the pull request's node ID and `$p<i>`
/// the path of `changes[i]`.
fn set_files_viewed_mutation(changes: &[(String, bool)]) -> String {
    use std::fmt::Write;
    let mut declarations = String::from("$pr:ID!");
    let mut fields = String::new();
    for (i, (_, viewed)) in changes.iter().enumerate() {
        let mutation = if *viewed {
            "markFileAsViewed"
        } else {
            "unmarkFileAsViewed"
        };
        let _ = write!(declarations, ",$p{i}:String!");
        let _ = write!(
            fields,
            "f{i}:{mutation}(input:{{pullRequestId:$pr,path:$p{i}}}){{clientMutationId}} "
        );
    }
    format!("mutation({declarations}){{{}}}", fields.trim_end())
}

#[derive(Deserialize)]
struct GraphqlError {
    message: String,
    /// Response path of the field the error belongs to; its first entry is
    /// the alias of an aliased root field.
    #[serde(default)]
    path: Vec<serde_json::Value>,
}

impl GraphqlError {
    fn is_about(&self, alias: &str) -> bool {
        self.path.first().and_then(serde_json::Value::as_str) == Some(alias)
    }
}

fn first_graphql_error(errors: &[GraphqlError]) -> Result<()> {
    match errors.first() {
        Some(error) => anyhow::bail!("GraphQL error: {}", error.message),
        None => Ok(()),
    }
}

/// Whether a GraphQL reply carries results: `gh api graphql` exits 1 on any
/// `errors` entry, also when `data` holds the aliases that did run.
fn has_graphql_data(stdout: &[u8]) -> bool {
    #[derive(Deserialize)]
    struct Reply {
        data: Option<serde::de::IgnoredAny>,
    }
    serde_json::from_slice::<Reply>(stdout).is_ok_and(|reply| reply.data.is_some())
}

/// The changes of a `set_files_viewed_mutation` reply GitHub did not apply:
/// alias `f<i>` is `changes[i]`, null (or missing) when refused. `Err` when
/// the reply carries no data at all.
fn rejected_viewed_paths(
    raw: &str,
    changes: &[(String, bool)],
) -> Result<Vec<crate::domain::viewed_files::RejectedViewedPath>> {
    #[derive(Deserialize)]
    struct Reply {
        data: Option<HashMap<String, Option<serde::de::IgnoredAny>>>,
        #[serde(default)]
        errors: Vec<GraphqlError>,
    }
    let reply: Reply = serde_json::from_str(raw).context("parsing the viewed-state reply")?;
    let Some(data) = reply.data else {
        first_graphql_error(&reply.errors)?;
        anyhow::bail!("the viewed-state reply carries no data");
    };
    Ok(changes
        .iter()
        .enumerate()
        .filter_map(|(i, (path, _))| {
            let alias = format!("f{i}");
            if matches!(data.get(&alias), Some(Some(_))) {
                return None;
            }
            let reason = reply
                .errors
                .iter()
                .find(|error| error.is_about(&alias))
                .map_or_else(|| "not applied".to_string(), |error| error.message.clone());
            Some(crate::domain::viewed_files::RejectedViewedPath {
                path: path.clone(),
                reason,
            })
        })
        .collect())
}

mod viewed_files_types {
    use crate::domain::viewed_files::FileViewedState;
    use serde::Deserialize;

    #[derive(Deserialize)]
    pub(super) struct GhResponse {
        pub(super) data: Option<GhData>,
        #[serde(default)]
        pub(super) errors: Vec<super::GraphqlError>,
    }
    #[derive(Deserialize)]
    pub(super) struct GhData {
        pub(super) repository: Option<GhRepo>,
    }
    #[derive(Deserialize)]
    pub(super) struct GhRepo {
        #[serde(rename = "pullRequest")]
        pub(super) pull_request: Option<GhPr>,
    }
    #[derive(Deserialize)]
    pub(super) struct GhPr {
        pub(super) id: String,
        pub(super) files: Option<GhFiles>,
    }
    #[derive(Deserialize, Default)]
    pub(super) struct GhFiles {
        pub(super) nodes: Vec<GhFile>,
    }
    #[derive(Deserialize)]
    pub(super) struct GhFile {
        pub(super) path: String,
        #[serde(rename = "viewerViewedState")]
        pub(super) viewer_viewed_state: FileViewedState,
    }
}

fn github_review_event(event: ReviewEvent) -> &'static str {
    match event {
        ReviewEvent::Comment => "COMMENT",
        ReviewEvent::Approve => "APPROVE",
        ReviewEvent::RequestChanges => "REQUEST_CHANGES",
    }
}

/// One `comments[]` entry of the create-review endpoint. An unchanged line
/// carries both line numbers; it is anchored on the new side, because GitHub
/// reads `line` against the side it is given.
fn github_review_comment(comment: &DraftComment) -> serde_json::Value {
    let (side, start, end) = match (comment.line_num, comment.old_line_num) {
        (Some(line), _) => ("RIGHT", line, comment.end_line_num),
        (None, Some(line)) => ("LEFT", line, comment.end_old_line_num),
        // `GitlabClient::submit_review` rejects comments without a line first.
        (None, None) => ("RIGHT", 1, None),
    };
    let mut value = serde_json::json!({
        "path": comment.file_path,
        "line": start,
        "side": side,
        "body": comment.body,
    });
    if let Some(end) = end.filter(|&end| end != start) {
        value["start_line"] = serde_json::json!(start.min(end));
        value["start_side"] = serde_json::json!(side);
        value["line"] = serde_json::json!(start.max(end));
    }
    value
}

fn github_review_payload(
    event: ReviewEvent,
    body: &str,
    comments: &[DraftComment],
) -> serde_json::Value {
    serde_json::json!({
        "body": body,
        "event": github_review_event(event),
        "comments": comments.iter().map(github_review_comment).collect::<Vec<_>>(),
    })
}

#[async_trait]
impl IssueOps for GhBackend {
    /// `_per_request` is unused in the GitHub backend (as with all `Backend`
    /// methods that take it) — `gh` uses `--limit` for the total item count,
    /// not per-page pagination. Only GitLab backends paginate per-request.
    async fn list_issues(
        &self,
        scope: &Scope,
        state: StateQuery,
        page_size: usize,
        _per_request: usize,
    ) -> Result<Vec<Issue>> {
        match scope {
            Scope::Repository(project) => {
                let state = gh_issue_state_flag(state);
                let total = gh_max_listed_rows(scope, page_size);
                let raw = self.cli.run(&[
                    "issue",
                    "list",
                    "--json",
                    "number,title,state,labels,author,body,createdAt,updatedAt,closedAt,milestone,assignees,url,closedByPullRequestsReferences,issueType,parent",
                    "-R",
                    project,
                    "--state",
                    state,
                    "--limit",
                    &total.to_string(),
                ],
                "Fetching Issues",)
                    .await?;

                let mut issues = parse_gh_issues(&raw)?;
                for issue in &mut issues {
                    if issue.project_path.is_empty() {
                        issue.project_path = project.to_string();
                    }
                }
                Ok(issues)
            }
            Scope::Group(org) => {
                let per_page = gh_max_listed_rows(scope, page_size);
                let q = if state != StateQuery::Open {
                    format!("owner:{org}+is:issue")
                } else {
                    format!("owner:{org}+is:issue+state:open")
                };
                let endpoint = format!("search/issues?q={q}&per_page={per_page}");
                let raw = self
                    .cli
                    .run(&["api", &endpoint], "Fetching Org Issues")
                    .await?;
                parse_gh_search_issues(&raw)
            }
        }
    }

    async fn get_issue(&self, project: &str, iid: u64) -> Result<Issue> {
        let raw = self.cli.run(&[
            "issue",
            "view",
            &iid.to_string(),
            "--json",
            "number,title,state,labels,author,body,createdAt,updatedAt,closedAt,milestone,assignees,url,closedByPullRequestsReferences,issueType,parent",
            "-R",
            project,
        ],
        "Fetching Issue",)
            .await?;
        parse_gh_issue(&raw)
    }

    async fn list_epics(&self, project: &str) -> Result<Vec<EpicRef>> {
        let raw = self
            .cli
            .run(
                &[
                    "issue",
                    "list",
                    "--json",
                    "number,title,url",
                    "-R",
                    project,
                    "--state",
                    "open",
                    "--limit",
                    PARENT_CHOICES_MAX,
                ],
                "Fetching Parent Issues",
            )
            .await?;
        let parents: Vec<GhIssueParent> = serde_json::from_str(&raw)?;
        Ok(parents
            .into_iter()
            .map(|parent| EpicRef {
                id: 0,
                iid: parent.number,
                title: parent.title,
                url: parent.url,
            })
            .collect())
    }

    async fn list_issue_types(&self, project: &str) -> Result<Vec<IssueType>> {
        let names = self.repository_issue_type_names(project).await?;
        if names.is_empty() {
            return Ok(IssueType::STANDARD.to_vec());
        }
        Ok(names.into_iter().map(IssueType::Named).collect())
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
                &["issue", "delete", &iid.to_string(), "-R", project, "--yes"],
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
        let owner = project.split('/').next().unwrap_or(project);
        let repo = project.split('/').nth(1).unwrap_or(project);
        // `gh issue view --json closedByPullRequestsReferences` only exposes
        // `id`/`number`/`repository`/`url` per PR — no title or state — because
        // the CLI surfaces the raw GraphQL nodes. Pull the same relationship
        // via a single GraphQL call so we get `title` and `state` in one round
        // trip, capped to the requested page size.
        let first = page_size.clamp(1, 100);
        let query = related_prs_graphql_query(owner, repo, issue_iid, first);
        let raw = self
            .cli
            .run(
                &["api", "graphql", "-f", &format!("query={query}")],
                "Fetching Related PRs",
            )
            .await?;
        use related_prs_types::*;
        let resp: GhResponse = serde_json::from_str(&raw)?;
        let refs = resp
            .data
            .and_then(|d| d.repository)
            .and_then(|r| r.issue)
            .map(|i| i.closed_by_pull_requests_references.nodes)
            .unwrap_or_default();
        Ok(refs
            .into_iter()
            .map(|p| RelatedMrRef {
                iid: p.number,
                title: p.title,
                state: p.state.to_lowercase(),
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
        let mut args: Vec<String> = vec![
            "issue".into(),
            "create".into(),
            "-R".into(),
            project.into(),
            "--title".into(),
            title.into(),
        ];
        if !description.is_empty() {
            args.push("--body".into());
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

    // ── Issue Field Updates ──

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
        let mut args: Vec<String> = vec!["issue".into(), "edit".into(), iid_str];
        if !project.is_empty() {
            args.extend(["-R".into(), project.into()]);
        }
        let base_args_len = args.len();
        if let Some(ref title) = update.title {
            args.extend(["--title".into(), title.clone()]);
        }
        if let Some(ref desc) = update.description {
            args.extend(["--body".into(), desc.clone()]);
        }
        for label in &update.add_labels {
            args.extend(["--add-label".into(), label.clone()]);
        }
        for label in &update.remove_labels {
            args.extend(["--remove-label".into(), label.clone()]);
        }
        for a in &update.add_assignees {
            args.extend(["--add-assignee".into(), a.clone()]);
        }
        for a in &update.remove_assignees {
            args.extend(["--remove-assignee".into(), a.clone()]);
        }
        if let Some(ref milestone) = update.milestone {
            if milestone == "--" || milestone.is_empty() {
                args.push("--remove-milestone".into());
            } else {
                args.extend(["--milestone".into(), milestone.clone()]);
            }
        }
        if update.due_date.is_some()
            && update.title.is_none()
            && update.description.is_none()
            && update.add_labels.is_empty()
            && update.remove_labels.is_empty()
            && update.add_assignees.is_empty()
            && update.remove_assignees.is_empty()
            && update.milestone.is_none()
            && update.issue_type.is_none()
            && update.severity.is_none()
            && update.epic.is_none()
        {
            anyhow::bail!("GitHub issues do not support due dates");
        }
        let mut scoped_labels = Vec::new();
        if let Some(change) = &update.issue_type {
            let on_issue: Vec<&str> = update
                .current_labels
                .iter()
                .map(String::as_str)
                .filter(|label| is_type_label(label))
                .collect();
            if self.repository_has_issue_types(project).await? {
                match &change.to {
                    Some(issue_type) => args.extend(["--type".into(), issue_type.name().into()]),
                    None => args.push("--remove-type".into()),
                }
                args.extend(label_swap_args(on_issue, None));
            } else {
                scoped_labels.extend(change.to.iter().map(IssueType::label_name));
                let from = change.from.as_ref().map(IssueType::label_name);
                args.extend(label_swap_args(
                    outdated_labels(from.as_deref(), &on_issue, TYPE_LABEL_PREFIX),
                    change.to.as_ref().map(IssueType::label_name),
                ));
            }
        }
        if let Some(change) = &update.severity {
            scoped_labels.extend(change.to.map(Severity::label_name));
            let from = change.from.map(Severity::label_name);
            let on_issue: Vec<&str> = update
                .current_labels
                .iter()
                .map(String::as_str)
                .filter(|label| severity_of_label(label).is_some())
                .collect();
            args.extend(label_swap_args(
                outdated_labels(from.as_deref(), &on_issue, SEVERITY_LABEL_PREFIX),
                change.to.map(Severity::label_name),
            ));
        }
        match update.epic.as_ref().map(|change| change.to.as_ref()) {
            Some(Some(parent)) => args.extend(["--parent".into(), parent.iid.to_string()]),
            Some(None) => args.push("--remove-parent".into()),
            None => {}
        }
        if args.len() == base_args_len {
            return Ok(());
        }
        self.ensure_labels_exist(project, &scoped_labels).await?;
        let args_refs: Vec<&str> = args.iter().map(AsRef::as_ref).collect();
        self.cli.run(&args_refs, "UPDATING ISSUE").await?;
        Ok(())
    }
}

#[async_trait]
impl MrOps for GhBackend {
    /// `_per_request` is unused in the GitHub backend — `gh` uses `--limit`
    /// for the total item count, not per-page pagination.
    async fn list_mrs(
        &self,
        scope: &Scope,
        state: StateQuery,
        page_size: usize,
        _per_request: usize,
    ) -> Result<Vec<MergeRequest>> {
        match scope {
            Scope::Repository(project) => {
                let state = gh_pr_state_flag(state);
                let total = gh_max_listed_rows(scope, page_size);
                let raw = self.cli.run(&[
                    "pr",
                    "list",
                    "--json",
                    "number,title,state,labels,author,body,createdAt,updatedAt,headRefName,baseRefName,isDraft,assignees,milestone,reviewRequests,url,closingIssuesReferences",
                    "-R",
                    project,
                    "--state",
                    state,
                    "--limit",
                    &total.to_string(),
                ],
                "Fetching PRs",)
                    .await?;

                #[derive(Deserialize)]
                struct GhPr {
                    number: u64,
                    title: String,
                    state: String,
                    #[serde(default)]
                    labels: Vec<serde_json::Value>,
                    author: Option<GhLogin>,
                    body: Option<String>,
                    #[serde(rename = "createdAt")]
                    #[allow(dead_code)]
                    created_at: String,
                    #[serde(rename = "updatedAt")]
                    updated_at: String,
                    #[serde(rename = "headRefName")]
                    head_ref_name: Option<String>,
                    #[serde(rename = "baseRefName")]
                    base_ref_name: Option<String>,
                    #[serde(rename = "isDraft")]
                    is_draft: Option<bool>,
                    #[serde(default)]
                    assignees: Vec<GhLogin>,
                    milestone: Option<GhMs>,
                    #[serde(rename = "reviewRequests", default)]
                    review_requests: Vec<serde_json::Value>,
                    #[serde(default)]
                    url: Option<String>,
                    #[serde(rename = "closingIssuesReferences", default)]
                    closing_issues_references: Option<Vec<GhPrIssueRef>>,
                }
                #[derive(Deserialize)]
                struct GhPrIssueRef {
                    number: u64,
                    #[serde(default)]
                    title: Option<String>,
                    #[serde(default)]
                    state: Option<String>,
                    #[serde(default)]
                    repository: Option<GhIssueRepoRef>,
                }
                #[derive(Deserialize)]
                struct GhLogin {
                    login: String,
                }
                #[derive(Deserialize)]
                struct GhMs {
                    title: String,
                }

                let gh_prs: Vec<GhPr> = serde_json::from_str(&raw)?;
                Ok(gh_prs
                    .into_iter()
                    .map(|gp| {
                        let state = map_gh_pr_state(&gp.state).to_string();
                        let labels: Vec<String> = gp
                            .labels
                            .iter()
                            .filter_map(|v| v.get("name")?.as_str().map(String::from))
                            .collect();
                        let author = crate::domain::mr::Author {
                            username: gp.author.map(|a| a.login).unwrap_or_default(),
                        };
                        let milestone = gp
                            .milestone
                            .map(|m| crate::domain::mr::Milestone { title: m.title });
                        let assignees: Vec<crate::domain::mr::Assignee> = gp
                            .assignees
                            .into_iter()
                            .map(|a| crate::domain::mr::Assignee { username: a.login })
                            .collect();
                        let reviewers: Vec<crate::domain::mr::Reviewer> = gp
                            .review_requests
                            .iter()
                            .filter_map(requested_reviewer)
                            .collect();
                        let related_issues = gp.closing_issues_references.map(|refs| {
                            if refs.is_empty() {
                                crate::domain::mr::RelatedIssuesState::Empty
                            } else {
                                crate::domain::mr::RelatedIssuesState::Items(
                                    refs.into_iter()
                                        .map(|r| {
                                            let project_path = r.repository.map(|repo| {
                                                format!("{}/{}", repo.owner.login, repo.name)
                                            });
                                            crate::domain::mr::RelatedIssueRef {
                                                iid: r.number,
                                                title: r.title.unwrap_or_default(),
                                                state: r.state.unwrap_or_default(),
                                                project_path,
                                            }
                                        })
                                        .collect(),
                                )
                            }
                        });
                        MergeRequest {
                            iid: gp.number,
                            title: gp.title,
                            state,
                            labels,
                            updated_at: gp.updated_at,
                            author,
                            milestone,
                            assignees,
                            reviewers,
                            target_branch: gp.base_ref_name.unwrap_or_default(),
                            source_branch: gp.head_ref_name.unwrap_or_default(),
                            // GitHub has no equivalent of GitLab's diff head SHA —
                            // `gh pr merge` decides locally and the `--sha`
                            // plumbing simply ignores this at the backend.
                            sha: None,
                            draft: gp.is_draft.unwrap_or(false),
                            squash: false,
                            description: gp.body,
                            head_pipeline: None,
                            blocking_discussions_resolved: None,
                            approval: None,
                            mergeability: None,
                            check_status: None,
                            workflow: None,
                            project_path: project.to_string(),
                            web_url: gp.url,
                            related_issues,
                            stack: None,
                            stack_entries: None,
                        }
                    })
                    .collect())
            }
            Scope::Group(org) => {
                let per_page = gh_max_listed_rows(scope, page_size);
                let q = if state != StateQuery::Open {
                    format!("owner:{org}+is:pr")
                } else {
                    format!("owner:{org}+is:pr+state:open")
                };
                let endpoint = format!("search/issues?q={q}&per_page={per_page}");
                let raw = self
                    .cli
                    .run(&["api", &endpoint], "Fetching Org PRs")
                    .await?;

                #[derive(Deserialize)]
                struct GhSearchPrUser {
                    login: String,
                }
                #[derive(Deserialize)]
                struct GhSearchPrMs {
                    title: String,
                }
                #[derive(Deserialize)]
                struct GhSearchPrLabel {
                    name: String,
                }
                #[derive(Deserialize)]
                struct GhSearchPrItem {
                    number: u64,
                    title: String,
                    state: String,
                    #[serde(default)]
                    labels: Vec<GhSearchPrLabel>,
                    user: Option<GhSearchPrUser>,
                    body: Option<String>,
                    updated_at: String,
                    milestone: Option<GhSearchPrMs>,
                    #[serde(default)]
                    assignees: Vec<GhSearchPrUser>,
                    #[serde(default)]
                    draft: bool,
                    html_url: Option<String>,
                    repository_url: Option<String>,
                }
                #[derive(Deserialize)]
                struct GhSearchResponse {
                    items: Vec<GhSearchPrItem>,
                }

                let resp: GhSearchResponse = serde_json::from_str(&raw)?;
                let mrs: Vec<MergeRequest> = resp
                    .items
                    .into_iter()
                    .map(|item| {
                        let project_path = item
                            .repository_url
                            .as_deref()
                            .and_then(|url| url.strip_prefix("https://api.github.com/repos/"))
                            .map(String::from)
                            .or_else(|| {
                                item.html_url.as_deref().and_then(|url| {
                                    let parts: Vec<&str> = url.split('/').collect();
                                    if parts.len() >= 5 {
                                        Some(format!("{}/{}", parts[3], parts[4]))
                                    } else {
                                        None
                                    }
                                })
                            })
                            .unwrap_or_default();

                        let norm_state = normalize_gh_search_state(&item.state);

                        MergeRequest {
                            iid: item.number,
                            title: item.title,
                            state: norm_state,
                            labels: item.labels.into_iter().map(|l| l.name).collect(),
                            updated_at: item.updated_at,
                            author: crate::domain::mr::Author {
                                username: item.user.map(|u| u.login).unwrap_or_default(),
                            },
                            milestone: item
                                .milestone
                                .map(|m| crate::domain::mr::Milestone { title: m.title }),
                            assignees: item
                                .assignees
                                .into_iter()
                                .map(|a| crate::domain::mr::Assignee { username: a.login })
                                .collect(),
                            reviewers: vec![],
                            target_branch: String::new(),
                            source_branch: String::new(),
                            // GitHub has no equivalent of GitLab's diff head SHA.
                            sha: None,
                            draft: item.draft,
                            squash: false,
                            description: item.body,
                            head_pipeline: None,
                            blocking_discussions_resolved: None,
                            approval: None,
                            mergeability: None,
                            check_status: None,
                            workflow: None,
                            project_path,
                            web_url: item.html_url.clone(),
                            related_issues: None,
                            stack: None,
                            stack_entries: None,
                        }
                    })
                    .collect();
                Ok(mrs)
            }
        }
    }

    async fn get_mr(&self, project: &str, iid: u64) -> Result<MergeRequest> {
        let raw = self.cli.run(&[
            "pr",
            "view",
            &iid.to_string(),
            "--json",
            "number,title,state,labels,author,body,createdAt,updatedAt,headRefName,baseRefName,isDraft,assignees,milestone,url,closingIssuesReferences",
            "-R",
            project,
        ],
        "Fetching PR",)
            .await?;
        #[derive(Deserialize)]
        struct GhPr {
            number: u64,
            title: String,
            state: String,
            #[serde(default)]
            labels: Vec<serde_json::Value>,
            author: Option<GhLogin>,
            body: Option<String>,
            #[serde(rename = "createdAt")]
            #[allow(dead_code)]
            created_at: String,
            #[serde(rename = "updatedAt")]
            updated_at: String,
            #[serde(rename = "headRefName")]
            head_ref_name: Option<String>,
            #[serde(rename = "baseRefName")]
            base_ref_name: Option<String>,
            #[serde(rename = "isDraft")]
            is_draft: Option<bool>,
            #[serde(default)]
            assignees: Vec<GhLogin>,
            milestone: Option<GhMs>,
            #[serde(default)]
            url: Option<String>,
            #[serde(rename = "closingIssuesReferences", default)]
            closing_issues_references: Option<Vec<GhPrIssueRef>>,
        }
        #[derive(Deserialize)]
        struct GhPrIssueRef {
            number: u64,
            #[serde(default)]
            title: Option<String>,
            #[serde(default)]
            state: Option<String>,
            #[serde(default)]
            repository: Option<GhIssueRepoRef>,
        }
        #[derive(Deserialize)]
        struct GhLogin {
            login: String,
        }
        #[derive(Deserialize)]
        struct GhMs {
            title: String,
        }
        let gp: GhPr = serde_json::from_str(&raw)?;
        let state = map_gh_pr_state(&gp.state).to_string();
        let labels: Vec<String> = gp
            .labels
            .iter()
            .filter_map(|v| v.get("name")?.as_str().map(String::from))
            .collect();
        let author = crate::domain::mr::Author {
            username: gp.author.map(|a| a.login).unwrap_or_default(),
        };
        let milestone = gp
            .milestone
            .map(|m| crate::domain::mr::Milestone { title: m.title });
        let assignees: Vec<crate::domain::mr::Assignee> = gp
            .assignees
            .into_iter()
            .map(|a| crate::domain::mr::Assignee { username: a.login })
            .collect();
        let related_issues = gp.closing_issues_references.map(|refs| {
            if refs.is_empty() {
                crate::domain::mr::RelatedIssuesState::Empty
            } else {
                crate::domain::mr::RelatedIssuesState::Items(
                    refs.into_iter()
                        .map(|r| {
                            let project_path = r
                                .repository
                                .map(|repo| format!("{}/{}", repo.owner.login, repo.name));
                            crate::domain::mr::RelatedIssueRef {
                                iid: r.number,
                                title: r.title.unwrap_or_default(),
                                state: r.state.unwrap_or_default(),
                                project_path,
                            }
                        })
                        .collect(),
                )
            }
        });
        Ok(MergeRequest {
            iid: gp.number,
            title: gp.title,
            state,
            labels,
            updated_at: gp.updated_at,
            author,
            milestone,
            assignees,
            // Deliberately left empty: get_mr has no UI caller, so fetching
            // reviewRequests here would cost a request for no benefit.
            reviewers: vec![],
            target_branch: gp.base_ref_name.unwrap_or_default(),
            source_branch: gp.head_ref_name.unwrap_or_default(),
            // GitHub has no equivalent of GitLab's diff head SHA.
            sha: None,
            draft: gp.is_draft.unwrap_or(false),
            squash: false,
            description: gp.body,
            head_pipeline: None,
            blocking_discussions_resolved: None,
            approval: None,
            mergeability: None,
            check_status: None,
            workflow: None,
            project_path: String::new(),
            web_url: gp.url,
            related_issues,
            stack: None,
            stack_entries: None,
        })
    }

    async fn get_pr_stack(
        &self,
        project: &str,
        pr_number: u64,
    ) -> Result<Option<crate::domain::mr::PrStack>> {
        let owner = project.split('/').next().unwrap_or(project);
        let repo = project.split('/').nth(1).unwrap_or(project);
        let query = pr_stack_entries_graphql_query(owner, repo, pr_number, 50);
        let raw = self
            .cli
            .run(
                &["api", "graphql", "-f", &format!("query={query}")],
                "Fetching PR Stack",
            )
            .await?;
        parse_pr_stack_entries_response(&raw)
    }

    async fn list_pr_stack_summaries(
        &self,
        project: &str,
        pr_numbers: &[u64],
    ) -> Result<HashMap<u64, crate::domain::mr::StackInfo>> {
        if pr_numbers.is_empty() {
            return Ok(HashMap::new());
        }
        let owner = project.split('/').next().unwrap_or(project);
        let repo = project.split('/').nth(1).unwrap_or(project);
        let query = pr_stack_graphql_query(owner, repo, pr_numbers);
        let raw = self
            .cli
            .run(
                &["api", "graphql", "-f", &format!("query={query}")],
                "Fetching PR Stacks",
            )
            .await?;
        Ok(parse_pr_stacks_response(&raw))
    }

    /// `gh pr merge` cannot merge a stacked PR: GitHub refuses stacks on the
    /// GraphQL mutation it calls, and the asynchronous merge endpoint is the
    /// only one that accepts them.
    async fn merge_pr_stack(
        &self,
        project: &str,
        pr_number: u64,
        method: crate::domain::mr::MergeMethod,
    ) -> Result<()> {
        let endpoint = format!("repos/{project}/pulls/{pr_number}/merge-async");
        let body = serde_json::json!({ "merge_method": method.as_api_str() }).to_string();
        let raw = self
            .cli
            .raw_api(&endpoint, "PUT", Some(&body), "Merging PR Stack")
            .await?;
        let mut progress = parse_async_merge_result(&raw)?;
        let mut polls = 0;
        while let AsyncMergeProgress::Pending { uuid } = progress {
            if polls == ASYNC_MERGE_MAX_POLLS {
                anyhow::bail!(
                    "GitHub is still merging PR #{pr_number} after {} seconds; check it on GitHub",
                    ASYNC_MERGE_POLL_INTERVAL.as_secs() * u64::from(ASYNC_MERGE_MAX_POLLS)
                );
            }
            polls += 1;
            tokio::time::sleep(ASYNC_MERGE_POLL_INTERVAL).await;
            let raw = self
                .cli
                .raw_api(
                    &format!("{endpoint}/{uuid}"),
                    "GET",
                    None,
                    "Checking PR Stack Merge",
                )
                .await?;
            progress = parse_async_merge_result(&raw)?;
        }
        Ok(())
    }

    async fn get_mr_diff(&self, project: &str, iid: u64) -> Result<String> {
        match self
            .cli
            .run_capped(
                &["pr", "diff", &iid.to_string(), "-R", project],
                "Fetching PR Diff",
                MR_DIFF_MAX_BYTES,
            )
            .await
        {
            Err(err) if is_pr_diff_too_large(&err) => self.diff_pr_locally(project, iid).await,
            Err(err) => Err(err),
            Ok(diff) => {
                ensure_complete_diff(diff.is_truncated, &format!("PR #{iid}"))?;
                Ok(String::from_utf8(diff.bytes)?)
            }
        }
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
                head_ref: &pr_head_ref(iid),
                subject: &format!("PR #{iid} since your last review"),
                fetch_label: "Fetching PR Commits",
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
                head_ref: &pr_head_ref(iid),
                subject: &format!("PR #{iid}"),
                fetch_label: "Fetching PR Commits",
                diff_label: "Diffing Whole PR",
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
        #[derive(Deserialize)]
        struct GhPrHead {
            head: GhCommitRef,
        }
        #[derive(Deserialize)]
        struct GhCommitRef {
            sha: String,
        }
        let raw = self
            .cli
            .raw_api(
                &format!("/repos/{project}/pulls/{iid}"),
                "GET",
                None,
                "Fetching PR Head Commit",
            )
            .await?;
        let head = serde_json::from_str::<GhPrHead>(&raw)
            .with_context(|| format!("parsing the head commit of PR #{iid}"))?
            .head
            .sha;
        super::local_git::check_out_detached_worktree(
            self.cli.tx(),
            checkout,
            project,
            &pr_head_ref(iid),
            &head,
            worktree,
        )
        .await
    }

    async fn close_mr(&self, project: &str, iid: u64) -> Result<()> {
        self.cli
            .run(
                &["pr", "close", &iid.to_string(), "-R", project],
                "CLOSING PR",
            )
            .await?;
        Ok(())
    }

    async fn reopen_mr(&self, project: &str, iid: u64) -> Result<()> {
        self.cli
            .run(
                &["pr", "reopen", &iid.to_string(), "-R", project],
                "REOPENING PR",
            )
            .await?;
        Ok(())
    }

    async fn delete_mr(&self, _project: &str, _iid: u64) -> Result<()> {
        anyhow::bail!("GitHub does not support deleting pull requests")
    }

    async fn approve_mr(&self, project: &str, iid: u64) -> Result<()> {
        self.cli
            .run(
                &["pr", "review", &iid.to_string(), "--approve", "-R", project],
                "APPROVING PR",
            )
            .await?;
        Ok(())
    }

    async fn revoke_mr(&self, _project: &str, _iid: u64) -> Result<()> {
        // `gh pr review` has no revoke flag. The only path is the review
        // dismissal API, which needs a review-ID lookup and write permission,
        // so it is deliberately out of scope.
        anyhow::bail!("Revoking approval isn't supported on GitHub")
    }

    async fn list_mr_related_issues(
        &self,
        project: &str,
        mr_iid: u64,
        page_size: usize,
    ) -> Result<Vec<crate::domain::mr::RelatedIssueRef>> {
        let owner = project.split('/').next().unwrap_or(project);
        let repo = project.split('/').nth(1).unwrap_or(project);
        let first = page_size.clamp(1, 100);
        let query = related_issues_graphql_query(owner, repo, mr_iid, first);
        let raw = self
            .cli
            .run(
                &["api", "graphql", "-f", &format!("query={query}")],
                "Fetching Related Issues",
            )
            .await?;
        use related_issues_types::*;
        let resp: GhResponse = serde_json::from_str(&raw)?;
        let refs = resp
            .data
            .and_then(|d| d.repository)
            .and_then(|r| r.pull_request)
            .map(|pr| pr.closing_issues_references.nodes)
            .unwrap_or_default();
        Ok(refs
            .into_iter()
            .map(|i| crate::domain::mr::RelatedIssueRef {
                iid: i.number,
                title: i.title,
                state: i.state.to_lowercase(),
                project_path: Some(project.to_string()),
            })
            .collect())
    }

    async fn rebase_mr(&self, project: &str, iid: u64) -> Result<()> {
        self.cli
            .run(
                &[
                    "pr",
                    "update-branch",
                    &iid.to_string(),
                    "-R",
                    project,
                    "--rebase",
                ],
                "REBASING PR",
            )
            .await?;
        Ok(())
    }

    async fn list_mr_state(&self, project: &str, iids: &[u64]) -> Result<MrStateMap> {
        if iids.is_empty() {
            return Ok(HashMap::new());
        }
        let owner = project.split('/').next().unwrap_or(project);
        let repo = project.split('/').nth(1).unwrap_or(project);
        let me = self.current_user().await.map(str::to_string);

        let queries = pr_state_queries(owner, repo, iids);
        let mut slots: Vec<Option<Result<MrStateMap>>> = (0..queries.len()).map(|_| None).collect();
        let mut batches = tokio::task::JoinSet::new();
        for (index, query) in queries.into_iter().enumerate() {
            let backend = self.clone();
            let query = format!("query={query}");
            let me = me.clone();
            batches.spawn(async move {
                let state = backend
                    .cli
                    .run_keeping_failed_stdout(
                        &["api", "graphql", "-f", &query],
                        "Fetching PR State",
                        has_graphql_data,
                    )
                    .await
                    .and_then(|raw| parse_pr_state_response(&raw, me.as_deref()));
                (index, state)
            });
        }

        let mut join_failure = None;
        while let Some(joined) = batches.join_next().await {
            match joined {
                Ok((index, state)) => slots[index] = Some(state),
                // A panicked task never reports its index: it leaves its slot
                // empty.
                Err(e) => join_failure = Some(e.to_string()),
            }
        }
        let results = slots
            .into_iter()
            .enumerate()
            .map(|(index, slot)| {
                let state = slot.unwrap_or_else(|| {
                    let cause = join_failure.as_deref().unwrap_or("task did not complete");
                    Err(anyhow::anyhow!(
                        "PR state batch {} failed: {cause}",
                        index + 1
                    ))
                });
                (index, state)
            })
            .collect();
        // A failed batch only leaves its own PRs without state.
        merge_tolerating_partial_failure(results)
    }

    async fn merge_mr(
        &self,
        project: &str,
        iid: u64,
        options: &super::MergeOptions<'_>,
    ) -> Result<()> {
        // GitHub's `gh pr merge` has no `--sha` equivalent — the CLI works
        // off the PR's HEAD ref rather than a specific commit SHA. Ignore it.
        // GitHub has no project-wide forced squash either.
        let super::MergeOptions {
            method,
            delete_branch,
            auto_merge,
            sha: _,
            squashes_every_merge: _,
        } = *options;
        let args = Self::merge_args(project, iid, method, delete_branch, auto_merge);
        let args_refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        self.cli.run(&args_refs, "MERGING PR").await?;
        Ok(())
    }

    async fn list_merge_methods(&self, project: &str) -> Result<MergeMethods> {
        let raw = self
            .cli
            .run(
                &[
                    "repo",
                    "view",
                    "--json",
                    "mergeCommitAllowed,squashMergeAllowed,rebaseMergeAllowed,viewerDefaultMergeMethod",
                    "--",
                    project,
                ],
                "Reading Merge Settings",
            )
            .await?;
        parse_repo_merge_methods(&raw)
    }

    async fn toggle_mr_draft(&self, project: &str, iid: u64, is_draft: bool) -> Result<()> {
        if is_draft {
            self.cli
                .run(
                    &["pr", "ready", &iid.to_string(), "--undo", "-R", project],
                    "MARKING PR DRAFT",
                )
                .await?;
        } else {
            self.cli
                .run(
                    &["pr", "ready", &iid.to_string(), "-R", project],
                    "MARKING PR READY",
                )
                .await?;
        }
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
            source_on_forge,
        } = *mr;
        let mut args: Vec<String> = vec![
            "pr".into(),
            "create".into(),
            "-R".into(),
            project.into(),
            "--title".into(),
            title.into(),
        ];
        if !source_branch.is_empty() {
            args.push("--head".into());
            if source_on_forge {
                args.push(source_branch.into());
            } else {
                let local_project =
                    crate::git_helpers::remote_project_path("origin").unwrap_or_default();
                args.push(qualify_head_ref(&local_project, project, source_branch));
            }
        }
        if !target_branch.is_empty() {
            args.push("--base".into());
            args.push(target_branch.into());
        }
        let body = if let Some(iid) = issue_iid {
            if description.is_empty() {
                format!("Closes #{iid}")
            } else if !description.contains("Closes #") {
                format!("{description}\n\nCloses #{iid}")
            } else {
                description.to_string()
            }
        } else {
            description.to_string()
        };
        if !body.is_empty() {
            args.push("--body".into());
            args.push(body);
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
        let args_refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        self.cli.run(&args_refs, "CREATING PR").await?;
        Ok(())
    }

    // ── PR Field Updates ──

    async fn update_mr(&self, project: &str, iid: u64, update: &super::MrUpdate) -> Result<()> {
        if update.is_empty() {
            return Ok(());
        }
        let iid_str = iid.to_string();
        let mut args: Vec<String> = vec!["pr".into(), "edit".into(), iid_str];
        if !project.is_empty() {
            args.extend(["-R".into(), project.into()]);
        }
        if let Some(ref title) = update.title {
            args.extend(["--title".into(), title.clone()]);
        }
        if let Some(ref desc) = update.description {
            args.extend(["--body".into(), desc.clone()]);
        }
        for label in &update.add_labels {
            args.extend(["--add-label".into(), label.clone()]);
        }
        for label in &update.remove_labels {
            args.extend(["--remove-label".into(), label.clone()]);
        }
        for a in &update.add_assignees {
            args.extend(["--add-assignee".into(), a.clone()]);
        }
        for a in &update.remove_assignees {
            args.extend(["--remove-assignee".into(), a.clone()]);
        }
        for r in &update.add_reviewers {
            args.extend(["--add-reviewer".into(), r.clone()]);
        }
        for r in &update.remove_reviewers {
            args.extend(["--remove-reviewer".into(), r.clone()]);
        }
        if let Some(ref milestone) = update.milestone {
            if milestone == "--" || milestone.is_empty() {
                args.push("--remove-milestone".into());
            } else {
                args.extend(["--milestone".into(), milestone.clone()]);
            }
        }
        if let Some(ref target_branch) = update.target_branch {
            args.extend(["--base".into(), target_branch.clone()]);
        }
        if let Some(draft) = update.draft {
            if draft {
                args.push("--draft".into());
            } else {
                args.push("--ready-for-review".into());
            }
        }
        let args_refs: Vec<&str> = args.iter().map(AsRef::as_ref).collect();
        self.cli.run(&args_refs, "UPDATING PR").await?;
        Ok(())
    }
}

#[async_trait]
impl ReviewOps for GhBackend {
    async fn find_reviewed_range(&self, project: &str, iid: u64) -> Result<Option<ReviewedRange>> {
        let number = iid.to_string();
        let args = [
            "pr",
            "view",
            number.as_str(),
            "-R",
            project,
            "--json",
            "reviews,headRefOid,baseRefOid",
        ];
        let (viewer, raw) = tokio::join!(
            self.current_user(),
            self.cli.run(&args, "Fetching PR Reviews")
        );
        let raw = raw?;
        let viewer = viewer.ok_or_else(|| {
            anyhow::anyhow!("could not read your GitHub login from `gh api user`")
        })?;
        let pr: GhPrReviewedCommits = serde_json::from_str(&raw)
            .with_context(|| format!("parsing the reviews of PR #{iid}"))?;
        Ok(viewer_reviewed_range(viewer, pr))
    }

    async fn list_mr_notes(&self, project: &str, mr_iid: u64) -> Result<Vec<DiscussionNote>> {
        let endpoint = format!("/repos/{project}/pulls/{mr_iid}/comments?per_page=100");
        let owner = project.split('/').next().unwrap_or(project);
        let repo = project.split('/').nth(1).unwrap_or(project);
        let query_arg = format!(
            "query={}",
            review_thread_resolution_graphql_query(owner, repo, mr_iid)
        );
        let comments_args = ["api", "--paginate", endpoint.as_str()];
        let graphql_args = ["api", "graphql", "--paginate", "-f", query_arg.as_str()];
        let iid = mr_iid.to_string();
        let conversation_args = [
            "pr",
            "view",
            iid.as_str(),
            "-R",
            project,
            "--json",
            "comments,reviews",
        ];
        let (raw_comments, raw_threads, raw_conversation) = tokio::try_join!(
            self.cli.run(&comments_args, "Fetching MR Notes"),
            self.cli.run(&graphql_args, "Fetching Review Threads"),
            self.cli.run(&conversation_args, "Fetching PR Conversation"),
        )?;
        let resolution = parse_review_thread_resolution(&raw_threads)?;
        let mut notes = parse_pr_review_comments(&raw_comments, &resolution)?;
        notes.extend(parse_pr_conversation(&raw_conversation)?);
        Ok(notes)
    }

    async fn list_viewed_files(
        &self,
        project: &str,
        iid: u64,
    ) -> Result<crate::domain::viewed_files::PrViewedFiles> {
        let owner = project.split('/').next().unwrap_or(project);
        let repo = project.split('/').nth(1).unwrap_or(project);
        let query = format!("query={VIEWED_FILES_QUERY}");
        let owner = format!("owner={owner}");
        let name = format!("name={repo}");
        let number = format!("number={iid}");
        let args = [
            "api",
            "graphql",
            "--paginate",
            "-f",
            &query,
            "-f",
            &owner,
            "-f",
            &name,
            "-F",
            &number,
        ];
        parse_viewed_files(&self.cli.run(&args, "Fetching Viewed Files").await?)
    }

    /// A failed reply that still carries `data` is read too: aliased
    /// mutations run independently, so some of them may have been applied.
    async fn set_files_viewed(
        &self,
        pull_request_id: &str,
        changes: &[(String, bool)],
    ) -> Result<Vec<crate::domain::viewed_files::RejectedViewedPath>> {
        let query = format!("query={}", set_files_viewed_mutation(changes));
        let pr = format!("pr={pull_request_id}");
        let paths: Vec<String> = changes
            .iter()
            .enumerate()
            .map(|(i, (path, _))| format!("p{i}={path}"))
            .collect();
        let mut args = vec!["api", "graphql", "-f", &query, "-f", &pr];
        for path in &paths {
            args.extend(["-f", path.as_str()]);
        }
        let raw = self
            .cli
            .run_keeping_failed_stdout(&args, "Syncing Viewed Files", has_graphql_data)
            .await?;
        rejected_viewed_paths(&raw, changes)
    }

    async fn submit_review(
        &self,
        project: &str,
        iid: u64,
        event: ReviewEvent,
        body: &str,
        comments: &[DraftComment],
    ) -> Result<()> {
        let payload = github_review_payload(event, body, comments).to_string();
        self.cli
            .raw_api(
                &format!("/repos/{project}/pulls/{iid}/reviews"),
                "POST",
                Some(&payload),
                "SUBMITTING REVIEW",
            )
            .await?;
        Ok(())
    }

    async fn reply_to_thread(
        &self,
        project: &str,
        iid: u64,
        thread_id: &str,
        body: &str,
    ) -> Result<()> {
        let Some(root_comment_id) = review_comment_thread_root(thread_id) else {
            anyhow::bail!(
                "cannot reply to thread '{thread_id}': GitHub takes replies only in review comment threads, not to a conversation comment or a review summary"
            );
        };
        let payload = serde_json::json!({ "body": body, "in_reply_to": root_comment_id });
        self.cli
            .raw_api(
                &format!("/repos/{project}/pulls/{iid}/comments"),
                "POST",
                Some(&payload.to_string()),
                "REPLYING TO THREAD",
            )
            .await?;
        Ok(())
    }

    async fn set_thread_resolved(
        &self,
        _project: &str,
        _iid: u64,
        thread_id: &str,
        _resolved: bool,
    ) -> Result<()> {
        if review_comment_thread_root(thread_id).is_none() {
            anyhow::bail!(
                "cannot resolve thread '{thread_id}': a conversation comment or review summary has no resolved state on GitHub"
            );
        }
        // Only the GraphQL `resolveReviewThread` mutation resolves a thread,
        // and it takes the thread's node id, which the REST comment listing
        // this backend reads does not carry.
        anyhow::bail!("Resolving review threads isn't supported on GitHub")
    }

    async fn edit_comment(
        &self,
        project: &str,
        _mr_iid: u64,
        comment: &DiscussionNote,
        body: &str,
    ) -> Result<()> {
        let endpoint = github_comment_endpoint(project, comment)?;
        let payload = serde_json::json!({ "body": body }).to_string();
        self.cli
            .raw_api(&endpoint, "PATCH", Some(&payload), "Editing Comment")
            .await
            .map(|_| ())
    }

    async fn delete_comment(
        &self,
        project: &str,
        _mr_iid: u64,
        comment: &DiscussionNote,
    ) -> Result<()> {
        let endpoint = github_comment_endpoint(project, comment)?;
        self.cli
            .raw_api(&endpoint, "DELETE", None, "Deleting Comment")
            .await
            .map(|_| ())
    }
}

#[async_trait]
impl CiOps for GhBackend {
    /// `_per_request` is unused in the GitHub backend — `gh api repos/{owner}/{repo}/actions/runs`
    /// uses `per_page` for pagination.
    async fn list_pipelines(
        &self,
        scope: &Scope,
        page_size: usize,
        _per_request: usize,
    ) -> Result<Vec<Pipeline>> {
        match scope {
            Scope::Repository(project) => {
                let mut runs = Vec::new();
                let limit = page_size.max(1);
                let per_page = limit.min(100);
                let mut page = 1;
                while runs.len() < limit {
                    let endpoint =
                        format!("repos/{project}/actions/runs?per_page={per_page}&page={page}");
                    let Ok(raw) = self.cli.run(&["api", &endpoint], "Fetching Actions").await
                    else {
                        break;
                    };
                    let fetched = parse_github_actions_runs(&raw)?;
                    if fetched.is_empty() {
                        break;
                    }
                    let count = fetched.len();
                    for mut run in fetched {
                        if run.project_path.is_empty() {
                            run.project_path = project.to_string();
                        }
                        runs.push(run);
                    }
                    if count < per_page {
                        break;
                    }
                    page += 1;
                }
                runs.truncate(limit);
                Ok(runs)
            }
            Scope::Group(org) => {
                let repos_raw = match self
                    .cli
                    .run(
                        &[
                            "api",
                            &format!("orgs/{org}/repos?per_page=100"),
                            "--jq",
                            ".[].full_name",
                        ],
                        "Fetching Org Repos",
                    )
                    .await
                {
                    Ok(raw) => raw,
                    Err(_) => {
                        self.cli
                            .run(
                                &[
                                    "api",
                                    &format!("users/{org}/repos?per_page=100"),
                                    "--jq",
                                    ".[].full_name",
                                ],
                                "Fetching User Repos",
                            )
                            .await?
                    }
                };
                let repos: Vec<String> = repos_raw
                    .lines()
                    .map(|l| l.trim().to_string())
                    .filter(|l| !l.is_empty())
                    .collect();

                let mut all_pipelines: Vec<Pipeline> = Vec::new();
                for repo in repos {
                    let endpoint = format!("repos/{repo}/actions/runs?per_page=10");
                    if let Ok(raw) = self.cli.run(&["api", &endpoint], "Fetching Actions").await
                        && let Ok(mut runs) = parse_github_actions_runs(&raw)
                    {
                        for run in runs.iter_mut() {
                            run.project_path = repo.clone();
                        }
                        all_pipelines.extend(runs);
                    }
                }
                all_pipelines.sort_by(|a, b| b.created_at().cmp(&a.created_at()));
                all_pipelines.truncate(page_size * 10);
                Ok(all_pipelines)
            }
        }
    }

    /// `gh run list` lists newest first. Pull-request runs carry the head
    /// branch too, so one query covers them.
    async fn find_branch_pipeline_id(&self, project: &str, branch: &str) -> Result<Option<u64>> {
        #[derive(Deserialize)]
        struct ListedRun {
            #[serde(rename = "databaseId")]
            id: u64,
        }
        let raw = self
            .cli
            .run(
                &[
                    "run",
                    "list",
                    "-R",
                    project,
                    "--branch",
                    branch,
                    "--limit",
                    "1",
                    "--json",
                    "databaseId",
                ],
                "Finding Branch Run",
            )
            .await?;
        let runs: Vec<ListedRun> =
            serde_json::from_str(raw.trim()).context("parsing `gh run list` output")?;
        Ok(runs.first().map(|run| run.id))
    }

    async fn get_pipeline_status(&self, project: &str, pipeline_id: u64) -> Result<String> {
        #[derive(Deserialize)]
        struct RunStatus {
            status: String,
            #[serde(default)]
            conclusion: Option<String>,
        }
        let endpoint = format!("repos/{project}/actions/runs/{pipeline_id}");
        let raw = self
            .cli
            .raw_api(&endpoint, "GET", None, "Fetching Run Status")
            .await?;
        let run: RunStatus =
            serde_json::from_str(raw.trim()).context("parsing the workflow run status")?;
        Ok(github_run_status(&run.status, run.conclusion.as_deref()).to_string())
    }

    async fn list_pipeline_jobs(
        &self,
        project: &str,
        pipeline_id: u64,
        _page_size: usize,
    ) -> Result<Vec<Job>> {
        let raw = self
            .cli
            .run(
                &[
                    "run",
                    "view",
                    &pipeline_id.to_string(),
                    "--json",
                    "jobs",
                    "--jq",
                    ".jobs",
                    "-R",
                    project,
                ],
                "Fetching Jobs",
            )
            .await?;

        #[derive(Deserialize)]
        struct GhJob {
            #[serde(rename = "databaseId")]
            id: u64,
            name: String,
            status: String,
            conclusion: Option<String>,
            #[serde(rename = "runnerName")]
            runner_name: Option<String>,
            #[serde(rename = "startedAt")]
            started_at: Option<String>,
            #[serde(rename = "completedAt")]
            completed_at: Option<String>,
            #[serde(default, deserialize_with = "deserialize_needs")]
            needs: Vec<String>,
            #[serde(default)]
            steps: Vec<GhStep>,
            #[serde(default)]
            url: Option<String>,
        }

        #[derive(Deserialize)]
        struct GhStep {
            name: String,
            conclusion: Option<String>,
        }

        let jobs: Vec<GhJob> = serde_json::from_str(&raw)?;
        let all_jobs: Vec<Job> = jobs
            .into_iter()
            .map(|j| {
                let status = github_run_status(&j.status, j.conclusion.as_deref()).to_string();
                let duration = match (&j.started_at, &j.completed_at) {
                    (Some(start), Some(end)) => chrono_duration(start, end),
                    _ => None,
                };
                let failure_reason = (status == "failed")
                    .then(|| {
                        github_job_failure_reason(
                            j.conclusion.as_deref(),
                            j.steps
                                .iter()
                                .map(|step| (step.name.as_str(), step.conclusion.as_deref())),
                        )
                    })
                    .flatten();
                Job {
                    id: j.id,
                    status,
                    // GitHub jobs form a dependency graph, not GitLab-style
                    // sequential stages. Keep this empty so stage grouping
                    // cannot imply semantics that do not exist.
                    stage: String::new(),
                    name: j.name,
                    api_name: String::new(),
                    matrix: None,
                    duration_seconds: duration,
                    runner: j.runner_name,
                    needs: j.needs,
                    web_url: j.url,
                    queued_seconds: None,
                    failure_reason,
                    artifact_file_types: Vec::new(),
                    commit: None,
                }
            })
            .collect();
        Ok(crate::domain::pipelines::process_pipeline_jobs(all_jobs))
    }

    async fn get_job_trace(&self, project: &str, job_id: u64) -> Result<JobTrace> {
        let log = self
            .cli
            .run_capped(
                &[
                    "run",
                    "view",
                    "--job",
                    &job_id.to_string(),
                    "--log",
                    "-R",
                    project,
                ],
                "Fetching Job Log",
                JOB_TRACE_MAX_BYTES,
            )
            .await?;
        Ok(JobTrace::from_read(&log.bytes, log.is_truncated))
    }

    /// `gh run view --log` only serves the log of a completed job, and a
    /// re-run gets a new job id, so a log read once never gains anything.
    async fn get_job_trace_since(
        &self,
        _project: &str,
        _job_id: u64,
        cursor: &TraceCursor,
    ) -> Result<TraceUpdate> {
        Ok(cursor.append_update(Vec::new(), false))
    }

    async fn retry_pipeline(&self, project: &str, pipeline_id: u64) -> Result<()> {
        self.cli
            .run(
                &["run", "rerun", &pipeline_id.to_string(), "-R", project],
                "Retrying Action",
            )
            .await?;
        Ok(())
    }

    async fn retry_failed_jobs(&self, project: &str, pipeline_id: u64) -> Result<()> {
        self.cli
            .run(
                &[
                    "run",
                    "rerun",
                    &pipeline_id.to_string(),
                    "--failed",
                    "-R",
                    project,
                ],
                "Retrying Failed Jobs",
            )
            .await?;
        Ok(())
    }

    async fn cancel_pipeline(&self, project: &str, pipeline_id: u64) -> Result<()> {
        self.cli
            .run(
                &["run", "cancel", &pipeline_id.to_string(), "-R", project],
                "Cancelling Action",
            )
            .await?;
        Ok(())
    }

    async fn retry_job(&self, project: &str, job_id: u64) -> Result<()> {
        self.cli
            .run(
                &["run", "rerun", "--job", &job_id.to_string(), "-R", project],
                "Retrying Job",
            )
            .await?;
        Ok(())
    }

    async fn cancel_job(&self, _project: &str, _job_id: u64) -> Result<()> {
        Err(anyhow::anyhow!(
            "Cancelling a single job is not supported on GitHub"
        ))
    }

    async fn start_job(&self, _project: &str, _job_id: u64) -> Result<()> {
        Err(anyhow::anyhow!(
            "Starting manual jobs is not supported on GitHub"
        ))
    }

    async fn run_pipeline(
        &self,
        project: &str,
        branch: &str,
        _mr: bool,
        variables: &[(String, String)],
        inputs: &[(String, String)],
        workflow_file: &str,
    ) -> Result<()> {
        let mut args: Vec<String> = Vec::new();
        if !workflow_file.is_empty() {
            args.push(workflow_file.into());
        }
        args.push("-R".into());
        args.push(project.into());
        if !branch.is_empty() {
            args.push("-r".into());
            args.push(branch.into());
        }
        for (k, v) in variables {
            args.push("-f".into());
            args.push(format!("{k}={v}"));
        }
        for (k, v) in inputs {
            args.push("-f".into());
            args.push(format!("{k}={v}"));
        }
        let mut cmd: Vec<String> = vec!["workflow".into(), "run".into()];
        cmd.extend(args);
        let cmd_refs: Vec<&str> = cmd.iter().map(|s| s.as_str()).collect();
        self.cli.run(&cmd_refs, "RUNNING WORKFLOW").await?;
        Ok(())
    }

    async fn download_artifact(
        &self,
        project: &str,
        _ref_name: &str,
        job_name: &str,
    ) -> Result<()> {
        self.cli
            .run(
                &["run", "download", "-R", project, "-n", job_name],
                "DOWNLOADING ARTIFACT",
            )
            .await?;
        Ok(())
    }
}

#[async_trait]
impl RunnerOps for GhBackend {
    async fn list_runners(&self, scope: &Scope, page_size: usize) -> Result<Vec<Runner>> {
        let project = match scope {
            Scope::Repository(p) => p,
            Scope::Group(_) => {
                return Err(anyhow::anyhow!("Org-level runners not supported on GitHub"));
            }
        };
        let endpoint = format!("/repos/{project}/actions/runners?per_page={page_size}");
        let raw = self
            .cli
            .raw_api(&endpoint, "GET", None, "Fetching Runners")
            .await?;
        #[derive(Deserialize)]
        struct GhRunners {
            runners: Vec<GhRunner>,
        }
        #[derive(Deserialize)]
        struct GhRunner {
            id: u64,
            name: String,
            status: String,
            #[serde(default)]
            labels: Vec<GhRunnerLabel>,
        }
        #[derive(Deserialize)]
        struct GhRunnerLabel {
            name: String,
        }
        let res: GhRunners = serde_json::from_str(&raw)?;
        Ok(res
            .runners
            .into_iter()
            .map(|r| Runner {
                id: r.id,
                description: Some(r.name),
                status: r.status,
                active: true,
                tags: r.labels.into_iter().map(|label| label.name).collect(),
                web_url: Some(github_runner_url(project, r.id)),
                ..Runner::default()
            })
            .collect())
    }

    async fn pause_runner(&self, _scope: &Scope, _runner_id: u64) -> Result<()> {
        anyhow::bail!("Runner management (pause/resume/edit) is not supported for GitHub runners")
    }

    async fn resume_runner(&self, _scope: &Scope, _runner_id: u64) -> Result<()> {
        anyhow::bail!("Runner management (pause/resume/edit) is not supported for GitHub runners")
    }

    async fn update_runner_description(
        &self,
        _scope: &Scope,
        _runner_id: u64,
        _description: &str,
    ) -> Result<()> {
        anyhow::bail!("Runner management (pause/resume/edit) is not supported for GitHub runners")
    }
}

#[async_trait]
impl ReleaseOps for GhBackend {
    async fn list_releases(&self, scope: &Scope, page_size: usize) -> Result<Vec<Release>> {
        let project = match scope {
            Scope::Repository(p) => p,
            Scope::Group(_) => {
                return Err(anyhow::anyhow!(
                    "Org-level releases not supported on GitHub"
                ));
            }
        };
        let raw = self
            .cli
            .run(
                &[
                    "api",
                    &format!("repos/{project}/releases?per_page={page_size}"),
                ],
                "Fetching Releases",
            )
            .await?;

        #[derive(Deserialize)]
        struct GhRel {
            name: Option<String>,
            tag_name: String,
            published_at: Option<String>,
            created_at: Option<String>,
            body: Option<String>,
            author: Option<GhAuthor>,
        }
        #[derive(Deserialize)]
        struct GhAuthor {
            login: String,
        }

        let rels: Vec<GhRel> = serde_json::from_str(&raw)?;
        Ok(rels
            .into_iter()
            .map(|r| Release {
                name: r.name.unwrap_or_else(|| r.tag_name.clone()),
                tag_name: r.tag_name,
                released_at: r
                    .published_at
                    .as_deref()
                    .map(|s| s.chars().take(10).collect::<String>())
                    .unwrap_or_else(|| {
                        r.created_at
                            .as_deref()
                            .map(|s| s.chars().take(10).collect::<String>())
                            .unwrap_or_default()
                    }),
                description: r.body,
                author_name: r.author.map(|a| a.login),
                commit_id: None,
                commit_title: None,
                assets_link: None,
                project_path: project.clone(),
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
                    "-t",
                    name,
                    "-n",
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
                    "edit",
                    tag_name,
                    "-R",
                    project,
                    "-t",
                    name,
                    "-n",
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

#[async_trait]
impl MilestoneOps for GhBackend {
    async fn list_milestones(&self, scope: &Scope, page_size: usize) -> Result<Vec<Milestone>> {
        let project = match scope {
            Scope::Repository(p) => p,
            Scope::Group(_) => {
                return Err(anyhow::anyhow!(
                    "Org-level milestones not supported on GitHub"
                ));
            }
        };
        let endpoint = format!("/repos/{project}/milestones?state=all&per_page={page_size}");
        let raw = self
            .cli
            .raw_api(&endpoint, "GET", None, "Fetching Milestones")
            .await?;
        #[derive(Deserialize, Default)]
        struct GhMs {
            #[serde(default)]
            id: u64,
            #[serde(default)]
            number: u64,
            #[serde(default)]
            title: String,
            description: Option<String>,
            #[serde(default)]
            state: String,
            due_on: Option<String>,
            #[serde(default)]
            created_at: String,
        }
        let milestones: Vec<GhMs> = serde_json::from_str(&raw)?;
        Ok(milestones
            .into_iter()
            .map(|m| {
                let state = if m.state == "open" {
                    "active"
                } else {
                    "closed"
                }
                .to_string();
                let due_date = m
                    .due_on
                    .as_deref()
                    .map(|s| s.chars().take(10).collect::<String>());
                Milestone {
                    id: m.id,
                    iid: m.number,
                    title: m.title,
                    description: m.description,
                    state,
                    start_date: None,
                    due_date,
                    created_at: m.created_at,
                    project_path: project.to_string(),
                    web_url: None,
                    group_milestone: false,
                }
            })
            .collect())
    }

    async fn list_milestone_issues(
        &self,
        project: &str,
        milestone_iid: u64,
        _milestone_title: &str,
        page_size: usize,
    ) -> Result<Vec<Issue>> {
        let total = page_size * 10;
        let raw = self.cli.run(&[
            "issue",
            "list",
            "--json",
            "number,title,state,labels,author,body,createdAt,updatedAt,closedAt,milestone,assignees,url",
            "-R",
            project,
            "--milestone",
            &milestone_iid.to_string(),
            "--state",
            "all",
            "--limit",
            &total.to_string(),
        ],
        "Fetching Milestone Issues",)
            .await?;
        parse_gh_issues(&raw)
    }

    async fn create_milestone(
        &self,
        project: &str,
        title: &str,
        description: &str,
        _start_date: Option<&str>,
        due_date: Option<&str>,
    ) -> Result<()> {
        let mut args: Vec<String> = vec![
            "api".into(),
            format!("repos/{}/milestones", project),
            "-f".into(),
            format!("title={}", title),
        ];
        if !description.is_empty() {
            args.push("-f".into());
            args.push(format!("description={description}"));
        }
        if let Some(due) = due_date
            && !due.is_empty()
        {
            let iso_due = if due.contains('T') {
                due.to_string()
            } else {
                format!("{due}T00:00:00Z")
            };
            args.push("-f".into());
            args.push(format!("due_on={iso_due}"));
        }
        let args_refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        self.cli.run(&args_refs, "CREATING MILESTONE").await?;
        Ok(())
    }

    async fn update_milestone_state(
        &self,
        project: &str,
        milestone: &Milestone,
        close: bool,
    ) -> Result<()> {
        let state = if close { "closed" } else { "open" };
        let desc = if close {
            "CLOSING MILESTONE"
        } else {
            "REOPENING MILESTONE"
        };
        self.cli
            .run(
                &[
                    "api",
                    "-X",
                    "PATCH",
                    &format!("repos/{project}/milestones/{}", milestone.iid),
                    "-f",
                    &format!("state={state}"),
                ],
                desc,
            )
            .await?;
        Ok(())
    }

    async fn update_milestone(
        &self,
        project: &str,
        milestone: &Milestone,
        title: &str,
        description: &str,
        _start_date: Option<&str>,
        due_date: Option<&str>,
    ) -> Result<()> {
        let mut args: Vec<String> = vec![
            "api".into(),
            "-X".into(),
            "PATCH".into(),
            format!("repos/{}/milestones/{}", project, milestone.iid),
            "-f".into(),
            format!("title={}", title),
        ];
        if !description.is_empty() {
            args.push("-f".into());
            args.push(format!("description={description}"));
        }
        if let Some(due) = due_date
            && !due.is_empty()
        {
            let iso_due = if due.contains('T') {
                due.to_string()
            } else {
                format!("{due}T00:00:00Z")
            };
            args.push("-f".into());
            args.push(format!("due_on={iso_due}"));
        }
        let args_refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        self.cli.run(&args_refs, "Updating Milestone").await?;
        Ok(())
    }

    async fn delete_milestone(&self, project: &str, milestone: &Milestone) -> Result<()> {
        self.cli
            .run(
                &[
                    "api",
                    "-X",
                    "DELETE",
                    &format!("repos/{project}/milestones/{}", milestone.iid),
                ],
                "Deleting Milestone",
            )
            .await?;
        Ok(())
    }
}

#[async_trait]
impl NotificationOps for GhBackend {
    async fn list_notifications(&self, show_read: bool) -> Result<Vec<Notification>> {
        let endpoint = if show_read {
            "notifications?all=true"
        } else {
            "notifications"
        };
        let raw = self
            .cli
            .raw_api(endpoint, "GET", None, "Fetching Todos")
            .await?;
        parse_github_notifications(&raw)
    }

    async fn get_notification_detail(&self, detail_api_path: &str) -> Result<NotificationDetail> {
        let raw = match native_detail_args(detail_api_path) {
            Some(args) => self.cli.run(&args, "Fetching Notification").await?,
            None => {
                self.cli
                    .raw_api(detail_api_path, "GET", None, "Fetching Notification")
                    .await?
            }
        };
        parse_github_notification_detail(&raw)
    }

    async fn mark_notification_as_read(&self, id: &str) -> Result<()> {
        let endpoint = format!("notifications/threads/{id}");
        self.cli
            .raw_api(&endpoint, "PATCH", None, "Marking Notification Read")
            .await?;
        Ok(())
    }

    async fn mark_notification_as_done(&self, id: &str) -> Result<()> {
        let endpoint = format!("notifications/threads/{id}");
        self.cli
            .raw_api(&endpoint, "DELETE", None, "Marking Notification Done")
            .await?;
        Ok(())
    }

    async fn mark_all_notifications_as_read(&self) -> Result<()> {
        self.cli
            .raw_api(
                "notifications",
                "PUT",
                None,
                "Marking All Notifications Read",
            )
            .await?;
        Ok(())
    }

    async fn unsubscribe_from_notification(&self, notification: &Notification) -> Result<()> {
        let endpoint = format!("notifications/threads/{}/subscription", notification.id);
        self.cli
            .raw_api(&endpoint, "DELETE", None, "Unsubscribing")
            .await?;
        Ok(())
    }
}

#[async_trait]
impl DeploymentOps for GhBackend {
    async fn list_environments(&self, scope: &Scope, page_size: usize) -> Result<Vec<Environment>> {
        let project = match scope {
            Scope::Repository(p) => p,
            Scope::Group(_) => {
                return Err(anyhow::anyhow!(
                    "Org-level environments not supported on GitHub"
                ));
            }
        };
        let endpoint = format!("/repos/{project}/environments?per_page={page_size}");
        let raw = self
            .cli
            .raw_api(&endpoint, "GET", None, "Fetching Environments")
            .await?;
        #[derive(Deserialize)]
        struct GhEnvResp {
            environments: Vec<GhEnv>,
        }
        #[derive(Deserialize)]
        struct GhEnv {
            id: u64,
            name: String,
            #[serde(default)]
            html_url: Option<String>,
        }
        let resp: GhEnvResp = serde_json::from_str(&raw)?;
        Ok(resp
            .environments
            .into_iter()
            .map(|e| Environment {
                id: e.id,
                name: e.name,
                state: "available".to_string(),
                external_url: e.html_url,
                last_deployment: None,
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
            Scope::Group(_) => {
                return Err(anyhow::anyhow!(
                    "Org-level deployments not supported on GitHub"
                ));
            }
        };
        let mut deployments = self
            .list_rest_deployments(project, page_size, environment)
            .await?;
        let (owner, repo) = project.split_once('/').unwrap_or((project, project));
        let query = deployment_states_graphql_query(owner, repo, environment, page_size);
        // Without the statuses the deployments still list, with an empty status.
        if let Ok(raw) = self
            .cli
            .run(
                &["api", "graphql", "-f", &format!("query={query}")],
                "Fetching Deployment Statuses",
            )
            .await
        {
            let mut states = parse_deployment_states(&raw);
            for deployment in &mut deployments {
                if let Some(state) = states.remove(&deployment.id) {
                    deployment.status = state;
                }
            }
        }
        Ok(deployments)
    }

    async fn stop_environment(&self, project: &str, environment: &Environment) -> Result<()> {
        let name = &environment.name;
        let deployments = self
            .list_rest_deployments(project, STOP_DEPLOYMENT_LOOKBACK, Some(name))
            .await?;
        // GitHub serves an environment from its newest deployment whose
        // latest status is `success`: a newer failed, pending or status-less
        // one (such as a rollback no workflow picked up) is not live.
        for deployment in &deployments {
            let statuses = self
                .cli
                .raw_api(
                    &format!(
                        "/repos/{project}/deployments/{}/statuses?per_page=1",
                        deployment.id
                    ),
                    "GET",
                    None,
                    "Fetching Deployment Status",
                )
                .await?;
            if parse_latest_deployment_state(&statuses)?.as_deref() != Some("success") {
                continue;
            }
            let endpoint = format!("/repos/{project}/deployments/{}/statuses", deployment.id);
            let body = serde_json::json!({ "state": "inactive" }).to_string();
            return self
                .cli
                .raw_api(&endpoint, "POST", Some(&body), "Stopping Environment")
                .await
                .map(|_| ());
        }
        Err(anyhow::anyhow!(
            "environment {name} has no active deployment to mark inactive"
        ))
    }

    async fn rollback_deployment(
        &self,
        project: &str,
        environment: &str,
        deployment: &Deployment,
    ) -> Result<()> {
        // By default GitHub verifies every status context on the commit and
        // refuses the deployment when one is not green. This SHA was already
        // deployed once, so the check is skipped.
        let body = serde_json::json!({
            "ref": deployment.sha,
            "environment": environment,
            "auto_merge": false,
            "required_contexts": [],
            "description": format!("Rollback to deployment #{}", deployment.id),
        })
        .to_string();
        self.cli
            .raw_api(
                &format!("/repos/{project}/deployments"),
                "POST",
                Some(&body),
                "Rolling Back Deployment",
            )
            .await
            .map(|_| ())
    }
}

#[async_trait]
impl RepoOps for GhBackend {
    async fn list_local_branches(&self) -> Result<Vec<String>> {
        super::local_git::list_branches(&self.cli).await
    }

    async fn list_local_tags(&self) -> Result<Vec<String>> {
        super::local_git::list_tags(&self.cli).await
    }

    async fn list_contribution_page(
        &self,
        scope: &Scope,
        _since: chrono::NaiveDate,
        page: usize,
    ) -> Result<FeedPage> {
        let Scope::Repository(project) = scope else {
            return Err(anyhow::anyhow!(
                "Org-level activity not supported on GitHub"
            ));
        };
        let endpoint = format!(
            "/repos/{project}/events?per_page={}&page={page}",
            crate::domain::contributions::EVENTS_PER_PAGE
        );
        let raw = self
            .cli
            .raw_api(&endpoint, "GET", None, "Fetching Activity")
            .await?;
        crate::domain::contributions::parse_github_events(&raw)
    }

    async fn list_branches(&self, scope: &Scope, page_size: usize) -> Result<Vec<Branch>> {
        let project = match scope {
            Scope::Repository(p) => p,
            Scope::Group(_) => {
                return Err(anyhow::anyhow!(
                    "Org-level branches not supported on GitHub"
                ));
            }
        };
        let endpoint = format!("/repos/{project}/branches?per_page={page_size}");
        let raw = self
            .cli
            .raw_api(&endpoint, "GET", None, "Fetching Branches")
            .await?;
        #[derive(Deserialize)]
        struct GhBr {
            name: String,
            #[serde(default)]
            protected: bool,
            commit: Option<GhBrCommit>,
        }
        #[derive(Deserialize)]
        struct GhBrCommit {
            sha: String,
        }
        #[derive(Deserialize)]
        struct GhRepo {
            default_branch: String,
        }
        let repo_raw = self
            .cli
            .raw_api(
                &format!("/repos/{project}"),
                "GET",
                None,
                "Fetching Repo Info",
            )
            .await?;
        let repo: GhRepo = serde_json::from_str(&repo_raw)?;
        let default_branch = repo.default_branch;

        let mut branches: Vec<Branch> = serde_json::from_str::<Vec<GhBr>>(&raw)?
            .into_iter()
            .map(|b| Branch {
                default: b.name == default_branch,
                protected: b.protected,
                web_url: format!("https://github.com/{}/tree/{}", project, b.name),
                name: b.name,
                can_push: false,
                commit_sha: b.commit.as_ref().map(|c| c.sha.clone()).unwrap_or_default(),
                commit_message: None,
                author_name: None,
                author_email: None,
                commit_date: None,
                ahead_behind: None,
            })
            .collect();

        // Ensure the default branch is included so ahead/behind calculation has a base SHA.
        if !branches.iter().any(|b| b.default) {
            let encoded = Self::encode_branch(&default_branch);
            if let Ok(br_raw) = self
                .cli
                .raw_api(
                    &format!("/repos/{project}/branches/{encoded}"),
                    "GET",
                    None,
                    "Fetching Default Branch",
                )
                .await
                && let Ok(br) = serde_json::from_str::<GhBr>(&br_raw)
            {
                branches.push(Branch {
                    default: true,
                    protected: br.protected,
                    web_url: format!("https://github.com/{project}/tree/{}", br.name),
                    name: br.name,
                    can_push: false,
                    commit_sha: br
                        .commit
                        .as_ref()
                        .map(|c| c.sha.clone())
                        .unwrap_or_default(),
                    commit_message: None,
                    author_name: None,
                    author_email: None,
                    commit_date: None,
                    ahead_behind: None,
                });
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
        // GitHub API expects a commit SHA, not a branch name. Resolve if needed.
        let sha = if ref_branch.len() == 40 && ref_branch.chars().all(|c| c.is_ascii_hexdigit()) {
            // Already looks like a SHA
            ref_branch.to_string()
        } else {
            // Try to resolve branch name to SHA via GitHub API
            let encoded = Self::encode_branch(ref_branch);
            let endpoint = format!("/repos/{project}/git/refs/heads/{encoded}");
            let resp = self
                .cli
                .raw_api(&endpoint, "GET", None, "Resolving Branch SHA")
                .await?;
            let parsed: serde_json::Value = serde_json::from_str(&resp)?;
            // GitHub returns {"ref":"refs/heads/main","node_id":...,"object":{"sha":"abc123..."},...}
            // or {"sha":"abc123...","url":"...","node_id":...} for newer API responses
            parsed
                .get("object")
                .and_then(|o| o.get("sha"))
                .and_then(|s| s.as_str())
                .or_else(|| parsed.get("sha").and_then(|s| s.as_str()))
                .map(|s| s.to_string())
                .ok_or_else(|| anyhow::anyhow!("Could not resolve branch '{ref_branch}' to SHA"))?
        };

        let endpoint = format!("/repos/{project}/git/refs");
        let payload = serde_json::json!({
            "ref": format!("refs/heads/{}", branch_name),
            "sha": sha,
        });
        let json_str = serde_json::to_string(&payload)?;
        self.cli
            .raw_api(&endpoint, "POST", Some(&json_str), "Creating Branch")
            .await?;
        Ok(())
    }

    async fn delete_branch(&self, project: &str, branch_name: &str) -> Result<()> {
        let encoded = Self::encode_branch(branch_name);
        let endpoint = format!("/repos/{project}/git/refs/heads/{encoded}");
        self.cli
            .raw_api(&endpoint, "DELETE", None, "Deleting Branch")
            .await?;
        Ok(())
    }

    // ── Labels / Members / Misc ──

    async fn fetch_labels(&self, scope: &Scope, _per_request: usize) -> Result<Vec<Label>> {
        let repo_arg = match scope {
            Scope::Repository(project) => project.as_str(),
            Scope::Group(_org) => return Ok(vec![]),
        };
        let raw = self
            .cli
            .run(
                &[
                    "label",
                    "list",
                    "--json",
                    "name,color",
                    "-R",
                    repo_arg,
                    "--limit",
                    "100",
                ],
                "Fetching Labels",
            )
            .await?;
        #[derive(Deserialize)]
        struct GhLabel {
            name: String,
            #[serde(default)]
            color: String,
        }
        let labels: Vec<GhLabel> = serde_json::from_str(&raw)?;
        Ok(labels
            .into_iter()
            .map(|l| Label {
                name: l.name,
                color: if l.color.is_empty() {
                    None
                } else {
                    Some(l.color)
                },
            })
            .collect())
    }

    async fn fetch_members(&self, scope: &Scope) -> Result<Vec<String>> {
        let endpoint = match scope {
            Scope::Repository(project) => format!("/repos/{project}/assignees?per_page=100"),
            Scope::Group(org) => format!("/orgs/{org}/members?per_page=100"),
        };
        let raw = self
            .cli
            .raw_api(&endpoint, "GET", None, "Fetching Members")
            .await?;
        #[derive(Deserialize)]
        struct GhAsn {
            login: String,
        }
        let members: Vec<GhAsn> = serde_json::from_str(&raw)?;
        Ok(members
            .into_iter()
            .map(|a| format!("@{}", a.login))
            .collect())
    }

    async fn list_group_projects(
        &self,
        group: &str,
        page_size: usize,
        per_request: usize,
    ) -> Result<Vec<String>> {
        let per = per_request.clamp(1, 100);
        let pages = page_size.div_ceil(per);
        let mut out = Vec::new();
        let mut is_user = false;

        for page in 1..=pages {
            let endpoint = if is_user {
                format!("/users/{group}/repos?per_page={per}&page={page}")
            } else {
                format!("/orgs/{group}/repos?per_page={per}&page={page}")
            };
            let desc = if is_user {
                "Fetching User Repos"
            } else {
                "Fetching Org Repos"
            };
            let raw = match self.cli.raw_api(&endpoint, "GET", None, desc).await {
                Ok(raw) => raw,
                Err(e)
                    if !is_user
                        && (e.to_string().contains("404")
                            || e.to_string().to_lowercase().contains("not found")) =>
                {
                    is_user = true;
                    let user_endpoint = format!("/users/{group}/repos?per_page={per}&page={page}");
                    self.cli
                        .raw_api(&user_endpoint, "GET", None, "Fetching User Repos")
                        .await?
                }
                Err(e) => return Err(e),
            };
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
impl Backend for GhBackend {
    fn kind(&self) -> super::BackendKind {
        super::BackendKind::GitHub
    }

    fn set_tx(&mut self, tx: TerminalCommandSender) {
        self.cli.set_tx(tx);
    }

    fn capabilities(&self, scope: &Scope) -> Capabilities {
        capabilities(scope)
    }

    /// `gh issue list` and `gh pr list` narrow a repository listing by state.
    /// Organization listings go through the search API and keep listing every
    /// state.
    fn server_state_query(&self, scope: &Scope, filtered: StateQuery) -> StateQuery {
        match scope {
            Scope::Repository(_) => filtered,
            Scope::Group(_) => StateQuery::All,
        }
    }

    fn max_listed_rows(&self, scope: &Scope, page_size: usize, _per_request: usize) -> usize {
        gh_max_listed_rows(scope, page_size)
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
            WebTarget::Pipeline { project, id } => {
                return self
                    .cli
                    .open_with_cli(&["run", "view", id], project, label)
                    .await;
            }
            WebTarget::Workflow { project, workflow } => {
                return self
                    .cli
                    .open_with_cli(&["workflow", "view", workflow], project, label)
                    .await;
            }
            WebTarget::Milestone { project, milestone } => {
                github_milestone_url(project, milestone.iid)?
            }
            WebTarget::Runner { scope, runner_id } => github_runner_url(scope.as_str(), runner_id),
            WebTarget::Branch { project, branch } => github_branch_url(project, branch)?,
            WebTarget::Environment { project, .. } => {
                if project.is_empty() {
                    anyhow::bail!("project path required to open environment in browser");
                }
                format!("https://github.com/{project}/settings/environments")
            }
            WebTarget::Job { web_url } => web_url.to_string(),
        };
        self.cli.open_url(&url, label).await
    }
}

fn view_subcommand(entity: ViewEntity) -> &'static str {
    match entity {
        ViewEntity::Issue => "issue",
        ViewEntity::MergeRequest => "pr",
        ViewEntity::Release => "release",
    }
}

/// Every listing works in a repository. An organization lists only its
/// pipelines (plus issues, PRs and members, which need no capability), and
/// GitHub's runner API cannot pause, resume or rename a runner anywhere.
pub(crate) fn capabilities(scope: &Scope) -> Capabilities {
    match scope {
        Scope::Repository(_) => Capabilities::all() - Capabilities::MANAGE_RUNNERS,
        Scope::Group(_) => Capabilities::LIST_PIPELINES,
    }
}

/// Compute duration in seconds between two ISO 8601 timestamps.
fn chrono_duration(start: &str, end: &str) -> Option<u64> {
    let s = chrono::DateTime::parse_from_rfc3339(start).ok()?;
    let e = chrono::DateTime::parse_from_rfc3339(end).ok()?;
    let diff = e.signed_duration_since(s);
    if diff < chrono::Duration::zero() {
        return None;
    }
    Some(diff.num_seconds() as u64)
}

/// The self-hosted runner's settings page in `repository` (`owner/repo`).
fn github_runner_url(repository: &str, runner_id: u64) -> String {
    format!("https://github.com/{repository}/settings/actions/runners/{runner_id}")
}

fn github_branch_url(project: &str, branch: &str) -> Result<String> {
    if project.is_empty() {
        anyhow::bail!("project path required to open branch in browser");
    }
    Ok(format!(
        "https://github.com/{project}/tree/{}",
        super::encode_path_segment(branch)
    ))
}

fn github_milestone_url(project: &str, iid: u64) -> Result<String> {
    if project.is_empty() {
        anyhow::bail!("project path required to open milestone in browser");
    }
    Ok(format!("https://github.com/{project}/milestone/{iid}"))
}

/// Why a failed GitHub job failed: its timeout, else the first failed step.
/// A job that fails before any step runs (a bad runner label) has neither.
fn github_job_failure_reason<'a>(
    conclusion: Option<&str>,
    mut steps: impl Iterator<Item = (&'a str, Option<&'a str>)>,
) -> Option<String> {
    if conclusion.is_some_and(|c| c.eq_ignore_ascii_case("timed_out")) {
        return Some("timed out".to_string());
    }
    steps
        .find(|(_, conclusion)| conclusion.is_some_and(|c| c.eq_ignore_ascii_case("failure")))
        .map(|(name, _)| format!("step \"{name}\" failed"))
}

/// A GitHub run's or job's `status` and `conclusion` as one status in
/// GitLab's vocabulary, the one every backend reports.
fn github_run_status(status: &str, conclusion: Option<&str>) -> &'static str {
    match status {
        "completed" | "COMPLETED" => match conclusion {
            Some("success") | Some("SUCCESS") => "success",
            Some("cancelled") | Some("CANCELLED") | Some("canceled") | Some("CANCELED") => {
                "canceled"
            }
            Some("skipped") | Some("SKIPPED") => "skipped",
            _ => "failed",
        },
        "in_progress" | "IN_PROGRESS" => "running",
        _ => "pending",
    }
}

/// Parse the JSON response from `gh api repos/{owner}/{repo}/actions/runs`.
pub fn parse_github_actions_runs(raw: &str) -> Result<Vec<Pipeline>> {
    #[derive(Deserialize)]
    struct GhRunsResponse {
        #[serde(default)]
        workflow_runs: Vec<GhRun>,
    }

    #[derive(Deserialize)]
    struct GhRun {
        id: u64,
        status: String,
        conclusion: Option<String>,
        #[serde(default)]
        head_branch: Option<String>,
        #[serde(default)]
        updated_at: String,
        #[serde(default)]
        created_at: Option<String>,
        #[serde(default)]
        run_started_at: Option<String>,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        display_title: Option<String>,
        #[serde(default)]
        head_sha: Option<String>,
        #[serde(default)]
        event: Option<String>,
        #[serde(default)]
        actor: Option<GhActor>,
        #[serde(default)]
        triggering_actor: Option<GhActor>,
        #[serde(default)]
        html_url: Option<String>,
        #[serde(default)]
        repository: Option<GhRepo>,
        #[serde(default)]
        head_commit: Option<GhHeadCommit>,
    }

    #[derive(Deserialize)]
    struct GhHeadCommit {
        #[serde(default)]
        message: String,
        #[serde(default)]
        author: Option<GhCommitAuthor>,
    }

    #[derive(Deserialize)]
    struct GhCommitAuthor {
        #[serde(default)]
        name: String,
    }

    #[derive(Deserialize)]
    struct GhRepo {
        #[serde(default)]
        full_name: String,
    }

    #[derive(Deserialize)]
    struct GhActor {
        #[serde(default)]
        login: Option<String>,
    }

    let res: GhRunsResponse = serde_json::from_str(raw)?;
    let pipelines: Vec<Pipeline> = res
        .workflow_runs
        .into_iter()
        .map(|r| {
            let status = github_run_status(&r.status, r.conclusion.as_deref()).to_string();
            let duration = r
                .run_started_at
                .as_deref()
                .and_then(|started| chrono_duration(started, &r.updated_at));
            let actor_login = r
                .triggering_actor
                .and_then(|a| a.login)
                .or_else(|| r.actor.and_then(|a| a.login))
                .unwrap_or_default();
            let project_path = r.repository.map(|repo| repo.full_name).unwrap_or_default();
            let commit = r.head_commit.map(|commit| CommitSummary {
                title: commit
                    .message
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .to_string(),
                author_name: commit.author.map(|author| author.name).unwrap_or_default(),
            });
            Pipeline {
                id: r.id,
                status,
                r#ref: r.head_branch.unwrap_or_default(),
                updated_at: r.updated_at,
                name: r.name.unwrap_or_default(),
                display_title: r.display_title.unwrap_or_default(),
                event: r.event.as_deref().unwrap_or_default().to_string(),
                head_sha: r.head_sha.unwrap_or_default(),
                actor_login,
                duration_seconds: duration,
                created_at: r.created_at,
                source: r.event,
                project_path,
                web_url: r.html_url,
                commit,
            }
        })
        .collect();

    Ok(pipelines)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[test]
    fn a_run_view_status_maps_to_gitlab_vocabulary_whatever_its_empty_conclusion() {
        let cases = [
            ("in_progress", Some(""), "running"),
            ("queued", Some(""), "pending"),
            ("completed", Some("timed_out"), "failed"),
            ("completed", Some("cancelled"), "canceled"),
            ("completed", Some("success"), "success"),
        ];
        for (status, conclusion, expected) in cases {
            assert_eq!(github_run_status(status, conclusion), expected, "{status}");
        }
    }

    #[test]
    fn a_requested_team_keeps_its_name_and_is_marked_a_team() {
        let reviewers: Vec<(String, bool)> = [
            serde_json::json!({ "__typename": "User", "login": "dee" }),
            serde_json::json!({ "__typename": "Team", "name": "Dev Team", "slug": "org/dev-team" }),
        ]
        .iter()
        .filter_map(requested_reviewer)
        .map(|reviewer| (reviewer.username, reviewer.is_team))
        .collect();

        assert_eq!(
            reviewers,
            vec![("dee".to_string(), false), ("Dev Team".to_string(), true)]
        );
    }

    #[test]
    fn github_branch_url_encodes_hash_slash_and_percent() {
        assert_eq!(
            github_branch_url("o/r", "fix#12/100%").unwrap(),
            "https://github.com/o/r/tree/fix%2312%2F100%25"
        );
    }

    #[test]
    fn viewed_files_reads_the_states_of_every_paginated_page() {
        use crate::domain::viewed_files::FileViewedState;
        let raw = r#"{"data":{"repository":{"pullRequest":{"id":"PR_kw1","files":{
            "pageInfo":{"hasNextPage":true,"endCursor":"MTAw"},
            "nodes":[{"path":"a.rs","viewerViewedState":"VIEWED"},
                     {"path":"b.rs","viewerViewedState":"DISMISSED"}]}}}}}
            {"data":{"repository":{"pullRequest":{"id":"PR_kw1","files":{
            "pageInfo":{"hasNextPage":false,"endCursor":null},
            "nodes":[{"path":"c.rs","viewerViewedState":"UNVIEWED"}]}}}}}"#;
        let viewed = parse_viewed_files(raw).unwrap();
        assert_eq!(viewed.pull_request_id, "PR_kw1");
        assert_eq!(
            viewed.files,
            HashMap::from([
                ("a.rs".to_string(), FileViewedState::Viewed),
                ("b.rs".to_string(), FileViewedState::Dismissed),
                ("c.rs".to_string(), FileViewedState::Unviewed),
            ])
        );
    }

    #[test]
    fn github_milestone_url_without_a_project_is_an_error() {
        assert!(github_milestone_url("", 3).is_err());
        assert_eq!(
            github_milestone_url("o/r", 3).unwrap(),
            "https://github.com/o/r/milestone/3"
        );
    }

    #[test]
    fn viewed_files_query_takes_the_cursor_gh_paginate_feeds_back() {
        assert!(VIEWED_FILES_QUERY.contains("$endCursor:String"));
        assert!(VIEWED_FILES_QUERY.contains("after:$endCursor"));
    }

    #[test]
    fn viewed_files_errors_and_missing_pull_request_are_errors() {
        assert!(parse_viewed_files(r#"{"errors":[{"message":"nope"}]}"#).is_err());
        assert!(parse_viewed_files(r#"{"data":{"repository":null}}"#).is_err());
        assert!(parse_viewed_files("").is_err());
        let good =
            r#"{"data":{"repository":{"pullRequest":{"id":"PR_kw1","files":{"nodes":[]}}}}}"#;
        let error_on_page_two = format!(r#"{good}{{"errors":[{{"message":"nope"}}]}}"#);
        assert_eq!(
            parse_viewed_files(&error_on_page_two)
                .unwrap_err()
                .to_string(),
            "GraphQL error: nope"
        );
    }

    #[test]
    fn set_files_viewed_mutation_aliases_each_file_by_its_variable() {
        let changes = vec![("a.rs".to_string(), true), ("b.rs".to_string(), false)];
        assert_eq!(
            set_files_viewed_mutation(&changes),
            "mutation($pr:ID!,$p0:String!,$p1:String!){\
             f0:markFileAsViewed(input:{pullRequestId:$pr,path:$p0}){clientMutationId} \
             f1:unmarkFileAsViewed(input:{pullRequestId:$pr,path:$p1}){clientMutationId}}"
        );
    }

    #[test]
    fn viewed_state_reply_names_each_refused_change_with_its_reason() {
        use crate::domain::viewed_files::RejectedViewedPath;
        let changes = vec![
            ("a.rs".to_string(), true),
            ("gone.rs".to_string(), true),
            ("c.rs".to_string(), false),
        ];
        let all_applied = r#"{"data":{"f0":{"clientMutationId":null},
            "f1":{"clientMutationId":null},"f2":{"clientMutationId":null}}}"#;
        assert_eq!(
            rejected_viewed_paths(all_applied, &changes).unwrap(),
            vec![]
        );

        let partial = r#"{"data":{"f0":{"clientMutationId":null},"f1":null},
            "errors":[{"message":"Path is not part of the pull request","path":["f1"]}]}"#;
        assert_eq!(
            rejected_viewed_paths(partial, &changes).unwrap(),
            vec![
                RejectedViewedPath {
                    path: "gone.rs".to_string(),
                    reason: "Path is not part of the pull request".to_string(),
                },
                RejectedViewedPath {
                    path: "c.rs".to_string(),
                    reason: "not applied".to_string(),
                },
            ]
        );

        let rate_limited = r#"{"data":null,"errors":[{"message":"API rate limit exceeded"}]}"#;
        assert_eq!(
            rejected_viewed_paths(rate_limited, &changes)
                .unwrap_err()
                .to_string(),
            "GraphQL error: API rate limit exceeded"
        );
    }

    #[test]
    fn a_failed_graphql_call_is_kept_only_when_its_reply_carries_data() {
        assert!(has_graphql_data(
            br#"{"data":{"f0":null},"errors":[{"message":"x"}]}"#
        ));
        assert!(!has_graphql_data(
            br#"{"data":null,"errors":[{"message":"x"}]}"#
        ));
        assert!(!has_graphql_data(b"gh: HTTP 502"));
    }

    #[test]
    fn a_github_notification_links_its_page_and_its_latest_comment() {
        let raw = r#"[
            {"id": "1", "unread": true, "reason": "mention", "updated_at": "2026-07-06T12:00:00Z",
             "repository": {"full_name": "acme/api", "html_url": "https://ghe.example/acme/api"},
             "subject": {"title": "Add retries", "type": "PullRequest",
                         "url": "https://ghe.example/api/v3/repos/acme/api/pulls/4",
                         "latest_comment_url": "https://ghe.example/api/v3/repos/acme/api/issues/comments/99"}},
            {"id": "2", "unread": false, "updated_at": "2026-07-05T12:00:00Z",
             "repository": {"full_name": "acme/api"},
             "subject": {"title": "Crash", "type": "Issue",
                         "url": "https://api.github.com/repos/acme/api/issues/9",
                         "latest_comment_url": null}},
            {"id": "3", "unread": true, "updated_at": "2026-07-04T12:00:00Z",
             "repository": {"full_name": "acme/api"},
             "subject": {"title": "CI", "type": "CheckSuite", "url": null, "latest_comment_url": null}}
        ]"#;

        let notifications = parse_github_notifications(raw).unwrap();

        let summary: Vec<_> = notifications
            .iter()
            .map(|n| {
                (
                    n.target_type.as_str(),
                    n.state.as_str(),
                    n.target_iid,
                    n.web_url.as_str(),
                    n.detail_api_path.as_deref(),
                    n.body.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                (
                    "MergeRequest",
                    "unread",
                    4,
                    "https://ghe.example/acme/api/pull/4",
                    Some("repos/acme/api/issues/comments/99"),
                    None,
                ),
                (
                    "Issue",
                    "read",
                    9,
                    "https://github.com/acme/api/issues/9",
                    Some("repos/acme/api/issues/9"),
                    None,
                ),
                (
                    "CheckSuite",
                    "unread",
                    0,
                    "https://github.com/acme/api",
                    None,
                    None
                ),
            ]
        );
        assert_eq!(notifications[0].reason, "mention");
    }

    #[test]
    fn a_notification_detail_reads_the_comment_or_release_author() {
        let comment = r#"{"body": "Looks **good**", "user": {"login": "alice"}}"#;
        let release = r#"{"body": null, "author": {"login": "bob"}}"#;
        assert_eq!(
            parse_github_notification_detail(comment).unwrap(),
            NotificationDetail {
                author: "alice".to_string(),
                body: "Looks **good**".to_string(),
            }
        );
        assert_eq!(
            parse_github_notification_detail(release).unwrap(),
            NotificationDetail {
                author: "bob".to_string(),
                body: String::new(),
            }
        );
    }

    #[test]
    fn only_an_issue_or_pr_subject_is_read_with_a_native_command() {
        assert_eq!(
            native_detail_args("repos/acme/api/issues/9"),
            Some([
                "issue",
                "view",
                "9",
                "-R",
                "acme/api",
                "--json",
                "body,author"
            ])
        );
        assert_eq!(
            native_detail_args("repos/acme/api/pulls/4"),
            Some(["pr", "view", "4", "-R", "acme/api", "--json", "body,author"])
        );
        for raw_only in [
            "repos/acme/api/issues/comments/99",
            "repos/acme/api/pulls/comments/7",
            "repos/acme/api/releases/123",
            "repos/acme/api/commits/abc123",
            "repos/acme/api/issues/",
        ] {
            assert_eq!(native_detail_args(raw_only), None, "{raw_only}");
        }
    }

    #[test]
    fn a_pending_async_merge_is_polled_by_its_uuid() {
        let raw = r#"{"status":"pending","details":{"message":"Merge request accepted","uuid":"5f1c","merge_method":"squash","merge_action":"default","expected_head_sha":"abc"}}"#;
        assert_eq!(
            parse_async_merge_result(raw).unwrap(),
            AsyncMergeProgress::Pending {
                uuid: "5f1c".to_string()
            }
        );
    }

    #[rstest]
    #[case::merged(
        r#"{"status":"merged","details":{"message":"Pull request merged","sha":"abc"}}"#
    )]
    #[case::enqueued(r#"{"status":"enqueued","details":{"message":"Added to the merge queue"}}"#)]
    fn merged_and_enqueued_async_merges_are_settled(#[case] raw: &str) {
        assert_eq!(
            parse_async_merge_result(raw).unwrap(),
            AsyncMergeProgress::Settled
        );
    }

    #[test]
    fn a_failed_async_merge_reports_githubs_message() {
        let raw = r#"{"status":"failed","details":{"message":"Required status check \"ci\" is failing"}}"#;
        assert_eq!(
            parse_async_merge_result(raw).unwrap_err().to_string(),
            "Required status check \"ci\" is failing"
        );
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
    fn review_comment_on_unchanged_line_uses_the_new_side() {
        let c = github_review_comment(&draft(Some(12), Some(10), None, None));
        assert_eq!(
            (c["side"].as_str(), c["line"].as_u64()),
            (Some("RIGHT"), Some(12))
        );
        assert!(c.get("start_line").is_none());
    }

    #[test]
    fn review_comment_range_on_old_side_spans_low_to_high() {
        let c = github_review_comment(&draft(None, Some(9), None, Some(5)));
        assert_eq!(c["side"], "LEFT");
        assert_eq!(c["start_side"], "LEFT");
        assert_eq!(
            (c["start_line"].as_u64(), c["line"].as_u64()),
            (Some(5), Some(9))
        );
    }

    #[test]
    fn review_payload_holds_every_comment_in_one_review() {
        let comments = [
            draft(Some(1), None, None, None),
            draft(None, Some(2), None, None),
        ];
        let payload = github_review_payload(ReviewEvent::RequestChanges, "summary", &comments);
        assert_eq!(payload["event"], "REQUEST_CHANGES");
        assert_eq!(payload["comments"].as_array().map(Vec::len), Some(2));
    }

    #[test]
    fn encode_branch_passes_simple_names_through() {
        // A branch name with no slashes must round-trip unchanged so common
        // cases like "main" or "release-1.2" keep working without surprises.
        assert_eq!(GhBackend::encode_branch("main"), "main");
        assert_eq!(GhBackend::encode_branch("release-1.2"), "release-1.2");
        assert_eq!(GhBackend::encode_branch(""), "");
    }

    #[test]
    fn encode_branch_percent_encodes_every_slash() {
        // REGRESSION GUARD for #448: a branch like "feature/foo" must be
        // percent-encoded to "feature%2Ffoo" before it goes into the URL
        // path of `/git/refs/heads/{}`, otherwise GitHub treats the slash
        // as a path separator and returns 404/422.
        assert_eq!(GhBackend::encode_branch("feature/foo"), "feature%2Ffoo");
        // Nested slashes — every slash must be encoded, not just the first.
        assert_eq!(GhBackend::encode_branch("a/b/c"), "a%2Fb%2Fc");
    }

    #[test]
    fn parse_closed_by_pull_requests_references() {
        // The implementation queries `gh api graphql` rather than `gh issue view`,
        // because the latter only exposes the bare GraphQL nodes (no title/state).
        // Verify the parser strips the `data.repository.issue.…nodes` envelope
        // and lowercases the PR state to match the GitLab shape consumed by
        // the rest of the app.
        let raw = r#"{
            "data": {
                "repository": {
                    "issue": {
                        "closedByPullRequestsReferences": {
                            "nodes": [
                                { "number": 408, "title": "fix: guard bracket slice", "state": "MERGED" },
                                { "number": 407, "title": "fix(merge): stop --auto-merge=false", "state": "OPEN" }
                            ]
                        }
                    }
                }
            }
        }"#;
        use super::related_prs_types::*;
        let resp: GhResponse = serde_json::from_str(raw).unwrap();
        let refs: Vec<RelatedMrRef> = resp
            .data
            .and_then(|d| d.repository)
            .and_then(|r| r.issue)
            .map(|i| i.closed_by_pull_requests_references.nodes)
            .unwrap_or_default()
            .into_iter()
            .map(|p| RelatedMrRef {
                iid: p.number,
                title: p.title,
                state: p.state.to_lowercase(),
                project_path: None,
            })
            .collect();
        assert_eq!(
            refs,
            vec![
                RelatedMrRef {
                    iid: 408,
                    title: "fix: guard bracket slice".into(),
                    state: "merged".into(),
                    project_path: None,
                },
                RelatedMrRef {
                    iid: 407,
                    title: "fix(merge): stop --auto-merge=false".into(),
                    state: "open".into(),
                    project_path: None,
                },
            ]
        );
    }

    #[test]
    fn parse_issue_with_no_closing_prs_returns_empty() {
        let raw = r#"{ "data": { "repository": { "issue": { "closedByPullRequestsReferences": { "nodes": [] } } } } }"#;
        use super::related_prs_types::*;
        let resp: GhResponse = serde_json::from_str(raw).unwrap();
        let refs: Vec<RelatedMrRef> = resp
            .data
            .and_then(|d| d.repository)
            .and_then(|r| r.issue)
            .map(|i| i.closed_by_pull_requests_references.nodes)
            .unwrap_or_default()
            .into_iter()
            .map(|p| RelatedMrRef {
                iid: p.number,
                title: p.title,
                state: p.state.to_lowercase(),
                project_path: None,
            })
            .collect();
        assert!(refs.is_empty());
    }

    #[test]
    fn related_prs_query_has_no_literal_backslashes() {
        // Regression: the template once used a raw string with `\`-newline
        // continuations, which emitted literal backslashes into the GraphQL
        // query and made every GitHub fetch fail server-side.
        let query = related_prs_graphql_query("rcieri", "glab-tui", 409, 100);
        assert!(
            !query.contains('\\'),
            "query must not contain backslashes: {query}"
        );
        assert!(query.starts_with("{ repository(owner:\"rcieri\",name:\"glab-tui\") {"));
        assert!(query.contains("issue(number:409)"));
        assert!(query.contains("closedByPullRequestsReferences(first:100)"));
        assert!(query.contains("nodes { number title state }"));
        assert_eq!(
            query.matches('{').count(),
            query.matches('}').count(),
            "query braces must balance: {query}"
        );
    }

    #[test]
    fn related_prs_query_escapes_quotes_in_owner_and_repo() {
        let query = related_prs_graphql_query("org\"inj", "repo\"inj", 1, 10);
        assert!(
            !query.contains("org\"inj"),
            "unescaped double-quote must not appear: {query}"
        );
        assert!(query.contains("org\\\"inj"));
        assert!(query.contains("repo\\\"inj"));
    }

    #[test]
    fn head_ref_stays_bare_when_target_is_the_local_project() {
        assert_eq!(
            qualify_head_ref("seflue/glab-tui", "seflue/glab-tui", "my-branch"),
            "my-branch"
        );
    }

    #[test]
    fn head_ref_gains_the_fork_owner_when_target_differs() {
        assert_eq!(
            qualify_head_ref("seflue/glab-tui", "rcieri/glab-tui", "my-branch"),
            "seflue:my-branch"
        );
    }

    #[test]
    fn head_ref_stays_bare_without_a_usable_local_project() {
        assert_eq!(
            qualify_head_ref("", "rcieri/glab-tui", "my-branch"),
            "my-branch"
        );
        assert_eq!(
            qualify_head_ref("no-slash", "rcieri/glab-tui", "my-branch"),
            "my-branch"
        );
    }

    #[test]
    fn head_ref_is_not_qualified_twice() {
        assert_eq!(
            qualify_head_ref("seflue/glab-tui", "rcieri/glab-tui", "seflue:my-branch"),
            "seflue:my-branch"
        );
    }

    #[test]
    fn github_issue_json_produces_a_copyable_reference() {
        let raw = r#"{
            "number": 42,
            "title": "Fix parser",
            "state": "OPEN",
            "labels": [{"name": "bug"}],
            "author": {"login": "octocat"},
            "body": "Details",
            "createdAt": "2026-08-29T10:00:00Z",
            "updatedAt": "2026-08-29T11:00:00Z",
            "closedAt": null,
            "milestone": null,
            "assignees": [],
            "url": "https://github.com/acme/project/issues/42"
        }"#;

        let issue = parse_gh_issue(raw).unwrap();

        assert_eq!(
            issue.markdown_reference(),
            "[#42: Fix parser](https://github.com/acme/project/issues/42)"
        );
    }

    #[test]
    fn github_issue_list_json_keeps_each_copyable_url() {
        let raw = r#"[{
            "number": 42,
            "title": "Fix parser",
            "state": "OPEN",
            "labels": [],
            "author": {"login": "octocat"},
            "body": null,
            "createdAt": "2026-08-29T10:00:00Z",
            "updatedAt": "2026-08-29T11:00:00Z",
            "closedAt": null,
            "milestone": null,
            "assignees": [],
            "url": "https://github.com/acme/project/issues/42"
        }]"#;

        let issues = parse_gh_issues(raw).unwrap();

        assert_eq!(issues.len(), 1);
        assert_eq!(
            issues[0].markdown_reference(),
            "[#42: Fix parser](https://github.com/acme/project/issues/42)"
        );
    }

    #[test]
    fn chrono_duration_rejects_invalid_and_negative_ranges() {
        assert_eq!(
            chrono_duration("2026-01-01T00:00:00Z", "2026-01-01T00:02:05Z"),
            Some(125)
        );
        assert_eq!(
            chrono_duration("2026-01-01T00:02:05Z", "2026-01-01T00:00:00Z"),
            None
        );
        assert_eq!(chrono_duration("invalid", "invalid"), None);
    }

    #[test]
    fn deserialize_needs_accepts_missing_null_string_and_array_shapes() {
        #[derive(Deserialize)]
        struct Fixture {
            #[serde(default, deserialize_with = "deserialize_needs")]
            needs: Vec<String>,
        }

        assert!(
            serde_json::from_str::<Fixture>(r#"{}"#)
                .unwrap()
                .needs
                .is_empty()
        );
        assert!(
            serde_json::from_str::<Fixture>(r#"{"needs":null}"#)
                .unwrap()
                .needs
                .is_empty()
        );
        assert_eq!(
            serde_json::from_str::<Fixture>(r#"{"needs":"build"}"#)
                .unwrap()
                .needs,
            vec!["build"]
        );
        assert_eq!(
            serde_json::from_str::<Fixture>(r#"{"needs":["build","test"]}"#)
                .unwrap()
                .needs,
            vec!["build", "test"]
        );
    }

    #[test]
    fn parse_gh_login_reads_a_normal_login() {
        assert_eq!(parse_gh_login("octocat"), Some("octocat".to_string()));
    }

    #[test]
    fn parse_gh_login_trims_the_trailing_newline_jq_emits() {
        // `gh api user --jq .login` emits the login followed by a newline.
        assert_eq!(parse_gh_login("octocat\n"), Some("octocat".to_string()));
    }

    #[test]
    fn parse_gh_login_empty_string_is_none() {
        assert_eq!(parse_gh_login(""), None);
    }

    #[test]
    fn parse_gh_login_whitespace_only_is_none_not_some_empty_string() {
        assert_eq!(parse_gh_login("   \n"), None);
    }

    fn review_nodes(reviews: serde_json::Value) -> Vec<pr_state_types::GhReviewNode> {
        serde_json::from_value(reviews).expect("valid review nodes")
    }

    #[test]
    fn split_review_authors_separates_approvals_from_all_reviews() {
        // One of each: an approval, a rejection, and a non-blocking comment.
        // `you_reviewed` must see all three; `approved_by` must see only the
        // approver.
        let opinionated = review_nodes(serde_json::json!([
            {"author": {"login": "approver"}, "state": "APPROVED"},
            {"author": {"login": "rejecter"}, "state": "CHANGES_REQUESTED"},
        ]));
        let latest = review_nodes(serde_json::json!([
            {"author": {"login": "approver"}},
            {"author": {"login": "rejecter"}},
            {"author": {"login": "commenter"}},
        ]));

        let summary = split_review_authors(&opinionated, &latest);

        assert_eq!(
            summary.authors,
            vec![
                "approver".to_string(),
                "rejecter".to_string(),
                "commenter".to_string(),
            ]
        );
        assert_eq!(summary.approvers, vec!["approver".to_string()]);
        assert!(summary.has_changes_requested);
    }

    #[test]
    fn split_review_authors_keeps_the_latest_opinion_past_a_later_comment() {
        // user1 approved, then commented: `latestReviews` shows the comment,
        // `latestOpinionatedReviews` still the approval. user2 approved, then
        // the approval was dismissed.
        let opinionated = review_nodes(serde_json::json!([
            {"author": {"login": "user1"}, "state": "APPROVED"},
            {"author": {"login": "user2"}, "state": "DISMISSED"},
        ]));
        let latest = review_nodes(serde_json::json!([
            {"author": {"login": "user1"}},
            {"author": {"login": "user2"}},
        ]));

        let summary = split_review_authors(&opinionated, &latest);

        assert_eq!(summary.approvers, vec!["user1".to_string()]);
        assert!(!summary.has_changes_requested);
        assert_eq!(
            summary.authors,
            vec!["user1".to_string(), "user2".to_string()]
        );
    }

    fn pr_state_node(number: u64, fields: serde_json::Value) -> serde_json::Value {
        let mut node = serde_json::json!({
            "number": number,
            "reviewDecision": null,
            "mergeable": "MERGEABLE",
            "mergeStateStatus": "CLEAN",
            "latestOpinionatedReviews": {"nodes": []},
            "latestReviews": {"nodes": []},
            "commits": {"nodes": []},
        });
        for (key, value) in fields.as_object().unwrap() {
            node[key] = value.clone();
        }
        node
    }

    #[test]
    fn pr_state_reply_leaves_a_null_alias_out() {
        let reply = serde_json::json!({"data": {"repository": {
            "pr_1": pr_state_node(1, serde_json::json!({})),
            "pr_2": null,
        }}});

        let state = parse_pr_state_response(&reply.to_string(), None).unwrap();

        assert_eq!(state.keys().copied().collect::<Vec<_>>(), vec![1]);
    }

    #[test]
    fn a_failed_state_batch_leaves_the_other_batches_prs_in_the_map() {
        let numbers: Vec<u64> = (1..=120).collect();
        let queries = pr_state_queries("owner", "repo", &numbers);
        assert_eq!(queries.len(), 3, "batches of 50, 50 and 20 PRs");

        // The second batch fails, the others answer every alias they sent.
        let results = queries
            .iter()
            .enumerate()
            .map(|(index, query)| {
                if index == 1 {
                    return (index, Err(anyhow::anyhow!("HTTP 502")));
                }
                let repository: serde_json::Map<String, serde_json::Value> = query
                    .split("pr_")
                    .skip(1)
                    .filter_map(|alias| alias.split_once(':'))
                    .map(|(number, _)| {
                        let number: u64 = number.parse().unwrap();
                        (
                            format!("pr_{number}"),
                            pr_state_node(number, serde_json::json!({})),
                        )
                    })
                    .collect();
                let reply = serde_json::json!({"data": {"repository": repository}});
                (index, parse_pr_state_response(&reply.to_string(), None))
            })
            .collect();

        let state = merge_tolerating_partial_failure(results)
            .expect("the batches that answered still count");
        let mut listed: Vec<u64> = state.keys().copied().collect();
        listed.sort_unstable();

        let expected: Vec<u64> = (1..=50).chain(101..=120).collect();
        assert_eq!(listed, expected);
    }

    #[test]
    fn pr_state_reply_without_repository_is_an_error() {
        let reply = r#"{"data": {"repository": null}}"#;
        assert!(parse_pr_state_response(reply, None).is_err());
    }

    #[test]
    fn pr_state_reply_keeps_an_approval_past_a_later_comment() {
        // octocat approved, then left a comment-only review: the latest
        // opinionated review is still the approval.
        let reply = serde_json::json!({"data": {"repository": {
            "pr_5": pr_state_node(5, serde_json::json!({
                "latestOpinionatedReviews": {"nodes": [
                    {"author": {"login": "octocat"}, "state": "APPROVED"}]},
                "latestReviews": {"nodes": [{"author": {"login": "octocat"}}]},
            })),
        }}});

        let state = parse_pr_state_response(&reply.to_string(), Some("octocat")).unwrap();
        let approval = state[&5].0.clone().unwrap();

        assert!(approval.approved);
        assert_eq!(approval.approved_by, vec!["octocat".to_string()]);
        assert!(approval.you_approved);
    }

    #[test]
    fn pr_state_reply_lets_a_change_request_outweigh_approvals_without_a_decision() {
        let reply = serde_json::json!({"data": {"repository": {
            "pr_6": pr_state_node(6, serde_json::json!({
                "latestOpinionatedReviews": {"nodes": [
                    {"author": {"login": "alice"}, "state": "APPROVED"},
                    {"author": {"login": "carol"}, "state": "APPROVED"},
                    {"author": {"login": "bob"}, "state": "CHANGES_REQUESTED"}]},
            })),
        }}});

        let state = parse_pr_state_response(&reply.to_string(), None).unwrap();
        let approval = state[&6].0.clone().unwrap();

        assert!(approval.changes_requested);
        assert!(!approval.approved);
    }

    #[test]
    fn pr_state_reply_counts_a_comment_only_review_as_yours() {
        let reply = serde_json::json!({"data": {"repository": {
            "pr_7": pr_state_node(7, serde_json::json!({
                "latestReviews": {"nodes": [{"author": {"login": "me"}}]},
            })),
        }}});

        let state = parse_pr_state_response(&reply.to_string(), Some("me")).unwrap();
        let approval = state[&7].0.clone().unwrap();

        assert!(approval.you_reviewed);
        assert!(!approval.you_approved);
    }

    #[test]
    fn pr_state_reply_tells_a_conflict_from_a_protection_block() {
        let reply = serde_json::json!({"data": {"repository": {
            "pr_8": pr_state_node(8, serde_json::json!({
                "mergeable": "CONFLICTING", "mergeStateStatus": "DIRTY"})),
            "pr_9": pr_state_node(9, serde_json::json!({
                "mergeable": "MERGEABLE", "mergeStateStatus": "BLOCKED"})),
        }}});

        let state = parse_pr_state_response(&reply.to_string(), None).unwrap();

        assert!(state[&8].1.clone().unwrap().conflicts);
        assert!(!state[&9].1.clone().unwrap().conflicts);
    }

    fn head_commit_with_checks(rollup: serde_json::Value) -> serde_json::Value {
        serde_json::json!({"nodes": [{"commit": {"statusCheckRollup": rollup}}]})
    }

    #[rstest]
    #[case::success("SUCCESS", Some(CheckStatus::Success))]
    #[case::failure("FAILURE", Some(CheckStatus::Failed))]
    #[case::error("ERROR", Some(CheckStatus::Failed))]
    #[case::pending("PENDING", Some(CheckStatus::Pending))]
    #[case::expected("EXPECTED", Some(CheckStatus::Pending))]
    #[case::a_state_github_adds_later("PAUSED", None)]
    fn pr_state_reply_reads_the_head_commits_check_status(
        #[case] rollup_state: &str,
        #[case] expected: Option<CheckStatus>,
    ) {
        let reply = serde_json::json!({"data": {"repository": {
            "pr_3": pr_state_node(3, serde_json::json!({
                "commits": head_commit_with_checks(serde_json::json!({"state": rollup_state})),
            })),
        }}});

        let state = parse_pr_state_response(&reply.to_string(), None).unwrap();

        assert_eq!(state[&3].3, expected);
    }

    #[rstest]
    #[case::no_checks(head_commit_with_checks(serde_json::Value::Null))]
    #[case::no_commits(serde_json::json!({"nodes": []}))]
    #[case::an_unresolved_head_commit(serde_json::json!({"nodes": [null]}))]
    #[case::a_null_commit_list(serde_json::json!({"nodes": null}))]
    fn pr_state_reply_without_checks_has_no_check_status(#[case] commits: serde_json::Value) {
        let reply = serde_json::json!({"data": {"repository": {
            "pr_3": pr_state_node(3, serde_json::json!({"commits": commits})),
        }}});

        let state = parse_pr_state_response(&reply.to_string(), None).unwrap();

        assert_eq!(state[&3].3, None);
    }

    #[test]
    fn pr_state_queries_ask_for_the_head_commits_combined_check_status() {
        let queries = pr_state_queries("owner", "repo", &[4]);

        assert!(
            queries[0]
                .contains("commits(last: 1) { nodes { commit { statusCheckRollup { state } } } }"),
            "{}",
            queries[0]
        );
    }

    #[test]
    fn pr_state_queries_ask_for_at_most_50_prs_each() {
        let numbers: Vec<u64> = (1..=101).collect();

        let queries = pr_state_queries("owner", "repo", &numbers);

        let aliases: Vec<usize> = queries
            .iter()
            .map(|q| q.matches("pullRequest(").count())
            .collect();
        assert_eq!(aliases, vec![50, 50, 1]);
        assert!(queries[2].contains("pr_101: pullRequest(number: 101)"));
    }

    #[tokio::test]
    async fn current_user_cache_is_shared_across_cloned_backend_instances() {
        // Regression guard for the bug this cache exists to avoid: an earlier
        // version cached in a `OnceCell` field *on* `GhBackend`. But
        // `GitlabClient::clone` rebuilds the backend from scratch
        // (`create_backend`), and every refresh clones the client
        // (`spawn_refresh_active_tab`), so a per-instance cell would start
        // empty on every refresh and never see a second call — zero cache
        // hits, ever. A test that only builds one `OnceCell` locally (as the
        // previous version of this test did) cannot see that bug: it passes
        // identically whether the cache is shared, per-instance, or absent.
        //
        // This test instead exercises the actual static, `GH_CURRENT_USER`,
        // through what stand in for two independently-cloned backends —
        // there is nothing left to construct per-instance, which is exactly
        // the fix: the cache no longer lives on the struct at all.
        use std::sync::atomic::{AtomicUsize, Ordering};

        static CALLS: AtomicUsize = AtomicUsize::new(0);
        async fn init() -> Option<String> {
            CALLS.fetch_add(1, Ordering::SeqCst);
            Some("cached-user".to_string())
        }

        let _first_backend = GhBackend::new();
        let _second_backend = GhBackend::new();

        let a = GH_CURRENT_USER.get_or_init(init).await.clone();
        let b = GH_CURRENT_USER.get_or_init(init).await.clone();

        assert_eq!(a, Some("cached-user".to_string()));
        assert_eq!(a, b);
        assert_eq!(
            CALLS.load(Ordering::SeqCst),
            1,
            "the initializer must run once total, not once per backend instance"
        );
    }

    #[test]
    fn map_gh_pr_state_pins_three_way_classification() {
        // REGRESSION GUARD for #435. GitHub's `gh pr list --state all` and
        // `gh pr view --json state,...` return one of "OPEN", "CLOSED", or
        // "MERGED". The MRs table renders a purple MERGED badge for
        // `m.state == "merged"` (`src/ui/tabs.rs:406`), and the State column
        // filter exposes a "MERGED" value (`src/app.rs:4078`) — but those
        // both read the `state` string the backend hands them. If the
        // backend collapses "MERGED" to "closed", the merged PR silently
        // shows up as CLOSED with no error.
        assert_eq!(map_gh_pr_state("OPEN"), "opened");
        assert_eq!(map_gh_pr_state("MERGED"), "merged");
        assert_eq!(map_gh_pr_state("CLOSED"), "closed");
    }

    #[test]
    fn map_gh_pr_state_unknown_values_collapse_to_closed() {
        // Forward-compat: GitHub has historically used uppercase ("OPEN") but
        // if a future API response includes an unrecognised variant, fall
        // through to "closed" rather than panic or surface a wrong badge.
        assert_eq!(map_gh_pr_state(""), "closed");
        assert_eq!(map_gh_pr_state("open"), "closed"); // case-sensitive on purpose
        assert_eq!(map_gh_pr_state("DRAFT"), "closed");
    }

    #[test]
    fn blocked_merge_state_is_not_a_conflict() {
        // REGRESSION GUARD. Every open PR sampled on ratatui/ratatui was
        // mergeable=MERGEABLE + mergeStateStatus=BLOCKED, which means blocked
        // by branch protection. Mapping BLOCKED to "conflict" would show false
        // conflicts on most GitHub PRs.
        let (_, merge) = gh_state_from_fields(
            Some("REVIEW_REQUIRED"),
            Some("MERGEABLE"),
            Some("BLOCKED"),
            &LatestReviews::default(),
            None,
        );
        let m = merge.unwrap();
        assert!(!m.conflicts);
        assert!(!m.needs_rebase);
        assert!(!m.computing);
    }

    #[test]
    fn conflicting_maps_to_conflicts() {
        let (_, merge) = gh_state_from_fields(
            None,
            Some("CONFLICTING"),
            Some("DIRTY"),
            &LatestReviews::default(),
            None,
        );
        assert!(merge.unwrap().conflicts);
    }

    #[test]
    fn behind_maps_to_needs_rebase() {
        let (_, merge) = gh_state_from_fields(
            None,
            Some("MERGEABLE"),
            Some("BEHIND"),
            &LatestReviews::default(),
            None,
        );
        assert!(merge.unwrap().needs_rebase);
    }

    #[test]
    fn unknown_mergeable_is_computing_not_failure() {
        // GitHub computes mergeability asynchronously.
        let (_, merge) = gh_state_from_fields(
            None,
            Some("UNKNOWN"),
            Some("UNKNOWN"),
            &LatestReviews::default(),
            None,
        );
        let m = merge.unwrap();
        assert!(m.computing);
        assert!(!m.conflicts);
    }

    #[test]
    fn absent_mergeable_is_computing() {
        let (_, merge) = gh_state_from_fields(None, None, None, &LatestReviews::default(), None);
        assert!(merge.unwrap().computing);
    }

    #[test]
    fn review_decision_approved_maps_to_approved_with_authors() {
        let (approval, _) = gh_state_from_fields(
            Some("APPROVED"),
            Some("MERGEABLE"),
            Some("CLEAN"),
            &LatestReviews {
                authors: vec!["octocat".to_string()],
                approvers: vec!["octocat".to_string()],
                has_changes_requested: false,
            },
            None,
        );
        let a = approval.unwrap();
        assert!(a.approved);
        assert_eq!(a.approved_by, vec!["octocat".to_string()]);
        assert!(!a.changes_requested);
    }

    #[test]
    fn review_decision_changes_requested_maps_through() {
        let (approval, _) = gh_state_from_fields(
            Some("CHANGES_REQUESTED"),
            Some("MERGEABLE"),
            Some("BLOCKED"),
            &LatestReviews::default(),
            None,
        );
        assert!(approval.unwrap().changes_requested);
    }

    #[test]
    fn github_never_sets_counts_or_awaiting_you() {
        // canApprove has no gh equivalent, so the ● marker is unreachable.
        let (approval, _) = gh_state_from_fields(
            Some("APPROVED"),
            Some("MERGEABLE"),
            Some("CLEAN"),
            &LatestReviews {
                authors: vec!["octocat".to_string()],
                approvers: vec![],
                has_changes_requested: false,
            },
            None,
        );
        let a = approval.unwrap();
        assert_eq!(a.approvals_required, None);
        assert_eq!(a.approvals_left, None);
        assert!(!a.awaiting_you);
    }

    #[test]
    fn null_review_decision_is_pending_not_unknown() {
        // A PR with no review yet returns null; that is "pending", and the
        // axis is still known.
        let (approval, _) = gh_state_from_fields(
            None,
            Some("MERGEABLE"),
            Some("CLEAN"),
            &LatestReviews::default(),
            None,
        );
        let a = approval.unwrap();
        assert!(!a.approved);
        assert!(!a.changes_requested);
    }

    #[test]
    fn github_carries_the_current_user_through() {
        let (approval, _) = gh_state_from_fields(
            Some("APPROVED"),
            Some("MERGEABLE"),
            Some("CLEAN"),
            &LatestReviews {
                authors: vec!["octocat".to_string()],
                approvers: vec![],
                has_changes_requested: false,
            },
            Some("octocat"),
        );
        let a = approval.unwrap();
        assert_eq!(a.current_user.as_deref(), Some("octocat"));
    }

    #[test]
    fn github_you_reviewed_is_true_when_you_are_in_latest_reviews() {
        let (approval, _) = gh_state_from_fields(
            Some("APPROVED"),
            Some("MERGEABLE"),
            Some("CLEAN"),
            &LatestReviews {
                authors: vec!["octocat".to_string()],
                approvers: vec![],
                has_changes_requested: false,
            },
            Some("octocat"),
        );
        assert!(approval.unwrap().you_reviewed);
    }

    #[test]
    fn a_review_requested_again_after_you_reviewed_is_owed_again() {
        let (mut approval, _) = gh_state_from_fields(
            None,
            Some("MERGEABLE"),
            Some("CLEAN"),
            &LatestReviews {
                authors: vec!["octocat".to_string()],
                approvers: vec![],
                has_changes_requested: false,
            },
            Some("octocat"),
        );
        let reviewers = [crate::domain::mr::Reviewer {
            username: "octocat".to_string(),
            is_team: false,
        }];
        reopen_requested_review(approval.as_mut(), &reviewers);
        assert!(!approval.expect("review state").you_reviewed);
    }

    #[test]
    fn github_you_reviewed_is_false_when_someone_else_reviewed() {
        let (approval, _) = gh_state_from_fields(
            Some("APPROVED"),
            Some("MERGEABLE"),
            Some("CLEAN"),
            &LatestReviews {
                authors: vec!["someone.else".to_string()],
                approvers: vec![],
                has_changes_requested: false,
            },
            Some("octocat"),
        );
        assert!(!approval.unwrap().you_reviewed);
    }

    #[test]
    fn github_unknown_current_user_leaves_it_none() {
        let (approval, _) = gh_state_from_fields(
            Some("APPROVED"),
            Some("MERGEABLE"),
            Some("CLEAN"),
            &LatestReviews::default(),
            None,
        );
        assert_eq!(approval.unwrap().current_user, None);
    }

    // ── you_approved (CRITICAL/IMPORTANT finding: was hard-coded `false`,
    // making `ApprovedByYou` unreachable on GitHub and rendering a PR you
    // personally approved as blank "not yours" once you dropped out of
    // reviewRequests) ──

    #[test]
    fn github_you_approved_is_true_when_you_are_in_approved_authors() {
        let (approval, _) = gh_state_from_fields(
            Some("APPROVED"),
            Some("MERGEABLE"),
            Some("CLEAN"),
            &LatestReviews {
                authors: vec!["octocat".to_string()],
                approvers: vec!["octocat".to_string()],
                has_changes_requested: false,
            },
            Some("octocat"),
        );
        assert!(approval.unwrap().you_approved);
    }

    #[test]
    fn github_you_approved_is_false_when_only_someone_else_approved() {
        let (approval, _) = gh_state_from_fields(
            Some("APPROVED"),
            Some("MERGEABLE"),
            Some("CLEAN"),
            &LatestReviews {
                authors: vec!["someone.else".to_string()],
                approvers: vec!["someone.else".to_string()],
                has_changes_requested: false,
            },
            Some("octocat"),
        );
        assert!(!approval.unwrap().you_approved);
    }

    #[test]
    fn null_review_decision_falls_back_to_an_approval_in_latest_reviews() {
        // `reviewDecision` is null when the branch requires no reviews, so
        // the review list is the only approval signal left.
        let (approval, _) = gh_state_from_fields(
            None,
            Some("MERGEABLE"),
            Some("CLEAN"),
            &LatestReviews {
                authors: vec!["octocat".to_string()],
                approvers: vec!["octocat".to_string()],
                has_changes_requested: false,
            },
            None,
        );
        let a = approval.unwrap();
        assert!(a.approved);
        assert!(!a.changes_requested);
    }

    #[test]
    fn null_review_decision_falls_back_to_a_changes_requested_review() {
        let (approval, _) = gh_state_from_fields(
            None,
            Some("MERGEABLE"),
            Some("CLEAN"),
            &LatestReviews {
                authors: vec!["octocat".to_string()],
                approvers: vec![],
                has_changes_requested: true,
            },
            None,
        );
        let a = approval.unwrap();
        assert!(!a.approved);
        assert!(a.changes_requested);
    }

    #[test]
    fn null_review_decision_with_both_signals_is_not_approved() {
        // One reviewer requesting changes outweighs another reviewer's approval.
        let (approval, _) = gh_state_from_fields(
            None,
            Some("MERGEABLE"),
            Some("CLEAN"),
            &LatestReviews {
                authors: vec!["octocat".to_string(), "critic".to_string()],
                approvers: vec!["octocat".to_string()],
                has_changes_requested: true,
            },
            None,
        );
        assert!(!approval.unwrap().approved);
    }

    #[test]
    fn test_parse_github_actions_runs_with_actors() {
        let json = r#"{
            "total_count": 1,
            "workflow_runs": [
                {
                    "id": 12345,
                    "name": "CI",
                    "display_title": "Fix bug",
                    "head_branch": "main",
                    "head_sha": "abcdef123456",
                    "status": "completed",
                    "conclusion": "success",
                    "event": "push",
                    "created_at": "2026-08-27T10:00:00Z",
                    "updated_at": "2026-08-27T10:02:00Z",
                    "run_started_at": "2026-08-27T10:00:00Z",
                    "actor": { "login": "committer" },
                    "triggering_actor": { "login": "triggerer" }
                }
            ]
        }"#;

        let pipelines = parse_github_actions_runs(json).unwrap();
        assert_eq!(pipelines.len(), 1);
        let p = &pipelines[0];
        assert_eq!(p.id, 12345);
        assert_eq!(p.status, "success");
        assert_eq!(p.name, "CI");
        assert_eq!(p.display_title, "Fix bug");
        assert_eq!(p.r#ref, "main");
        assert_eq!(p.head_sha, "abcdef123456");
        assert_eq!(p.event, "push");
        assert_eq!(p.actor_login, "triggerer");
        assert_eq!(p.duration_seconds, Some(120));
    }

    #[test]
    fn run_head_commit_becomes_the_pipeline_commit_headline_and_author() {
        let json = r#"{"workflow_runs": [{
            "id": 7, "status": "completed", "conclusion": "failure", "updated_at": "",
            "head_commit": {
                "message": "Fix flaky login test\n\nThe retry hid a race.",
                "author": { "name": "Ada Lovelace", "email": "ada@example.com" }
            }
        }]}"#;

        let pipelines = parse_github_actions_runs(json).unwrap();

        assert_eq!(
            pipelines[0].commit,
            Some(CommitSummary {
                title: "Fix flaky login test".to_string(),
                author_name: "Ada Lovelace".to_string(),
            })
        );
    }

    #[test]
    fn failed_job_reason_names_its_timeout_or_its_first_failed_step() {
        let steps = [
            ("Checkout", Some("success")),
            ("Run tests", Some("failure")),
            ("Upload", Some("failure")),
        ];
        let reason = |conclusion| github_job_failure_reason(conclusion, steps.iter().copied());

        assert_eq!(
            reason(Some("failure")).as_deref(),
            Some("step \"Run tests\" failed")
        );
        assert_eq!(reason(Some("timed_out")).as_deref(), Some("timed out"));
        assert_eq!(
            github_job_failure_reason(Some("failure"), std::iter::empty()),
            None
        );
    }

    #[test]
    fn test_parse_org_repos() {
        let json = r#"[
            {"full_name": "myorg/repo1"},
            {"full_name": "myorg/repo2"}
        ]"#;
        let names = parse_group_projects(json).unwrap();
        assert_eq!(names, vec!["myorg/repo1", "myorg/repo2"]);

        // Empty array
        let empty_names = parse_group_projects("[]").unwrap();
        assert!(empty_names.is_empty());

        // Malformed / missing field
        assert!(parse_group_projects(r#"[{"id": 1}]"#).is_err());
    }

    #[test]
    fn deployment_states_query_filters_by_environment_and_caps_the_page() {
        let q = deployment_states_graphql_query("acme", "api", Some("prod\"x"), 500);
        assert!(q.contains("repository(owner:\"acme\",name:\"api\")"));
        assert!(q.contains("deployments(environments:[\"prod\\\"x\"],first:100,"));
        assert!(q.contains("orderBy:{field:CREATED_AT,direction:DESC}"));
        assert!(q.contains("nodes { databaseId latestStatus { state } }"));

        let q = deployment_states_graphql_query("acme", "api", None, 30);
        assert!(q.contains("deployments(first:30,"));
    }

    #[test]
    fn deployment_states_are_keyed_by_rest_id_in_glab_tui_words() {
        let raw = r#"{"data":{"repository":{"deployments":{"nodes":[
            {"databaseId":7785087816,"latestStatus":{"state":"SUCCESS"}},
            {"databaseId":2,"latestStatus":{"state":"FAILURE"}},
            {"databaseId":3,"latestStatus":{"state":"ERROR"}},
            {"databaseId":4,"latestStatus":{"state":"INACTIVE"}},
            {"databaseId":5,"latestStatus":{"state":"IN_PROGRESS"}},
            {"databaseId":6,"latestStatus":{"state":"QUEUED"}},
            {"databaseId":7,"latestStatus":{"state":"PENDING"}},
            {"databaseId":8,"latestStatus":{"state":"WAITING"}},
            {"databaseId":9,"latestStatus":null},
            null
        ]}}}}"#;

        let states = parse_deployment_states(raw);

        let expected = [
            (7785087816, "success"),
            (2, "failed"),
            (3, "error"),
            (4, "inactive"),
            (5, "running"),
            (6, "pending"),
            (7, "pending"),
            (8, "pending"),
        ];
        assert_eq!(states.len(), expected.len(), "{states:?}");
        for (id, status) in expected {
            assert_eq!(states.get(&id).map(String::as_str), Some(status), "{id}");
        }
    }

    #[test]
    fn deployment_states_of_a_failed_query_are_empty() {
        let raw = r#"{"data":null,"errors":[{"message":"Something went wrong"}]}"#;
        assert!(parse_deployment_states(raw).is_empty());
        assert!(parse_deployment_states("not json").is_empty());
    }

    #[test]
    fn test_pr_stack_graphql_query() {
        let q = pr_stack_graphql_query("rcieri", "glab-tui", &[101, 102]);
        assert!(q.contains("pr_101: pullRequest(number: 101)"));
        assert!(q.contains("pr_102: pullRequest(number: 102)"));
        assert!(q.contains("stack { number size }"));
        assert!(q.contains("stackEntry { position }"));
    }

    #[test]
    fn test_parse_pr_stacks_response() {
        let json = r#"{
            "data": {
                "repository": {
                    "pr_101": {
                        "number": 101,
                        "stack": { "number": 7, "size": 3 },
                        "stackEntry": { "position": 1 }
                    },
                    "pr_102": {
                        "number": 102,
                        "stack": { "number": 7, "size": 3 },
                        "stackEntry": { "position": 2 }
                    },
                    "pr_103": {
                        "number": 103,
                        "stack": null,
                        "stackEntry": null
                    }
                }
            }
        }"#;
        let stacks = parse_pr_stacks_response(json);
        assert_eq!(stacks.len(), 2);
        let s101 = stacks.get(&101).unwrap();
        assert_eq!(s101.number, 7);
        assert_eq!(s101.size, 3);
        assert_eq!(s101.position, 1);

        let s102 = stacks.get(&102).unwrap();
        assert_eq!(s102.number, 7);
        assert_eq!(s102.size, 3);
        assert_eq!(s102.position, 2);

        assert!(!stacks.contains_key(&103));
    }

    #[test]
    fn review_thread_resolution_reads_every_page_gh_paginate_prints() {
        let raw = r#"{"data":{"repository":{"pullRequest":{"reviewThreads":{
            "pageInfo":{"hasNextPage":true,"endCursor":"c1"},"nodes":[
            {"isResolved":true,"comments":{"nodes":[{"fullDatabaseId":"11"}]}},
            {"isResolved":false,"comments":{"nodes":[{"fullDatabaseId":"21"}]}}
        ]}}}}}
        {"data":{"repository":{"pullRequest":{"reviewThreads":{
            "pageInfo":{"hasNextPage":false,"endCursor":"c2"},"nodes":[
            {"isResolved":false,"comments":{"nodes":[{"fullDatabaseId":"3000000000"}]}},
            {"isResolved":true,"comments":{"nodes":[]}}
        ]}}}}}"#;
        let map = parse_review_thread_resolution(raw).unwrap();
        assert_eq!(
            map,
            HashMap::from([(11, true), (21, false), (3_000_000_000, false)])
        );
    }

    #[test]
    fn review_thread_resolution_error_names_the_unreadable_id() {
        let raw = r#"{"data":{"repository":{"pullRequest":{"reviewThreads":{
            "pageInfo":{"hasNextPage":false,"endCursor":"c1"},"nodes":[
            {"isResolved":true,"comments":{"nodes":[{"fullDatabaseId":"12a"}]}}
        ]}}}}}"#;
        let err = parse_review_thread_resolution(raw).unwrap_err();
        let message = format!("{err:#}");
        assert!(
            message.contains(r#"string "12a", expected a decimal u64"#),
            "{message}"
        );
    }

    #[test]
    fn review_thread_resolution_query_selects_the_full_database_id() {
        let q = review_thread_resolution_graphql_query("o", "r", 7);
        assert!(q.contains("comments(first:1) { nodes { fullDatabaseId } }"));
    }

    #[test]
    fn review_thread_resolution_graphql_error_on_a_later_page_is_an_error() {
        let raw = r#"{"data":{"repository":{"pullRequest":{"reviewThreads":{"nodes":[]}}}}}
            {"data":null,"errors":[{"message":"API rate limit exceeded"}]}"#;
        let err = parse_review_thread_resolution(raw).unwrap_err();
        assert_eq!(err.to_string(), "GraphQL error: API rate limit exceeded");
    }

    fn review_comment_json(id: u64, in_reply_to_id: Option<u64>) -> String {
        let in_reply_to_id = in_reply_to_id.map_or("null".to_string(), |id| id.to_string());
        format!(
            r#"{{"id":{id},"body":"comment {id}","user":{{"login":"octo"}},
            "created_at":"2026-07-06T09:00:00Z","path":"src/lib.rs","line":3,
            "side":"RIGHT","start_line":null,"in_reply_to_id":{in_reply_to_id}}}"#
        )
    }

    #[test]
    fn review_comments_on_every_page_take_their_threads_resolution() {
        let raw = format!(
            "[{},{}]\n[{},{},{}]",
            review_comment_json(11, None),
            review_comment_json(21, None),
            review_comment_json(12, Some(11)),
            review_comment_json(31, None),
            review_comment_json(41, None),
        );
        let resolution = HashMap::from([(11, true), (21, false), (31, false)]);
        let notes = parse_pr_review_comments(&raw, &resolution).unwrap();
        let states: Vec<_> = notes
            .iter()
            .map(|n| (n.id, n.discussion_id.as_deref(), n.resolvable, n.resolved))
            .collect();
        assert_eq!(
            states,
            vec![
                (Some(11), Some("11"), Some(true), Some(true)),
                (Some(21), Some("21"), Some(true), Some(false)),
                (Some(12), Some("11"), Some(true), Some(true)),
                (Some(31), Some("31"), Some(true), Some(false)),
                (Some(41), Some("41"), Some(false), None),
            ]
        );
    }

    #[test]
    fn pr_conversation_lists_comments_and_review_summaries_as_general_notes() {
        let raw = r#"{
            "comments": [
                {"id": "IC_kwDOA", "author": {"login": "alice"}, "body": "Can this land today?",
                 "createdAt": "2026-11-03T02:55:00Z",
                 "url": "https://github.com/acme/api/pull/7#issuecomment-6594253981"}
            ],
            "reviews": [
                {"id": "PRR_kwDOB", "author": {"login": "bob"}, "body": "Rename the flag first.",
                 "submittedAt": "2026-11-02T08:31:26Z", "state": "CHANGES_REQUESTED"},
                {"id": "PRR_kwDOC", "author": {"login": "bob"}, "body": "",
                 "submittedAt": "2026-11-02T08:45:19Z", "state": "APPROVED"},
                {"id": "PRR_kwDOD", "author": {"login": "carol"}, "body": "Draft thoughts",
                 "submittedAt": null, "state": "PENDING"}
            ]
        }"#;
        let notes = parse_pr_conversation(raw).unwrap();
        let summary: Vec<_> = notes
            .iter()
            .map(|n| {
                (
                    n.id,
                    n.discussion_id.as_deref(),
                    n.author.username.as_str(),
                    n.body.as_str(),
                    n.created_at.as_str(),
                    n.position.is_none(),
                    n.resolvable,
                    n.kind,
                )
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                (
                    Some(6594253981),
                    Some("IC_kwDOA"),
                    "alice",
                    "Can this land today?",
                    "2026-11-03T02:55:00Z",
                    true,
                    Some(false),
                    NoteKind::Conversation,
                ),
                (
                    None,
                    Some("PRR_kwDOB"),
                    "bob",
                    "Rename the flag first.",
                    "2026-11-02T08:31:26Z",
                    true,
                    Some(false),
                    NoteKind::ReviewSummary(ReviewState::ChangesRequested),
                ),
            ]
        );
    }

    #[test]
    fn conversation_comment_without_an_issue_comment_url_has_no_rest_id() {
        let raw = r#"{"comments": [{"id": "IC_kwDOA", "author": null, "body": "Hi",
            "createdAt": "2026-11-03T02:55:00Z", "url": ""}], "reviews": []}"#;
        let notes = parse_pr_conversation(raw).unwrap();
        assert_eq!(notes[0].id, None);
        assert_eq!(notes[0].author.username, "");
    }

    #[test]
    fn review_thread_resolution_graphql_errors_are_errors() {
        let raw = r#"{"data":null,"errors":[{"message":"Could not resolve to a Repository"}]}"#;
        let err = parse_review_thread_resolution(raw).unwrap_err();
        assert!(err.to_string().contains("Could not resolve"));
    }

    #[test]
    fn stack_query_response_carries_the_prs_position_and_its_entries_in_order() {
        let json = r#"{
            "data": {
                "repository": {
                    "pullRequest": {
                        "stackEntry": { "position": 2 },
                        "stack": {
                            "number": 7,
                            "size": 3,
                            "entries": {
                                "nodes": [
                                    {
                                        "position": 2,
                                        "pullRequest": {
                                            "number": 102,
                                            "title": "Middle PR",
                                            "state": "OPEN",
                                            "isDraft": false
                                        }
                                    },
                                    {
                                        "position": 1,
                                        "pullRequest": {
                                            "number": 101,
                                            "title": "Base PR",
                                            "state": "MERGED",
                                            "isDraft": false
                                        }
                                    },
                                    {
                                        "position": 3,
                                        "pullRequest": {
                                            "number": 103,
                                            "title": "Top PR",
                                            "state": "OPEN",
                                            "isDraft": true
                                        }
                                    }
                                ]
                            }
                        }
                    }
                }
            }
        }"#;
        let stack = parse_pr_stack_entries_response(json).unwrap().unwrap();
        let entry =
            |position, number, title: &str, state: &str, is_draft| crate::domain::mr::StackEntry {
                position,
                number,
                title: title.to_string(),
                state: state.to_string(),
                is_draft,
            };
        assert_eq!(
            stack,
            crate::domain::mr::PrStack {
                info: crate::domain::mr::StackInfo {
                    number: 7,
                    size: 3,
                    position: 2,
                },
                entries: vec![
                    entry(1, 101, "Base PR", "merged", false),
                    entry(2, 102, "Middle PR", "open", false),
                    entry(3, 103, "Top PR", "open", true),
                ],
            }
        );
    }

    #[test]
    fn stack_query_response_without_a_stack_entry_means_not_stacked() {
        let json = r#"{"data":{"repository":{"pullRequest":{"stackEntry":null,"stack":null}}}}"#;
        assert_eq!(parse_pr_stack_entries_response(json).unwrap(), None);
    }

    #[test]
    fn merge_args_pass_exactly_one_explicit_method_flag() {
        assert_eq!(
            GhBackend::merge_args("owner/repo", 42, MergeMethod::Squash, true, true),
            vec![
                "pr",
                "merge",
                "42",
                "-R",
                "owner/repo",
                "--squash",
                "--delete-branch",
                "--auto"
            ]
        );
        assert_eq!(
            GhBackend::merge_args("owner/repo", 42, MergeMethod::Rebase, false, false),
            vec!["pr", "merge", "42", "-R", "owner/repo", "--rebase"]
        );
        assert_eq!(
            GhBackend::merge_args("owner/repo", 42, MergeMethod::Merge, false, false),
            vec!["pr", "merge", "42", "-R", "owner/repo", "--merge"]
        );
    }

    #[test]
    fn repo_merge_settings_list_only_the_allowed_methods_and_keep_the_viewer_default() {
        let methods = parse_repo_merge_methods(
            r#"{"mergeCommitAllowed":false,"squashMergeAllowed":true,"rebaseMergeAllowed":true,"viewerDefaultMergeMethod":"REBASE"}"#,
        )
        .unwrap();
        assert_eq!(
            methods.allowed(),
            &[MergeMethod::Squash, MergeMethod::Rebase]
        );
        assert_eq!(methods.preferred(), MergeMethod::Rebase);
    }

    #[test]
    fn a_viewer_default_the_repo_no_longer_allows_falls_back_to_squash() {
        let methods = parse_repo_merge_methods(
            r#"{"mergeCommitAllowed":true,"squashMergeAllowed":true,"rebaseMergeAllowed":false,"viewerDefaultMergeMethod":"REBASE"}"#,
        )
        .unwrap();
        assert_eq!(methods.preferred(), MergeMethod::Squash);
    }

    #[test]
    fn a_viewer_default_this_build_does_not_know_is_no_preference() {
        let methods = parse_repo_merge_methods(
            r#"{"mergeCommitAllowed":true,"squashMergeAllowed":false,"rebaseMergeAllowed":true,"viewerDefaultMergeMethod":"AUTO"}"#,
        )
        .unwrap();
        assert_eq!(
            methods.allowed(),
            &[MergeMethod::Merge, MergeMethod::Rebase]
        );
        assert_eq!(methods.preferred(), MergeMethod::Merge);
    }

    #[test]
    fn a_repo_allowing_no_merge_method_is_an_error() {
        let error = parse_repo_merge_methods(
            r#"{"mergeCommitAllowed":false,"squashMergeAllowed":false,"rebaseMergeAllowed":false}"#,
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "the repository allows no merge method");
    }

    #[test]
    fn only_githubs_too_large_diff_error_triggers_the_local_fallback() {
        let too_large = anyhow::anyhow!(
            "gh command failed: could not find pull request diff: HTTP 406: Sorry, the diff \
             exceeded the maximum number of lines (20000) \
             (https://api.github.com/repos/o/r/pulls/1)\nPullRequest.diff too_large"
        );
        let not_found = anyhow::anyhow!(
            "gh command failed: GraphQL: Could not resolve to a PullRequest with the number of 9."
        );
        assert!(is_pr_diff_too_large(&too_large));
        assert!(!is_pr_diff_too_large(&not_found));
    }

    fn reviewed_commits(json: &str) -> GhPrReviewedCommits {
        serde_json::from_str(json).expect("valid reviews")
    }

    const HEAD_SHA: &str = "cccccccccccccccccccccccccccccccccccccccc";
    const BASE_SHA: &str = "dddddddddddddddddddddddddddddddddddddddd";
    const FIRST_SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const SECOND_SHA: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn review_json(login: &str, state: &str, submitted_at: &str, oid: &str) -> String {
        format!(
            r#"{{"author":{{"login":"{login}"}},"state":"{state}","submittedAt":"{submitted_at}","commit":{{"oid":"{oid}"}}}}"#
        )
    }

    fn pr_json(reviews: &[String]) -> String {
        format!(
            r#"{{"headRefOid":"{HEAD_SHA}","baseRefOid":"{BASE_SHA}","reviews":[{}]}}"#,
            reviews.join(",")
        )
    }

    #[test]
    fn viewer_reviewed_range_takes_the_latest_submitted_review_of_the_viewer() {
        let pr = reviewed_commits(&pr_json(&[
            review_json("octocat", "COMMENTED", "2026-07-02T10:00:00Z", SECOND_SHA),
            review_json("octocat", "APPROVED", "2026-07-01T10:00:00Z", FIRST_SHA),
        ]));
        assert_eq!(
            viewer_reviewed_range("octocat", pr),
            Some(ReviewedRange {
                reviewed_sha: SECOND_SHA.to_string(),
                head_sha: HEAD_SHA.to_string(),
                base_sha: BASE_SHA.to_string(),
            })
        );
    }

    #[test]
    fn viewer_reviewed_range_ignores_pending_reviews() {
        let pr = reviewed_commits(&pr_json(&[
            review_json("octocat", "COMMENTED", "2026-07-01T10:00:00Z", FIRST_SHA),
            review_json("octocat", "PENDING", "2026-07-03T10:00:00Z", SECOND_SHA),
        ]));
        assert_eq!(
            viewer_reviewed_range("octocat", pr).map(|range| range.reviewed_sha),
            Some(FIRST_SHA.to_string())
        );
    }

    #[test]
    fn viewer_reviewed_range_ignores_reviews_of_other_users() {
        let pr = reviewed_commits(&pr_json(&[review_json(
            "hubot",
            "APPROVED",
            "2026-07-01T10:00:00Z",
            FIRST_SHA,
        )]));
        assert_eq!(viewer_reviewed_range("octocat", pr), None);
    }

    #[test]
    fn viewer_reviewed_range_matches_the_login_case_insensitively() {
        let pr = reviewed_commits(&pr_json(&[review_json(
            "OctoCat",
            "APPROVED",
            "2026-07-01T10:00:00Z",
            FIRST_SHA,
        )]));
        assert!(viewer_reviewed_range("octocat", pr).is_some());
    }

    #[test]
    fn viewer_reviewed_range_is_none_without_reviews() {
        let pr = reviewed_commits(&pr_json(&[]));
        assert_eq!(viewer_reviewed_range("octocat", pr), None);
    }

    #[test]
    fn github_issue_json_carries_issue_type_parent_and_severity_label() {
        let issues = parse_gh_issues(
            r#"[{"number": 7, "title": "Outage", "state": "OPEN",
                 "url": "https://github.com/acme/app/issues/7",
                 "labels": [{"name": "Severity::S1"}],
                 "author": {"login": "ana"}, "body": "", "createdAt": "2026-07-01T00:00:00Z",
                 "updatedAt": "2026-07-02T00:00:00Z", "closedAt": null, "milestone": null,
                 "assignees": [],
                 "issueType": {"id": "IT_1", "name": "Incident", "color": "RED"},
                 "parent": {"id": "I_9", "number": 3, "state": "OPEN", "title": "Reliability",
                            "url": "https://github.com/acme/app/issues/3"}}]"#,
        )
        .unwrap();

        let issue = &issues[0];
        assert_eq!(issue.issue_type, Some(IssueType::Named("Incident".into())));
        assert!(issue.is_incident());
        assert_eq!(issue.severity, Some(Severity::S1));
        assert_eq!(
            issue.epic,
            Some(EpicRef {
                id: 0,
                iid: 3,
                title: "Reliability".into(),
                url: "https://github.com/acme/app/issues/3".into(),
            })
        );
    }

    #[test]
    fn only_s1_to_s4_severity_labels_give_a_github_issue_its_severity() {
        let issue_with = |labels: &str| {
            let raw = format!(
                r#"[{{"number": 7, "title": "Outage", "state": "OPEN", "url": "u",
                     "labels": {labels}, "author": null, "body": null,
                     "createdAt": "2026-07-01T00:00:00Z", "updatedAt": "2026-07-02T00:00:00Z",
                     "issueType": null, "parent": null}}]"#
            );
            parse_gh_issues(&raw).unwrap().remove(0)
        };

        assert_eq!(
            issue_with(r#"[{"name": "severity::critical"}]"#).severity,
            None
        );
        assert_eq!(
            issue_with(r#"[{"name": "severity::later"}, {"name": "severity::S2"}]"#).severity,
            Some(Severity::S2)
        );
    }

    #[test]
    fn a_type_label_stands_in_for_an_issue_type_the_repository_lacks() {
        let issues = parse_gh_issues(
            r#"[{"number": 8, "title": "Chore", "state": "OPEN", "url": "u",
                 "labels": [{"name": "type::task"}], "author": null, "body": null,
                 "createdAt": "2026-07-01T00:00:00Z", "updatedAt": "2026-07-02T00:00:00Z",
                 "issueType": null, "parent": null}]"#,
        )
        .unwrap();

        assert_eq!(issues[0].issue_type, Some(IssueType::Task));
        assert_eq!(issues[0].epic, None);
    }

    #[test]
    fn an_empty_type_label_does_not_hide_the_one_after_it() {
        let labels = ["type::", "type::task"].map(String::from);

        assert_eq!(classify_gh_issue_type(None, &labels), Some(IssueType::Task));
        assert_eq!(classify_gh_issue_type(None, &labels[..1]), None);
    }

    #[test]
    fn the_issue_types_query_names_the_repository() {
        assert_eq!(
            issue_types_graphql_query("acme", "app"),
            "{ repository(owner:\"acme\",name:\"app\") { issueTypes(first:50) { nodes { name } } } }"
        );
    }

    #[test]
    fn issue_type_names_are_read_from_the_reply() {
        let names = parse_issue_type_names(
            r#"{"data":{"repository":{"issueTypes":{"nodes":[{"name":"Task"},{"name":"Bug"}]}}}}"#,
        )
        .unwrap();

        assert_eq!(names, ["Task", "Bug"]);
    }

    #[test]
    fn a_repository_without_issue_types_lists_none() {
        let names =
            parse_issue_type_names(r#"{"data":{"repository":{"issueTypes":null}}}"#).unwrap();

        assert!(names.is_empty());
    }

    #[test]
    fn a_reply_without_the_repository_is_an_error() {
        assert!(parse_issue_type_names(r#"{"data":{"repository":null}}"#).is_err());
    }

    #[test]
    fn swapping_a_label_removes_the_old_one_and_adds_the_new_one() {
        assert_eq!(
            label_swap_args(["severity::S1"], Some("severity::S3".into())),
            [
                "--remove-label",
                "severity::S1",
                "--add-label",
                "severity::S3"
            ]
        );
        assert_eq!(
            label_swap_args(["severity::S1"], None),
            ["--remove-label", "severity::S1"]
        );
        assert_eq!(
            label_swap_args(["severity::S1"], Some("severity::S1".into())),
            ["--add-label", "severity::S1"]
        );
    }

    #[test]
    fn clearing_a_severity_takes_off_every_severity_label_the_issue_has() {
        assert_eq!(
            label_swap_args(["severity::S1", "severity::S1", "Severity::S2"], None),
            [
                "--remove-label",
                "severity::S1",
                "--remove-label",
                "Severity::S2"
            ]
        );
        assert_eq!(
            label_swap_args(
                ["severity::S1", "severity::S2"],
                Some("severity::S2".into())
            ),
            [
                "--remove-label",
                "severity::S1",
                "--add-label",
                "severity::S2"
            ]
        );
    }

    #[test]
    fn a_label_is_taken_off_in_the_spelling_the_issue_has() {
        let outdated =
            |from, on_issue: &[&'static str], prefix| outdated_labels(Some(from), on_issue, prefix);

        assert_eq!(
            outdated("severity::S2", &["severity:: S2"], SEVERITY_LABEL_PREFIX),
            ["severity:: S2"]
        );
        assert_eq!(
            outdated("type::bug", &["Type::Bug"], TYPE_LABEL_PREFIX),
            ["Type::Bug"]
        );
    }

    #[test]
    fn a_label_saved_after_the_labels_were_listed_is_taken_off_too() {
        assert_eq!(
            outdated_labels(
                Some("severity::S3"),
                &["severity::S2"],
                SEVERITY_LABEL_PREFIX
            ),
            ["severity::S3", "severity::S2"]
        );
    }

    #[test]
    fn a_label_holding_a_comma_reaches_gh_as_one_csv_field() {
        assert_eq!(
            label_swap_args(["type::Bug,triage", "type::task"], None),
            [
                "--remove-label",
                "\"type::Bug,triage\"",
                "--remove-label",
                "type::task"
            ]
        );
    }

    #[test]
    fn parse_gh_search_issues_normalizes_open_state_for_preview_and_dashboard() {
        let raw = r#"{
            "total_count": 2,
            "items": [
                {
                    "number": 5,
                    "title": "Org issue open",
                    "state": "open",
                    "labels": [],
                    "user": { "login": "octocat" },
                    "body": "Open issue in org search.",
                    "created_at": "2026-10-01T00:00:00Z",
                    "updated_at": "2026-10-02T00:00:00Z",
                    "closed_at": null,
                    "milestone": null,
                    "assignees": [],
                    "html_url": "https://github.com/acme/project-b/issues/5",
                    "repository_url": "https://api.github.com/repos/acme/project-b"
                },
                {
                    "number": 6,
                    "title": "Org issue closed",
                    "state": "closed",
                    "labels": [],
                    "user": { "login": "octocat" },
                    "body": "Closed issue in org search.",
                    "created_at": "2026-10-01T00:00:00Z",
                    "updated_at": "2026-10-02T00:00:00Z",
                    "closed_at": "2026-10-03T00:00:00Z",
                    "milestone": null,
                    "assignees": [],
                    "html_url": "https://github.com/acme/project-b/issues/6",
                    "repository_url": "https://api.github.com/repos/acme/project-b"
                }
            ]
        }"#;

        let issues = parse_gh_search_issues(raw).unwrap();
        assert_eq!(issues.len(), 2);
        assert_eq!(issues[0].state, "opened");
        assert_eq!(issues[1].state, "closed");

        let preview = crate::entity_editor::build_issue_document(&issues[0], true, false);
        let state_field = preview
            .fields
            .iter()
            .find(|f| f.label == "State")
            .expect("State field in issue preview");
        assert_eq!(state_field.value, "OPEN");

        let now =
            crate::domain::dashboard::Now::current(crate::domain::dashboard::IdleDays::default());
        assert_eq!(
            crate::domain::dashboard::IssueQueue::Open.count(
                &issues,
                crate::domain::dashboard::Person::Everyone,
                now,
            ),
            1
        );
    }
}

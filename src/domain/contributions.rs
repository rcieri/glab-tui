//! Commits, comments, review threads and reviews people made in a project,
//! read from its activity feed (GitLab project events, GitHub repository
//! events). Opening and closing issues and MRs/PRs are left out: the issue
//! and MR/PR lists already carry them. Merging one through the web UI shows
//! up as an ordinary push by whoever clicked merge: the feed gives no way to
//! tell a merge commit's push apart from any other, so it counts as a
//! commit like any other push.
//!
//! `list_contributions` pages `RepoOps::list_contribution_page` back
//! `HISTORY_DAYS` (30) until `ContributionHistory::add_page` reaches that
//! date or `FeedPage::is_last` is set (empty page on GitLab, since GitLab
//! filters unreadable events after paging; short page on GitHub), capped at
//! `MAX_GITLAB_PAGES` (10) / `MAX_GITHUB_PAGES` (3). `cut_off_at` records
//! where a short read stopped, and a failed page after the first stops with
//! `read_error` and keeps earlier pages.

use crate::domain::client::GitlabClient;
use crate::scope::Scope;
use crate::utils::format::parse_rfc3339;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use std::collections::HashSet;

/// Feed events per page.
pub const EVENTS_PER_PAGE: usize = 100;
/// How far back the Dashboard reads the feed: its longest activity window.
pub const HISTORY_DAYS: i64 = 30;
/// GitLab filters the feed by date, so paging only stops a busy project
/// from costing too many calls.
const MAX_GITLAB_PAGES: usize = 10;
/// GitHub serves at most 300 events of a repository and refuses later pages.
const MAX_GITHUB_PAGES: usize = 3;

/// One page of the activity feed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FeedPage {
    pub contributions: Vec<Contribution>,
    /// The feed has nothing older. GitLab drops the events the token cannot
    /// see after paging, so a short page can sit mid-feed and only an empty
    /// page ends it. A short GitHub page does.
    pub is_last: bool,
    /// RFC 3339 time of the page's oldest event.
    pub oldest_at: Option<String>,
}

/// The feed read back to a point in time.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContributionHistory {
    pub contributions: Vec<Contribution>,
    /// The oldest event read when the page cap or a failed page stopped the
    /// read short of `since`. `None` when the history covers `since` or holds
    /// the whole feed.
    pub cut_off_at: Option<String>,
    /// Why reading stopped at `cut_off_at` when a page after the first
    /// failed, so the history is short for a reason a retry may fix.
    pub read_error: Option<String>,
}

impl ContributionHistory {
    /// Adds a page read newest first and keeps its contributions made after
    /// `since` and not already held. Offset paging can hand back an event a
    /// previous page already carried when a new one arrives mid-read and
    /// shifts every later page by one, so a page's events are also checked
    /// against the ids already in `contributions`. Returns whether reading
    /// can stop: the page reached back to `since`, or the feed has nothing
    /// older.
    pub fn add_page(&mut self, page: FeedPage, since: DateTime<Utc>) -> bool {
        let reaches_since = page
            .oldest_at
            .as_deref()
            .and_then(parse_rfc3339)
            .is_some_and(|oldest| oldest <= since);
        let is_last = page.is_last;
        let known_ids: HashSet<&str> = self.contributions.iter().map(|c| c.id.as_str()).collect();
        let kept: Vec<Contribution> = page
            .contributions
            .into_iter()
            .filter(|c| c.made_at > since && !known_ids.contains(c.id.as_str()))
            .collect();
        self.contributions.extend(kept);
        self.cut_off_at = if reaches_since || is_last {
            None
        } else {
            page.oldest_at
        };
        reaches_since || is_last
    }
}

/// The feed of the last `HISTORY_DAYS` days, read page by page.
pub async fn list_contributions(
    client: &GitlabClient,
    scope: &Scope,
    now: DateTime<Utc>,
) -> anyhow::Result<ContributionHistory> {
    let since = now - chrono::Duration::days(HISTORY_DAYS);
    let max_pages = if client.backend.kind().is_github() {
        MAX_GITHUB_PAGES
    } else {
        MAX_GITLAB_PAGES
    };
    let day = since.date_naive();
    read_history(max_pages, since, move |page| {
        client.backend.list_contribution_page(scope, day, page)
    })
    .await
}

/// Reads up to `max_pages` pages back to `since`. A failed first page fails
/// the read, while a later one ends it with the pages already read and the
/// failure in `read_error`.
async fn read_history<F, Fut>(
    max_pages: usize,
    since: DateTime<Utc>,
    mut read_page: F,
) -> anyhow::Result<ContributionHistory>
where
    F: FnMut(usize) -> Fut,
    Fut: Future<Output = anyhow::Result<FeedPage>>,
{
    let mut history = ContributionHistory::default();
    for page in 1..=max_pages {
        match read_page(page).await {
            Ok(feed) => {
                if history.add_page(feed, since) {
                    return Ok(history);
                }
            }
            Err(e) if page == 1 => return Err(e),
            Err(e) => {
                history.read_error = Some(e.to_string());
                return Ok(history);
            }
        }
    }
    Ok(history)
}

const SHORT_SHA_CHARS: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContributionKind {
    Commit,
    Comment,
    /// A comment in a discussion thread or on a diff line.
    ThreadComment,
    /// A verdict on an MR/PR: a GitLab approval, or a GitHub review whose
    /// state is approved or changes requested. A GitHub review with no
    /// verdict (state `commented`) is a `Comment` when it has a body, and
    /// counts as nothing by itself otherwise, since its inline comments
    /// arrive as `ThreadComment` events.
    Review,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetKind {
    Issue,
    MergeRequest,
}

/// The issue or MR/PR a contribution was made on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContributionTarget {
    pub kind: TargetKind,
    pub iid: u64,
    /// `None` when the feed event names none, as GitHub's review events do.
    pub title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Contribution {
    /// The feed event's id, carried through so `ContributionHistory` can
    /// tell an event offset paging served twice from a genuinely new one.
    pub id: String,
    pub author: String,
    pub kind: ContributionKind,
    /// RFC 3339, for display.
    pub created_at: String,
    /// `created_at` parsed once, so comparisons against a window's start
    /// never reparse the same string on every frame.
    pub made_at: DateTime<Utc>,
    /// The commit title, the comment's first line, or the review verdict.
    pub summary: String,
    pub target: Option<ContributionTarget>,
    /// The branch and short SHA of a commit, or the file a diff comment is on.
    pub location: Option<String>,
}

fn first_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default()
        .to_string()
}

fn short_sha(sha: &str) -> &str {
    sha.get(..SHORT_SHA_CHARS).unwrap_or(sha)
}

fn branch_name(r#ref: &str) -> &str {
    r#ref.strip_prefix("refs/heads/").unwrap_or(r#ref)
}

#[derive(Deserialize)]
struct GlEvent {
    #[serde(default)]
    id: u64,
    action_name: String,
    #[serde(default)]
    author_username: String,
    created_at: String,
    #[serde(default)]
    target_type: Option<String>,
    #[serde(default)]
    target_iid: Option<u64>,
    #[serde(default)]
    target_title: Option<String>,
    #[serde(default)]
    push_data: Option<GlPushData>,
    #[serde(default)]
    note: Option<GlNote>,
}

#[derive(Deserialize)]
struct GlPushData {
    #[serde(default)]
    commit_count: u64,
    #[serde(default)]
    r#ref: Option<String>,
    #[serde(default)]
    ref_type: Option<String>,
    #[serde(default)]
    commit_to: Option<String>,
    #[serde(default)]
    commit_title: Option<String>,
}

#[derive(Deserialize)]
struct GlNote {
    #[serde(default)]
    body: String,
    #[serde(default)]
    noteable_type: Option<String>,
    #[serde(default)]
    noteable_iid: Option<u64>,
    #[serde(default)]
    position: Option<GlNotePosition>,
}

#[derive(Deserialize)]
struct GlNotePosition {
    #[serde(default)]
    new_path: Option<String>,
}

fn gitlab_target_kind(noteable_type: &str) -> Option<TargetKind> {
    match noteable_type {
        "Issue" => Some(TargetKind::Issue),
        "MergeRequest" => Some(TargetKind::MergeRequest),
        _ => None,
    }
}

fn gitlab_contribution(event: GlEvent) -> Option<Contribution> {
    let made_at = parse_rfc3339(&event.created_at)?;
    let id = event.id.to_string();
    let base = |kind, summary, target, location| Contribution {
        id: id.clone(),
        author: event.author_username.clone(),
        kind,
        created_at: event.created_at.clone(),
        made_at,
        summary,
        target,
        location,
    };
    if let Some(push) = &event.push_data {
        if push.commit_count == 0 || push.ref_type.as_deref() == Some("tag") {
            return None;
        }
        let branch = push.r#ref.as_deref().unwrap_or_default();
        let sha = push.commit_to.as_deref().map(short_sha).unwrap_or_default();
        let mut summary = push.commit_title.clone().unwrap_or_default();
        if push.commit_count > 1 {
            summary = format!("{summary} (+{} more)", push.commit_count - 1);
        }
        return Some(base(
            ContributionKind::Commit,
            summary,
            None,
            Some(format!("{branch} {sha}").trim().to_string()),
        ));
    }
    if let Some(note) = &event.note {
        let target = note
            .noteable_type
            .as_deref()
            .and_then(gitlab_target_kind)
            .zip(note.noteable_iid)
            .map(|(kind, iid)| ContributionTarget {
                kind,
                iid,
                title: event.target_title.clone(),
            });
        let kind = match event.target_type.as_deref() {
            Some("DiffNote" | "DiscussionNote") => ContributionKind::ThreadComment,
            _ => ContributionKind::Comment,
        };
        let path = note.position.as_ref().and_then(|p| p.new_path.clone());
        return Some(base(kind, first_line(&note.body), target, path));
    }
    if event.action_name == "approved" {
        let target = event.target_iid.map(|iid| ContributionTarget {
            kind: TargetKind::MergeRequest,
            iid,
            title: event.target_title.clone(),
        });
        return Some(base(
            ContributionKind::Review,
            "approved".to_string(),
            target,
            None,
        ));
    }
    None
}

/// Contributions in a GitLab `/projects/:id/events` reply, newest first.
pub fn parse_gitlab_events(raw: &str) -> anyhow::Result<FeedPage> {
    let events: Vec<GlEvent> = serde_json::from_str(raw)?;
    Ok(FeedPage {
        is_last: events.is_empty(),
        oldest_at: events.last().map(|e| e.created_at.clone()),
        contributions: events.into_iter().filter_map(gitlab_contribution).collect(),
    })
}

#[derive(Deserialize)]
struct GhEvent {
    #[serde(default)]
    id: String,
    r#type: String,
    actor: GhActor,
    created_at: String,
    #[serde(default)]
    payload: serde_json::Value,
}

#[derive(Deserialize)]
struct GhActor {
    login: String,
}

#[derive(Deserialize)]
struct GhPushPayload {
    #[serde(default)]
    r#ref: String,
    #[serde(default)]
    head: String,
    /// Total commits in the push, including any the payload truncates out of
    /// `commits`.
    #[serde(default)]
    size: Option<u64>,
    /// Like `size` but excluding commits already known from a force-push,
    /// GitHub's more accurate count when both are present.
    #[serde(default)]
    distinct_size: Option<u64>,
    #[serde(default)]
    commits: Vec<GhPushCommit>,
}

#[derive(Deserialize)]
struct GhPushCommit {
    #[serde(default)]
    sha: String,
    #[serde(default)]
    message: String,
}

#[derive(Deserialize)]
struct GhIssueCommentPayload {
    #[serde(default)]
    action: String,
    comment: GhComment,
    issue: GhIssue,
}

#[derive(Deserialize)]
struct GhIssue {
    number: u64,
    #[serde(default)]
    title: Option<String>,
    /// Present when the issue is a pull request.
    #[serde(default)]
    pull_request: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct GhComment {
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    path: Option<String>,
}

#[derive(Deserialize)]
struct GhPullRequest {
    number: u64,
}

#[derive(Deserialize)]
struct GhReviewCommentPayload {
    #[serde(default)]
    action: String,
    comment: GhComment,
    pull_request: GhPullRequest,
}

#[derive(Deserialize)]
struct GhReviewPayload {
    #[serde(default)]
    action: String,
    review: GhReview,
    pull_request: GhPullRequest,
}

#[derive(Deserialize)]
struct GhReview {
    #[serde(default)]
    state: String,
    #[serde(default)]
    body: Option<String>,
}

fn pull_request_target(pr: GhPullRequest) -> ContributionTarget {
    ContributionTarget {
        kind: TargetKind::MergeRequest,
        iid: pr.number,
        title: None,
    }
}

/// One feed event as contributions: a push yields one `Commit`, summarised
/// like the GitLab parser (the newest commit's title plus a `(+N more)`
/// suffix when more were pushed), or `"pushed to <branch>"` when the feed
/// leaves the commits out.
fn github_contributions(event: GhEvent) -> Vec<Contribution> {
    let Some(made_at) = parse_rfc3339(&event.created_at) else {
        return Vec::new();
    };
    let id = event.id;
    let author = event.actor.login;
    let created_at = event.created_at;
    let base = |kind, summary, target, location| Contribution {
        id: id.clone(),
        author: author.clone(),
        kind,
        created_at: created_at.clone(),
        made_at,
        summary,
        target,
        location,
    };
    match event.r#type.as_str() {
        "PushEvent" => {
            let Ok(push) = serde_json::from_value::<GhPushPayload>(event.payload) else {
                return Vec::new();
            };
            if push.r#ref.starts_with("refs/tags/") {
                return Vec::new();
            }
            let branch = branch_name(&push.r#ref);
            let Some(newest) = push.commits.last() else {
                return vec![base(
                    ContributionKind::Commit,
                    format!("pushed to {branch}"),
                    None,
                    Some(
                        format!("{branch} {}", short_sha(&push.head))
                            .trim()
                            .to_string(),
                    ),
                )];
            };
            let commit_count = push
                .distinct_size
                .or(push.size)
                .map_or(push.commits.len(), |n| n as usize)
                .max(push.commits.len());
            let mut summary = first_line(&newest.message);
            if commit_count > 1 {
                summary = format!("{summary} (+{} more)", commit_count - 1);
            }
            vec![base(
                ContributionKind::Commit,
                summary,
                None,
                Some(format!("{branch} {}", short_sha(&newest.sha))),
            )]
        }
        "IssueCommentEvent" => {
            let Ok(payload) = serde_json::from_value::<GhIssueCommentPayload>(event.payload) else {
                return Vec::new();
            };
            if payload.action != "created" {
                return Vec::new();
            }
            let kind = if payload.issue.pull_request.is_some() {
                TargetKind::MergeRequest
            } else {
                TargetKind::Issue
            };
            vec![base(
                ContributionKind::Comment,
                first_line(payload.comment.body.as_deref().unwrap_or_default()),
                Some(ContributionTarget {
                    kind,
                    iid: payload.issue.number,
                    title: payload.issue.title,
                }),
                None,
            )]
        }
        "PullRequestReviewCommentEvent" => {
            let Ok(payload) = serde_json::from_value::<GhReviewCommentPayload>(event.payload)
            else {
                return Vec::new();
            };
            if payload.action != "created" {
                return Vec::new();
            }
            vec![base(
                ContributionKind::ThreadComment,
                first_line(payload.comment.body.as_deref().unwrap_or_default()),
                Some(pull_request_target(payload.pull_request)),
                payload.comment.path,
            )]
        }
        "PullRequestReviewEvent" => {
            let Ok(payload) = serde_json::from_value::<GhReviewPayload>(event.payload) else {
                return Vec::new();
            };
            if payload.action != "created" {
                return Vec::new();
            }
            let (kind, summary) = match payload.review.state.to_lowercase().as_str() {
                "approved" => (ContributionKind::Review, "approved".to_string()),
                "changes_requested" => (ContributionKind::Review, "requested changes".to_string()),
                "commented" => match payload.review.body.as_deref().map(first_line) {
                    Some(summary) if !summary.is_empty() => (ContributionKind::Comment, summary),
                    _ => return Vec::new(),
                },
                _ => return Vec::new(),
            };
            vec![base(
                kind,
                summary,
                Some(pull_request_target(payload.pull_request)),
                None,
            )]
        }
        _ => Vec::new(),
    }
}

/// Contributions in a GitHub `/repos/{owner}/{repo}/events` reply, newest
/// first.
pub fn parse_github_events(raw: &str) -> anyhow::Result<FeedPage> {
    let events: Vec<GhEvent> = serde_json::from_str(raw)?;
    Ok(FeedPage {
        is_last: events.len() < EVENTS_PER_PAGE,
        oldest_at: events.last().map(|e| e.created_at.clone()),
        contributions: events.into_iter().flat_map(github_contributions).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(times: &[&str]) -> FeedPage {
        FeedPage {
            contributions: times
                .iter()
                .enumerate()
                .map(|(i, at)| Contribution {
                    id: i.to_string(),
                    author: "ada".to_string(),
                    kind: ContributionKind::Commit,
                    created_at: at.to_string(),
                    made_at: parse_rfc3339(at).expect("valid time"),
                    summary: String::new(),
                    target: None,
                    location: None,
                })
                .collect(),
            is_last: false,
            oldest_at: times.last().map(|at| at.to_string()),
        }
    }

    fn last_page(times: &[&str]) -> FeedPage {
        FeedPage {
            is_last: true,
            ..page(times)
        }
    }

    fn since() -> DateTime<Utc> {
        parse_rfc3339("2026-10-01T00:00:00Z").expect("valid time")
    }

    #[test]
    fn reading_stops_at_a_page_reaching_back_past_since_and_drops_older_events() {
        let mut history = ContributionHistory::default();

        let is_done = history.add_page(
            page(&["2026-10-05T00:00:00Z", "2026-09-30T00:00:00Z"]),
            since(),
        );

        assert!(is_done);
        assert_eq!(history.contributions.len(), 1);
        assert_eq!(history.cut_off_at, None);
    }

    #[test]
    fn a_full_page_short_of_since_asks_for_more_and_records_where_it_stopped() {
        let mut history = ContributionHistory::default();

        let is_done = history.add_page(page(&["2026-10-05T00:00:00Z"]), since());

        assert!(!is_done);
        assert_eq!(history.cut_off_at.as_deref(), Some("2026-10-05T00:00:00Z"));
    }

    #[test]
    fn the_last_page_ends_the_feed_even_before_since_with_no_cut_off() {
        let mut history = ContributionHistory::default();

        let is_done = history.add_page(last_page(&["2026-10-05T00:00:00Z"]), since());

        assert!(is_done);
        assert_eq!(history.cut_off_at, None);
    }

    #[tokio::test]
    async fn a_failed_later_page_keeps_the_pages_read_and_says_why() {
        let mut second = page(&["2026-10-04T00:00:00Z"]);
        second.contributions[0].id = "second".to_string();
        let mut pages = vec![
            Ok(page(&["2026-10-05T00:00:00Z"])),
            Ok(second),
            Err(anyhow::anyhow!("HTTP 502")),
        ]
        .into_iter();

        let history = read_history(10, since(), |_| {
            std::future::ready(pages.next().expect("no read past the failed page"))
        })
        .await
        .expect("the pages before the failure");

        assert_eq!(history.contributions.len(), 2);
        assert_eq!(history.cut_off_at.as_deref(), Some("2026-10-04T00:00:00Z"));
        assert_eq!(history.read_error.as_deref(), Some("HTTP 502"));
    }

    #[tokio::test]
    async fn a_failed_first_page_fails_the_read() {
        let result = read_history(10, since(), |_| {
            std::future::ready(Err::<FeedPage, _>(anyhow::anyhow!("HTTP 502")))
        })
        .await;

        assert_eq!(
            result.map_err(|e| e.to_string()),
            Err("HTTP 502".to_string())
        );
    }

    #[test]
    fn a_duplicate_event_id_across_pages_is_counted_once() {
        let mut history = ContributionHistory::default();
        let commit = |id: &str, at: &str| Contribution {
            id: id.to_string(),
            author: "ada".to_string(),
            kind: ContributionKind::Commit,
            created_at: at.to_string(),
            made_at: parse_rfc3339(at).expect("valid time"),
            summary: String::new(),
            target: None,
            location: None,
        };

        history.add_page(
            FeedPage {
                contributions: vec![commit("2", "2026-10-05T00:00:00Z")],
                is_last: false,
                oldest_at: Some("2026-10-05T00:00:00Z".to_string()),
            },
            since(),
        );
        history.add_page(
            FeedPage {
                contributions: vec![
                    commit("2", "2026-10-05T00:00:00Z"),
                    commit("3", "2026-10-04T00:00:00Z"),
                ],
                is_last: false,
                oldest_at: Some("2026-10-04T00:00:00Z".to_string()),
            },
            since(),
        );

        assert_eq!(history.contributions.len(), 2);
    }

    #[test]
    fn only_an_empty_gitlab_page_ends_the_feed() {
        let short = r#"[
            {"action_name": "opened", "author_username": "cy", "created_at": "2026-10-01T00:00:00Z",
             "target_type": "Issue", "target_iid": 4}
        ]"#;

        assert!(!parse_gitlab_events(short).expect("valid events").is_last);
        assert!(parse_gitlab_events("[]").expect("valid events").is_last);
    }

    #[test]
    fn a_short_github_page_ends_the_feed() {
        let short = r#"[
            {"type": "PushEvent", "actor": {"login": "ada"}, "created_at": "2026-10-05T00:00:00Z",
             "payload": {"ref": "refs/tags/v2.0.0", "head": "aaaaaaaaaa"}}
        ]"#;

        assert!(parse_github_events(short).expect("valid events").is_last);
    }

    #[test]
    fn a_gitlab_tag_push_produces_no_contribution() {
        let raw = r#"[
            {"id": 1, "action_name": "pushed to", "author_username": "ada", "created_at": "2026-10-05T00:00:00Z",
             "push_data": {"commit_count": 1, "ref": "refs/tags/v1.0.0", "ref_type": "tag",
                           "commit_to": "abc", "commit_title": "v1.0.0"}}
        ]"#;

        assert!(
            parse_gitlab_events(raw)
                .expect("valid events")
                .contributions
                .is_empty()
        );
    }

    #[test]
    fn gitlab_pushes_comments_threads_and_approvals_become_contributions() {
        let raw = r#"[
            {"action_name": "pushed to", "author_username": "ada", "created_at": "2026-10-05T00:00:00Z",
             "push_data": {"commit_count": 3, "ref": "fix/parser", "commit_to": "0123456789abcdef",
                           "commit_title": "Fix parser"}},
            {"action_name": "deleted", "author_username": "ada", "created_at": "2026-10-05T00:00:00Z",
             "push_data": {"commit_count": 0, "ref": "old"}},
            {"action_name": "commented on", "author_username": "bob", "created_at": "2026-10-04T00:00:00Z",
             "target_type": "DiffNote", "target_title": "Fix parser",
             "note": {"body": "\n  Why not a match?\nmore", "noteable_type": "MergeRequest",
                      "noteable_iid": 7, "position": {"new_path": "src/parser.rs"}}},
            {"action_name": "commented on", "author_username": "bob", "created_at": "2026-10-03T00:00:00Z",
             "target_type": "Note", "target_title": "Crash",
             "note": {"body": "Reproduced", "noteable_type": "Issue", "noteable_iid": 3}},
            {"action_name": "approved", "author_username": "cy", "created_at": "2026-10-02T00:00:00Z",
             "target_type": "MergeRequest", "target_iid": 7, "target_title": "Fix parser"},
            {"action_name": "opened", "author_username": "cy", "created_at": "2026-10-01T00:00:00Z",
             "target_type": "Issue", "target_iid": 4}
        ]"#;

        let contributions = parse_gitlab_events(raw)
            .expect("valid events")
            .contributions;

        let target = |kind, iid, title: &str| {
            Some(ContributionTarget {
                kind,
                iid,
                title: Some(title.to_string()),
            })
        };
        let made_at = |at: &str| parse_rfc3339(at).expect("valid time");
        assert_eq!(
            contributions,
            vec![
                Contribution {
                    id: "0".to_string(),
                    author: "ada".to_string(),
                    kind: ContributionKind::Commit,
                    created_at: "2026-10-05T00:00:00Z".to_string(),
                    made_at: made_at("2026-10-05T00:00:00Z"),
                    summary: "Fix parser (+2 more)".to_string(),
                    target: None,
                    location: Some("fix/parser 01234567".to_string()),
                },
                Contribution {
                    id: "0".to_string(),
                    author: "bob".to_string(),
                    kind: ContributionKind::ThreadComment,
                    created_at: "2026-10-04T00:00:00Z".to_string(),
                    made_at: made_at("2026-10-04T00:00:00Z"),
                    summary: "Why not a match?".to_string(),
                    target: target(TargetKind::MergeRequest, 7, "Fix parser"),
                    location: Some("src/parser.rs".to_string()),
                },
                Contribution {
                    id: "0".to_string(),
                    author: "bob".to_string(),
                    kind: ContributionKind::Comment,
                    created_at: "2026-10-03T00:00:00Z".to_string(),
                    made_at: made_at("2026-10-03T00:00:00Z"),
                    summary: "Reproduced".to_string(),
                    target: target(TargetKind::Issue, 3, "Crash"),
                    location: None,
                },
                Contribution {
                    id: "0".to_string(),
                    author: "cy".to_string(),
                    kind: ContributionKind::Review,
                    created_at: "2026-10-02T00:00:00Z".to_string(),
                    made_at: made_at("2026-10-02T00:00:00Z"),
                    summary: "approved".to_string(),
                    target: target(TargetKind::MergeRequest, 7, "Fix parser"),
                    location: None,
                },
            ]
        );
    }

    #[test]
    fn a_github_tag_push_produces_no_contribution() {
        let raw = r#"[
            {"type": "PushEvent", "actor": {"login": "ada"}, "created_at": "2026-10-05T00:00:00Z",
             "payload": {"ref": "refs/tags/v2.0.0", "head": "aaaaaaaaaa"}}
        ]"#;

        assert!(
            parse_github_events(raw)
                .expect("valid events")
                .contributions
                .is_empty()
        );
    }

    #[test]
    fn a_dismissed_github_review_produces_no_contribution() {
        let raw = r#"[
            {"type": "PullRequestReviewEvent", "actor": {"login": "cy"}, "created_at": "2026-10-03T00:00:00Z",
             "payload": {"action": "dismissed", "review": {"state": "approved"},
                         "pull_request": {"number": 9}}}
        ]"#;

        assert!(
            parse_github_events(raw)
                .expect("valid events")
                .contributions
                .is_empty()
        );
    }

    #[test]
    fn a_github_review_with_no_verdict_counts_only_its_summary_as_a_comment() {
        let review = |review: &str| {
            format!(
                r#"[{{"type": "PullRequestReviewEvent", "actor": {{"login": "cy"}},
                      "created_at": "2026-10-03T00:00:00Z",
                      "payload": {{"action": "created", "review": {review},
                                   "pull_request": {{"number": 9}}}}}}]"#
            )
        };
        let shown = |raw: String| -> Vec<(ContributionKind, String)> {
            parse_github_events(&raw)
                .expect("valid events")
                .contributions
                .into_iter()
                .map(|c| (c.kind, c.summary))
                .collect()
        };

        assert_eq!(
            shown(review(
                r#"{"state": "commented", "body": "\nLooks close.\nTwo nits."}"#
            )),
            vec![(ContributionKind::Comment, "Looks close.".to_string())]
        );
        for empty in [
            r#"{"state": "commented"}"#,
            r#"{"state": "commented", "body": null}"#,
            r#"{"state": "commented", "body": "  \n "}"#,
        ] {
            assert_eq!(shown(review(empty)), vec![], "{empty}");
        }
    }

    #[test]
    fn github_events_become_contributions_and_each_push_is_one_commit_contribution() {
        let raw = r#"[
            {"type": "PushEvent", "actor": {"login": "ada"}, "created_at": "2026-10-06T00:00:00Z",
             "payload": {"ref": "refs/heads/main", "head": "fedcba9876543210",
                         "commits": [{"sha": "1111111111", "message": "First\n\nbody"},
                                     {"sha": "2222222222", "message": "Second"}]}},
            {"type": "PushEvent", "actor": {"login": "ada"}, "created_at": "2026-10-05T00:00:00Z",
             "payload": {"ref": "refs/heads/dev", "head": "abcdef0123456789"}},
            {"type": "IssueCommentEvent", "actor": {"login": "bob"}, "created_at": "2026-10-04T00:00:00Z",
             "payload": {"action": "created", "comment": {"body": "LGTM"},
                         "issue": {"number": 9, "title": "Add cache", "pull_request": {}}}},
            {"type": "IssueCommentEvent", "actor": {"login": "bob"}, "created_at": "2026-10-04T00:00:00Z",
             "payload": {"action": "deleted", "comment": {"body": "gone"},
                         "issue": {"number": 9, "title": "Add cache"}}},
            {"type": "PullRequestReviewCommentEvent", "actor": {"login": "cy"},
             "created_at": "2026-10-03T00:00:00Z",
             "payload": {"action": "created", "comment": {"body": "nit", "path": "src/cache.rs"},
                         "pull_request": {"number": 9}}},
            {"type": "PullRequestReviewCommentEvent", "actor": {"login": "cy"},
             "created_at": "2026-10-03T00:00:00Z",
             "payload": {"action": "deleted", "comment": {"body": "gone", "path": "src/cache.rs"},
                         "pull_request": {"number": 9}}},
            {"type": "PullRequestReviewEvent", "actor": {"login": "cy"}, "created_at": "2026-10-03T00:00:00Z",
             "payload": {"action": "created", "review": {"state": "changes_requested"},
                         "pull_request": {"number": 9}}},
            {"type": "WatchEvent", "actor": {"login": "dee"}, "created_at": "2026-10-01T00:00:00Z",
             "payload": {}}
        ]"#;

        let shown: Vec<String> = parse_github_events(raw)
            .expect("valid events")
            .contributions
            .into_iter()
            .map(|c| {
                format!(
                    "{} {:?} {} | {} | {}",
                    c.author,
                    c.kind,
                    c.summary,
                    c.location.unwrap_or_default(),
                    c.target.map_or(String::new(), |t| {
                        format!("#{} {}", t.iid, t.title.unwrap_or_default())
                    }),
                )
            })
            .collect();

        assert_eq!(
            shown,
            vec![
                "ada Commit Second (+1 more) | main 22222222 | ",
                "ada Commit pushed to dev | dev abcdef01 | ",
                "bob Comment LGTM |  | #9 Add cache",
                "cy ThreadComment nit | src/cache.rs | #9 ",
                "cy Review requested changes |  | #9 ",
            ]
        );
    }
}

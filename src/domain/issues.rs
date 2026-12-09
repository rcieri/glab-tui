use crate::domain::client::GitlabClient;
use anyhow::Result;
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize, Serialize, Clone, PartialEq, Eq)]
pub struct Author {
    pub username: String,
}

#[derive(Debug, Deserialize, Serialize, Clone, PartialEq, Eq)]
pub struct Milestone {
    pub title: String,
    /// GitLab `iid` (issue-scoped within project); GitHub `number` mapped
    /// onto the same field. Used to key `App::milestone_progress_cache`
    /// without re-fetching per-milestone issue lists.
    #[serde(default)]
    pub iid: u64,
    /// GitLab `id` (global). Kept for parity with the API; not used by
    /// the progress cache.
    #[serde(default)]
    pub id: u64,
    /// GitLab `state` ("active"/"closed"); GitHub `state` ("open"/"closed").
    /// Default-empty preserves backward compatibility with older cached
    /// issue JSON that didn't carry the field.
    #[serde(default)]
    pub state: String,
}

#[derive(Debug, Deserialize, Serialize, Clone, PartialEq, Eq)]
pub struct Assignee {
    pub username: String,
}

#[derive(Debug, Deserialize, Serialize, Clone, PartialEq, Eq)]
pub struct RelatedMrRef {
    pub iid: u64,
    pub title: String,
    pub state: String,
    #[serde(default)]
    pub project_path: Option<String>,
}

/// Cache for the related-MR/PRs fetch on the issue preview.
///
/// `None` means "not yet fetched"; the app tracks in-flight requests via
/// `App::fetching_related_mrs` to distinguish that from "fetched and empty".
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
pub enum RelatedMrsState {
    Empty,
    Items(Vec<RelatedMrRef>),
    Failed(String),
}

#[derive(Debug, Deserialize, Serialize, Clone, PartialEq, Eq)]
pub struct Issue {
    pub iid: u64,
    pub title: String,
    pub state: String,
    #[serde(default)]
    pub labels: Vec<String>,
    pub updated_at: String,
    pub created_at: Option<String>,
    pub closed_at: Option<String>,
    pub author: Author,
    pub milestone: Option<Milestone>,
    #[serde(default)]
    pub assignees: Vec<Assignee>,
    pub description: Option<String>,
    #[serde(default)]
    pub due_date: Option<String>,
    #[serde(default)]
    pub web_url: String,
    #[serde(default)]
    pub project_path: String,
    /// Cache of the related-MRs/PRs fetch.
    #[serde(default)]
    pub related_mrs: Option<RelatedMrsState>,
    /// Whether the conversation is locked: GitLab's `discussion_locked`.
    /// `None` while unknown, never "unlocked".
    #[serde(default, alias = "discussion_locked")]
    pub is_locked: Option<bool>,
}

impl Issue {
    /// GitLab and GitHub repository listings say `opened`, GitHub
    /// organization searches keep the API's `open`.
    pub fn is_open(&self) -> bool {
        ["opened", "open"]
            .iter()
            .any(|open| self.state.eq_ignore_ascii_case(open))
    }

    pub fn markdown_reference(&self) -> String {
        let title = self
            .title
            .replace('\\', "\\\\")
            .replace('[', "\\[")
            .replace(']', "\\]");
        format!("[#{}: {}]({})", self.iid, title, self.web_url)
    }
}

pub async fn list_issues(
    client: &GitlabClient,
    scope: &crate::scope::Scope,
    state: crate::domain::state_query::StateQuery,
) -> Result<Vec<Issue>> {
    client
        .backend
        .list_issues(scope, state, client.page_size, client.api_per_page)
        .await
}

#[allow(dead_code)]
pub async fn get_issue(client: &GitlabClient, project_path: &str, iid: u64) -> Result<Issue> {
    client.backend.get_issue(project_path, iid).await
}

/// Fetch the merge requests / pull requests that reference this issue (the
/// "closing" relationship on both hosts). Returns an empty `Vec` when the
/// hosts have no related MRs for the issue; surfaces a backend error otherwise.
pub async fn fetch_related_mrs(
    client: &GitlabClient,
    project_path: &str,
    issue_iid: u64,
) -> Result<Vec<RelatedMrRef>> {
    client
        .backend
        .list_issue_related_mrs(project_path, issue_iid, client.page_size)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issue_reference_is_a_markdown_link_with_id_and_title() {
        let issue: Issue = serde_json::from_str(
            r#"{
                "iid": 42,
                "title": "Fix parser",
                "state": "opened",
                "labels": [],
                "updated_at": "2026-07-03T00:00:00Z",
                "author": { "username": "testuser" },
                "web_url": "https://github.com/acme/project/issues/42"
            }"#,
        )
        .unwrap();

        assert_eq!(
            issue.markdown_reference(),
            "[#42: Fix parser](https://github.com/acme/project/issues/42)"
        );
    }

    #[test]
    fn issue_reference_escapes_markdown_link_text() {
        let issue: Issue = serde_json::from_str(
            r#"{
                "iid": 42,
                "title": "Fix [parser] \\ paths",
                "state": "opened",
                "labels": [],
                "updated_at": "2026-07-03T00:00:00Z",
                "author": { "username": "testuser" },
                "web_url": "https://github.com/acme/project/issues/42"
            }"#,
        )
        .unwrap();

        assert_eq!(
            issue.markdown_reference(),
            r"[#42: Fix \[parser\] \\ paths](https://github.com/acme/project/issues/42)"
        );
    }

    #[test]
    fn test_deserialize_issue_due_date() {
        let json_data = r#"{
            "iid": 42,
            "title": "Test Issue",
            "state": "opened",
            "labels": ["bug"],
            "updated_at": "2026-07-03T00:00:00Z",
            "author": { "username": "testuser" },
            "due_date": "2026-07-15"
        }"#;

        let issue: Issue = serde_json::from_str(json_data).unwrap();
        assert_eq!(issue.iid, 42);
        assert_eq!(issue.due_date, Some("2026-07-15".to_string()));
        assert_eq!(issue.related_mrs, None);

        let json_no_due_date = r#"{
            "iid": 43,
            "title": "Test Issue No Due Date",
            "state": "opened",
            "labels": [],
            "updated_at": "2026-07-03T00:00:00Z",
            "author": { "username": "testuser" }
        }"#;

        let issue_no_due: Issue = serde_json::from_str(json_no_due_date).unwrap();
        assert_eq!(issue_no_due.iid, 43);
        assert_eq!(issue_no_due.due_date, None);
    }

    #[test]
    fn test_related_mrs_serialized_and_deserialized() {
        let issue = Issue {
            is_locked: None,
            iid: 7,
            title: "x".into(),
            state: "opened".into(),
            labels: vec![],
            updated_at: "2026-01-01T00:00:00Z".into(),
            created_at: None,
            closed_at: None,
            author: Author {
                username: "alice".into(),
            },
            milestone: None,
            assignees: vec![],
            description: None,
            due_date: None,
            web_url: String::new(),
            project_path: String::new(),
            related_mrs: Some(RelatedMrsState::Items(vec![RelatedMrRef {
                iid: 12,
                title: "fix".into(),
                state: "opened".into(),
                project_path: None,
            }])),
        };

        let serialized = serde_json::to_string(&issue).unwrap();
        assert!(
            serialized.contains("related_mrs"),
            "related_mrs must be serialized with cache: {serialized}"
        );

        let round_trip: Issue = serde_json::from_str(&serialized).unwrap();
        assert_eq!(round_trip, issue);
    }

    #[test]
    fn gitlab_discussion_locked_reads_as_the_lock_state() {
        let issue = |extra: &str| -> Issue {
            serde_json::from_str(&format!(
                r#"{{"iid": 1, "title": "t", "state": "opened", "updated_at": "2026-07-03T00:00:00Z",
                    "created_at": null, "closed_at": null, "author": {{"username": "a"}},
                    "milestone": null, "description": null {extra}}}"#
            ))
            .unwrap()
        };

        assert_eq!(
            issue(r#", "discussion_locked": true"#).is_locked,
            Some(true)
        );
        assert_eq!(
            issue(r#", "discussion_locked": false"#).is_locked,
            Some(false)
        );
        assert_eq!(issue("").is_locked, None);
    }
}

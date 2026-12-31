//! Merge requests and pull requests: the listed rows, their stacks, the merge
//! methods a project accepts and the notes of their discussions.

//! Merge requests and pull requests: the listed rows, their stacks, the merge
//! methods a project accepts and the notes of their discussions.
//!
//! # Merge Methods
//!
//! - Merge methods come from the project's settings, never a fixed list.
//!   `Backend::list_merge_methods` reads them (`gh repo view --json
//!   mergeCommitAllowed,squashMergeAllowed,rebaseMergeAllowed,viewerDefaultMergeMethod`
//!   on GitHub; `glab repo view --output json` -> `merge_method` /
//!   `squash_option`, mapped by `parse_project_merge_methods` on GitLab) into
//!   [`MergeMethods`], cached for the session in `App::merge_methods`.
//! - `fetch::fetch_missing_merge_methods` starts a read for each project the
//!   open merge dialog waits on; `Event::MergeMethodsFetched` applies them via
//!   `App::apply_merge_methods` -> `Form::apply_loaded`.
//! - On GitLab `merge_method` and `squash_option` deserialize into enums
//!   (`ProjectMergeMethod`, `SquashOption`), with `""` for `squash_option`
//!   reading as `default_off`. A plain merge (`MergeMethod::Merge`) is labelled
//!   "Fast-forward" on a GitLab `ff` project and "Merge commit" elsewhere. A
//!   project with `squash_option: always` (`MergeMethods::squashes_every_merge`)
//!   offers no Merge commit, labels Rebase "Rebase and squash", and leaves the
//!   MR's squash flag alone. A single-MR merge preselects Squash when the MR's
//!   own flag is set and the project allows it, otherwise the project's
//!   preferred method. `Rebase` is never sent with `--sha`. A bulk merge
//!   offers `MergeMethods::intersect`. `SubmitDialog::merge_blocker` refuses
//!   Submit until a method is picked; a failed read is not retried while the
//!   dialog is open.

use crate::domain::client::GitlabClient;
use anyhow::Result;
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct Author {
    pub username: String,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct Milestone {
    pub title: String,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct Assignee {
    pub username: String,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct Reviewer {
    pub username: String,
    /// A GitHub team review request: `username` is the team's name, not a login.
    #[serde(default)]
    pub is_team: bool,
}

#[derive(Debug, Deserialize, Serialize, Clone, PartialEq, Eq)]
pub struct RelatedIssueRef {
    pub iid: u64,
    pub title: String,
    pub state: String,
    #[serde(default)]
    pub project_path: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
pub enum RelatedIssuesState {
    Empty,
    Items(Vec<RelatedIssueRef>),
    Failed(String),
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct MergeRequest {
    pub iid: u64,
    pub title: String,
    pub state: String,
    #[serde(default)]
    pub labels: Vec<String>,
    pub updated_at: String,
    pub author: Author,
    pub milestone: Option<Milestone>,
    #[serde(default)]
    pub assignees: Vec<Assignee>,
    #[serde(default)]
    pub reviewers: Vec<Reviewer>,
    pub target_branch: String,
    #[serde(default)]
    pub source_branch: String,
    /// Diff head SHA of the source branch, returned by `glab mr list`. Required
    /// by `glab mr merge --sha` on GitLab 19.2+ instances and repos with the
    /// "Require a commit SHA when merging" merge-request API setting. `None`
    /// for GitHub (which has no equivalent field) and for older cached entries.
    #[serde(default)]
    pub sha: Option<String>,
    pub draft: bool,
    /// The MR's own "Squash commits" flag from the GitLab response. Always
    /// false on GitHub, which has no per-PR flag, and for older cached entries.
    #[serde(default)]
    pub squash: bool,
    pub description: Option<String>,
    #[serde(default)]
    pub head_pipeline: Option<crate::domain::pipelines::Pipeline>,
    /// From `blocking_discussions_resolved` in the GitLab list response.
    /// `None` on GitHub, which has no equivalent list field.
    /// Deliberately NOT inside `MergeabilityState`: it comes free from REST,
    /// so it must survive a GraphQL outage.
    #[serde(default)]
    pub blocking_discussions_resolved: Option<bool>,
    /// Populated after the list fetch. `None` means unknown, never "unapproved".
    #[serde(default)]
    pub approval: Option<crate::domain::mr_state::ApprovalState>,
    /// Populated after the list fetch. `None` means unknown, never "clean".
    #[serde(default)]
    pub mergeability: Option<crate::domain::mr_state::MergeabilityState>,
    /// Populated after the list fetch, on GitHub only. `None` means no checks
    /// or unknown.
    #[serde(default)]
    pub check_status: Option<crate::domain::mr_state::CheckStatus>,
    /// Derived after the state fetch, never deserialized. `None` means the
    /// status could not be determined — distinct from `Some(NotYours)`.
    #[serde(skip)]
    pub workflow: Option<crate::domain::mr_state::WorkflowStatus>,
    #[serde(default)]
    pub project_path: String,
    #[serde(default)]
    pub web_url: Option<String>,
    /// Cache of the related/closing-issues fetch.
    #[serde(default)]
    pub related_issues: Option<RelatedIssuesState>,
    #[serde(default)]
    pub stack: Option<StackInfo>,
    #[serde(default)]
    pub stack_entries: Option<Vec<StackEntry>>,
}

/// The head pipelines of `mrs`, as far as they are known.
pub fn head_pipelines(
    mrs: &[MergeRequest],
) -> impl Iterator<Item = &crate::domain::pipelines::Pipeline> {
    mrs.iter().filter_map(|mr| mr.head_pipeline.as_ref())
}

#[derive(Debug, Deserialize, Serialize, Clone, PartialEq, Eq)]
pub struct StackInfo {
    pub number: u64,
    pub size: usize,
    pub position: usize,
}

#[derive(Debug, Deserialize, Serialize, Clone, PartialEq, Eq)]
pub struct StackEntry {
    pub position: usize,
    pub number: u64,
    pub title: String,
    pub state: String,
    pub is_draft: bool,
}

/// A PR's full stack, fetched on demand for one PR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrStack {
    pub info: StackInfo,
    pub entries: Vec<StackEntry>,
}

impl PrStack {
    /// The PRs a merge of this stack's own PR takes with it: every open entry
    /// at or below its position, bottom first. GitHub merges them together.
    pub fn downstack_open_entries(&self) -> impl Iterator<Item = &StackEntry> {
        self.entries
            .iter()
            .filter(|e| e.position <= self.info.position && e.state == "open")
    }
}

/// How a merge brings a PR's commits into its base branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MergeMethod {
    Merge,
    Squash,
    Rebase,
}

impl MergeMethod {
    /// Every method, in the order the merge form lists them.
    pub const ALL: [MergeMethod; 3] = [Self::Merge, Self::Squash, Self::Rebase];

    pub fn as_api_str(self) -> &'static str {
        match self {
            Self::Merge => "merge",
            Self::Squash => "squash",
            Self::Rebase => "rebase",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Merge => "Merge commit",
            Self::Squash => "Squash",
            Self::Rebase => "Rebase",
        }
    }
}

/// What a merge without a method flag does: GitLab projects whose merge
/// method is fast-forward only fast-forward their target branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlainMerge {
    MergeCommit,
    FastForward,
    /// A merge spanning projects that disagree.
    Mixed,
}

/// The merge methods a project accepts and the one a merge preselects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeMethods {
    allowed: Vec<MergeMethod>,
    preferred: MergeMethod,
    plain_merge: PlainMerge,
    /// GitLab projects that always squash do so whatever a merge asks for.
    squashes_every_merge: bool,
}

impl MergeMethods {
    /// `None` when `allowed` is empty. `allowed` is kept in
    /// [`MergeMethod::ALL`] order; a `preferred` method the project does not
    /// allow falls back to Squash, then to the first allowed one.
    pub fn new(allowed: &[MergeMethod], preferred: Option<MergeMethod>) -> Option<Self> {
        let allowed: Vec<MergeMethod> = MergeMethod::ALL
            .into_iter()
            .filter(|method| allowed.contains(method))
            .collect();
        let preferred = preferred
            .filter(|method| allowed.contains(method))
            .or_else(|| {
                allowed
                    .contains(&MergeMethod::Squash)
                    .then_some(MergeMethod::Squash)
            })
            .or_else(|| allowed.first().copied())?;
        Some(Self {
            allowed,
            preferred,
            plain_merge: PlainMerge::MergeCommit,
            squashes_every_merge: false,
        })
    }

    pub fn with_plain_merge(self, plain_merge: PlainMerge) -> Self {
        Self {
            plain_merge,
            ..self
        }
    }

    pub fn squashing_every_merge(self) -> Self {
        Self {
            squashes_every_merge: true,
            ..self
        }
    }

    /// Whether every merge squashes whatever method it picks, so the MR's own
    /// squash flag decides nothing.
    pub fn squashes_every_merge(&self) -> bool {
        self.squashes_every_merge
    }

    pub fn allowed(&self) -> &[MergeMethod] {
        &self.allowed
    }

    pub fn preferred(&self) -> MergeMethod {
        self.preferred
    }

    /// The name the merge form gives `method` for these projects.
    pub fn label(&self, method: MergeMethod) -> &'static str {
        match (method, self.plain_merge) {
            (MergeMethod::Merge, PlainMerge::FastForward) => "Fast-forward",
            (MergeMethod::Merge, PlainMerge::Mixed) => "Merge commit or fast-forward",
            (MergeMethod::Rebase, _) if self.squashes_every_merge => "Rebase and squash",
            _ => method.label(),
        }
    }

    /// The methods both accept, for a merge spanning several projects.
    /// `None` when they share none. It squashes every merge only when both
    /// projects do.
    pub fn intersect(&self, other: &MergeMethods) -> Option<Self> {
        let shared: Vec<MergeMethod> = self
            .allowed
            .iter()
            .copied()
            .filter(|method| other.allowed.contains(method))
            .collect();
        let plain_merge = if self.plain_merge == other.plain_merge {
            self.plain_merge
        } else {
            PlainMerge::Mixed
        };
        Self::new(&shared, Some(self.preferred)).map(|methods| Self {
            plain_merge,
            squashes_every_merge: self.squashes_every_merge && other.squashes_every_merge,
            ..methods
        })
    }
}

/// What the session has learned about one PR's stack membership.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StackLookup {
    NotStacked,
    /// Position only, from the batch query behind the Stack column. The
    /// entries still have to be fetched before the breakdown can render.
    Summary(StackInfo),
    Full(PrStack),
}

impl MergeRequest {
    pub fn markdown_reference(&self, kind: crate::backend::BackendKind) -> String {
        let title = self
            .title
            .replace('\\', "\\\\")
            .replace('[', "\\[")
            .replace(']', "\\]");
        let prefix = match kind {
            crate::backend::BackendKind::GitLab => '!',
            crate::backend::BackendKind::GitHub => '#',
        };
        format!(
            "[{}{}: {}]({})",
            prefix,
            self.iid,
            title,
            self.web_url.as_deref().unwrap_or("")
        )
    }
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct NotePosition {
    #[serde(default)]
    pub new_path: Option<String>,
    #[serde(default)]
    pub old_path: Option<String>,
    #[serde(default)]
    pub new_line: Option<u64>,
    #[serde(default)]
    pub old_line: Option<u64>,
    #[serde(default)]
    pub start_line: Option<u64>,
    #[serde(default)]
    pub line_range: Option<serde_json::Value>,
}

impl NotePosition {
    pub fn get_line_range(&self) -> (Option<u64>, Option<u64>, Option<u64>, Option<u64>) {
        let mut start_new = self.new_line;
        let mut end_new = self.new_line;
        let mut start_old = self.old_line;
        let mut end_old = self.old_line;

        if let Some(ref lr) = self.line_range {
            if let Some(start_obj) = lr.get("start") {
                if let Some(nl) = start_obj.get("new_line").and_then(|v| v.as_u64()) {
                    start_new = Some(nl);
                }
                if let Some(ol) = start_obj.get("old_line").and_then(|v| v.as_u64()) {
                    start_old = Some(ol);
                }
            }
            if let Some(end_obj) = lr.get("end") {
                if let Some(nl) = end_obj.get("new_line").and_then(|v| v.as_u64()) {
                    end_new = Some(nl);
                }
                if let Some(ol) = end_obj.get("old_line").and_then(|v| v.as_u64()) {
                    end_old = Some(ol);
                }
            }
        }

        if let Some(sl) = self.start_line {
            if self.new_line.is_some() {
                start_new = Some(sl);
            } else if self.old_line.is_some() {
                start_old = Some(sl);
            }
        }

        (start_new, end_new, start_old, end_old)
    }
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct DiscussionNote {
    /// The note's REST id. `None` for a GitHub review summary, which
    /// `gh pr view` lists by its GraphQL node id only.
    pub id: Option<u64>,
    pub body: String,
    pub author: Author,
    pub created_at: String,
    pub system: bool,
    #[serde(default)]
    pub position: Option<NotePosition>,
    #[serde(default)]
    pub discussion_id: Option<String>,
    #[serde(default)]
    pub resolved: Option<bool>,
    #[serde(default)]
    pub resolvable: Option<bool>,
    #[serde(default)]
    pub kind: NoteKind,
}

/// What a note is on the forge, which decides what can be done with it.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
pub enum NoteKind {
    /// A note in a discussion that takes replies: every GitLab note and every
    /// GitHub review comment.
    #[default]
    Discussion,
    /// A comment on a GitHub pull request's Conversation tab.
    Conversation,
    /// The body submitted with a GitHub review.
    ReviewSummary(ReviewState),
}

impl NoteKind {
    /// GitHub conversation comments and review summaries are not threads on
    /// the forge: nothing can be posted in reply to them.
    pub fn accepts_replies(self) -> bool {
        self == Self::Discussion
    }
}

/// The verdict of a submitted GitHub review.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ReviewState {
    Approved,
    ChangesRequested,
    Commented,
    Dismissed,
}

impl ReviewState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Approved => "APPROVED",
            Self::ChangesRequested => "CHANGES REQUESTED",
            Self::Commented => "COMMENTED",
            Self::Dismissed => "DISMISSED",
        }
    }
}

pub async fn list_mrs(
    client: &GitlabClient,
    scope: &crate::scope::Scope,
    state: crate::domain::state_query::StateQuery,
) -> Result<Vec<MergeRequest>> {
    client
        .backend
        .list_mrs(scope, state, client.page_size, client.api_per_page)
        .await
}

#[allow(dead_code)]
pub async fn get_mr(client: &GitlabClient, project_path: &str, iid: u64) -> Result<MergeRequest> {
    client.backend.get_mr(project_path, iid).await
}

pub async fn get_mr_diff(client: &GitlabClient, project_path: &str, mr_iid: u64) -> Result<String> {
    client.backend.get_mr_diff(project_path, mr_iid).await
}

/// Most bytes of one diff glab-tui reads.
pub const MR_DIFF_MAX_BYTES: usize = 32 * 1024 * 1024;

/// Refuses a diff read that stopped at `MR_DIFF_MAX_BYTES`: a diff cut short
/// would let a review look complete when files are missing from it.
pub fn ensure_complete_diff(is_truncated: bool, subject: &str) -> Result<()> {
    if is_truncated {
        anyhow::bail!(
            "the diff of {subject} is larger than {} MiB, the most glab-tui reads of a diff",
            MR_DIFF_MAX_BYTES / (1024 * 1024)
        );
    }
    Ok(())
}

pub async fn list_mr_notes(
    client: &GitlabClient,
    project_path: &str,
    mr_iid: u64,
) -> Result<Vec<DiscussionNote>> {
    client.backend.list_mr_notes(project_path, mr_iid).await
}

pub async fn fetch_related_issues(
    client: &GitlabClient,
    project_path: &str,
    mr_iid: u64,
) -> Result<Vec<RelatedIssueRef>> {
    client
        .backend
        .list_mr_related_issues(project_path, mr_iid, client.page_size)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Trimmed from a real `glab mr list --output json` response.
    const GLAB_MR_JSON: &str = r#"{
        "iid": 1471,
        "title": "wire up webhooks",
        "state": "opened",
        "updated_at": "2026-07-29T15:11:38.322Z",
        "author": { "username": "chandler.anderson" },
        "milestone": null,
        "target_branch": "main",
        "sha": "b968d3bc753974a475d5475b7ca46639f9ec3cba",
        "draft": false,
        "description": null,
        "blocking_discussions_resolved": false
    }"#;

    #[test]
    fn deserializes_blocking_discussions_resolved_from_glab_list() {
        let mr: MergeRequest = serde_json::from_str(GLAB_MR_JSON).unwrap();
        assert_eq!(mr.blocking_discussions_resolved, Some(false));
    }

    #[test]
    fn deserializes_sha_from_glab_list() {
        let mr: MergeRequest = serde_json::from_str(GLAB_MR_JSON).unwrap();
        assert_eq!(
            mr.sha.as_deref(),
            Some("b968d3bc753974a475d5475b7ca46639f9ec3cba")
        );
    }

    #[test]
    fn state_axes_default_to_none_when_absent() {
        let mr: MergeRequest = serde_json::from_str(GLAB_MR_JSON).unwrap();
        assert!(mr.approval.is_none());
        assert!(mr.mergeability.is_none());
    }

    #[test]
    fn missing_discussions_field_is_none_not_false() {
        // GitHub's mapping never sets it; unknown must not read as a problem.
        let json = GLAB_MR_JSON.replace(",\n        \"blocking_discussions_resolved\": false", "");
        let mr: MergeRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(mr.blocking_discussions_resolved, None);
    }

    #[test]
    fn markdown_reference_formats_for_gitlab_and_github_with_escaping() {
        let mut mr: MergeRequest = serde_json::from_str(GLAB_MR_JSON).unwrap();
        mr.title = r"feat(core): support [nested] \brackets\".to_string();
        mr.web_url = Some("https://gitlab.com/acme/project/-/merge_requests/1471".to_string());

        assert_eq!(
            mr.markdown_reference(crate::backend::BackendKind::GitLab),
            r"[!1471: feat(core): support \[nested\] \\brackets\\](https://gitlab.com/acme/project/-/merge_requests/1471)"
        );

        assert_eq!(
            mr.markdown_reference(crate::backend::BackendKind::GitHub),
            r"[#1471: feat(core): support \[nested\] \\brackets\\](https://gitlab.com/acme/project/-/merge_requests/1471)"
        );
    }

    #[test]
    fn test_related_issues_state_default() {
        let mr: MergeRequest = serde_json::from_str(GLAB_MR_JSON).unwrap();
        assert!(mr.related_issues.is_none());
    }

    #[test]
    fn test_related_issues_serialized_and_deserialized() {
        let mut mr: MergeRequest = serde_json::from_str(GLAB_MR_JSON).unwrap();
        mr.related_issues = Some(RelatedIssuesState::Items(vec![RelatedIssueRef {
            iid: 513,
            title: "enhancement: linked issues".into(),
            state: "opened".into(),
            project_path: None,
        }]));

        let serialized = serde_json::to_string(&mr).unwrap();
        assert!(
            serialized.contains("related_issues"),
            "related_issues must be serialized with cache: {serialized}"
        );

        let round_trip: MergeRequest = serde_json::from_str(&serialized).unwrap();
        assert_eq!(round_trip.related_issues, mr.related_issues);
    }

    fn stack_entry(position: usize, number: u64, state: &str) -> StackEntry {
        StackEntry {
            position,
            number,
            title: format!("PR {number}"),
            state: state.to_string(),
            is_draft: false,
        }
    }

    #[test]
    fn a_stack_merge_takes_the_open_prs_at_and_below_its_own_position() {
        let stack = PrStack {
            info: StackInfo {
                number: 7,
                size: 4,
                position: 3,
            },
            entries: vec![
                stack_entry(1, 10, "merged"),
                stack_entry(2, 11, "open"),
                stack_entry(3, 12, "open"),
                stack_entry(4, 13, "open"),
            ],
        };

        let numbers: Vec<u64> = stack.downstack_open_entries().map(|e| e.number).collect();

        assert_eq!(numbers, vec![11, 12]);
    }
}

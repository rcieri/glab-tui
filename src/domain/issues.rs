//! Issues as the lists show them. Besides the plain fields an issue carries
//! its classification: the type (GitLab's `issue_type`, GitHub's Issue Type or
//! a `type::` label), the severity (GitLab's `severity`, GitHub's
//! `severity::S1` to `S4` label), the weight (GitLab) and the epic (GitLab's
//! `epic`, GitHub's parent issue). The listing backends fill them, the Issues
//! tab draws, filters, sorts and groups by them, and the edit menu changes them
//! through `backend::IssueUpdate`.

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
    #[serde(default)]
    pub issue_type: Option<IssueType>,
    #[serde(default, deserialize_with = "deserialize_severity")]
    pub severity: Option<Severity>,
    #[serde(default)]
    pub weight: Option<u64>,
    /// GitLab epic, or the GitHub parent issue.
    #[serde(default)]
    pub epic: Option<EpicRef>,
}

/// What kind of work an issue tracks. GitLab has a fixed set of types, whose
/// lower case API names are the variants. GitHub has the repository's own
/// Issue Types, whose names keep their case for `gh issue edit --type`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub enum IssueType {
    Issue,
    Incident,
    Task,
    TestCase,
    Named(String),
}

/// The few kinds the issue list draws a glyph and a color for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IssueCategory {
    Issue,
    Incident,
    Task,
    Test,
}

impl IssueType {
    /// The types GitLab and a GitHub repository without Issue Types offer.
    pub const STANDARD: [IssueType; 3] = [IssueType::Issue, IssueType::Incident, IssueType::Task];

    /// The name the type goes by in lists and on the command line.
    pub fn name(&self) -> &str {
        match self {
            IssueType::Issue => "issue",
            IssueType::Incident => "incident",
            IssueType::Task => "task",
            IssueType::TestCase => "test_case",
            IssueType::Named(name) => name,
        }
    }

    /// What the type counts as, whatever its case: a GitHub type named
    /// `Incident` is an incident.
    pub fn category(&self) -> IssueCategory {
        match self.name().to_lowercase().as_str() {
            "incident" => IssueCategory::Incident,
            "task" => IssueCategory::Task,
            "test" | "test_case" | "test case" => IssueCategory::Test,
            _ => IssueCategory::Issue,
        }
    }

    /// The scoped label a GitHub repository without Issue Types keeps this
    /// type in.
    pub fn label_name(&self) -> String {
        format!("{TYPE_LABEL_PREFIX}{}", self.name())
    }
}

/// GitHub keeps severity, and the type of a repository without Issue Types,
/// in scoped labels such as `severity::S1`.
pub const SEVERITY_LABEL_PREFIX: &str = "severity::";
pub const TYPE_LABEL_PREFIX: &str = "type::";

/// The values of the labels starting with `prefix`, in any case, in order.
pub fn scoped_label_values<'a>(
    labels: &'a [String],
    prefix: &str,
) -> impl Iterator<Item = &'a str> {
    labels
        .iter()
        .filter_map(move |label| label_scope_value(label, prefix))
}

/// The value of `label` when it starts with `prefix`, in any case.
pub fn label_scope_value<'a>(label: &'a str, prefix: &str) -> Option<&'a str> {
    let head = label.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| label[prefix.len()..].trim())
}

impl From<String> for IssueType {
    fn from(raw: String) -> Self {
        match raw.trim() {
            "issue" => IssueType::Issue,
            "incident" => IssueType::Incident,
            "task" => IssueType::Task,
            "test_case" => IssueType::TestCase,
            other => IssueType::Named(other.to_string()),
        }
    }
}

impl From<IssueType> for String {
    fn from(issue_type: IssueType) -> Self {
        issue_type.name().to_string()
    }
}

/// How bad an incident is, S1 the worst. GitLab's `UNKNOWN` is "not set".
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Severity {
    S1,
    S2,
    S3,
    S4,
}

impl Severity {
    pub const ALL: [Severity; 4] = [Severity::S1, Severity::S2, Severity::S3, Severity::S4];

    pub fn label(self) -> &'static str {
        match self {
            Severity::S1 => "S1",
            Severity::S2 => "S2",
            Severity::S3 => "S3",
            Severity::S4 => "S4",
        }
    }

    /// The scoped label GitHub keeps this severity in.
    pub fn label_name(self) -> String {
        format!("{SEVERITY_LABEL_PREFIX}{}", self.label())
    }

    /// The value GitLab's `severity` takes.
    pub fn api_value(self) -> &'static str {
        match self {
            Severity::S1 => "critical",
            Severity::S2 => "high",
            Severity::S3 => "medium",
            Severity::S4 => "low",
        }
    }

    /// `S1`, `critical` and so on, in any case. `None` for "unknown" and for
    /// anything else.
    pub fn parse(raw: &str) -> Option<Severity> {
        let raw = raw.trim().to_lowercase();
        Severity::ALL
            .into_iter()
            .find(|severity| raw == severity.label().to_lowercase() || raw == severity.api_value())
    }

    /// Whether `typed` is the start of this severity's label or API name,
    /// with or without the leading `S`.
    pub fn starts_with(self, typed: &str) -> bool {
        let typed = typed.trim().to_lowercase();
        let label = self.label().to_lowercase();
        label.starts_with(&typed)
            || label[1..].starts_with(&typed)
            || self.api_value().starts_with(&typed)
    }
}

fn deserialize_severity<'de, D>(deserializer: D) -> Result<Option<Severity>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Option::<String>::deserialize(deserializer)?;
    Ok(raw.as_deref().and_then(Severity::parse))
}

/// The epic an issue belongs to, or on GitHub its parent issue.
#[derive(Debug, Deserialize, Serialize, Clone, PartialEq, Eq)]
pub struct EpicRef {
    /// GitLab's global epic id, which an issue update takes. Zero on GitHub,
    /// where the parent's number and URL name it.
    #[serde(default, deserialize_with = "deserialize_flexible_id")]
    pub id: u64,
    #[serde(deserialize_with = "deserialize_flexible_id")]
    pub iid: u64,
    #[serde(default)]
    pub title: String,
    #[serde(default, alias = "web_url")]
    pub url: String,
}

impl EpicRef {
    /// Two issues share an epic exactly when their keys are equal. A GitHub
    /// parent may sit in another repository under the same number, so it is
    /// told apart by its URL. A GitLab epic is not: its global id already
    /// names it, and GitLab sends an issue's epic URL relative but the epic
    /// list's absolute.
    pub fn key(&self) -> (u64, u64, &str) {
        let url = if self.id == 0 { self.url.as_str() } else { "" };
        (self.id, self.iid, url)
    }

    /// `&12 Auth hardening` on GitLab, `#12 Auth hardening` on GitHub.
    pub fn label(&self, prefix: char) -> String {
        if self.title.is_empty() {
            format!("{prefix}{}", self.iid)
        } else {
            format!("{prefix}{} {}", self.iid, self.title)
        }
    }

    /// The path of the GitLab group the epic belongs to, or of the GitHub
    /// repository the parent issue is in, read from its URL.
    fn container_path(&self) -> Option<&str> {
        if let Some((_, rest)) = self.url.split_once("/groups/") {
            return rest.split_once("/-/epics/").map(|(path, _)| path);
        }
        let (_, address) = self.url.split_once("://")?;
        let (_, path) = address.split_once('/')?;
        path.split_once("/issues/")
            .map(|(repository, _)| repository)
    }
}

/// The Epic selector's line for each of `epics`, in order. Numbers are only
/// unique within a GitLab group or a GitHub repository, so a line two epics
/// would share starts with that path, the way the host writes a full reference.
pub fn epic_choice_labels(epics: &[EpicRef], prefix: char) -> Vec<String> {
    let labels: Vec<String> = epics.iter().map(|epic| epic.label(prefix)).collect();
    let is_shared = |label: &String| labels.iter().filter(|other| *other == label).count() > 1;
    labels
        .iter()
        .zip(epics)
        .map(|(label, epic)| match epic.container_path() {
            Some(path) if is_shared(label) => format!("{path}{label}"),
            _ => label.clone(),
        })
        .collect()
}

/// The epic of `epics` that the Epic selector shows as `line`.
pub fn find_epic_choice<'a>(epics: &'a [EpicRef], prefix: char, line: &str) -> Option<&'a EpicRef> {
    epic_choice_labels(epics, prefix)
        .iter()
        .zip(epics)
        .find_map(|(label, epic)| (label == line).then_some(epic))
}

/// GitLab describes epic ids as strings but sends numbers, so both parse.
fn deserialize_flexible_id<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Id {
        Number(u64),
        Text(String),
    }
    match Id::deserialize(deserializer)? {
        Id::Number(number) => Ok(number),
        Id::Text(text) => text.trim().parse().map_err(serde::de::Error::custom),
    }
}

/// `rows` with each epic's issues together: the epics in the order each
/// first appears, then the issues without one. `issue` reads a row's issue.
/// Rows keep their order inside a group.
pub fn order_by_epic<'a, T: Copy>(rows: Vec<T>, issue: impl Fn(T) -> &'a Issue) -> Vec<T> {
    let row_epic = |row: T| epic_key(issue(row));
    let mut epics = Vec::new();
    for &row in &rows {
        let key = row_epic(row);
        if key.is_some() && !epics.contains(&key) {
            epics.push(key);
        }
    }
    epics.push(None);
    let mut ordered = Vec::with_capacity(rows.len());
    for epic in epics {
        ordered.extend(rows.iter().copied().filter(|&row| row_epic(row) == epic));
    }
    ordered
}

fn epic_key(issue: &Issue) -> Option<(u64, u64, &str)> {
    issue.epic.as_ref().map(EpicRef::key)
}

/// One line of the epic tree.
#[derive(Debug, PartialEq)]
pub enum TreeRow<'a> {
    /// The epic that the following `count` issues belong to, `None` for the
    /// issues without one.
    Epic {
        epic: Option<&'a EpicRef>,
        count: usize,
    },
    /// The issue at this index of the ordered list.
    Issue(usize),
}

/// The lines of the epic tree over `ordered`, issues already grouped by
/// [`order_by_epic`]: an epic line before each run of its issues.
pub fn tree_rows<'a>(ordered: &[&'a Issue]) -> Vec<TreeRow<'a>> {
    let mut rows = Vec::with_capacity(ordered.len() + 1);
    let mut start = 0;
    while start < ordered.len() {
        let key = epic_key(ordered[start]);
        let count = ordered[start..]
            .iter()
            .take_while(|issue| epic_key(issue) == key)
            .count();
        rows.push(TreeRow::Epic {
            epic: ordered[start].epic.as_ref(),
            count,
        });
        rows.extend((start..start + count).map(TreeRow::Issue));
        start += count;
    }
    rows
}

impl Issue {
    pub fn is_incident(&self) -> bool {
        self.issue_type
            .as_ref()
            .is_some_and(|issue_type| issue_type.category() == IssueCategory::Incident)
    }

    /// Severity matters for incidents, and for any issue that has one.
    pub fn shows_severity(&self) -> bool {
        self.severity.is_some() || self.is_incident()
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

    fn issue_json(extra: &str) -> Issue {
        serde_json::from_str(&format!(
            r#"{{"iid": 1, "title": "t", "state": "opened", "updated_at": "2026-07-03T00:00:00Z",
                "author": {{"username": "a"}}{extra}}}"#
        ))
        .unwrap()
    }

    #[test]
    fn gitlab_issue_json_carries_type_severity_weight_and_epic() {
        let issue = issue_json(
            r#", "issue_type": "incident", "severity": "CRITICAL", "weight": 5,
                "epic": {"id": 33, "iid": 12, "title": "Auth hardening",
                         "url": "/groups/acme/-/epics/12", "group_id": 7}"#,
        );

        assert_eq!(issue.issue_type, Some(IssueType::Incident));
        assert_eq!(issue.severity, Some(Severity::S1));
        assert_eq!(issue.weight, Some(5));
        assert_eq!(
            issue.epic,
            Some(EpicRef {
                id: 33,
                iid: 12,
                title: "Auth hardening".into(),
                url: "/groups/acme/-/epics/12".into(),
            })
        );
    }

    #[test]
    fn epic_ids_sent_as_strings_parse_like_numbers() {
        let issue = issue_json(r#", "epic": {"id": "33", "iid": "12", "title": "Auth"}"#);

        assert_eq!(issue.epic.map(|epic| (epic.id, epic.iid)), Some((33, 12)));
    }

    #[test]
    fn an_issue_without_the_new_fields_has_none_of_them() {
        let issue = issue_json(r#", "severity": null, "weight": null, "epic": null"#);

        assert_eq!(
            (issue.issue_type, issue.severity, issue.weight, issue.epic),
            (None, None, None, None)
        );
    }

    #[test]
    fn unknown_severity_is_not_set() {
        assert_eq!(issue_json(r#", "severity": "UNKNOWN""#).severity, None);
    }

    #[test]
    fn severity_names_map_to_s1_through_s4() {
        let parsed: Vec<Option<Severity>> = ["critical", "HIGH", "Medium", "low", "S3", "s4", "x"]
            .into_iter()
            .map(Severity::parse)
            .collect();

        assert_eq!(
            parsed,
            vec![
                Some(Severity::S1),
                Some(Severity::S2),
                Some(Severity::S3),
                Some(Severity::S4),
                Some(Severity::S3),
                Some(Severity::S4),
                None
            ]
        );
    }

    #[test]
    fn severity_prefixes_match_the_label_the_number_and_the_name() {
        assert!(Severity::S1.starts_with("s"));
        assert!(Severity::S1.starts_with("1"));
        assert!(Severity::S1.starts_with("crit"));
        assert!(!Severity::S2.starts_with("1"));
    }

    #[test]
    fn issue_type_keeps_a_github_name_and_reads_gitlab_slugs() {
        assert_eq!(
            IssueType::from("test_case".to_string()),
            IssueType::TestCase
        );
        assert_eq!(
            IssueType::from("Task".to_string()),
            IssueType::Named("Task".into())
        );
    }

    #[test]
    fn an_issue_type_goes_by_the_name_it_was_read_from() {
        for raw in [
            "issue",
            "incident",
            "task",
            "test",
            "test_case",
            "Task",
            "Bug",
        ] {
            assert_eq!(IssueType::from(raw.to_string()).name(), raw);
        }
    }

    #[test]
    fn a_github_type_named_incident_counts_as_an_incident() {
        let issue = Issue {
            issue_type: Some(IssueType::Named("Incident".into())),
            ..issue_json("")
        };

        assert!(issue.is_incident());
        assert!(issue.shows_severity());
    }

    #[test]
    fn severity_shows_for_an_incident_or_an_issue_that_has_one() {
        assert!(!issue_json("").shows_severity());
        assert!(issue_json(r#", "issue_type": "incident""#).shows_severity());
        assert!(issue_json(r#", "severity": "LOW""#).shows_severity());
    }

    #[test]
    fn issue_type_and_severity_survive_the_offline_cache() {
        let issue = issue_json(r#", "issue_type": "test_case", "severity": "HIGH""#);

        let cached: Issue = serde_json::from_str(&serde_json::to_string(&issue).unwrap()).unwrap();

        assert_eq!(cached.issue_type, Some(IssueType::TestCase));
        assert_eq!(cached.severity, Some(Severity::S2));
    }

    #[test]
    fn scoped_label_values_reads_the_labels_with_the_prefix_in_any_case() {
        let labels = ["bug", "Severity::S2", "severity::S1"].map(String::from);
        let values = |prefix| scoped_label_values(&labels, prefix).collect::<Vec<_>>();

        assert_eq!(values(SEVERITY_LABEL_PREFIX), ["S2", "S1"]);
        assert!(values(TYPE_LABEL_PREFIX).is_empty());
    }

    #[test]
    fn epic_labels_name_the_number_and_the_title() {
        let epic = EpicRef {
            id: 1,
            iid: 12,
            title: "Auth".into(),
            url: String::new(),
        };

        assert_eq!(epic.label('&'), "&12 Auth");
    }

    fn in_epic(iid: u64, epic: Option<(u64, &str)>) -> Issue {
        let epic = epic.map_or_else(String::new, |(id, title)| {
            format!(r#", "epic": {{"id": {id}, "iid": {id}, "title": "{title}"}}"#)
        });
        Issue {
            iid,
            ..issue_json(&epic)
        }
    }

    #[test]
    fn order_by_epic_groups_issues_under_their_epic_and_puts_the_rest_last() {
        let issues = [
            in_epic(1, None),
            in_epic(2, Some((12, "Auth"))),
            in_epic(3, Some((15, "Docs"))),
            in_epic(4, Some((12, "Auth"))),
        ];

        let ordered = order_by_epic(issues.iter().collect(), |issue| issue);

        assert_eq!(
            ordered.iter().map(|issue| issue.iid).collect::<Vec<_>>(),
            vec![2, 4, 3, 1]
        );
    }

    #[test]
    fn the_epic_tree_has_an_epic_line_before_each_run_of_issues() {
        let issues = [
            in_epic(2, Some((12, "Auth"))),
            in_epic(4, Some((12, "Auth"))),
            in_epic(1, None),
        ];
        let ordered: Vec<&Issue> = issues.iter().collect();

        let rows = tree_rows(&ordered);

        assert_eq!(
            rows,
            vec![
                TreeRow::Epic {
                    epic: issues[0].epic.as_ref(),
                    count: 2
                },
                TreeRow::Issue(0),
                TreeRow::Issue(1),
                TreeRow::Epic {
                    epic: None,
                    count: 1
                },
                TreeRow::Issue(2),
            ]
        );
    }

    #[test]
    fn github_parents_sharing_a_number_in_two_repositories_are_two_epics() {
        let parent = |iid: u64, repo: &str| Issue {
            iid,
            ..issue_json(&format!(
                r#", "epic": {{"iid": 3, "title": "Plan", "url": "https://github.com/acme/{repo}/issues/3"}}"#
            ))
        };
        let issues = [parent(1, "roadmap"), parent(2, "platform")];
        let ordered: Vec<&Issue> = issues.iter().collect();

        assert_eq!(
            tree_rows(&ordered),
            vec![
                TreeRow::Epic {
                    epic: issues[0].epic.as_ref(),
                    count: 1
                },
                TreeRow::Issue(0),
                TreeRow::Epic {
                    epic: issues[1].epic.as_ref(),
                    count: 1
                },
                TreeRow::Issue(1),
            ]
        );
    }

    #[test]
    fn a_gitlab_epic_read_with_a_relative_and_an_absolute_url_is_one_epic() {
        let epic = |iid: u64, url: &str| Issue {
            iid,
            ..issue_json(&format!(
                r#", "epic": {{"id": 33, "iid": 12, "title": "Auth", "url": "{url}"}}"#
            ))
        };
        let issues = [
            epic(1, "/groups/acme/-/epics/12"),
            epic(2, "https://gitlab.com/groups/acme/-/epics/12"),
        ];
        let ordered: Vec<&Issue> = issues.iter().collect();

        assert_eq!(
            tree_rows(&ordered),
            vec![
                TreeRow::Epic {
                    epic: issues[0].epic.as_ref(),
                    count: 2
                },
                TreeRow::Issue(0),
                TreeRow::Issue(1),
            ]
        );
    }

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
            issue_type: None,
            severity: None,
            weight: None,
            epic: None,
        };

        let serialized = serde_json::to_string(&issue).unwrap();
        assert!(
            serialized.contains("related_mrs"),
            "related_mrs must be serialized with cache: {serialized}"
        );

        let round_trip: Issue = serde_json::from_str(&serialized).unwrap();
        assert_eq!(round_trip, issue);
    }
}

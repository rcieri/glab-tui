//! What the inspector shows and edits per entity: the documents of the previews,
//! the fields of the edit and creation forms, and how a changed field is applied.

pub fn branch_fields(
    branch_name: String,
    create_from: String,
    project: Option<String>,
) -> Vec<crate::app::Field> {
    let mut fields = Vec::new();
    if let Some(proj) = project {
        fields.push(crate::app::Field::ref_field("Project", proj));
    }
    fields.push(crate::app::Field::text("Branch Name", branch_name));
    fields.push(crate::app::Field::ref_field("Create From", create_from));
    fields
}

use crate::app::App;
use crate::domain::issues::Issue;
use crate::effect::Effects;
use crate::event::{CommandOutcome, Event};

fn get_entity_project_path(app: &App, entity_type: &str, iid: u64) -> String {
    if entity_type.contains("issue") {
        app.project_path_for_issue(iid)
    } else if entity_type.contains("mr") {
        app.project_path_for_mr(iid)
    } else if entity_type.contains("runner") {
        app.project_path_for_runner(iid)
    } else if entity_type.contains("milestone") {
        app.project_path_for_milestone(iid)
    } else {
        app.scope.as_str().to_string()
    }
}

#[inline]
pub fn entity_is_mr(entity_type: &str) -> bool {
    entity_type == "mr" || entity_type == "edit_mr"
}

#[inline]
pub fn entity_is_issue(entity_type: &str) -> bool {
    entity_type == "issue" || entity_type == "edit_issue"
}

#[inline]
pub fn entity_is_milestone(entity_type: &str) -> bool {
    entity_type == "milestone" || entity_type == "edit_milestone"
}

/// Return a muted dash for empty values so optional fields read cleanly
/// instead of cluttering the preview with "--" or blank rows.
pub(crate) fn display_branch(value: &str) -> &str {
    if value.trim().is_empty() || value == "--" {
        "\u{2014}"
    } else {
        value
    }
}

// ── Shared field builders (single source of truth for edit/creation forms) ──

/// Initial values of the issue edit/creation form fields.
#[derive(Default)]
pub struct IssueFieldValues {
    pub title: String,
    pub labels: String,
    pub assignees: String,
    pub milestone: String,
    pub confidential: String,
    pub due_date: String,
    pub weight: String,
    pub description: String,
}

pub fn issue_fields(
    values: IssueFieldValues,
    is_github: bool,
    project: Option<String>,
) -> Vec<crate::app::Field> {
    let mut fields = Vec::new();
    if let Some(proj) = project {
        fields.push(crate::app::Field::ref_field("Project", proj));
    }
    fields.push(crate::app::Field::text("Title", values.title));
    fields.push(crate::app::Field::multi_select(
        "Assignees",
        values.assignees,
    ));
    fields.push(crate::app::Field::multi_select(
        "Milestone",
        values.milestone,
    ));
    fields.push(crate::app::Field::multi_select("Labels", values.labels));
    if !is_github {
        fields.push(crate::app::Field::toggle(
            "Confidential",
            values.confidential,
        ));
        fields.push(crate::app::Field::date("Due Date", values.due_date));
        fields.push(crate::app::Field::text("Weight", values.weight));
    }
    fields.push(crate::app::Field::ref_field(
        "Description Template",
        String::new(),
    ));
    fields.push(crate::app::Field::text("Description", values.description));
    fields
}

/// Initial values of the MR/PR edit/creation form fields.
#[derive(Default)]
pub struct MrFieldValues {
    pub title: String,
    pub labels: String,
    pub assignees: String,
    pub reviewers: String,
    pub milestone: String,
    pub target_branch: String,
    pub source_branch: String,
    pub create_from_issue: String,
    pub draft_status: String,
    pub description: String,
}

pub fn mr_fields(
    values: MrFieldValues,
    is_github: bool,
    project: Option<String>,
) -> Vec<crate::app::Field> {
    let mut fields = Vec::new();
    if let Some(proj) = project {
        fields.push(crate::app::Field::ref_field("Project", proj));
    }
    fields.push(crate::app::Field::text("Title", values.title));
    if !is_github {
        fields.push(crate::app::Field::toggle(
            "Status (Draft/Ready)",
            values.draft_status,
        ));
    }
    fields.push(crate::app::Field::ref_field(
        "Target Branch",
        values.target_branch,
    ));
    fields.push(crate::app::Field::ref_field(
        "Create from Issue",
        values.create_from_issue,
    ));
    fields.push(crate::app::Field::ref_field(
        "Source Branch",
        values.source_branch,
    ));
    fields.push(crate::app::Field::multi_select(
        "Assignees",
        values.assignees,
    ));
    fields.push(crate::app::Field::multi_select(
        "Reviewers",
        values.reviewers,
    ));
    fields.push(crate::app::Field::multi_select(
        "Milestone",
        values.milestone,
    ));
    fields.push(crate::app::Field::multi_select("Labels", values.labels));
    fields.push(crate::app::Field::ref_field(
        "Description Template",
        String::new(),
    ));
    fields.push(crate::app::Field::text("Description", values.description));
    fields
}

pub fn milestone_fields(
    title: String,
    start_date: String,
    due_date: String,
    description: String,
    is_github: bool,
    project: Option<String>,
) -> Vec<crate::app::Field> {
    let mut fields = Vec::new();
    if let Some(proj) = project {
        fields.push(crate::app::Field::ref_field("Project", proj));
    }
    fields.push(crate::app::Field::text("Title", title));
    if !is_github {
        fields.push(crate::app::Field::date("Start Date", start_date));
    }
    fields.push(crate::app::Field::date("Due Date", due_date));
    fields.push(crate::app::Field::text("Description", description));
    fields
}

/// What a row of the edit menu shows for a value that is not set.
pub const NO_VALUE: &str = "--";

/// The weight a Weight row holds: `None` when it is empty or `--`.
pub fn parse_weight(value: &str) -> Result<Option<u64>, String> {
    let value = value.trim();
    if value.is_empty() || value == NO_VALUE {
        return Ok(None);
    }
    value
        .parse()
        .map(Some)
        .map_err(|_| format!("Weight must be a whole number, not {value}"))
}

/// Which classification rows `issue_document` draws.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ClassificationRows {
    /// Those the issue has a value for.
    WhenSet,
    /// Those the host can set, with a value or not: the edit menu.
    AllEditable(crate::backend::Capabilities),
}

/// The Type, Severity, Weight and Epic rows of an issue. Weight is GitLab's
/// alone, and the Epic row needs `ISSUE_EPICS`.
fn classification_fields(
    issue: &Issue,
    is_github: bool,
    rows: ClassificationRows,
) -> Vec<crate::app::Field> {
    use crate::app::Field;
    let (offers_all, epics) = match rows {
        ClassificationRows::WhenSet => (false, true),
        ClassificationRows::AllEditable(caps) => (
            true,
            caps.contains(crate::backend::Capabilities::ISSUE_EPICS),
        ),
    };
    let kind = if is_github {
        crate::backend::BackendKind::GitHub
    } else {
        crate::backend::BackendKind::GitLab
    };
    let mut fields = Vec::new();
    if offers_all || issue.issue_type.is_some() {
        fields.push(Field::multi_select(
            "Type",
            issue
                .issue_type
                .as_ref()
                .map_or_else(|| NO_VALUE.to_string(), |t| t.name().to_string()),
        ));
    }
    if offers_all || issue.shows_severity() {
        fields.push(Field::multi_select(
            "Severity",
            issue
                .severity
                .map_or_else(|| NO_VALUE.to_string(), |s| s.label().to_string()),
        ));
    }
    if !is_github && (offers_all || issue.weight.is_some()) {
        fields.push(Field::ref_field(
            "Weight",
            issue
                .weight
                .map_or_else(|| NO_VALUE.to_string(), |w| w.to_string()),
        ));
    }
    if epics && (offers_all || issue.epic.is_some()) {
        fields.push(Field::multi_select(
            "Epic",
            issue.epic.as_ref().map_or_else(
                || NO_VALUE.to_string(),
                |epic| epic.label(kind.epic_reference_prefix()),
            ),
        ));
    }
    fields
}

/// What the issue edit menu changed in the rows that are no plain text.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ClassificationEdit {
    pub issue_type: Option<crate::backend::Reassign<crate::domain::issues::IssueType>>,
    pub severity: Option<crate::backend::Reassign<crate::domain::issues::Severity>>,
    pub epic: Option<crate::backend::Reassign<crate::domain::issues::EpicRef>>,
}

/// The value of the `label` row when it differs from what the row showed
/// when the edit menu opened.
fn changed_row<'a>(
    fields: &'a [crate::app::Field],
    initial_fields: &std::collections::HashMap<String, String>,
    label: &str,
) -> Option<&'a str> {
    let value = fields.iter().find(|f| f.label == label)?.value.trim();
    let initial = initial_fields.get(label).map(|v| v.trim());
    (initial != Some(value)).then_some(value)
}

/// Whether the Type, Severity or Epic row of an issue edit menu changed,
/// the rows `classification_edit` needs the listed issue for.
pub fn changes_classification(
    fields: &[crate::app::Field],
    initial_fields: &std::collections::HashMap<String, String>,
) -> bool {
    ["Type", "Severity", "Epic"]
        .iter()
        .any(|label| changed_row(fields, initial_fields, label).is_some())
}

/// Compares the Type, Severity and Epic rows of the edit menu of `issue` with
/// what they showed when it opened. `epic_choices` are the epics the Epic
/// selector listed, which the picked line is looked up in. The error names
/// what the host would refuse.
pub fn classification_edit(
    issue: &Issue,
    fields: &[crate::app::Field],
    initial_fields: &std::collections::HashMap<String, String>,
    epic_choices: &[crate::domain::issues::EpicRef],
    kind: crate::backend::BackendKind,
) -> Result<ClassificationEdit, String> {
    use crate::backend::Reassign;
    use crate::domain::issues::{IssueType, Severity};
    let changed = |label: &str| changed_row(fields, initial_fields, label).map(str::to_string);
    let mut edit = ClassificationEdit::default();
    if let Some(value) = changed("Type") {
        let to = (value != NO_VALUE).then(|| IssueType::from(value));
        edit.issue_type = Reassign::between(issue.issue_type.clone(), to);
    }
    if let Some(value) = changed("Severity") {
        let to = (value != NO_VALUE)
            .then(|| Severity::parse(&value).ok_or_else(|| format!("unknown severity {value}")))
            .transpose()?;
        edit.severity = Reassign::between(issue.severity, to);
        let becomes_incident = edit.issue_type.as_ref().map_or_else(
            || issue.is_incident(),
            |change| {
                change.to.as_ref().is_some_and(|to| {
                    to.category() == crate::domain::issues::IssueCategory::Incident
                })
            },
        );
        if kind.is_gitlab() && to.is_some() && !becomes_incident {
            return Err("GitLab sets a severity on incidents only".to_string());
        }
    }
    if let Some(value) = changed("Epic") {
        let to = if value == NO_VALUE {
            None
        } else {
            let prefix = kind.epic_reference_prefix();
            let epic = crate::domain::issues::find_epic_choice(epic_choices, prefix, &value)
                .ok_or_else(|| format!("{value} is not among the epics listed"))?;
            Some(epic.clone())
        };
        let keeps_current = to.as_ref().map(crate::domain::issues::EpicRef::key)
            == issue.epic.as_ref().map(crate::domain::issues::EpicRef::key);
        if !keeps_current {
            if kind.is_github() && to.as_ref().is_some_and(|epic| epic.iid == issue.iid) {
                return Err("an issue cannot be its own parent".to_string());
            }
            edit.epic = Reassign::between(issue.epic.clone(), to);
        }
    }
    Ok(edit)
}

pub fn build_issue_document(
    issue: &crate::domain::issues::Issue,
    is_github: bool,
    fetching_related_mrs: bool,
) -> crate::app::EntityDocument {
    issue_document(
        issue,
        is_github,
        fetching_related_mrs,
        ClassificationRows::WhenSet,
    )
}

/// The issue edit menu's document: the preview, every classification row the
/// host can set, and the Description.
pub fn build_issue_edit_document(
    issue: &crate::domain::issues::Issue,
    is_github: bool,
    capabilities: crate::backend::Capabilities,
    fetching_related_mrs: bool,
) -> crate::app::EntityDocument {
    let mut doc = issue_document(
        issue,
        is_github,
        fetching_related_mrs,
        ClassificationRows::AllEditable(capabilities),
    );
    doc.fields.push(crate::app::Field::text(
        "Description",
        issue.description.clone().unwrap_or_default(),
    ));
    doc
}

fn issue_document(
    issue: &crate::domain::issues::Issue,
    is_github: bool,
    fetching_related_mrs: bool,
    rows: ClassificationRows,
) -> crate::app::EntityDocument {
    let mut fields = vec![
        crate::app::Field::read_only("ID", format!("#{}", issue.iid)),
        crate::app::Field::text("Title", issue.title.clone()),
        crate::app::Field::read_only(
            "State",
            if issue.state == "opened" {
                "OPEN".to_string()
            } else {
                "CLOSED".to_string()
            },
        ),
        crate::app::Field::read_only("Author", format!("@{}", issue.author.username)),
        crate::app::Field::multi_select(
            "Assignees",
            if issue.assignees.is_empty() {
                "--".to_string()
            } else {
                issue
                    .assignees
                    .iter()
                    .map(|a| format!("@{}", a.username))
                    .collect::<Vec<_>>()
                    .join(", ")
            },
        ),
        crate::app::Field::multi_select(
            "Milestone",
            issue
                .milestone
                .as_ref()
                .map(|m| m.title.clone())
                .unwrap_or_else(|| "--".to_string()),
        ),
        crate::app::Field::multi_select(
            "Labels",
            if issue.labels.is_empty() {
                "--".to_string()
            } else {
                issue.labels.join(", ")
            },
        ),
    ];
    fields.extend(classification_fields(issue, is_github, rows));
    if let Some(due) = &issue.due_date {
        fields.push(crate::app::Field::date("Due Date", due.clone()));
    }
    fields.push(crate::app::Field::read_only(
        "Updated",
        crate::utils::format::time_ago(&issue.updated_at),
    ));
    let kind = if is_github {
        crate::backend::BackendKind::GitHub
    } else {
        crate::backend::BackendKind::GitLab
    };
    let related_label = kind.term("mr_plural").to_string();
    fields.push(crate::app::Field::read_only(
        &related_label,
        format_related_mrs_value(issue.related_mrs.as_ref(), fetching_related_mrs),
    ));
    if !issue.project_path.is_empty() {
        fields.push(crate::app::Field::read_only(
            "Project",
            issue.project_path.clone(),
        ));
    }
    crate::app::EntityDocument {
        title: format!("Issue #{}", issue.iid),
        fields,
        content: crate::app::InspectorContent::Markdown(
            issue.description.clone().unwrap_or_default(),
        ),
    }
}

/// Render the value cell of the "Merge Requests / Pull Requests" row.
///
/// The field is either a list of related PRs/MRs, `--` when there are none
/// (whether or not the fetch has run), or `Loading…` while one is in flight.
/// On a fetch failure we surface a short error string so the user can
/// distinguish it from the empty case.
fn format_related_mrs_value(
    state: Option<&crate::domain::issues::RelatedMrsState>,
    fetching: bool,
) -> String {
    use crate::domain::issues::RelatedMrsState;
    match state {
        None if fetching => "Loading…".to_string(),
        None => "--".to_string(),
        Some(RelatedMrsState::Empty) => "--".to_string(),
        Some(RelatedMrsState::Failed(msg)) => format!("Failed: {}", truncate_inline(msg, 40)),
        Some(RelatedMrsState::Items(items)) => items
            .iter()
            .map(|r| {
                let badge = match r.state.as_str() {
                    "opened" | "open" => "OPEN",
                    "closed" | "close" => "CLOSED",
                    "merged" => "MERGED",
                    other => other,
                };
                format!("!{} [{}] {}", r.iid, badge, truncate_inline(&r.title, 60))
            })
            .collect::<Vec<_>>()
            .join(", "),
    }
}

fn truncate_inline(text: &str, max: usize) -> String {
    let mut out = String::with_capacity(max);
    for (i, ch) in text.chars().enumerate() {
        if i >= max {
            out.push('…');
            return out;
        }
        out.push(ch);
    }
    out
}

pub fn build_mr_document(
    mr: &crate::domain::mr::MergeRequest,
    is_github: bool,
    unresolved_threads_count: Option<usize>,
    fetching_linked_issues: bool,
    icons: &crate::config::Icons,
) -> crate::app::EntityDocument {
    let mut fields = vec![
        crate::app::Field::read_only("ID", format!("!{}", mr.iid)),
        crate::app::Field::text("Title", mr.title.clone()),
        crate::app::Field::read_only(
            "State",
            if mr.state == "opened" {
                "OPEN".to_string()
            } else if mr.state == "merged" {
                "MERGED".to_string()
            } else {
                "CLOSED".to_string()
            },
        ),
        crate::app::Field::toggle(
            "Status",
            if mr.draft {
                "Draft".to_string()
            } else {
                "Ready".to_string()
            },
        ),
    ];

    if let Some(wf) = mr.workflow {
        let text = if let Some(label) = crate::domain::mr_state::workflow_label(Some(wf)) {
            let glyph = crate::domain::mr_state::workflow_icon(Some(wf), icons);
            if glyph.is_empty() {
                label.to_string()
            } else {
                format!("{glyph} {label}")
            }
        } else {
            crate::domain::mr_state::workflow_cell(Some(wf), icons)
        };
        fields.push(crate::app::Field::read_only("Workflow", text));
    }
    if let Some(approval) = &mr.approval {
        let (text, tone) = crate::domain::mr_state::approval_cell(Some(approval), is_github, icons);
        fields.push(crate::app::Field::read_only_toned(
            "Approval",
            text,
            match tone {
                crate::domain::mr_state::ApprovalTone::ChangesRequested => {
                    crate::app::FieldTone::Red
                }
                crate::domain::mr_state::ApprovalTone::AwaitingYou => crate::app::FieldTone::Yellow,
                crate::domain::mr_state::ApprovalTone::Approved => crate::app::FieldTone::Green,
                crate::domain::mr_state::ApprovalTone::Pending => crate::app::FieldTone::Yellow,
                crate::domain::mr_state::ApprovalTone::Unknown => crate::app::FieldTone::Muted,
            },
        ));
    }
    if let Some(mergeability) = &mr.mergeability {
        let (text, tone) = crate::domain::mr_state::mergeable_cell(Some(mergeability), icons);
        fields.push(crate::app::Field::read_only_toned(
            "Mergeable",
            text,
            match tone {
                crate::domain::mr_state::MergeTone::Conflict => crate::app::FieldTone::Red,
                crate::domain::mr_state::MergeTone::Rebase => crate::app::FieldTone::Yellow,
                crate::domain::mr_state::MergeTone::Clean => crate::app::FieldTone::Green,
                crate::domain::mr_state::MergeTone::Computing => crate::app::FieldTone::Blue,
                crate::domain::mr_state::MergeTone::Unknown => crate::app::FieldTone::Muted,
            },
        ));
    }
    if !is_github {
        let blocking = mr.blocking_discussions_resolved.unwrap_or(true);
        if let Some((text, _)) = crate::domain::mr_state::threads_line_text(
            Some(blocking),
            unresolved_threads_count,
            icons,
        ) {
            fields.push(crate::app::Field::read_only("Threads", text));
        }
    }

    fields.push(crate::app::Field::read_only(
        "Author",
        format!("@{}", mr.author.username),
    ));
    fields.push(crate::app::Field::multi_select(
        "Assignees",
        if mr.assignees.is_empty() {
            "--".to_string()
        } else {
            mr.assignees
                .iter()
                .map(|a| format!("@{}", a.username))
                .collect::<Vec<_>>()
                .join(", ")
        },
    ));
    fields.push(crate::app::Field::multi_select(
        "Reviewers",
        if mr.reviewers.is_empty() {
            "--".to_string()
        } else {
            mr.reviewers
                .iter()
                .map(|r| format!("@{}", r.username))
                .collect::<Vec<_>>()
                .join(", ")
        },
    ));
    fields.push(crate::app::Field::multi_select(
        "Milestone",
        mr.milestone
            .as_ref()
            .map(|m| m.title.clone())
            .unwrap_or_else(|| "--".to_string()),
    ));
    fields.push(crate::app::Field::multi_select(
        "Labels",
        if mr.labels.is_empty() {
            "--".to_string()
        } else {
            mr.labels.join(", ")
        },
    ));
    fields.push(crate::app::Field::read_only(
        "Closes Issues",
        format_linked_issues_value(mr.related_issues.as_ref(), fetching_linked_issues),
    ));
    fields.push(crate::app::Field::read_only(
        "Source Branch",
        display_branch(&mr.source_branch).to_string(),
    ));
    fields.push(crate::app::Field::ref_field(
        "Target Branch",
        display_branch(&mr.target_branch).to_string(),
    ));
    fields.push(crate::app::Field::read_only(
        "Updated",
        crate::utils::format::time_ago(&mr.updated_at),
    ));
    if let Some(stack) = &mr.stack {
        fields.push(crate::app::Field::read_only(
            "Stack",
            format!(
                "#{} (position {} of {})",
                stack.number, stack.position, stack.size
            ),
        ));
    }
    if !mr.project_path.is_empty() {
        fields.push(crate::app::Field::read_only(
            "Project",
            mr.project_path.clone(),
        ));
    }

    let mut description = mr.description.clone().unwrap_or_default();
    if let Some(entries) = &mr.stack_entries
        && !entries.is_empty()
    {
        if !description.is_empty() {
            description.push_str("\n\n---\n\n");
        }
        let stack_num = mr.stack.as_ref().map(|s| s.number).unwrap_or(0);
        if stack_num > 0 {
            description.push_str(&format!(
                "### Stack #{stack_num} ({} PRs)\n\n",
                entries.len()
            ));
        } else {
            description.push_str(&format!("### Stack ({} PRs)\n\n", entries.len()));
        }
        for entry in entries {
            let current_marker = if entry.number == mr.iid {
                format!(" {} (current)", icons.nav_prev)
            } else {
                String::new()
            };
            let draft_str = if entry.is_draft { " [draft]" } else { "" };
            description.push_str(&format!(
                "{}. #{}: {} ({}){}{}\n",
                entry.position,
                entry.number,
                entry.title,
                entry.state.to_uppercase(),
                draft_str,
                current_marker
            ));
        }
    }

    crate::app::EntityDocument {
        title: format!("MR !{}", mr.iid),
        fields,
        content: crate::app::InspectorContent::Markdown(description),
    }
}

fn format_linked_issues_value(
    state: Option<&crate::domain::mr::RelatedIssuesState>,
    fetching: bool,
) -> String {
    use crate::domain::mr::RelatedIssuesState;
    match state {
        None if fetching => "Loading…".to_string(),
        None => "--".to_string(),
        Some(RelatedIssuesState::Empty) => "--".to_string(),
        Some(RelatedIssuesState::Failed(_)) => "Error".to_string(),
        Some(RelatedIssuesState::Items(items)) => {
            if items.is_empty() {
                "--".to_string()
            } else {
                items
                    .iter()
                    .map(|i| {
                        let badge = match i.state.as_str() {
                            "opened" | "open" => "OPEN",
                            "closed" | "close" => "CLOSED",
                            _ => "",
                        };
                        let title = truncate_inline(&i.title, 20);
                        let mut s = format!("#{}", i.iid);
                        if !badge.is_empty() {
                            s.push_str(&format!(" [{badge}]"));
                        }
                        if !title.is_empty() {
                            s.push_str(&format!(" ({title})"));
                        }
                        s
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        }
    }
}

pub fn build_pipeline_document(
    pipeline: &crate::domain::pipelines::Pipeline,
    jobs: &[crate::domain::pipelines::Job],
    is_github: bool,
) -> crate::app::EntityDocument {
    use crate::app::Field;
    let mut fields = vec![
        Field::read_only("ID", format!("#{}", pipeline.id)),
        Field::read_only("Status", pipeline.status.to_uppercase()),
    ];
    let failed_jobs = jobs.iter().filter(|job| job.is_failed()).count();
    if failed_jobs > 0 {
        fields.push(Field::read_only_toned(
            "Failed Jobs",
            format!("{failed_jobs} of {}", jobs.len()),
            crate::app::FieldTone::Red,
        ));
    }
    fields.push(Field::read_only("Ref", pipeline.r#ref.clone()));
    fields.push(Field::read_only(
        "SHA",
        crate::utils::format::truncate(&pipeline.head_sha, 8),
    ));
    let commit = crate::domain::pipelines::triggering_commit(pipeline, jobs);
    if let Some(commit) = commit.filter(|commit| !commit.title.is_empty()) {
        fields.push(Field::read_only("Commit", commit.title.clone()));
    }
    if let Some(commit) = commit.filter(|commit| !commit.author_name.is_empty()) {
        fields.push(Field::read_only(
            "Commit Author",
            commit.author_name.clone(),
        ));
    }
    let differs_from_commit = commit.is_none_or(|commit| commit.title != pipeline.display_title);
    if !pipeline.display_title.is_empty() && differs_from_commit {
        fields.push(Field::read_only("Title", pipeline.display_title.clone()));
    }
    if !pipeline.project_path.is_empty() {
        fields.push(Field::read_only("Project", pipeline.project_path.clone()));
    }
    if let Some(source) = &pipeline.source {
        let label = if is_github { "Event" } else { "Source" };
        fields.push(Field::read_only(label, source.clone()));
    }
    if !pipeline.actor_login.is_empty() {
        fields.push(Field::read_only(
            "Actor",
            format!("@{}", pipeline.actor_login),
        ));
    }
    if let Some(duration) = pipeline.duration_seconds {
        fields.push(Field::read_only("Duration", format!("{duration}s")));
    }
    if let Some(created) = &pipeline.created_at {
        fields.push(Field::read_only(
            "Created",
            crate::utils::format::time_ago(created),
        ));
    }
    crate::app::EntityDocument {
        title: format!("Pipeline #{}", pipeline.id),
        fields,
        content: crate::app::InspectorContent::PipelineStages(jobs.to_vec()),
    }
}

/// Metadata of one job, above its log or the pipeline's stage summary
/// (`content`). GitHub jobs carry no stage, so none is shown for them.
pub fn build_job_document(
    job: &crate::domain::pipelines::Job,
    content: crate::app::InspectorContent,
) -> crate::app::EntityDocument {
    let status_tone = match job.status.as_str() {
        "success" => crate::app::FieldTone::Green,
        "failed" => crate::app::FieldTone::Red,
        "running" => crate::app::FieldTone::Blue,
        "pending" | "preparing" | "waiting_for_resource" => crate::app::FieldTone::Yellow,
        _ => crate::app::FieldTone::Muted,
    };
    let mut fields = vec![
        crate::app::Field::read_only("ID", format!("#{}", job.id)),
        crate::app::Field::read_only("Name", job.name.clone()),
        crate::app::Field::read_only_toned("Status", job.status.to_uppercase(), status_tone),
    ];
    if !job.stage.is_empty() {
        fields.push(crate::app::Field::read_only("Stage", job.stage.clone()));
    }
    if let Some(matrix) = &job.matrix {
        fields.push(crate::app::Field::read_only("Matrix", matrix.clone()));
    }
    if let Some(failure_reason) = &job.failure_reason {
        fields.push(crate::app::Field::read_only(
            "Failure",
            failure_reason.replace('_', " "),
        ));
    }
    if let Some(runner) = &job.runner {
        fields.push(crate::app::Field::read_only("Runner", runner.clone()));
    }
    if let Some(queued) = job.queued_seconds {
        fields.push(crate::app::Field::read_only(
            "Queued",
            format!("{}m {}s", queued / 60, queued % 60),
        ));
    }
    if let Some(duration) = job.duration_seconds {
        fields.push(crate::app::Field::read_only(
            "Duration",
            format!("{}m {}s", duration / 60, duration % 60),
        ));
    }
    if !job.needs.is_empty() {
        fields.push(crate::app::Field::read_only("Needs", job.needs.join(", ")));
    }
    if !job.artifact_file_types.is_empty() {
        fields.push(crate::app::Field::read_only(
            "Artifacts",
            job.artifact_file_types.join(", "),
        ));
    }
    if let Some(url) = &job.web_url {
        fields.push(crate::app::Field::read_only("URL", url.clone()));
    }
    crate::app::EntityDocument {
        title: format!("Job #{}", job.id),
        fields,
        content,
    }
}

pub fn build_milestone_document(
    milestone: &crate::domain::milestones::Milestone,
    issues: Option<&[crate::domain::issues::Issue]>,
    progress: Option<(usize, usize)>,
    _is_github: bool,
) -> crate::app::EntityDocument {
    let mut fields = vec![
        crate::app::Field::read_only("ID", format!("%{}", milestone.iid)),
        crate::app::Field::text("Title", milestone.title.clone()),
        crate::app::Field::read_only("State", milestone.state.to_uppercase()),
        crate::app::Field::date(
            "Start Date",
            milestone
                .start_date
                .clone()
                .unwrap_or_else(|| "Set".to_string()),
        ),
        crate::app::Field::date(
            "Due Date",
            milestone
                .due_date
                .clone()
                .unwrap_or_else(|| "Set".to_string()),
        ),
        crate::app::Field::read_only(
            "Created",
            crate::utils::format::time_ago(&milestone.created_at),
        ),
    ];
    if !milestone.project_path.is_empty() {
        fields.push(crate::app::Field::read_only(
            "Project",
            milestone.project_path.clone(),
        ));
    }
    let progress_tuple = issues
        .map(|iss| {
            let total = iss.len();
            let closed = iss.iter().filter(|i| i.state == "closed").count();
            (closed, total)
        })
        .or(progress);

    if let Some((closed, total)) = progress_tuple {
        let pct = if total > 0 {
            (closed as f32 / total as f32) * 100.0
        } else {
            0.0
        };
        let bar_segments = 10;
        let filled_len = (closed * bar_segments).checked_div(total).unwrap_or(0);
        let bar = format!(
            "[{}{}] {:.0}% ({}/{} closed)",
            "█".repeat(filled_len),
            "░".repeat(bar_segments - filled_len),
            pct,
            closed,
            total
        );
        fields.push(crate::app::Field::read_only("Progress", bar));
    } else {
        fields.push(crate::app::Field::read_only(
            "Progress",
            "[░░░░░░░░░░] 0% (Loading...)".to_string(),
        ));
    }

    let content = crate::app::InspectorContent::MilestoneRelated {
        description: milestone.description.clone().unwrap_or_default(),
        issues: issues.map(<[Issue]>::to_vec),
    };

    crate::app::EntityDocument {
        title: format!("Milestone %{}", milestone.iid),
        fields,
        content,
    }
}

pub fn build_release_document(
    release: &crate::domain::releases::Release,
) -> crate::app::EntityDocument {
    let mut fields = vec![
        crate::app::Field::read_only("Tag", release.tag_name.clone()),
        crate::app::Field::text("Release Name", release.name.clone()),
    ];
    if let Some(author) = &release.author_name {
        fields.push(crate::app::Field::read_only("Author", format!("@{author}")));
    }
    if let Some(commit_id) = &release.commit_id {
        let commit_text = if let Some(title) = &release.commit_title {
            format!("{} {}", crate::utils::format::truncate(commit_id, 8), title)
        } else {
            crate::utils::format::truncate(commit_id, 8)
        };
        fields.push(crate::app::Field::read_only("Commit", commit_text));
    }
    if let Some(assets) = &release.assets_link {
        fields.push(crate::app::Field::read_only("Assets", assets.clone()));
    }
    fields.push(crate::app::Field::read_only(
        "Released",
        crate::utils::format::time_ago(&release.released_at),
    ));
    crate::app::EntityDocument {
        title: format!("Release {}", release.tag_name),
        fields,
        content: crate::app::InspectorContent::Markdown(
            release.description.clone().unwrap_or_default(),
        ),
    }
}

pub fn build_runner_document(
    runner: &crate::domain::runners::Runner,
) -> crate::app::EntityDocument {
    let or_placeholder =
        |value: Option<&str>| value.filter(|v| !v.is_empty()).unwrap_or("--").to_string();
    let mut fields = vec![
        crate::app::Field::read_only("ID", format!("#{}", runner.id)),
        crate::app::Field::read_only("Description", or_placeholder(runner.description.as_deref())),
        crate::app::Field::read_only("Status", runner.status_kind().label().to_string()),
        crate::app::Field::read_only(
            "Active",
            crate::app::runner_active_display(runner.active).to_string(),
        ),
        crate::app::Field::read_only(
            "Type",
            or_placeholder(runner.runner_type.map(|kind| kind.label())),
        ),
        crate::app::Field::read_only(
            "Tags",
            or_placeholder(Some(runner.tags.join(", ").as_str())),
        ),
        crate::app::Field::read_only("Version", or_placeholder(runner.version.as_deref())),
        crate::app::Field::read_only(
            "Last Contact",
            or_placeholder(
                runner
                    .contacted_at
                    .as_deref()
                    .map(crate::utils::format::time_ago)
                    .as_deref(),
            ),
        ),
    ];
    if let Some(ip) = runner.ip_address.as_deref().filter(|ip| !ip.is_empty()) {
        fields.push(crate::app::Field::read_only("IP Address", ip.to_string()));
    }
    if let Some(url) = &runner.web_url {
        fields.push(crate::app::Field::read_only("URL", url.clone()));
    }
    crate::app::EntityDocument {
        title: format!("Runner #{}", runner.id),
        fields,
        content: crate::app::InspectorContent::Empty("Runner status and metadata"),
    }
}

pub fn build_todo_document(
    todo: &crate::domain::notifications::Notification,
    kind: crate::backend::BackendKind,
    detail_fetch_error: Option<&str>,
) -> crate::app::EntityDocument {
    let mut fields = vec![
        crate::app::Field::text("Title", todo.title.clone()),
        crate::app::Field::read_only("Type", todo.type_label(kind).to_string()),
        crate::app::Field::read_only("State", todo.state.clone()),
    ];
    if !todo.reason.is_empty() {
        fields.push(crate::app::Field::read_only(
            "Reason",
            todo.reason.replace('_', " "),
        ));
    }
    if !todo.author.is_empty() {
        fields.push(crate::app::Field::read_only(
            "Author",
            format!("@{}", todo.author),
        ));
    }
    fields.push(crate::app::Field::read_only(
        "Updated",
        crate::utils::format::time_ago(&todo.updated_at),
    ));
    fields.push(crate::app::Field::read_only(
        "Project",
        todo.project_path.clone(),
    ));
    let content = match (&todo.body, detail_fetch_error) {
        (Some(body), _) => crate::app::InspectorContent::Markdown(body.clone()),
        (None, Some(error)) => {
            crate::app::InspectorContent::Markdown(format!("_Could not load details: {error}_"))
        }
        (None, None) if todo.detail_api_path.is_some() => {
            crate::app::InspectorContent::Empty("Loading details…")
        }
        (None, None) => crate::app::InspectorContent::Markdown(String::new()),
    };
    let title = match todo.reference(kind) {
        Some(reference) => format!("{} {reference}", todo.type_label(kind)),
        None => todo.type_label(kind).to_string(),
    };
    crate::app::EntityDocument {
        title,
        fields,
        content,
    }
}

pub fn build_branch_document(
    branch: &crate::domain::branches::Branch,
) -> crate::app::EntityDocument {
    let author_display = branch.author_name.as_ref().map(|name| {
        match branch.author_email.as_deref().filter(|e| !e.is_empty()) {
            Some(email) => format!("{name} <{email}>"),
            None => name.clone(),
        }
    });

    let date_display = branch.commit_date.as_ref().map(|d| {
        let ago = crate::utils::format::time_ago(d);
        if &ago == d {
            d.clone()
        } else {
            format!("{ago} ({d})")
        }
    });

    let ahead_behind = branch.ahead_behind;
    let ahead_behind_display = ahead_behind.map(|(ahead, behind)| {
        if ahead == 0 && behind == 0 && branch.default {
            "Default branch".to_string()
        } else {
            format!("{ahead} ahead, {behind} behind")
        }
    });

    let commit_msg = branch
        .commit_message
        .clone()
        .filter(|m| !m.trim().is_empty());

    let mut fields = vec![
        crate::app::Field::ref_field("Branch", branch.name.clone()),
        crate::app::Field::read_only_toned(
            "Default",
            if branch.default {
                "YES".to_string()
            } else {
                "NO".to_string()
            },
            if branch.default {
                crate::app::FieldTone::Green
            } else {
                crate::app::FieldTone::Muted
            },
        ),
        crate::app::Field::read_only_toned(
            "Protected",
            if branch.protected {
                "YES".to_string()
            } else {
                "NO".to_string()
            },
            if branch.protected {
                crate::app::FieldTone::Yellow
            } else {
                crate::app::FieldTone::Muted
            },
        ),
        crate::app::Field::read_only_toned(
            "Can Push",
            if branch.can_push {
                "YES".to_string()
            } else {
                "NO".to_string()
            },
            if branch.can_push {
                crate::app::FieldTone::Green
            } else {
                crate::app::FieldTone::Muted
            },
        ),
        crate::app::Field::read_only(
            "Commit",
            if branch.commit_sha.is_empty() {
                "--".to_string()
            } else {
                branch.commit_sha.clone()
            },
        ),
    ];
    if let Some(auth) = author_display {
        fields.push(crate::app::Field::read_only("Author", auth));
    }
    if let Some(dt) = date_display {
        fields.push(crate::app::Field::date("Date", dt));
    }
    if let Some(ab) = ahead_behind_display {
        fields.push(crate::app::Field::read_only("Ahead/Behind", ab));
    }
    if !branch.web_url.is_empty() {
        fields.push(crate::app::Field::read_only("URL", branch.web_url.clone()));
    }

    let content = if let Some(msg) = commit_msg {
        crate::app::InspectorContent::Markdown(msg)
    } else {
        crate::app::InspectorContent::Empty("Branch details")
    };

    crate::app::EntityDocument {
        title: format!("Branch {}", branch.name),
        fields,
        content,
    }
}

pub fn build_environment_document(
    env: &crate::domain::deployments::Environment,
    keys: &crate::keymap::Keymap,
    is_github: bool,
) -> crate::app::EntityDocument {
    use crate::keymap::Action;
    let mut fields = vec![
        crate::app::Field::read_only("Environment", env.name.clone()),
        crate::app::Field::read_only("State", env.state.to_uppercase()),
        crate::app::Field::read_only(
            "URL",
            env.external_url.clone().unwrap_or_else(|| "--".to_string()),
        ),
    ];
    if let Some(dep) = &env.last_deployment {
        fields.push(crate::app::Field::read_only(
            "Deploy ID",
            format!("#{}", dep.id),
        ));
        fields.push(crate::app::Field::read_only(
            "Deploy Status",
            dep.status.to_uppercase(),
        ));
        fields.push(crate::app::Field::read_only(
            "Deploy Ref",
            dep.ref_name.clone(),
        ));
        fields.push(crate::app::Field::read_only(
            "Deploy SHA",
            dep.short_sha().to_string(),
        ));
        if let Some(user) = &dep.user {
            fields.push(crate::app::Field::read_only(
                "Deployer",
                format!("@{}", user.username),
            ));
        }
        fields.push(crate::app::Field::read_only(
            "Deployed",
            crate::utils::format::time_ago(&dep.created_at),
        ));
    }
    let mut action_lines = vec![format!(
        "- `{}` rolls back to the selected deployment",
        keys.display(Action::EnvironmentsRollbackDeployment)
    )];
    if !is_github {
        action_lines.push(format!(
            "- `{}` opens the selected deployment's job log",
            keys.display(Action::EnvironmentsViewDeploymentLog)
        ));
    }
    action_lines.push(format!(
        "- `{}` stops the environment",
        keys.display(Action::EnvironmentsStopEnvironment)
    ));
    action_lines.push(format!(
        "- `{}` copies its URL",
        keys.display(Action::EnvironmentsCopyUrl)
    ));
    let actions = format!(
        "Press `{}` to list this environment's deployments and `{}` to move between them and \
         the environment list.\n\n{}",
        keys.display(Action::EnvironmentsViewDeployments),
        keys.display(Action::EnvironmentsFocusDeployments),
        action_lines.join("\n"),
    );
    crate::app::EntityDocument {
        title: format!("Environment {}", env.name),
        fields,
        content: crate::app::InspectorContent::Markdown(actions),
    }
}

pub fn build_deployment_document(
    deployment: &crate::domain::deployments::Deployment,
) -> crate::app::EntityDocument {
    let mut fields = vec![
        crate::app::Field::read_only("Deployment", format!("#{}", deployment.iid)),
        crate::app::Field::read_only("Deploy Status", deployment.status.to_uppercase()),
        crate::app::Field::read_only(
            if deployment.tag { "Tag" } else { "Ref" },
            deployment.ref_name.clone(),
        ),
        crate::app::Field::read_only("Commit", deployment.sha.clone()),
    ];
    if let Some(user) = &deployment.user {
        fields.push(crate::app::Field::read_only(
            "Deployer",
            format!("@{}", user.username),
        ));
    }
    if let Some(job) = &deployment.deployable {
        fields.push(crate::app::Field::read_only(
            "Job",
            format!("{} (#{})", job.name, job.id),
        ));
        if let Some(status) = &job.status {
            fields.push(crate::app::Field::read_only(
                "Status",
                status.to_uppercase(),
            ));
        }
    }
    fields.push(crate::app::Field::read_only(
        "Created",
        crate::utils::format::time_ago(&deployment.created_at),
    ));
    fields.push(crate::app::Field::read_only(
        "Updated",
        crate::utils::format::time_ago(&deployment.updated_at),
    ));
    let content = if deployment.description.trim().is_empty() {
        crate::app::InspectorContent::Empty("No deployment notes")
    } else {
        crate::app::InspectorContent::Markdown(deployment.description.clone())
    };
    crate::app::EntityDocument {
        title: format!("Deployment #{}", deployment.iid),
        fields,
        content,
    }
}

pub fn apply_field_text_change(
    app: &mut App,
    entity_type: &str,
    iid: u64,
    field_type: &str,
    value: String,
    tx: tokio::sync::mpsc::UnboundedSender<Event>,
    fx: &mut Effects,
) {
    let tab = app.active_tab;
    if entity_is_milestone(entity_type) {
        app.milestones.update_first(
            |m| m.iid == iid,
            |item| match field_type {
                "title" => item.title = value.clone(),
                "start_date" => {
                    item.start_date = if value.trim().is_empty() {
                        None
                    } else {
                        Some(value.clone())
                    }
                }
                "due_date" => {
                    item.due_date = if value.trim().is_empty() {
                        None
                    } else {
                        Some(value.clone())
                    }
                }
                "description" => item.description = Some(value.clone()),
                _ => {}
            },
        );
        let milestone_opt = app
            .milestones
            .items()
            .iter()
            .find(|m| m.iid == iid)
            .cloned();
        if let Some(milestone) = milestone_opt {
            let mut title = milestone.title.clone();
            let mut start_date = milestone.start_date.clone();
            let mut due_date = milestone.due_date.clone();
            let mut description = milestone.description.clone().unwrap_or_default();

            match field_type {
                "title" => title = value.clone(),
                "start_date" => {
                    start_date = if value.trim().is_empty() {
                        None
                    } else {
                        Some(value.clone())
                    }
                }
                "due_date" => {
                    due_date = if value.trim().is_empty() {
                        None
                    } else {
                        Some(value.clone())
                    }
                }
                "description" => description = value.clone(),
                _ => {}
            }

            let Some(client) = app.gitlab_client.clone() else {
                return;
            };
            let project_path = app.project_path_for_milestone(iid);
            let tx_spawn = tx.clone();
            fx.spawn(async move {
                let res = crate::domain::milestones::update_milestone(
                    &client,
                    &project_path,
                    &milestone,
                    &title,
                    &description,
                    start_date.as_deref(),
                    due_date.as_deref(),
                )
                .await;
                match res {
                    Ok(_) => {
                        let _ = tx_spawn.send(Event::MilestoneUpdated);
                    }
                    Err(e) => {
                        let _ = tx_spawn.send(Event::CommandCompleted(
                            crate::tab::Tab::Milestones,
                            Err(e.to_string()),
                        ));
                    }
                }
            });
        }
        return;
    }

    match field_type {
        "title" => {
            let project_path = get_entity_project_path(app, entity_type, iid);
            if entity_is_issue(entity_type) {
                app.issues.update_first(
                    |i| i.iid == iid,
                    |item| {
                        item.title = value.clone();
                    },
                );
            } else if entity_is_mr(entity_type) {
                app.mrs.update_first(
                    |m| m.iid == iid,
                    |item| {
                        item.title = value.clone();
                    },
                );
            }
            let Some(client) = app.gitlab_client.clone() else {
                return;
            };
            let et = entity_type.to_string();
            let tx2 = tx.clone();
            fx.spawn(async move {
                let result = if entity_is_issue(&et) {
                    client.update_issue_title(&project_path, iid, &value).await
                } else {
                    client.update_mr_title(&project_path, iid, &value).await
                };
                let _ = tx2.send(Event::CommandCompleted(
                    tab,
                    CommandOutcome::mutation(result),
                ));
            });
        }
        "target_branch" => {
            // Intentional eager path for the *inline per-row edit* form
            // (reached when the user types a branch name and presses Enter
            // outside of the edit/create form). The change is applied to
            // both the row's cached value and the remote in one step so the
            // MR table refreshes immediately — no second submit.
            if entity_is_mr(entity_type) {
                let project_path = app.project_path_for_mr(iid);
                app.mrs.update_first(
                    |m| m.iid == iid,
                    |item| {
                        item.target_branch = value.clone();
                    },
                );
                let Some(client) = app.gitlab_client.clone() else {
                    return;
                };
                let tx2 = tx.clone();
                fx.spawn(async move {
                    let result = client
                        .update_mr_target_branch(&project_path, iid, &value)
                        .await;
                    let _ = tx2.send(Event::CommandCompleted(
                        tab,
                        CommandOutcome::mutation(result),
                    ));
                });
            }
        }
        "due_date" => {
            if entity_is_issue(entity_type) {
                let project_path = app.project_path_for_issue(iid);
                let flag_value = if value == "YYYY-MM-DD" || value.trim().is_empty() {
                    String::new()
                } else {
                    value.clone()
                };
                app.issues.update_first(
                    |i| i.iid == iid,
                    |item| {
                        item.due_date = if flag_value.is_empty() {
                            None
                        } else {
                            Some(flag_value.clone())
                        };
                    },
                );
                let Some(client) = app.gitlab_client.clone() else {
                    return;
                };
                let tx2 = tx.clone();
                fx.spawn(async move {
                    let result = client
                        .update_issue_due_date(&project_path, iid, &flag_value)
                        .await;
                    let _ = tx2.send(Event::CommandCompleted(
                        tab,
                        CommandOutcome::mutation(result),
                    ));
                });
            }
        }
        "weight" => {
            if entity_is_issue(entity_type) {
                let weight = match parse_weight(&value) {
                    Ok(weight) => weight,
                    Err(reason) => {
                        app.show_error(reason);
                        return;
                    }
                };
                let project_path = app.project_path_for_issue(iid);
                let Some(client) = app.gitlab_client.clone() else {
                    return;
                };
                let tx2 = tx.clone();
                fx.spawn(async move {
                    let result = client.update_issue_weight(&project_path, iid, weight).await;
                    let _ = tx2.send(Event::CommandCompleted(
                        tab,
                        CommandOutcome::mutation(result),
                    ));
                });
            }
        }
        "runner_description" => {
            app.runners.update(&iid, |runner| {
                runner.description = Some(value.clone());
            });
            let Some(client) = app.gitlab_client.clone() else {
                return;
            };
            let scope = app.scope.clone();
            let tx2 = tx.clone();
            fx.spawn(async move {
                let result = client.update_runner_description(&scope, iid, &value).await;
                let _ = tx2.send(Event::CommandCompleted(
                    tab,
                    CommandOutcome::mutation(result),
                ));
            });
        }
        "description" => {
            let project_path = get_entity_project_path(app, entity_type, iid);
            if entity_is_issue(entity_type) {
                app.issues.update_first(
                    |i| i.iid == iid,
                    |item| {
                        item.description = Some(value.clone());
                    },
                );
            } else if entity_is_mr(entity_type) {
                app.mrs.update_first(
                    |m| m.iid == iid,
                    |item| {
                        item.description = Some(value.clone());
                    },
                );
            }
            let Some(client) = app.gitlab_client.clone() else {
                return;
            };
            let et = entity_type.to_string();
            let tx2 = tx.clone();
            fx.spawn(async move {
                let result = if entity_is_issue(&et) {
                    client
                        .update_issue_description(&project_path, iid, &value)
                        .await
                } else {
                    client
                        .update_mr_description(&project_path, iid, &value)
                        .await
                };
                let _ = tx2.send(Event::CommandCompleted(
                    tab,
                    CommandOutcome::mutation(result),
                ));
            });
        }
        _ => {}
    }
}

pub fn apply_selector_changes(
    app: &mut App,
    entity_type: &str,
    iid: u64,
    field: &crate::app::SelectorField,
    values: Vec<String>,
    tx: tokio::sync::mpsc::UnboundedSender<Event>,
    fx: &mut Effects,
) {
    use crate::app::SelectorField;
    let tab = app.active_tab;
    match field {
        SelectorField::Labels => {
            let current_labels: Vec<String> = if entity_is_issue(entity_type) {
                app.issues
                    .items()
                    .iter()
                    .find(|i| i.iid == iid)
                    .map(|i| i.labels.clone())
                    .unwrap_or_default()
            } else {
                app.mrs
                    .items()
                    .iter()
                    .find(|m| m.iid == iid)
                    .map(|m| m.labels.clone())
                    .unwrap_or_default()
            };

            // Determine which labels to add and which to remove
            let value_set: std::collections::HashSet<String> = values.iter().cloned().collect();
            let current_set: std::collections::HashSet<String> =
                current_labels.iter().cloned().collect();

            let to_add: Vec<&String> = value_set.difference(&current_set).collect();
            let to_remove: Vec<&String> = current_set.difference(&value_set).collect();

            if !to_add.is_empty() || !to_remove.is_empty() {
                let to_add: Vec<String> = to_add.iter().map(|s| (*s).clone()).collect();
                let to_remove: Vec<String> = to_remove.iter().map(|s| (*s).clone()).collect();
                let Some(client) = app.gitlab_client.clone() else {
                    return;
                };
                let project_path = get_entity_project_path(app, entity_type, iid);
                let et = entity_type.to_string();
                let tx2 = tx.clone();
                fx.spawn(async move {
                    let result = if entity_is_issue(&et) {
                        client
                            .update_issue_labels(&project_path, iid, &to_add, &to_remove)
                            .await
                    } else {
                        client
                            .update_mr_labels(&project_path, iid, &to_add, &to_remove)
                            .await
                    };
                    let _ = tx2.send(Event::CommandCompleted(
                        tab,
                        CommandOutcome::mutation(result),
                    ));
                });
            }

            if entity_is_issue(entity_type) {
                app.issues.update_first(
                    |i| i.iid == iid,
                    |item| {
                        item.labels = values;
                    },
                );
            } else if entity_is_mr(entity_type) {
                app.mrs.update_first(
                    |m| m.iid == iid,
                    |item| {
                        item.labels = values;
                    },
                );
            }
        }
        SelectorField::Assignees => {
            let clean_values: Vec<String> = values
                .iter()
                .map(|v| v.trim_start_matches('@').to_string())
                .collect();
            let current_assignees: Vec<String> = if entity_is_issue(entity_type) {
                app.issues
                    .items()
                    .iter()
                    .find(|i| i.iid == iid)
                    .map(|i| i.assignees.iter().map(|a| a.username.clone()).collect())
                    .unwrap_or_default()
            } else {
                app.mrs
                    .items()
                    .iter()
                    .find(|m| m.iid == iid)
                    .map(|m| m.assignees.iter().map(|a| a.username.clone()).collect())
                    .unwrap_or_default()
            };

            let value_set: std::collections::HashSet<String> =
                clean_values.iter().cloned().collect();
            let current_set: std::collections::HashSet<String> =
                current_assignees.iter().cloned().collect();

            let to_add: Vec<&String> = value_set.difference(&current_set).collect();
            let to_remove: Vec<&String> = current_set.difference(&value_set).collect();

            if !to_add.is_empty() || !to_remove.is_empty() {
                let to_add: Vec<String> = to_add.iter().map(|s| (*s).clone()).collect();
                let to_remove: Vec<String> = to_remove.iter().map(|s| (*s).clone()).collect();
                let Some(client) = app.gitlab_client.clone() else {
                    return;
                };
                let project_path = get_entity_project_path(app, entity_type, iid);
                let et = entity_type.to_string();
                let tx2 = tx.clone();
                fx.spawn(async move {
                    let result = if entity_is_issue(&et) {
                        client
                            .update_issue_assignees(&project_path, iid, &to_add, &to_remove)
                            .await
                    } else {
                        client
                            .update_mr_assignees(&project_path, iid, &to_add, &to_remove)
                            .await
                    };
                    let _ = tx2.send(Event::CommandCompleted(
                        tab,
                        CommandOutcome::mutation(result),
                    ));
                });
            }

            if entity_is_issue(entity_type) {
                app.issues.update_first(
                    |i| i.iid == iid,
                    |item| {
                        item.assignees = clean_values
                            .iter()
                            .map(|username| crate::domain::issues::Assignee {
                                username: username.clone(),
                            })
                            .collect();
                    },
                );
            } else if entity_is_mr(entity_type) {
                app.mrs.update_first(
                    |m| m.iid == iid,
                    |item| {
                        item.assignees = clean_values
                            .iter()
                            .map(|username| crate::domain::mr::Assignee {
                                username: username.clone(),
                            })
                            .collect();
                    },
                );
            }
        }
        SelectorField::Reviewers => {
            if entity_is_mr(entity_type) {
                let clean_values: Vec<String> = values
                    .iter()
                    .map(|v| v.trim_start_matches('@').to_string())
                    .collect();
                let current_reviewers: Vec<String> = app
                    .mrs
                    .items()
                    .iter()
                    .find(|m| m.iid == iid)
                    .map(|m| m.reviewers.iter().map(|r| r.username.clone()).collect())
                    .unwrap_or_default();

                let value_set: std::collections::HashSet<String> =
                    clean_values.iter().cloned().collect();
                let current_set: std::collections::HashSet<String> =
                    current_reviewers.iter().cloned().collect();

                let to_add: Vec<&String> = value_set.difference(&current_set).collect();
                let to_remove: Vec<&String> = current_set.difference(&value_set).collect();

                if !to_add.is_empty() || !to_remove.is_empty() {
                    let to_add: Vec<String> = to_add.iter().map(|s| (*s).clone()).collect();
                    let to_remove: Vec<String> = to_remove.iter().map(|s| (*s).clone()).collect();
                    let Some(client) = app.gitlab_client.clone() else {
                        return;
                    };
                    let project_path = app.project_path_for_mr(iid);
                    let tx2 = tx.clone();
                    fx.spawn(async move {
                        let result = client
                            .update_mr_reviewers(&project_path, iid, &to_add, &to_remove)
                            .await;
                        let _ = tx2.send(Event::CommandCompleted(
                            tab,
                            CommandOutcome::mutation(result),
                        ));
                    });
                }

                app.mrs.update_first(
                    |m| m.iid == iid,
                    |item| {
                        item.reviewers = clean_values
                            .iter()
                            .map(|username| crate::domain::mr::Reviewer {
                                username: username.clone(),
                                is_team: item
                                    .reviewers
                                    .iter()
                                    .any(|kept| kept.is_team && kept.username == *username),
                            })
                            .collect();
                    },
                );
            }
        }
        SelectorField::Milestone => {
            let first_val = values.first().cloned().unwrap_or_default();
            let clear_milestone = first_val.is_empty() || first_val == "--";
            if entity_is_issue(entity_type) {
                app.issues.update_first(
                    |i| i.iid == iid,
                    |item| {
                        item.milestone = if clear_milestone {
                            None
                        } else {
                            Some(crate::domain::issues::Milestone {
                                title: first_val.clone(),
                                iid: 0,
                                id: 0,
                                state: String::new(),
                            })
                        };
                    },
                );
            } else if entity_is_mr(entity_type) {
                app.mrs.update_first(
                    |m| m.iid == iid,
                    |item| {
                        item.milestone = if clear_milestone {
                            None
                        } else {
                            Some(crate::domain::mr::Milestone {
                                title: first_val.clone(),
                            })
                        };
                    },
                );
            }
            let Some(client) = app.gitlab_client.clone() else {
                return;
            };
            let project_path = get_entity_project_path(app, entity_type, iid);
            let et = entity_type.to_string();
            let tx2 = tx.clone();
            fx.spawn(async move {
                let result = if entity_is_issue(&et) {
                    client
                        .update_issue_milestone(&project_path, iid, &first_val)
                        .await
                } else {
                    client
                        .update_mr_milestone(&project_path, iid, &first_val)
                        .await
                };
                let _ = tx2.send(Event::CommandCompleted(
                    tab,
                    CommandOutcome::mutation(result),
                ));
            });
        }
        SelectorField::Confidential if entity_is_issue(entity_type) => {
            let is_confidential = values.iter().any(|v| v == "Yes" || v == "true");
            let Some(client) = app.gitlab_client.clone() else {
                return;
            };
            let project_path = app.project_path_for_issue(iid);
            let tx2 = tx.clone();
            fx.spawn(async move {
                let result = client
                    .update_issue_confidential(&project_path, iid, is_confidential)
                    .await;
                let _ = tx2.send(Event::CommandCompleted(
                    tab,
                    CommandOutcome::mutation(result),
                ));
            });
        }
        _ => {}
    }
}

pub fn rebuild_edit_menu(app: &mut App, entity_type: &str, entity_iid: u64) {
    if entity_is_issue(entity_type) {
        if let Some(issue) = app.issues.items().iter().find(|i| i.iid == entity_iid) {
            let issue = issue.clone();
            let selected_idx = app.edit_menu().map(|m| m.selected_idx).unwrap_or(0);
            let is_github = app.is_github();

            let doc = build_issue_edit_document(
                &issue,
                is_github,
                app.capabilities(),
                app.fetching_related_mrs.contains(&issue.iid),
            );

            app.open_edit_menu(crate::app::EditMenu {
                title: format!("Edit Issue #{}", issue.iid),
                entity_project: issue.project_path.clone(),
                fields: doc.fields,
                initial_fields: std::collections::HashMap::new(),
                selected_idx,
                entity_iid: issue.iid,
                entity_kind: crate::app::EditEntityKind::EditIssue,
                state: {
                    let mut s = ratatui::widgets::ListState::default();
                    s.select(Some(selected_idx));
                    s
                },
                workflow_inputs: vec![],
                cursor_pos: 0,
                editing: false,
                desc_scroll: 0,
                source_on_forge: false,
            });
        }
    } else if entity_is_mr(entity_type) {
        if let Some(mr) = app.mrs.items().iter().find(|m| m.iid == entity_iid) {
            let mr = mr.clone();
            let selected_idx = app.edit_menu().map(|m| m.selected_idx).unwrap_or(0);
            let is_github = app.is_github();

            // Recompute the unresolved-threads hint the same way the MRs tab
            // preview does, so the Threads field matches the live state.
            let unresolved = if app.diff_view().map(|d| d.mr_iid) == Some(mr.iid) {
                Some(app.unresolved_threads_count())
            } else {
                None
            };

            let is_fetching_issues = app.fetching_mr_related_issues.contains(&mr.iid);
            let mut doc =
                build_mr_document(&mr, is_github, unresolved, is_fetching_issues, &app.icons);
            doc.fields.push(crate::app::Field::text(
                "Description",
                mr.description.clone().unwrap_or_default(),
            ));

            let mr_label = app.kind().term("mr_short");
            app.open_edit_menu(crate::app::EditMenu {
                title: format!("Edit {} #{}", mr_label, mr.iid),
                entity_project: mr.project_path.clone(),
                fields: doc.fields,
                initial_fields: std::collections::HashMap::new(),
                selected_idx,
                entity_iid: mr.iid,
                entity_kind: crate::app::EditEntityKind::EditMr,
                state: {
                    let mut s = ratatui::widgets::ListState::default();
                    s.select(Some(selected_idx));
                    s
                },
                workflow_inputs: vec![],
                cursor_pos: 0,
                editing: false,
                desc_scroll: 0,
                source_on_forge: false,
            });
        }
    } else if entity_is_milestone(entity_type)
        && let Some(milestone) = app.milestones.items().iter().find(|m| m.iid == entity_iid)
    {
        let milestone = milestone.clone();
        let selected_idx = app.edit_menu().map(|m| m.selected_idx).unwrap_or(0);
        let is_github = app.is_github();

        let issues_ref = app.milestone_issues(milestone.iid);
        let progress = app.milestone_progress_cache.get(&milestone.iid).copied();
        let mut doc = build_milestone_document(&milestone, issues_ref, progress, is_github);
        doc.fields.push(crate::app::Field::text(
            "Description",
            milestone.description.clone().unwrap_or_default(),
        ));

        app.open_edit_menu(crate::app::EditMenu {
            title: format!("Edit Milestone %{}", milestone.iid),
            entity_project: milestone.project_path.clone(),
            fields: doc.fields,
            initial_fields: std::collections::HashMap::new(),
            selected_idx,
            entity_iid: milestone.iid,
            entity_kind: crate::app::EditEntityKind::EditMilestone,
            state: {
                let mut s = ratatui::widgets::ListState::default();
                s.select(Some(selected_idx));
                s
            },
            workflow_inputs: vec![],
            cursor_pos: 0,
            editing: false,
            desc_scroll: 0,
            source_on_forge: false,
        });
    }
}

/// The edit menu for `release`. Releases have no numeric id, so the menu's
/// `entity_iid` stays 0 and submitting resolves the release by its
/// read-only Tag field.
pub fn release_edit_menu(
    release: &crate::domain::releases::Release,
    project: &str,
) -> crate::app::EditMenu {
    let mut doc = build_release_document(release);
    doc.fields.push(crate::app::Field::text(
        "Release Notes",
        release.description.clone().unwrap_or_default(),
    ));
    crate::app::EditMenu {
        title: format!("Edit Release {}", release.tag_name),
        entity_project: project.to_string(),
        fields: doc.fields,
        initial_fields: std::collections::HashMap::new(),
        selected_idx: 0,
        entity_iid: 0,
        entity_kind: crate::app::EditEntityKind::EditRelease,
        state: {
            let mut s = ratatui::widgets::ListState::default();
            s.select(Some(0));
            s
        },
        workflow_inputs: vec![],
        cursor_pos: 0,
        editing: false,
        desc_scroll: 0,
        source_on_forge: false,
    }
}

pub fn open_release_edit_menu(app: &mut App, release: &crate::domain::releases::Release) {
    let menu = release_edit_menu(release, release.project_or(&app.scope));
    app.open_edit_menu(menu);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::BackendKind;
    use crate::domain::issues::{Author, Issue, RelatedMrRef, RelatedMrsState};

    fn mk_issue() -> Issue {
        Issue {
            iid: 7,
            title: "Test issue".into(),
            state: "opened".into(),
            labels: vec![],
            updated_at: "2026-07-03T00:00:00Z".into(),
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
            related_mrs: None,
            issue_type: None,
            severity: None,
            weight: None,
            epic: None,
        }
    }

    #[test]
    fn build_issue_document_includes_backend_aware_related_mrs_label() {
        let mut issue = mk_issue();
        issue.related_mrs = Some(RelatedMrsState::Empty);

        let gitlab_doc = build_issue_document(&issue, false, false);
        let gh_doc = build_issue_document(&issue, true, false);

        assert!(
            gitlab_doc
                .fields
                .iter()
                .any(|f| f.label == "Merge Requests"),
            "GitLab issues must label the row 'Merge Requests'"
        );
        assert!(
            gh_doc.fields.iter().any(|f| f.label == "Pull Requests"),
            "GitHub issues must label the row 'Pull Requests'"
        );
    }

    fn field_values(doc: &crate::app::EntityDocument) -> Vec<(&str, &str)> {
        doc.fields
            .iter()
            .map(|f| (f.label.as_str(), f.value.as_str()))
            .collect()
    }

    #[test]
    fn gitlab_pipeline_document_takes_the_commit_from_its_jobs_and_counts_failures() {
        let pipeline: crate::domain::pipelines::Pipeline =
            serde_json::from_value(serde_json::json!({
                "id": 88, "status": "failed", "ref": "main", "updated_at": "",
                "head_sha": "0123456789abcdef", "actor_login": "deployer", "source": "push"
            }))
            .unwrap();
        let jobs: Vec<crate::domain::pipelines::Job> = serde_json::from_value(serde_json::json!([
            {"id": 1, "status": "success", "stage": "build", "name": "compile",
             "commit": {"title": "Bump parser", "author_name": "Grace Hopper"}},
            {"id": 2, "status": "failed", "stage": "test", "name": "rspec",
             "failure_reason": "script failure",
             "commit": {"title": "Bump parser", "author_name": "Grace Hopper"}}
        ]))
        .unwrap();

        let doc = build_pipeline_document(&pipeline, &jobs, false);

        assert_eq!(
            field_values(&doc),
            vec![
                ("ID", "#88"),
                ("Status", "FAILED"),
                ("Failed Jobs", "1 of 2"),
                ("Ref", "main"),
                ("SHA", "01234567..."),
                ("Commit", "Bump parser"),
                ("Commit Author", "Grace Hopper"),
                ("Source", "push"),
                ("Actor", "@deployer"),
            ]
        );
    }

    #[test]
    fn github_run_title_is_shown_only_when_it_differs_from_the_commit() {
        let run = |display_title: &str| -> crate::domain::pipelines::Pipeline {
            serde_json::from_value(serde_json::json!({
                "id": 5, "status": "success", "ref": "main", "updated_at": "",
                "display_title": display_title,
                "commit": {"title": "Fix login", "author_name": "Ada"}
            }))
            .unwrap()
        };
        let title = |doc: &crate::app::EntityDocument| {
            doc.fields
                .iter()
                .find(|f| f.label == "Title")
                .map(|f| f.value.clone())
        };

        assert_eq!(
            title(&build_pipeline_document(&run("Fix login"), &[], true)),
            None
        );
        assert_eq!(
            title(&build_pipeline_document(
                &run("Release 2.0 (#40)"),
                &[],
                true
            )),
            Some("Release 2.0 (#40)".to_string())
        );
    }

    #[test]
    fn build_issue_document_renders_loading_placeholder() {
        let mut issue = mk_issue();
        issue.related_mrs = None;

        let doc = build_issue_document(&issue, false, true);
        let field = doc
            .fields
            .iter()
            .find(|f| f.label == "Merge Requests")
            .expect("related-mrs field must be present");
        assert_eq!(field.value, "Loading…");
    }

    #[test]
    fn build_issue_document_renders_empty_state_as_dashes() {
        let mut issue = mk_issue();
        issue.related_mrs = Some(RelatedMrsState::Empty);

        let doc = build_issue_document(&issue, false, false);
        let field = doc
            .fields
            .iter()
            .find(|f| f.label == "Merge Requests")
            .expect("related-mrs field must be present");
        assert_eq!(field.value, "--");
    }

    #[test]
    fn build_issue_document_renders_closing_items_with_state_badges() {
        let mut issue = mk_issue();
        issue.related_mrs = Some(RelatedMrsState::Items(vec![
            RelatedMrRef {
                iid: 12,
                title: "fix closing flow".into(),
                state: "merged".into(),
                project_path: None,
            },
            RelatedMrRef {
                iid: 14,
                title: "wire up webhooks".into(),
                state: "opened".into(),
                project_path: None,
            },
        ]));

        let doc = build_issue_document(&issue, false, false);
        let field = doc
            .fields
            .iter()
            .find(|f| f.label == "Merge Requests")
            .expect("related-mrs field must be present");
        assert!(field.value.contains("!12 [MERGED] fix closing flow"));
        assert!(field.value.contains("!14 [OPEN] wire up webhooks"));
    }

    #[test]
    fn test_milestone_removal_clears_milestone_field() {
        let mut app = App::default();
        let issue = crate::domain::issues::Issue {
            iid: 1,
            title: "Issue 1".to_string(),
            state: "opened".to_string(),
            labels: vec![],
            updated_at: "".to_string(),
            created_at: None,
            closed_at: None,
            author: crate::domain::issues::Author {
                username: "u1".to_string(),
            },
            milestone: Some(crate::domain::issues::Milestone {
                title: "v1.0".to_string(),
                iid: 0,
                id: 0,
                state: String::new(),
            }),
            assignees: vec![],
            description: None,
            due_date: None,
            web_url: String::new(),
            project_path: String::new(),
            related_mrs: None,
            issue_type: None,
            severity: None,
            weight: None,
            epic: None,
        };
        app.issues.set_items(vec![issue]);

        let mr = crate::domain::mr::MergeRequest {
            iid: 1,
            title: "MR 1".to_string(),
            state: "opened".to_string(),
            labels: vec![],
            updated_at: "".to_string(),
            author: crate::domain::mr::Author {
                username: "u1".to_string(),
            },
            milestone: Some(crate::domain::mr::Milestone {
                title: "v1.0".to_string(),
            }),
            assignees: vec![],
            reviewers: vec![],
            target_branch: "main".to_string(),
            source_branch: "feature".to_string(),
            sha: None,
            draft: false,
            squash: false,
            description: None,
            head_pipeline: None,
            blocking_discussions_resolved: None,
            approval: None,
            mergeability: None,
            check_status: None,
            workflow: None,
            project_path: String::new(),
            web_url: None,
            related_issues: None,
            stack: None,
            stack_entries: None,
        };
        app.mrs.set_items(vec![mr]);

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();

        // Clear milestone by passing no value (deselected in the selector) on Issue
        apply_selector_changes(
            &mut app,
            "issue",
            1,
            &crate::app::SelectorField::Milestone,
            vec![],
            tx.clone(),
            &mut crate::effect::Effects::default(),
        );

        assert!(app.issues.items()[0].milestone.is_none());

        // Clear milestone by passing no value on MR
        apply_selector_changes(
            &mut app,
            "mr",
            1,
            &crate::app::SelectorField::Milestone,
            vec![],
            tx,
            &mut crate::effect::Effects::default(),
        );

        assert!(app.mrs.items()[0].milestone.is_none());
    }

    #[test]
    fn test_entity_is_helpers() {
        assert!(entity_is_mr("mr"));
        assert!(entity_is_mr("edit_mr"));
        assert!(!entity_is_mr("issue"));
        assert!(!entity_is_mr("milestone"));

        assert!(entity_is_issue("issue"));
        assert!(entity_is_issue("edit_issue"));
        assert!(!entity_is_issue("mr"));
        assert!(!entity_is_issue("milestone"));

        assert!(entity_is_milestone("milestone"));
        assert!(entity_is_milestone("edit_milestone"));
        assert!(!entity_is_milestone("mr"));
        assert!(!entity_is_milestone("issue"));
    }

    #[test]
    fn test_group_view_creation_fields_include_project() {
        let issue_f = issue_fields(
            IssueFieldValues {
                title: "title".into(),
                confidential: "No".into(),
                weight: "0".into(),
                ..IssueFieldValues::default()
            },
            false,
            Some("owner/repo".into()),
        );
        assert_eq!(issue_f[0].label, "Project");
        assert_eq!(issue_f[0].value, "owner/repo");

        let mr_f = mr_fields(
            MrFieldValues {
                title: "title".into(),
                target_branch: "main".into(),
                draft_status: "Draft".into(),
                ..MrFieldValues::default()
            },
            false,
            Some("owner/repo".into()),
        );
        assert_eq!(mr_f[0].label, "Project");
        assert_eq!(mr_f[0].value, "owner/repo");

        let branch_f = branch_fields("feat".into(), "main".into(), Some("owner/repo".into()));
        assert_eq!(branch_f[0].label, "Project");
        assert_eq!(branch_f[0].value, "owner/repo");

        let milestone_f = milestone_fields(
            "v1.0".into(),
            "".into(),
            "".into(),
            "".into(),
            false,
            Some("owner/repo".into()),
        );
        assert_eq!(milestone_f[0].label, "Project");
        assert_eq!(milestone_f[0].value, "owner/repo");
    }

    #[test]
    fn test_inspector_documents_include_project_when_present() {
        let mut issue = crate::domain::issues::Issue {
            iid: 1,
            title: "Test Issue".into(),
            state: "opened".into(),
            description: Some("Desc".into()),
            author: crate::domain::issues::Author {
                username: "alice".into(),
            },
            assignees: vec![],
            labels: vec![],
            milestone: None,
            due_date: None,
            created_at: Some("2026-01-01T00:00:00Z".into()),
            closed_at: None,
            updated_at: "2026-01-01T00:00:00Z".into(),
            project_path: "group/my-project".into(),
            web_url: String::new(),
            related_mrs: None,
            issue_type: None,
            severity: None,
            weight: None,
            epic: None,
        };
        let doc = build_issue_document(&issue, false, false);
        assert!(
            doc.fields
                .iter()
                .any(|f| f.label == "Project" && f.value == "group/my-project")
        );

        issue.project_path.clear();
        let doc_no_proj = build_issue_document(&issue, false, false);
        assert!(!doc_no_proj.fields.iter().any(|f| f.label == "Project"));
    }

    #[test]
    fn test_build_milestone_document_shows_progress_from_progress_cache() {
        let milestone = crate::domain::milestones::Milestone {
            id: 1,
            iid: 5,
            title: "v1.0".to_string(),
            description: Some("Release 1.0".to_string()),
            state: "active".to_string(),
            start_date: None,
            due_date: None,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            project_path: "owner/repo".to_string(),
            web_url: None,
            group_milestone: false,
        };

        // Case 1: with progress tuple (3 closed, 5 total)
        let doc = build_milestone_document(&milestone, None, Some((3, 5)), false);
        let progress_field = doc.fields.iter().find(|f| f.label == "Progress").unwrap();
        assert_eq!(progress_field.value, "[██████░░░░] 60% (3/5 closed)");
        assert!(doc.fields.iter().all(|f| f.label != "Issues"));
        // The doc carries the raw pieces; the actual markdown rendering +
        // Related Issues block composition happens in the inspector
        // renderer (see render_inspector_content, InspectorContent::MilestoneRelated).
        match &doc.content {
            crate::app::InspectorContent::MilestoneRelated {
                description,
                issues,
            } => {
                assert_eq!(description, "Release 1.0");
                assert!(issues.is_none(), "no issues supplied for this case");
            }
            other => panic!("Expected MilestoneRelated content, got {other:?}"),
        }

        // Case 2: with issues list
        let issue1 = crate::domain::issues::Issue {
            iid: 1,
            title: "Issue 1".into(),
            state: "closed".into(),
            description: None,
            author: crate::domain::issues::Author {
                username: "alice".into(),
            },
            assignees: vec![],
            labels: vec![],
            milestone: None,
            due_date: None,
            created_at: None,
            closed_at: None,
            updated_at: String::new(),
            project_path: "owner/repo".into(),
            web_url: String::new(),
            related_mrs: None,
            issue_type: None,
            severity: None,
            weight: None,
            epic: None,
        };
        let issue2 = crate::domain::issues::Issue {
            iid: 2,
            title: "Issue 2".into(),
            state: "opened".into(),
            description: None,
            author: crate::domain::issues::Author {
                username: "bob".into(),
            },
            assignees: vec![],
            labels: vec![],
            milestone: None,
            due_date: None,
            created_at: None,
            closed_at: None,
            updated_at: String::new(),
            project_path: "owner/repo".into(),
            web_url: String::new(),
            related_mrs: None,
            issue_type: None,
            severity: None,
            weight: None,
            epic: None,
        };
        let doc_issues = build_milestone_document(&milestone, Some(&[issue1, issue2]), None, false);
        let progress_issues_field = doc_issues
            .fields
            .iter()
            .find(|f| f.label == "Progress")
            .unwrap();
        assert_eq!(progress_issues_field.value, "[█████░░░░░] 50% (1/2 closed)");
        assert!(doc_issues.fields.iter().all(|f| f.label != "Issues"));
        match &doc_issues.content {
            crate::app::InspectorContent::MilestoneRelated {
                description,
                issues,
            } => {
                assert_eq!(description, "Release 1.0");
                let issues = issues.as_ref().expect("issues should be present");
                assert_eq!(issues.len(), 2);
                let iids: Vec<u64> = issues.iter().map(|i| i.iid).collect();
                assert!(iids.contains(&1));
                assert!(iids.contains(&2));
            }
            other => panic!("Expected MilestoneRelated content, got {other:?}"),
        }

        // Case 3: without progress and without issues
        let doc_none = build_milestone_document(&milestone, None, None, false);
        let progress_none_field = doc_none
            .fields
            .iter()
            .find(|f| f.label == "Progress")
            .unwrap();
        assert_eq!(progress_none_field.value, "[░░░░░░░░░░] 0% (Loading...)");
        assert!(doc_none.fields.iter().all(|f| f.label != "Issues"));
        match &doc_none.content {
            crate::app::InspectorContent::MilestoneRelated {
                description,
                issues,
            } => {
                assert_eq!(description, "Release 1.0");
                assert!(issues.is_none(), "issues not fetched yet");
            }
            other => panic!("Expected MilestoneRelated content, got {other:?}"),
        }
    }

    #[test]
    fn test_build_milestone_document_uses_milestone_related_content() {
        let milestone = crate::domain::milestones::Milestone {
            id: 1,
            iid: 5,
            title: "v1.0".to_string(),
            description: Some("desc".to_string()),
            state: "active".to_string(),
            start_date: None,
            due_date: None,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            project_path: "owner/repo".to_string(),
            web_url: None,
            group_milestone: false,
        };
        let issue = crate::domain::issues::Issue {
            iid: 12,
            title: "#12 Fix login flow".into(),
            state: "opened".into(),
            description: None,
            author: crate::domain::issues::Author {
                username: "alice".into(),
            },
            assignees: vec![],
            labels: vec![],
            milestone: None,
            due_date: None,
            created_at: None,
            closed_at: None,
            updated_at: String::new(),
            project_path: "owner/repo".into(),
            web_url: String::new(),
            related_mrs: None,
            issue_type: None,
            severity: None,
            weight: None,
            epic: None,
        };
        let doc = build_milestone_document(&milestone, Some(&[issue]), None, false);
        // The build step hands the description and issues off to the
        // renderer; the renderer is responsible for stripping the
        // `#NN` marker and styling each row. Verify the data wires
        // through correctly.
        match &doc.content {
            crate::app::InspectorContent::MilestoneRelated {
                description,
                issues,
            } => {
                assert_eq!(description, "desc");
                let issues = issues.as_ref().unwrap();
                assert_eq!(issues.len(), 1);
                assert_eq!(issues[0].iid, 12);
                // Marker still present at the build layer; renderer strips it.
                assert!(issues[0].title.starts_with("#12"));
            }
            other => panic!("Expected MilestoneRelated content, got {other:?}"),
        }
    }

    #[test]
    fn test_build_mr_document_with_stack() {
        let mr = crate::domain::mr::MergeRequest {
            iid: 102,
            title: "Middle PR".to_string(),
            state: "opened".to_string(),
            labels: vec![],
            updated_at: "".to_string(),
            author: crate::domain::mr::Author {
                username: "alice".to_string(),
            },
            milestone: None,
            assignees: vec![],
            reviewers: vec![],
            target_branch: "feature-1".to_string(),
            source_branch: "feature-2".to_string(),
            sha: None,
            draft: false,
            squash: false,
            description: Some("My PR description".to_string()),
            head_pipeline: None,
            blocking_discussions_resolved: None,
            approval: None,
            mergeability: None,
            check_status: None,
            workflow: None,
            project_path: "rcieri/glab-tui".to_string(),
            web_url: None,
            related_issues: None,
            stack: Some(crate::domain::mr::StackInfo {
                number: 7,
                size: 3,
                position: 2,
            }),
            stack_entries: Some(vec![
                crate::domain::mr::StackEntry {
                    position: 1,
                    number: 101,
                    title: "Base PR".to_string(),
                    state: "merged".to_string(),
                    is_draft: false,
                },
                crate::domain::mr::StackEntry {
                    position: 2,
                    number: 102,
                    title: "Middle PR".to_string(),
                    state: "open".to_string(),
                    is_draft: false,
                },
                crate::domain::mr::StackEntry {
                    position: 3,
                    number: 103,
                    title: "Top PR".to_string(),
                    state: "open".to_string(),
                    is_draft: true,
                },
            ]),
        };

        let doc = build_mr_document(&mr, true, None, false, &crate::config::Icons::nerd());
        assert!(
            doc.fields
                .iter()
                .any(|f| f.label == "Stack" && f.value == "#7 (position 2 of 3)")
        );

        if let crate::app::InspectorContent::Markdown(content) = doc.content {
            assert!(content.contains("### Stack #7 (3 PRs)"));
            assert!(content.contains("1. #101: Base PR (MERGED)"));
            let nav_prev = crate::config::Icons::nerd().nav_prev;
            assert!(content.contains(&format!("2. #102: Middle PR (OPEN) {nav_prev} (current)")));
            assert!(content.contains("3. #103: Top PR (OPEN) [draft]"));
        } else {
            panic!("Expected Markdown content");
        }
    }

    #[test]
    fn release_edit_form_targets_the_selected_row_project_when_tags_repeat() {
        let release = |project: &str| crate::domain::releases::Release {
            name: format!("Release in {project}"),
            tag_name: "v1.0.0".to_string(),
            released_at: "2026-10-01".to_string(),
            description: Some(format!("notes for {project}")),
            author_name: None,
            commit_id: None,
            commit_title: None,
            assets_link: None,
            project_path: project.to_string(),
        };
        let mut app = App::default();
        app.scope = crate::scope::Scope::Group("group".to_string());
        app.releases
            .set_items(vec![release("group/a"), release("group/b")]);

        let selected = app.releases.items()[1].clone();
        open_release_edit_menu(&mut app, &selected);

        let menu = app.edit_menu().expect("release edit form opens");
        let notes = menu
            .fields
            .iter()
            .find(|f| f.label == "Release Notes")
            .map(|f| f.value.as_str());
        assert_eq!(menu.entity_project, "group/b");
        assert_eq!(notes, Some("notes for group/b"));
    }

    #[test]
    fn test_build_branch_document() {
        let branch = crate::domain::branches::Branch {
            name: "feature/awesome".to_string(),
            default: false,
            protected: true,
            web_url: "https://gitlab.com/test/repo/-/tree/feature/awesome".to_string(),
            can_push: true,
            commit_sha: "abcdef1234567890".to_string(),
            commit_message: Some("feat: add cool feature\n\nMore details".to_string()),
            author_name: Some("Alice Developer".to_string()),
            author_email: Some("alice@example.com".to_string()),
            commit_date: Some("2026-10-18T10:00:00Z".to_string()),
            ahead_behind: Some((3, 1)),
        };

        let doc = build_branch_document(&branch);
        assert_eq!(doc.title, "Branch feature/awesome");

        let author_field = doc
            .fields
            .iter()
            .find(|f| f.label == "Author")
            .expect("Author field");
        assert_eq!(author_field.value, "Alice Developer <alice@example.com>");

        let ahead_field = doc
            .fields
            .iter()
            .find(|f| f.label == "Ahead/Behind")
            .expect("Ahead/Behind field");
        assert_eq!(ahead_field.value, "3 ahead, 1 behind");

        let date_field = doc
            .fields
            .iter()
            .find(|f| f.label == "Date")
            .expect("Date field");
        assert!(date_field.value.contains("2026-10-18T10:00:00Z"));

        if let crate::app::InspectorContent::Markdown(ref msg) = doc.content {
            assert!(msg.contains("feat: add cool feature"));
            assert!(msg.contains("More details"));
        } else {
            panic!("Expected Markdown content for commit message");
        }
    }

    fn epic(id: u64, iid: u64, title: &str) -> crate::domain::issues::EpicRef {
        crate::domain::issues::EpicRef {
            id,
            iid,
            title: title.into(),
            url: String::new(),
        }
    }

    fn edit_rows(values: &[(&str, &str)]) -> Vec<crate::app::Field> {
        values
            .iter()
            .map(|(label, value)| crate::app::Field::multi_select(label, value.to_string()))
            .collect()
    }

    fn opened_with(values: &[(&str, &str)]) -> std::collections::HashMap<String, String> {
        values
            .iter()
            .map(|(label, value)| (label.to_string(), value.to_string()))
            .collect()
    }

    #[test]
    fn the_preview_lists_classification_rows_only_for_the_values_the_issue_has() {
        let mut issue = mk_issue();
        issue.issue_type = Some(crate::domain::issues::IssueType::Incident);
        issue.severity = Some(crate::domain::issues::Severity::S2);
        issue.weight = Some(3);
        issue.epic = Some(epic(33, 12, "Auth hardening"));

        let doc = build_issue_document(&issue, false, false);

        let rows: Vec<(&str, &str)> = field_values(&doc)
            .into_iter()
            .filter(|(label, _)| ["Type", "Severity", "Weight", "Epic"].contains(label))
            .collect();
        assert_eq!(
            rows,
            [
                ("Type", "incident"),
                ("Severity", "S2"),
                ("Weight", "3"),
                ("Epic", "&12 Auth hardening")
            ]
        );
        let plain = build_issue_document(&mk_issue(), false, false);
        assert!(
            field_values(&plain)
                .iter()
                .all(|(label, _)| !["Type", "Severity", "Weight", "Epic"].contains(label))
        );
    }

    #[test]
    fn the_edit_menu_offers_every_row_the_host_can_set() {
        let all = crate::backend::Capabilities::all();
        let gitlab = build_issue_edit_document(&mk_issue(), false, all, false);
        let github = build_issue_edit_document(&mk_issue(), true, all, false);
        let github_org = build_issue_edit_document(
            &mk_issue(),
            true,
            crate::backend::Capabilities::LIST_PIPELINES,
            false,
        );
        let labels = |doc: &crate::app::EntityDocument| -> Vec<String> {
            doc.fields
                .iter()
                .map(|f| f.label.clone())
                .filter(|label| ["Type", "Severity", "Weight", "Epic"].contains(&label.as_str()))
                .collect()
        };

        assert_eq!(labels(&gitlab), ["Type", "Severity", "Weight", "Epic"]);
        assert_eq!(labels(&github), ["Type", "Severity", "Epic"]);
        assert_eq!(labels(&github_org), ["Type", "Severity"]);
    }

    #[test]
    fn an_unchanged_edit_menu_changes_no_classification() {
        let mut issue = mk_issue();
        issue.issue_type = Some(crate::domain::issues::IssueType::Issue);
        let rows = [("Type", "issue"), ("Severity", "--"), ("Epic", "--")];

        let edit = classification_edit(
            &issue,
            &edit_rows(&rows),
            &opened_with(&rows),
            &[],
            BackendKind::GitLab,
        )
        .unwrap();

        assert_eq!(edit, ClassificationEdit::default());
    }

    #[test]
    fn picking_incident_and_s1_changes_type_and_severity_together() {
        let issue = mk_issue();
        let opened = [("Type", "issue"), ("Severity", "--")];
        let now = [("Type", "incident"), ("Severity", "S1")];

        let edit = classification_edit(
            &issue,
            &edit_rows(&now),
            &opened_with(&opened),
            &[],
            BackendKind::GitLab,
        )
        .unwrap();

        assert_eq!(
            edit.issue_type.map(|c| c.to),
            Some(Some(crate::domain::issues::IssueType::Incident))
        );
        assert_eq!(
            edit.severity.map(|c| c.to),
            Some(Some(crate::domain::issues::Severity::S1))
        );
    }

    #[test]
    fn gitlab_refuses_a_severity_on_an_issue_that_is_no_incident() {
        let mut issue = mk_issue();
        issue.issue_type = Some(crate::domain::issues::IssueType::Issue);
        let opened = [("Severity", "--")];
        let now = [("Severity", "S1")];

        let result = classification_edit(
            &issue,
            &edit_rows(&now),
            &opened_with(&opened),
            &[],
            BackendKind::GitLab,
        );

        assert_eq!(
            result,
            Err("GitLab sets a severity on incidents only".to_string())
        );
    }

    #[test]
    fn github_takes_a_severity_on_any_issue() {
        let issue = mk_issue();
        let opened = [("Severity", "--")];
        let now = [("Severity", "S3")];

        let edit = classification_edit(
            &issue,
            &edit_rows(&now),
            &opened_with(&opened),
            &[],
            BackendKind::GitHub,
        )
        .unwrap();

        assert_eq!(
            edit.severity.map(|c| c.to),
            Some(Some(crate::domain::issues::Severity::S3))
        );
    }

    #[test]
    fn picking_an_epic_looks_up_the_epic_the_selector_listed() {
        let issue = mk_issue();
        let choices = [epic(33, 12, "Auth hardening"), epic(40, 15, "Docs")];
        let opened = [("Epic", "--")];
        let now = [("Epic", "&15 Docs")];

        let edit = classification_edit(
            &issue,
            &edit_rows(&now),
            &opened_with(&opened),
            &choices,
            BackendKind::GitLab,
        )
        .unwrap();

        assert_eq!(edit.epic.map(|c| c.to), Some(Some(epic(40, 15, "Docs"))));
    }

    #[test]
    fn picking_an_epic_tells_apart_epics_of_two_groups_sharing_its_number() {
        let issue = mk_issue();
        let choices = [epic(33, 3, "Parent epic"), epic(40, 3, "Sub epic")];
        let opened = [("Epic", "--")];
        let now = [("Epic", "&3 Sub epic")];

        let edit = classification_edit(
            &issue,
            &edit_rows(&now),
            &opened_with(&opened),
            &choices,
            BackendKind::GitLab,
        )
        .unwrap();

        assert_eq!(edit.epic.map(|c| c.to), Some(Some(epic(40, 3, "Sub epic"))));
    }

    #[test]
    fn picking_an_epic_tells_apart_epics_of_two_groups_sharing_its_number_and_title() {
        let in_group = |id, group: &str| crate::domain::issues::EpicRef {
            url: format!("https://gitlab.com/groups/{group}/-/epics/12"),
            ..epic(id, 12, "Auth")
        };
        let choices = [in_group(33, "acme"), in_group(40, "acme/sub")];
        let opened = [("Epic", "--")];
        let now = [("Epic", "acme/sub&12 Auth")];

        let edit = classification_edit(
            &mk_issue(),
            &edit_rows(&now),
            &opened_with(&opened),
            &choices,
            BackendKind::GitLab,
        )
        .unwrap();

        assert_eq!(edit.epic.map(|c| c.to), Some(Some(choices[1].clone())));
    }

    #[test]
    fn picking_the_current_epic_under_its_group_qualified_line_changes_nothing() {
        let in_group = |id, group: &str| crate::domain::issues::EpicRef {
            url: format!("https://gitlab.com/groups/{group}/-/epics/12"),
            ..epic(id, 12, "Auth")
        };
        let choices = [in_group(33, "acme"), in_group(40, "acme/sub")];
        let mut issue = mk_issue();
        issue.epic = Some(crate::domain::issues::EpicRef {
            url: "/groups/acme/sub/-/epics/12".to_string(),
            ..epic(40, 12, "Auth")
        });
        let opened = [("Epic", "&12 Auth")];
        let now = [("Epic", "acme/sub&12 Auth")];

        let edit = classification_edit(
            &issue,
            &edit_rows(&now),
            &opened_with(&opened),
            &choices,
            BackendKind::GitLab,
        )
        .unwrap();

        assert_eq!(edit, ClassificationEdit::default());
    }

    #[test]
    fn clearing_the_epic_row_removes_the_issue_from_its_epic() {
        let mut issue = mk_issue();
        issue.epic = Some(epic(33, 12, "Auth hardening"));
        let opened = [("Epic", "&12 Auth hardening")];
        let now = [("Epic", "--")];

        let edit = classification_edit(
            &issue,
            &edit_rows(&now),
            &opened_with(&opened),
            &[],
            BackendKind::GitLab,
        )
        .unwrap();

        assert_eq!(
            edit.epic,
            Some(crate::backend::Reassign {
                from: Some(epic(33, 12, "Auth hardening")),
                to: None
            })
        );
    }

    #[test]
    fn an_empty_or_unset_weight_row_removes_the_weight() {
        assert_eq!(parse_weight(""), Ok(None));
        assert_eq!(parse_weight(" -- "), Ok(None));
        assert_eq!(parse_weight("3"), Ok(Some(3)));
        assert_eq!(
            parse_weight("three"),
            Err("Weight must be a whole number, not three".to_string())
        );
    }

    #[test]
    fn an_epic_the_selector_did_not_list_is_refused() {
        let issue = mk_issue();
        let opened = [("Epic", "--")];
        let now = [("Epic", "&99 Ghost")];

        let result = classification_edit(
            &issue,
            &edit_rows(&now),
            &opened_with(&opened),
            &[],
            BackendKind::GitLab,
        );

        assert_eq!(
            result,
            Err("&99 Ghost is not among the epics listed".to_string())
        );
    }

    #[test]
    fn github_parents_of_two_repositories_sharing_a_number_and_a_title_are_told_apart() {
        let parent = |repo: &str, iid| crate::domain::issues::EpicRef {
            url: format!("https://github.com/acme/{repo}/issues/{iid}"),
            ..epic(0, iid, "Plan")
        };
        let picked = |iid: u64, line: &str| {
            let mut issue = mk_issue();
            issue.epic = Some(parent("roadmap", iid));
            classification_edit(
                &issue,
                &edit_rows(&[("Epic", line)]),
                &opened_with(&[("Epic", &format!("#{iid} Plan"))]),
                &[parent("roadmap", iid), parent("app", iid)],
                BackendKind::GitHub,
            )
            .map(|edit| edit.epic.map(|change| change.to))
        };

        assert_eq!(
            picked(3, "acme/app#3 Plan"),
            Ok(Some(Some(parent("app", 3))))
        );
        assert_eq!(picked(3, "acme/roadmap#3 Plan"), Ok(None));
        assert_eq!(picked(7, "acme/roadmap#7 Plan"), Ok(None));
    }

    #[test]
    fn a_github_issue_cannot_be_its_own_parent() {
        let issue = mk_issue();
        let choices = [epic(0, 7, "Itself")];
        let opened = [("Epic", "--")];
        let now = [("Epic", "#7 Itself")];

        let result = classification_edit(
            &issue,
            &edit_rows(&now),
            &opened_with(&opened),
            &choices,
            BackendKind::GitHub,
        );

        assert_eq!(result, Err("an issue cannot be its own parent".to_string()));
    }
}

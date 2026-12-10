use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use ratatui::layout::{Alignment, Constraint};
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::Cell;

use super::{CellContext, ColumnDef, Row, SortKey, col_w};
use crate::backend::BackendKind;
use crate::domain::issues::Issue;
use crate::domain::mr::{MergeRequest, RelatedIssuesState};
use crate::domain::mr_state::{self, ApprovalTone, MergeTone, WorkflowStatus};
use crate::domain::pipelines::{Job, Pipeline};
use crate::ui::helpers::{
    get_stages_dots, pipeline_status_badge, render_fuzzy_cell, render_labels_cell,
};
use crate::utils::format::{parse_mr_title_prefix, truncate};

/// What an MR/PR cell shows for an empty value.
const NONE: &str = "—";
/// What the Closes cell shows for an MR/PR without linked issues.
const NO_LINKED_ISSUES: &str = "--";

impl Row for MergeRequest {
    type Key = (String, u64);

    fn key(&self) -> (String, u64) {
        (self.project_path.clone(), self.iid)
    }

    fn has_key(&self, key: &(String, u64)) -> bool {
        self.iid == key.1 && self.project_path == key.0
    }
}

/// App state the MRs/PRs cells read beyond the MR/PR.
pub struct MrCells<'a> {
    pub label_colors: &'a HashMap<String, Color>,
    /// The listed pipelines, whose run on its source branch a GitHub PR
    /// listed without a head pipeline shows.
    pub pipelines: &'a [Pipeline],
    /// Jobs by pipeline id, drawn as the Pipeline cell's stage dots.
    pub pipeline_jobs: &'a HashMap<u64, Vec<Job>>,
    /// Pipelines whose jobs are being fetched.
    pub fetching_pipelines: &'a HashSet<u64>,
    /// MRs/PRs whose linked issues are being fetched.
    pub fetching_related_issues: &'a HashSet<u64>,
    /// The listed issues, whose state a linked issue listed without one
    /// shows.
    pub issues: &'a [Issue],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MrColumn {
    Project,
    Id,
    State,
    Status,
    Mergeable,
    Approval,
    Title,
    Assignees,
    Reviewers,
    Workflow,
    Labels,
    /// The head pipeline, on GitLab.
    Pipeline,
    /// The head workflow run, on GitHub.
    Action,
    Stack,
    Milestone,
    Closes,
    Author,
}

/// The word the State cell shows and the State filter offers.
fn state_word(mr: &MergeRequest) -> &'static str {
    match mr.state.as_str() {
        "opened" => "OPEN",
        "merged" => "MERGED",
        _ => "CLOSED",
    }
}

/// Whether the MR/PR is a draft, by its flag or its title prefix.
fn is_draft(mr: &MergeRequest) -> bool {
    let (prefix, _) = parse_mr_title_prefix(&mr.title);
    mr.draft || prefix.eq_ignore_ascii_case("wip") || prefix.eq_ignore_ascii_case("draft")
}

fn usernames_text<'a>(users: impl Iterator<Item = &'a str>) -> String {
    users
        .map(|login| format!("@{login}"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn assignees_text(mr: &MergeRequest) -> String {
    usernames_text(mr.assignees.iter().map(|a| a.username.as_str()))
}

fn reviewers_text(mr: &MergeRequest) -> String {
    usernames_text(mr.reviewers.iter().map(|r| r.username.as_str()))
}

fn approval_word(mr: &MergeRequest) -> &'static str {
    match mr_state::approval_tone(mr.approval.as_ref(), false) {
        ApprovalTone::Unknown => NONE,
        ApprovalTone::ChangesRequested => "CHG",
        ApprovalTone::AwaitingYou => "AWAITING",
        ApprovalTone::Approved => "APPROVED",
        ApprovalTone::Pending => "REVIEW REQ",
    }
}

fn mergeable_word(mr: &MergeRequest) -> &'static str {
    match mr_state::mergeable_tone(mr.mergeability.as_ref()) {
        MergeTone::Unknown => NONE,
        MergeTone::Conflict => "CONFLICT",
        MergeTone::Rebase => "REBASE",
        MergeTone::Computing => "CHECKING",
        MergeTone::Clean => "CLEAN",
    }
}

fn stack_values(mr: &MergeRequest) -> Vec<String> {
    match &mr.stack {
        Some(s) => vec![
            format!("#{}", s.number),
            format!("#{} {}/{}", s.number, s.position, s.size),
        ],
        None => vec![NONE.to_string()],
    }
}

fn linked_issues(mr: &MergeRequest) -> &[crate::domain::mr::RelatedIssueRef] {
    match &mr.related_issues {
        Some(RelatedIssuesState::Items(items)) => items,
        _ => &[],
    }
}

impl MrColumn {
    /// The Closes cell: the first two linked issues with their state, and
    /// how many more there are.
    fn linked_issues_text(mr: &MergeRequest, ctx: &CellContext<'_, MrCells<'_>>) -> String {
        let items = match &mr.related_issues {
            None if ctx.extra.fetching_related_issues.contains(&mr.iid) => {
                return "…".to_string();
            }
            None | Some(RelatedIssuesState::Empty) => return NO_LINKED_ISSUES.to_string(),
            Some(RelatedIssuesState::Failed(_)) => return "!".to_string(),
            Some(RelatedIssuesState::Items(items)) if items.is_empty() => {
                return NO_LINKED_ISSUES.to_string();
            }
            Some(RelatedIssuesState::Items(items)) => items,
        };
        let icons = ctx.icons;
        let mut parts: Vec<String> = items
            .iter()
            .take(2)
            .map(|linked| {
                let state = if linked.state.is_empty() {
                    ctx.extra
                        .issues
                        .iter()
                        .find(|issue| issue.iid == linked.iid)
                        .map_or("", |issue| issue.state.as_str())
                } else {
                    linked.state.as_str()
                };
                let symbol = match state {
                    "opened" | "open" => icons.state_open.as_str(),
                    "closed" | "close" => icons.state_closed.as_str(),
                    _ => "",
                };
                if symbol.is_empty() {
                    format!("#{}", linked.iid)
                } else {
                    format!("#{} {symbol}", linked.iid)
                }
            })
            .collect();
        if items.len() > 2 {
            parts.push(format!("+{}", items.len() - 2));
        }
        parts.join(", ")
    }

    /// Every value the Closes filter matches; the picker offers all but
    /// `Has Issues` and `—`.
    fn linked_issue_values(mr: &MergeRequest) -> Vec<String> {
        let linked = linked_issues(mr);
        if linked.is_empty() {
            return vec![
                "No Issues".to_string(),
                NO_LINKED_ISSUES.to_string(),
                NONE.to_string(),
            ];
        }
        ["Closes Issues", "Has Issues"]
            .map(String::from)
            .into_iter()
            .chain(linked.iter().map(|r| format!("#{}", r.iid)))
            .collect()
    }

    /// The Pipeline cell: the stage dots of the head pipeline (on GitHub
    /// the listed run of the source branch), or its status while its jobs
    /// list no stage.
    fn pipeline_cell(mr: &MergeRequest, ctx: &CellContext<'_, MrCells<'_>>) -> Cell<'static> {
        let (theme, icons) = (ctx.theme, ctx.icons);
        let pipeline = mr.head_pipeline.as_ref().or_else(|| {
            ctx.kind
                .is_github()
                .then(|| {
                    ctx.extra
                        .pipelines
                        .iter()
                        .find(|p| p.ref_branch() == mr.source_branch)
                })
                .flatten()
        });
        let Some(pipeline) = pipeline else {
            return render_fuzzy_cell(
                NONE,
                ctx.query,
                ctx.is_highlighted,
                false,
                Style::default().fg(theme.text_muted),
                Alignment::Center,
                theme,
            );
        };
        let stages_dots = if let Some(jobs) = ctx.extra.pipeline_jobs.get(&pipeline.id()) {
            get_stages_dots(jobs, icons)
        } else if ctx.extra.fetching_pipelines.contains(&pipeline.id()) {
            icons.label_loading.clone()
        } else {
            String::new()
        };
        if !stages_dots.is_empty() {
            return render_fuzzy_cell(
                &stages_dots,
                ctx.query,
                ctx.is_highlighted,
                false,
                Style::default().fg(theme.text_normal),
                Alignment::Left,
                theme,
            );
        }
        let (text, fg, bg) = pipeline_status_badge(pipeline.status(), icons, theme);
        badge(&text, fg, bg, ctx)
    }
}

/// A bold, centered cell on `bg`, or on the highlight on the cursor row.
fn badge(text: &str, fg: Color, bg: Color, ctx: &CellContext<'_, MrCells<'_>>) -> Cell<'static> {
    let bg = if ctx.is_highlighted {
        ctx.theme.highlight_bg
    } else {
        bg
    };
    render_fuzzy_cell(
        text,
        ctx.query,
        ctx.is_highlighted,
        false,
        Style::default().fg(fg).bg(bg).add_modifier(Modifier::BOLD),
        Alignment::Center,
        ctx.theme,
    )
}

impl ColumnDef for MrColumn {
    type Row = MergeRequest;
    type Extra<'a> = MrCells<'a>;

    const ALL: &'static [Self] = &[
        Self::Project,
        Self::Id,
        Self::State,
        Self::Status,
        Self::Mergeable,
        Self::Approval,
        Self::Title,
        Self::Assignees,
        Self::Reviewers,
        Self::Workflow,
        Self::Labels,
        Self::Pipeline,
        Self::Action,
        Self::Stack,
        Self::Milestone,
        Self::Closes,
        Self::Author,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Project => "Project",
            Self::Id => "ID",
            Self::State => "State",
            Self::Status => "Status",
            Self::Mergeable => "Mergeable",
            Self::Approval => "Approval",
            Self::Title => "Title",
            Self::Assignees => "Assignees",
            Self::Reviewers => "Reviewers",
            Self::Workflow => "Workflow",
            Self::Labels => "Labels",
            Self::Pipeline => "Pipeline",
            Self::Action => "Action",
            Self::Stack => "Stack",
            Self::Milestone => "Milestone",
            Self::Closes => "Closes",
            Self::Author => "Author",
        }
    }

    fn is_default(self) -> bool {
        matches!(
            self,
            Self::Project
                | Self::Id
                | Self::State
                | Self::Status
                | Self::Mergeable
                | Self::Approval
                | Self::Title
                | Self::Labels
        )
    }

    fn only_on(self) -> Option<BackendKind> {
        match self {
            Self::Pipeline => Some(BackendKind::GitLab),
            Self::Action | Self::Stack => Some(BackendKind::GitHub),
            _ => None,
        }
    }

    fn only_in_group(self) -> bool {
        self == Self::Project
    }

    /// Stacks are looked up per repository, so an organization listing has
    /// no Stack column.
    fn is_available(self, kind: BackendKind, is_group: bool) -> bool {
        self.is_available_on(kind)
            && (is_group || !self.only_in_group())
            && !(is_group && self == Self::Stack)
    }

    fn width(self, table_width: u16) -> Constraint {
        match self {
            Self::Project => col_w(table_width, 30),
            Self::Id => Constraint::Length(8),
            Self::State => Constraint::Length(10),
            Self::Status | Self::Pipeline | Self::Action => Constraint::Length(12),
            Self::Mergeable | Self::Workflow => col_w(table_width, 13),
            Self::Approval => col_w(table_width, 12),
            Self::Title => Constraint::Fill(1),
            Self::Assignees | Self::Reviewers => col_w(table_width, 22),
            Self::Labels => col_w(table_width, 26),
            Self::Stack => col_w(table_width, 14),
            Self::Milestone | Self::Author => col_w(table_width, 18),
            Self::Closes => col_w(table_width, 16),
        }
    }

    fn header_alignment(self) -> Alignment {
        match self {
            Self::State
            | Self::Status
            | Self::Mergeable
            | Self::Approval
            | Self::Workflow
            | Self::Pipeline
            | Self::Action
            | Self::Stack => Alignment::Center,
            _ => Alignment::Left,
        }
    }

    /// The Pipeline cell reads the listed pipelines and their jobs, which
    /// the row lacks, so the column neither filters nor sorts.
    fn text(self, row: &MergeRequest, _kind: BackendKind) -> Cow<'_, str> {
        match self {
            Self::Project => Cow::Borrowed(&row.project_path),
            Self::Id => Cow::Owned(format!("!{}", row.iid)),
            Self::State => Cow::Borrowed(state_word(row)),
            Self::Status => Cow::Borrowed(if is_draft(row) { "DRAFT" } else { "READY" }),
            Self::Mergeable => Cow::Borrowed(mergeable_word(row)),
            Self::Approval => Cow::Borrowed(approval_word(row)),
            Self::Title => Cow::Borrowed(&row.title),
            Self::Assignees => Cow::Owned(assignees_text(row)),
            Self::Reviewers => Cow::Owned(reviewers_text(row)),
            Self::Workflow => {
                Cow::Borrowed(mr_state::workflow_cell_word(row.workflow).unwrap_or(""))
            }
            Self::Labels => Cow::Owned(row.labels.join(", ")),
            Self::Pipeline | Self::Action => Cow::Borrowed(""),
            Self::Stack => Cow::Owned(stack_values(row).join(" ")),
            Self::Milestone => row
                .milestone
                .as_ref()
                .map_or(Cow::Borrowed(""), |m| Cow::Borrowed(&m.title)),
            Self::Closes => Cow::Owned(Self::linked_issue_values(row).join(" ")),
            Self::Author => Cow::Owned(format!("@{}", row.author.username)),
        }
    }

    /// ID is found with and without `!`, State only by its shown word,
    /// Labels by each label.
    fn search_text(self, row: &MergeRequest, kind: BackendKind) -> Cow<'_, str> {
        match self {
            Self::State => Cow::Borrowed(match row.state.as_str() {
                "opened" => "OPEN",
                "merged" => "MERGED",
                "closed" => "CLOSED",
                _ => "",
            }),
            Self::Labels => Cow::Owned(row.labels.join(" ")),
            _ => self.text(row, kind),
        }
    }

    fn searchable(self) -> bool {
        !matches!(self, Self::Pipeline | Self::Action | Self::Closes)
    }

    fn sort_key(self, row: &MergeRequest, kind: BackendKind) -> SortKey {
        let first = |value: Option<&String>| SortKey::Text(value.cloned().unwrap_or_default());
        match self {
            Self::Id => SortKey::Number(row.iid),
            Self::State => SortKey::Text(row.state.clone()),
            Self::Status => SortKey::Text(if row.draft { "Draft" } else { "Ready" }.to_string()),
            Self::Mergeable => {
                SortKey::Number(mr_state::mergeable_sort_key(row.mergeability.as_ref()).into())
            }
            Self::Approval => {
                SortKey::Number(mr_state::approval_sort_key(row.approval.as_ref()).into())
            }
            Self::Workflow => SortKey::Number(mr_state::workflow_sort_key(row.workflow).into()),
            Self::Assignees => first(row.assignees.first().map(|a| &a.username)),
            Self::Reviewers => first(row.reviewers.first().map(|r| &r.username)),
            Self::Labels => first(row.labels.first()),
            Self::Stack => SortKey::Text(
                row.stack
                    .as_ref()
                    .map(|s| format!("{:08}:{:04}", s.number, s.position))
                    .unwrap_or_default(),
            ),
            Self::Closes => SortKey::Number(linked_issues(row).first().map_or(0, |r| r.iid)),
            Self::Author => SortKey::Text(row.author.username.clone()),
            Self::Project | Self::Title | Self::Milestone | Self::Pipeline | Self::Action => {
                SortKey::Text(self.text(row, kind).into_owned())
            }
        }
    }

    fn filter_values(self, row: &MergeRequest, kind: BackendKind) -> Vec<String> {
        match self {
            Self::Id => vec![row.iid.to_string()],
            Self::Status => {
                mr_state::status_filter_values(row.draft, row.blocking_discussions_resolved)
            }
            Self::Assignees => row.assignees.iter().map(|a| a.username.clone()).collect(),
            Self::Reviewers => row.reviewers.iter().map(|r| r.username.clone()).collect(),
            Self::Labels => row.labels.clone(),
            Self::Mergeable => vec![mergeable_word(row).to_string()],
            Self::Approval => vec![approval_word(row).to_string()],
            Self::Stack => stack_values(row),
            Self::Closes => Self::linked_issue_values(row)
                .into_iter()
                .filter(|value| value != "Has Issues" && value != NONE)
                .collect(),
            Self::Author => vec![row.author.username.clone()],
            _ => super::cell_filter_values(self.text(row, kind)),
        }
    }

    /// The Closes filter also matches `Has Issues` and `—`, which the
    /// picker does not offer.
    fn matches_filter(
        self,
        row: &MergeRequest,
        selected: &HashSet<String>,
        kind: BackendKind,
    ) -> bool {
        let values = match self {
            Self::Closes => Self::linked_issue_values(row),
            _ => self.filter_values(row, kind),
        };
        crate::app::column_filter_matches(self.label(), &values, selected)
    }

    fn cell(self, row: &MergeRequest, ctx: &CellContext<'_, MrCells<'_>>) -> Cell<'static> {
        let (theme, icons) = (ctx.theme, ctx.icons);
        let fuzzy = |text: &str, fg: Color| {
            render_fuzzy_cell(
                text,
                ctx.query,
                ctx.is_highlighted,
                false,
                Style::default().fg(fg),
                Alignment::Left,
                theme,
            )
        };
        let or_none = |text: String| {
            if text.is_empty() {
                NONE.to_string()
            } else {
                text
            }
        };
        match self {
            Self::Project => fuzzy(&truncate(&row.project_path, 35), theme.badge_group_bg),
            Self::Id => fuzzy(&format!("!{}", row.iid), theme.text_normal),
            Self::State => match row.state.as_str() {
                "opened" => badge(
                    &format!("{} OPEN", icons.state_open),
                    theme.green,
                    theme.green_bg,
                    ctx,
                ),
                "merged" => badge(
                    &format!("{} MERGED", icons.state_merged),
                    theme.purple,
                    theme.purple_bg,
                    ctx,
                ),
                _ => badge(
                    &format!("{} CLOSED", icons.state_closed),
                    theme.red,
                    theme.red_bg,
                    ctx,
                ),
            },
            Self::Status => {
                let flags = mr_state::status_flags(row.blocking_discussions_resolved, icons);
                if is_draft(row) {
                    badge(
                        &format!("{} DRAFT{flags}", icons.status_draft),
                        theme.yellow,
                        theme.yellow_bg,
                        ctx,
                    )
                } else {
                    badge(
                        &format!("{} READY{flags}", icons.approval_approved),
                        theme.green,
                        theme.green_bg,
                        ctx,
                    )
                }
            }
            Self::Mergeable => {
                let (text, tone) = mr_state::mergeable_cell(row.mergeability.as_ref(), icons);
                match tone {
                    MergeTone::Conflict => badge(&text, theme.red, theme.red_bg, ctx),
                    MergeTone::Rebase => badge(&text, theme.yellow, theme.yellow_bg, ctx),
                    MergeTone::Clean => badge(&text, theme.green, theme.green_bg, ctx),
                    MergeTone::Computing => badge(&text, theme.blue, theme.blue_bg, ctx),
                    MergeTone::Unknown => muted(&text, ctx),
                }
            }
            Self::Approval => {
                let (text, tone) =
                    mr_state::approval_cell(row.approval.as_ref(), ctx.kind.is_github(), icons);
                match tone {
                    ApprovalTone::ChangesRequested => badge(&text, theme.red, theme.red_bg, ctx),
                    ApprovalTone::AwaitingYou | ApprovalTone::Pending => {
                        badge(&text, theme.yellow, theme.yellow_bg, ctx)
                    }
                    ApprovalTone::Approved => badge(&text, theme.green, theme.green_bg, ctx),
                    ApprovalTone::Unknown => muted(&text, ctx),
                }
            }
            Self::Title => {
                let (_, clean_title) = parse_mr_title_prefix(&row.title);
                fuzzy(&truncate(&clean_title, 100), theme.text_normal)
            }
            Self::Assignees => fuzzy(&truncate(&or_none(assignees_text(row)), 20), theme.blue),
            Self::Reviewers => fuzzy(&truncate(&or_none(reviewers_text(row)), 20), theme.blue),
            Self::Workflow => {
                let text = mr_state::workflow_cell(row.workflow, icons);
                match row.workflow {
                    Some(WorkflowStatus::ReturnedToYou) => {
                        badge(&text, theme.red, theme.red_bg, ctx)
                    }
                    Some(WorkflowStatus::ReviewRequested) => {
                        badge(&text, theme.yellow, theme.yellow_bg, ctx)
                    }
                    Some(WorkflowStatus::YourMergeRequest) => {
                        badge(&text, theme.blue, theme.blue_bg, ctx)
                    }
                    Some(WorkflowStatus::ApprovedByYou) => {
                        badge(&text, theme.green, theme.green_bg, ctx)
                    }
                    _ => muted(&text, ctx),
                }
            }
            Self::Labels => render_labels_cell(
                &row.labels,
                ctx.extra.label_colors,
                ctx.query,
                ctx.is_highlighted,
                false,
                24,
                theme,
            ),
            Self::Pipeline | Self::Action => Self::pipeline_cell(row, ctx),
            Self::Stack => match &row.stack {
                Some(s) => render_fuzzy_cell(
                    &format!("#{} {}/{}", s.number, s.position, s.size),
                    ctx.query,
                    ctx.is_highlighted,
                    false,
                    Style::default().fg(theme.purple),
                    Alignment::Center,
                    theme,
                ),
                None => muted(NONE, ctx),
            },
            Self::Milestone => fuzzy(
                &truncate(&or_none(self.text(row, ctx.kind).into_owned()), 18),
                theme.yellow,
            ),
            Self::Closes => fuzzy(
                &truncate(&Self::linked_issues_text(row, ctx), 16),
                theme.blue,
            ),
            Self::Author => fuzzy(
                &truncate(&format!("@{}", row.author.username), 15),
                theme.blue,
            ),
        }
    }
}

/// A centered cell in the muted text colour, for an unknown or empty state.
fn muted(text: &str, ctx: &CellContext<'_, MrCells<'_>>) -> Cell<'static> {
    render_fuzzy_cell(
        text,
        ctx.query,
        ctx.is_highlighted,
        false,
        Style::default().fg(ctx.theme.text_muted),
        Alignment::Center,
        ctx.theme,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mr(iid: u64) -> MergeRequest {
        serde_json::from_value(serde_json::json!({
            "iid": iid, "title": "t", "state": "opened", "updated_at": "",
            "author": { "username": "u" }, "target_branch": "main", "draft": false
        }))
        .expect("merge request fixture")
    }

    #[test]
    fn closes_sorts_by_issue_number_after_mrs_without_one() {
        let key = |linked: &[u64]| {
            let mut row = mr(1);
            row.related_issues = Some(RelatedIssuesState::Items(
                linked
                    .iter()
                    .map(|&iid| crate::domain::mr::RelatedIssueRef {
                        iid,
                        title: String::new(),
                        state: "opened".to_string(),
                        project_path: None,
                    })
                    .collect(),
            ));
            MrColumn::Closes.sort_key(&row, BackendKind::GitLab)
        };
        assert!(key(&[]) < key(&[7]));
        assert!(key(&[99_999]) < key(&[100_000]));
    }

    #[test]
    fn the_id_matches_with_and_without_its_prefix_but_not_doubled_digits() {
        let row = mr(12);
        let text = MrColumn::Id.search_text(&row, BackendKind::GitLab);
        let matches = |query: &str| {
            fuzzy_matcher::FuzzyMatcher::fuzzy_match(&*crate::app::FUZZY_MATCHER, &text, query)
                .is_some()
        };
        assert!(matches("12"));
        assert!(matches("!12"));
        assert!(!matches("1212"));
    }
}

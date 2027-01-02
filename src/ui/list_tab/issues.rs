use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use ratatui::layout::{Alignment, Constraint};
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::Cell;

use super::{CellContext, ColumnDef, Row, SortKey, col_w};
use crate::backend::{BackendKind, Capabilities};
use crate::domain::issues::{Issue, IssueCategory, RelatedMrsState, Severity};
use crate::domain::mr::MergeRequest;
use crate::ui::helpers::{render_fuzzy_cell, render_labels_cell};
use crate::utils::format::truncate;

/// What an issue cell shows for an empty value.
const NONE: &str = "—";
/// What the MRs/PRs cell shows for an issue without related MRs/PRs.
const NO_RELATED_MRS: &str = "--";
/// What the column filters offer for an issue without a type, a severity
/// or an epic.
const NO_TYPE: &str = "No Type";
const NO_SEVERITY: &str = "None";
const NO_EPIC: &str = "No Epic";
/// Sorts an issue without a severity after S1 to S4.
const WITHOUT_SEVERITY_RANK: u64 = 9;
/// Widths of the Type, Severity and Weight columns, which hold short values.
const TYPE_COLUMN_WIDTH: u16 = 11;
const SEVERITY_COLUMN_WIDTH: u16 = 9;
const WEIGHT_COLUMN_WIDTH: u16 = 7;

impl Row for Issue {
    type Key = (String, u64);

    fn key(&self) -> (String, u64) {
        (self.project_path.clone(), self.iid)
    }

    fn has_key(&self, key: &(String, u64)) -> bool {
        self.iid == key.1 && self.project_path == key.0
    }
}

/// App state the Issues cells read beyond the issue.
pub struct IssueCells<'a> {
    pub label_colors: &'a HashMap<String, Color>,
    /// Issues whose related MRs/PRs are being fetched.
    pub fetching_related_mrs: &'a HashSet<u64>,
    /// The listed MRs/PRs, whose state a related MR/PR listed without one
    /// shows.
    pub mrs: &'a [MergeRequest],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IssueColumn {
    Project,
    Id,
    State,
    Type,
    Severity,
    Title,
    Assignees,
    Labels,
    Milestone,
    Epic,
    Weight,
    /// The related merge requests, on GitLab.
    Mrs,
    /// The related pull requests, on GitHub.
    Prs,
    DueDate,
    Author,
}

fn is_open(issue: &Issue) -> bool {
    ["opened", "open"]
        .iter()
        .any(|open| issue.state.eq_ignore_ascii_case(open))
}

/// The word the State filter offers and matches.
fn state_word(issue: &Issue) -> &'static str {
    if is_open(issue) { "OPEN" } else { "CLOSED" }
}

fn assignees_text(issue: &Issue) -> String {
    issue
        .assignees
        .iter()
        .map(|a| format!("@{}", a.username))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Whether `kind` lists an epic for each issue in a repository or, with
/// `is_group`, in a group or organization.
fn offers_epics(kind: BackendKind, is_group: bool) -> bool {
    let scope = if is_group {
        crate::scope::Scope::Group(String::new())
    } else {
        crate::scope::Scope::Repository(String::new())
    };
    kind.capabilities(&scope)
        .contains(Capabilities::ISSUE_EPICS)
}

fn related_mrs(issue: &Issue) -> &[crate::domain::issues::RelatedMrRef] {
    match &issue.related_mrs {
        Some(RelatedMrsState::Items(items)) => items,
        _ => &[],
    }
}

impl IssueColumn {
    /// The Type cell: the type's glyph and name, coloured by what it counts
    /// as.
    fn type_cell(issue: &Issue, ctx: &CellContext<'_, IssueCells<'_>>) -> (String, Color) {
        let Some(issue_type) = &issue.issue_type else {
            return (NONE.to_string(), ctx.theme.text_muted);
        };
        let (glyph, color) = match issue_type.category() {
            IssueCategory::Incident => (&ctx.icons.issue_type_incident, ctx.theme.red),
            IssueCategory::Issue => (&ctx.icons.issue_type_issue, ctx.theme.purple),
            IssueCategory::Task => (&ctx.icons.issue_type_task, ctx.theme.green),
            IssueCategory::Test => (&ctx.icons.issue_type_test, ctx.theme.blue),
        };
        (
            truncate(
                &format!("{glyph} {}", issue_type.name()),
                usize::from(TYPE_COLUMN_WIDTH),
            ),
            color,
        )
    }

    /// The Severity cell: `S1` to `S4` when set, `S?` for an incident
    /// without one, a dash for an issue that has none to show.
    fn severity_cell(issue: &Issue, ctx: &CellContext<'_, IssueCells<'_>>) -> (String, Color) {
        let theme = ctx.theme;
        match issue.severity {
            Some(severity) => {
                let color = match severity {
                    Severity::S1 | Severity::S2 => theme.red,
                    Severity::S3 => theme.yellow,
                    Severity::S4 => theme.blue,
                };
                (severity.label().to_string(), color)
            }
            None if issue.shows_severity() => ("S?".to_string(), theme.text_muted),
            None => (NONE.to_string(), theme.text_muted),
        }
    }

    /// The MRs/PRs cell: the first two related MRs/PRs with their state,
    /// and how many more there are.
    fn related_mrs_text(issue: &Issue, ctx: &CellContext<'_, IssueCells<'_>>) -> String {
        let items = match &issue.related_mrs {
            None if ctx.extra.fetching_related_mrs.contains(&issue.iid) => {
                return "…".to_string();
            }
            None | Some(RelatedMrsState::Empty) => return NO_RELATED_MRS.to_string(),
            Some(RelatedMrsState::Failed(_)) => return "!".to_string(),
            Some(RelatedMrsState::Items(items)) if items.is_empty() => {
                return NO_RELATED_MRS.to_string();
            }
            Some(RelatedMrsState::Items(items)) => items,
        };
        let icons = ctx.icons;
        let prefix = ctx.kind.mr_reference_prefix();
        let mut parts: Vec<String> = items
            .iter()
            .take(2)
            .map(|related| {
                let state = if related.state.is_empty() {
                    ctx.extra
                        .mrs
                        .iter()
                        .find(|mr| mr.iid == related.iid)
                        .map_or("", |mr| mr.state.as_str())
                } else {
                    related.state.as_str()
                };
                let symbol = match state {
                    "opened" | "open" => icons.state_open.as_str(),
                    "closed" | "close" => icons.state_closed.as_str(),
                    "merged" => icons.state_merged.as_str(),
                    _ => "",
                };
                if symbol.is_empty() {
                    format!("{prefix}{}", related.iid)
                } else {
                    format!("{prefix}{} {symbol}", related.iid)
                }
            })
            .collect();
        if items.len() > 2 {
            parts.push(format!("+{}", items.len() - 2));
        }
        parts.join(", ")
    }

    /// The values the MRs/PRs filter offers: whether an issue has related
    /// MRs/PRs, in this host's words, and their numbers.
    fn related_filter_values(issue: &Issue, kind: BackendKind) -> Vec<String> {
        let term = if kind.is_github() { "PR" } else { "MR" };
        let related = related_mrs(issue);
        if related.is_empty() {
            return vec![format!("No {term}"), NO_RELATED_MRS.to_string()];
        }
        std::iter::once(format!("Has {term}"))
            .chain(
                related
                    .iter()
                    .map(|r| format!("{}{}", kind.mr_reference_prefix(), r.iid)),
            )
            .collect()
    }
}

impl ColumnDef for IssueColumn {
    type Row = Issue;
    type Extra<'a> = IssueCells<'a>;

    const ALL: &'static [Self] = &[
        Self::Project,
        Self::Id,
        Self::State,
        Self::Type,
        Self::Severity,
        Self::Title,
        Self::Assignees,
        Self::Labels,
        Self::Milestone,
        Self::Epic,
        Self::Weight,
        Self::Mrs,
        Self::Prs,
        Self::DueDate,
        Self::Author,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Project => "Project",
            Self::Id => "ID",
            Self::State => "State",
            Self::Type => "Type",
            Self::Severity => "Severity",
            Self::Title => "Title",
            Self::Assignees => "Assignees",
            Self::Labels => "Labels",
            Self::Milestone => "Milestone",
            Self::Epic => "Epic",
            Self::Weight => "Weight",
            Self::Mrs => "MRs",
            Self::Prs => "PRs",
            Self::DueDate => "Due Date",
            Self::Author => "Author",
        }
    }

    fn is_default(self) -> bool {
        matches!(
            self,
            Self::Project | Self::Id | Self::State | Self::Title | Self::Labels | Self::DueDate
        )
    }

    /// GitHub issues seldom carry a type or a severity, so those columns
    /// are shown by default on GitLab only.
    fn is_default_on(self, kind: BackendKind) -> bool {
        match self {
            Self::Type | Self::Severity => !kind.is_github(),
            _ => self.is_default(),
        }
    }

    fn only_on(self) -> Option<BackendKind> {
        match self {
            Self::Mrs | Self::DueDate | Self::Weight => Some(BackendKind::GitLab),
            Self::Prs => Some(BackendKind::GitHub),
            _ => None,
        }
    }

    fn only_in_group(self) -> bool {
        self == Self::Project
    }

    fn is_available(self, kind: BackendKind, is_group: bool) -> bool {
        self.is_available_on(kind)
            && (is_group || !self.only_in_group())
            && (self != Self::Epic || offers_epics(kind, is_group))
    }

    fn width(self, table_width: u16) -> Constraint {
        match self {
            Self::Project => col_w(table_width, 30),
            Self::Id => Constraint::Length(8),
            Self::State => Constraint::Length(10),
            Self::Type => Constraint::Length(TYPE_COLUMN_WIDTH),
            Self::Severity => Constraint::Length(SEVERITY_COLUMN_WIDTH),
            Self::Weight => Constraint::Length(WEIGHT_COLUMN_WIDTH),
            Self::Epic => col_w(table_width, 24),
            Self::Title => Constraint::Fill(1),
            Self::Assignees => col_w(table_width, 22),
            Self::Labels => col_w(table_width, 26),
            Self::Milestone | Self::Author => col_w(table_width, 18),
            Self::Mrs | Self::Prs => col_w(table_width, 16),
            Self::DueDate => col_w(table_width, 20),
        }
    }

    fn header_alignment(self) -> Alignment {
        match self {
            Self::State => Alignment::Center,
            Self::Weight => Alignment::Right,
            _ => Alignment::Left,
        }
    }

    fn text(self, row: &Issue, kind: BackendKind) -> Cow<'_, str> {
        match self {
            Self::Project => Cow::Borrowed(&row.project_path),
            Self::Id => Cow::Owned(format!("#{}", row.iid)),
            Self::State => Cow::Borrowed(state_word(row)),
            Self::Type => row
                .issue_type
                .as_ref()
                .map_or(Cow::Borrowed(""), |t| Cow::Borrowed(t.name())),
            Self::Severity => Cow::Borrowed(row.severity.map_or("", Severity::label)),
            Self::Epic => row.epic.as_ref().map_or(Cow::Borrowed(""), |epic| {
                Cow::Owned(epic.label(kind.epic_reference_prefix()))
            }),
            Self::Weight => row
                .weight
                .map_or(Cow::Borrowed(""), |w| Cow::Owned(w.to_string())),
            Self::Title => Cow::Borrowed(&row.title),
            Self::Assignees => Cow::Owned(assignees_text(row)),
            Self::Labels => Cow::Owned(row.labels.join(", ")),
            Self::Milestone => row
                .milestone
                .as_ref()
                .map_or(Cow::Borrowed(""), |m| Cow::Borrowed(&m.title)),
            Self::Mrs | Self::Prs => Cow::Owned(
                Self::related_filter_values(row, kind)
                    .into_iter()
                    .next()
                    .unwrap_or_default(),
            ),
            Self::DueDate => Cow::Borrowed(row.due_date.as_deref().unwrap_or("")),
            Self::Author => Cow::Owned(format!("@{}", row.author.username)),
        }
    }

    /// State is found by the shown word and the raw state, ID by the number
    /// with and without `#`, Labels by each label, Severity by its label and
    /// its API name, Epic by its title and its shown reference.
    fn search_text(self, row: &Issue, kind: BackendKind) -> Cow<'_, str> {
        match self {
            Self::State if is_open(row) => Cow::Borrowed("OPEN opened open"),
            Self::State if row.state.eq_ignore_ascii_case("closed") => {
                Cow::Borrowed("CLOSED closed")
            }
            Self::State => Cow::Borrowed(&row.state),
            Self::Labels => Cow::Owned(row.labels.join(" ")),
            Self::Severity => row.severity.map_or(Cow::Borrowed(""), |severity| {
                Cow::Owned(format!("{} {}", severity.label(), severity.api_value()))
            }),
            Self::Epic => row.epic.as_ref().map_or(Cow::Borrowed(""), |epic| {
                Cow::Owned(format!(
                    "{} {}",
                    epic.title,
                    epic.label(kind.epic_reference_prefix())
                ))
            }),
            _ => self.text(row, kind),
        }
    }

    fn searchable(self) -> bool {
        !matches!(self, Self::Mrs | Self::Prs | Self::DueDate)
    }

    fn sort_key(self, row: &Issue, kind: BackendKind) -> SortKey {
        let first = |value: Option<&String>| SortKey::Text(value.cloned().unwrap_or_default());
        match self {
            Self::Id => SortKey::Number(row.iid),
            Self::State => SortKey::Text(row.state.clone()),
            Self::Assignees => first(row.assignees.first().map(|a| &a.username)),
            Self::Labels => first(row.labels.first()),
            Self::Author => SortKey::Text(row.author.username.clone()),
            Self::Mrs | Self::Prs => SortKey::Number(related_mrs(row).first().map_or(0, |r| r.iid)),
            Self::Type => SortKey::Text(
                row.issue_type
                    .as_ref()
                    .map(|t| t.name().to_lowercase())
                    .unwrap_or_default(),
            ),
            Self::Severity => SortKey::Number(
                row.severity
                    .map_or(WITHOUT_SEVERITY_RANK, |severity| severity as u64 + 1),
            ),
            // Shifted by one so an issue without a weight sorts before weight 0.
            Self::Weight => SortKey::Number(row.weight.map_or(0, |w| w.saturating_add(1))),
            Self::Epic => SortKey::Text(
                row.epic
                    .as_ref()
                    .map(|epic| epic.title.to_lowercase())
                    .unwrap_or_default(),
            ),
            Self::Project | Self::Title | Self::Milestone | Self::DueDate => {
                SortKey::Text(self.text(row, kind).into_owned())
            }
        }
    }

    fn filter_values(self, row: &Issue, kind: BackendKind) -> Vec<String> {
        match self {
            Self::Id => vec![row.iid.to_string()],
            Self::Assignees => row.assignees.iter().map(|a| a.username.clone()).collect(),
            Self::Labels => row.labels.clone(),
            Self::Author => vec![row.author.username.clone()],
            Self::Mrs | Self::Prs => Self::related_filter_values(row, kind),
            Self::Type => vec![
                row.issue_type
                    .as_ref()
                    .map_or_else(|| NO_TYPE.to_string(), |t| t.name().to_string()),
            ],
            Self::Severity => vec![
                row.severity
                    .map_or_else(|| NO_SEVERITY.to_string(), |s| s.label().to_string()),
            ],
            Self::Epic => vec![row.epic.as_ref().map_or_else(
                || NO_EPIC.to_string(),
                |epic| {
                    if epic.title.is_empty() {
                        epic.label(kind.epic_reference_prefix())
                    } else {
                        epic.title.clone()
                    }
                },
            )],
            _ => super::cell_filter_values(self.text(row, kind)),
        }
    }

    /// An MRs/PRs filter saved with the other host's words or with `#`
    /// numbers still matches.
    fn matches_filter(self, row: &Issue, selected: &HashSet<String>, kind: BackendKind) -> bool {
        let values = match self {
            Self::Mrs | Self::Prs => {
                let related = related_mrs(row);
                if related.is_empty() {
                    ["No PR", "No MR", "No PR/MR", NO_RELATED_MRS, NONE]
                        .map(String::from)
                        .to_vec()
                } else {
                    ["Has PR", "Has MR", "Has PR/MR"]
                        .map(String::from)
                        .into_iter()
                        .chain(related.iter().map(|r| format!("#{}", r.iid)))
                        .chain(related.iter().map(|r| format!("!{}", r.iid)))
                        .collect()
                }
            }
            _ => self.filter_values(row, kind),
        };
        crate::app::column_filter_matches(self.label(), &values, selected)
    }

    fn cell(self, row: &Issue, ctx: &CellContext<'_, IssueCells<'_>>) -> Cell<'static> {
        let theme = ctx.theme;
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
            Self::Id => fuzzy(&format!("#{}", row.iid), theme.text_normal),
            Self::State => {
                let (word, icon, fg, bg) = if is_open(row) {
                    ("OPEN", &ctx.icons.state_open, theme.green, theme.green_bg)
                } else {
                    ("CLOSED", &ctx.icons.state_closed, theme.red, theme.red_bg)
                };
                let bg = if ctx.is_highlighted {
                    theme.highlight_bg
                } else {
                    bg
                };
                render_fuzzy_cell(
                    &format!("{icon} {word}"),
                    ctx.query,
                    ctx.is_highlighted,
                    false,
                    Style::default().fg(fg).bg(bg).add_modifier(Modifier::BOLD),
                    Alignment::Center,
                    theme,
                )
            }
            Self::Type => {
                let (text, fg) = Self::type_cell(row, ctx);
                fuzzy(&text, fg)
            }
            Self::Severity => {
                let (text, fg) = Self::severity_cell(row, ctx);
                fuzzy(&text, fg)
            }
            Self::Epic => fuzzy(
                &truncate(&or_none(self.text(row, ctx.kind).into_owned()), 24),
                if row.epic.is_some() {
                    theme.purple
                } else {
                    theme.text_muted
                },
            ),
            Self::Weight => render_fuzzy_cell(
                &or_none(self.text(row, ctx.kind).into_owned()),
                ctx.query,
                ctx.is_highlighted,
                false,
                Style::default().fg(theme.yellow),
                Alignment::Right,
                theme,
            ),
            Self::Title => fuzzy(&truncate(&row.title, 100), theme.text_normal),
            Self::Assignees => fuzzy(&truncate(&or_none(assignees_text(row)), 20), theme.blue),
            Self::Labels => render_labels_cell(
                &row.labels,
                ctx.extra.label_colors,
                ctx.query,
                ctx.is_highlighted,
                false,
                24,
                theme,
            ),
            Self::Milestone => fuzzy(
                &truncate(&or_none(self.text(row, ctx.kind).into_owned()), 18),
                theme.yellow,
            ),
            Self::Mrs | Self::Prs => fuzzy(
                &truncate(&Self::related_mrs_text(row, ctx), 16),
                theme.purple,
            ),
            Self::DueDate => fuzzy(row.due_date.as_deref().unwrap_or(NONE), theme.yellow),
            Self::Author => fuzzy(
                &truncate(&format!("@{}", row.author.username), 15),
                theme.blue,
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::issues::RelatedMrRef;
    use crate::ui::list_tab::{ListTab, ViewInputs};

    fn issue(state: &str, related: &[u64]) -> Issue {
        let mut issue: Issue = serde_json::from_value(serde_json::json!({
            "iid": 1, "title": "t", "state": state, "labels": [], "updated_at": "",
            "author": { "username": "u" }
        }))
        .expect("issue fixture");
        issue.related_mrs = Some(RelatedMrsState::Items(
            related
                .iter()
                .map(|&iid| RelatedMrRef {
                    iid,
                    title: String::new(),
                    state: "opened".to_string(),
                    project_path: None,
                })
                .collect(),
        ));
        issue
    }

    #[test]
    fn the_id_matches_with_and_without_its_prefix_but_not_doubled_digits() {
        let mut row = issue("opened", &[]);
        row.iid = 12;
        let text = IssueColumn::Id.search_text(&row, BackendKind::GitLab);
        let matches = |query: &str| {
            fuzzy_matcher::FuzzyMatcher::fuzzy_match(&*crate::app::FUZZY_MATCHER, &text, query)
                .is_some()
        };
        assert!(matches("12"));
        assert!(matches("#12"));
        assert!(!matches("1212"));
    }

    #[test]
    fn related_prs_on_github_read_with_a_hash() {
        let row = issue("opened", &[42]);
        let (theme, icons) = (
            crate::config::Theme::default(),
            crate::config::Icons::ascii(),
        );
        let (colors, fetching) = (HashMap::new(), HashSet::new());
        let extra = IssueCells {
            label_colors: &colors,
            fetching_related_mrs: &fetching,
            mrs: &[],
        };
        let cell_text = |kind: BackendKind| {
            let ctx = CellContext {
                kind,
                theme: &theme,
                icons: &icons,
                query: "",
                is_highlighted: false,
                row_style: Style::default(),
                extra: &extra,
            };
            IssueColumn::related_mrs_text(&row, &ctx)
        };
        assert!(cell_text(BackendKind::GitHub).starts_with("#42"));
        assert!(cell_text(BackendKind::GitLab).starts_with("!42"));
        assert!(
            IssueColumn::Prs
                .filter_values(&row, BackendKind::GitHub)
                .contains(&"#42".to_string())
        );
        assert!(
            IssueColumn::Mrs
                .filter_values(&row, BackendKind::GitLab)
                .contains(&"!42".to_string())
        );
        let saved = HashSet::from(["!42".to_string()]);
        assert!(IssueColumn::Prs.matches_filter(&row, &saved, BackendKind::GitHub));
    }

    #[test]
    fn related_mrs_sort_by_number_after_issues_without_one() {
        let key = |related: &[u64]| {
            IssueColumn::Mrs.sort_key(&issue("opened", related), BackendKind::GitLab)
        };
        assert!(key(&[]) < key(&[7]));
        assert!(key(&[99_999]) < key(&[100_000]));
    }

    #[test]
    fn an_issue_listed_as_open_filters_as_open() {
        let row = issue("open", &[]);
        assert_eq!(IssueColumn::State.text(&row, BackendKind::GitHub), "OPEN");
        assert_eq!(
            IssueColumn::State.filter_values(&row, BackendKind::GitHub),
            ["OPEN"]
        );
    }

    fn issues(rows: serde_json::Value) -> ListTab<IssueColumn> {
        let mut list = ListTab::default();
        list.set_items(serde_json::from_value(rows).expect("issue fixture"));
        list
    }

    fn listed_iids(list: &mut ListTab<IssueColumn>, kind: BackendKind, query: &str) -> Vec<u64> {
        list.refresh(ViewInputs {
            kind,
            is_group: false,
            query,
            enabled_columns: None,
            column_order: None,
            column_filters: None,
            column_exclusions: None,
            sort: None,
        });
        list.view_rows().map(|issue| issue.iid).collect()
    }

    #[test]
    fn a_github_parent_is_found_by_the_reference_its_cell_shows() {
        let mut list = issues(serde_json::json!([
            { "iid": 7, "title": "t", "state": "open", "updated_at": "",
              "author": { "username": "u" },
              "epic": { "iid": 3, "title": "Reliability" } },
            { "iid": 8, "title": "t", "state": "open", "updated_at": "",
              "author": { "username": "u" } }
        ]));
        assert_eq!(listed_iids(&mut list, BackendKind::GitHub, "#3"), [7]);
        assert_eq!(listed_iids(&mut list, BackendKind::GitLab, "&3"), [7]);
    }

    #[test]
    fn an_issue_is_found_by_its_weight() {
        let mut list = issues(serde_json::json!([
            { "iid": 1, "title": "t", "state": "opened", "updated_at": "",
              "author": { "username": "u" }, "weight": 5 },
            { "iid": 2, "title": "t", "state": "opened", "updated_at": "",
              "author": { "username": "u" }, "weight": 2 }
        ]));
        assert_eq!(listed_iids(&mut list, BackendKind::GitLab, "5"), [1]);
    }
}

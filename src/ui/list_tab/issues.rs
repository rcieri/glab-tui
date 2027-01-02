use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use ratatui::layout::{Alignment, Constraint};
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::Cell;

use super::{CellContext, ColumnDef, Row, SortKey, col_w};
use crate::backend::BackendKind;
use crate::domain::issues::{Issue, RelatedMrsState};
use crate::domain::mr::MergeRequest;
use crate::ui::helpers::{render_fuzzy_cell, render_labels_cell};
use crate::utils::format::truncate;

/// What an issue cell shows for an empty value.
const NONE: &str = "—";
/// What the MRs/PRs cell shows for an issue without related MRs/PRs.
const NO_RELATED_MRS: &str = "--";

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
    Title,
    Assignees,
    Labels,
    Milestone,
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

fn related_mrs(issue: &Issue) -> &[crate::domain::issues::RelatedMrRef] {
    match &issue.related_mrs {
        Some(RelatedMrsState::Items(items)) => items,
        _ => &[],
    }
}

impl IssueColumn {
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
        Self::Title,
        Self::Assignees,
        Self::Labels,
        Self::Milestone,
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
            Self::Title => "Title",
            Self::Assignees => "Assignees",
            Self::Labels => "Labels",
            Self::Milestone => "Milestone",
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

    fn only_on(self) -> Option<BackendKind> {
        match self {
            Self::Mrs | Self::DueDate => Some(BackendKind::GitLab),
            Self::Prs => Some(BackendKind::GitHub),
            _ => None,
        }
    }

    fn only_in_group(self) -> bool {
        self == Self::Project
    }

    fn width(self, table_width: u16) -> Constraint {
        match self {
            Self::Project => col_w(table_width, 30),
            Self::Id => Constraint::Length(8),
            Self::State => Constraint::Length(10),
            Self::Title => Constraint::Fill(1),
            Self::Assignees => col_w(table_width, 22),
            Self::Labels => col_w(table_width, 26),
            Self::Milestone | Self::Author => col_w(table_width, 18),
            Self::Mrs | Self::Prs => col_w(table_width, 16),
            Self::DueDate => col_w(table_width, 20),
        }
    }

    fn header_alignment(self) -> Alignment {
        if self == Self::State {
            Alignment::Center
        } else {
            Alignment::Left
        }
    }

    fn text(self, row: &Issue, kind: BackendKind) -> Cow<'_, str> {
        match self {
            Self::Project => Cow::Borrowed(&row.project_path),
            Self::Id => Cow::Owned(format!("#{}", row.iid)),
            Self::State => Cow::Borrowed(state_word(row)),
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
    /// with and without `#`, Labels by each label.
    fn search_text(self, row: &Issue, kind: BackendKind) -> Cow<'_, str> {
        match self {
            Self::State if is_open(row) => Cow::Borrowed("OPEN opened open"),
            Self::State if row.state.eq_ignore_ascii_case("closed") => {
                Cow::Borrowed("CLOSED closed")
            }
            Self::State => Cow::Borrowed(&row.state),
            Self::Labels => Cow::Owned(row.labels.join(" ")),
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
                is_expanded: None,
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
}

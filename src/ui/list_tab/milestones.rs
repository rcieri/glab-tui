use std::borrow::Cow;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use ratatui::layout::{Alignment, Constraint};
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::Cell;

use super::{CellContext, ColumnDef, Row, SortKey};
use crate::app::milestone_state_display;
use crate::backend::BackendKind;
use crate::domain::issues::Issue;
use crate::domain::milestones::Milestone;
use crate::ui::helpers::{progress_bar, render_fuzzy_cell};

impl Row for Milestone {
    type Key = (String, u64);

    fn key(&self) -> (String, u64) {
        (self.project_path.clone(), self.iid)
    }

    fn has_key(&self, key: &(String, u64)) -> bool {
        self.iid == key.1 && self.project_path == key.0
    }
}

/// App state the Milestones cells read beyond the milestone.
pub struct MilestoneCells<'a> {
    /// `(closed, total)` issues by milestone iid, counted from the listed
    /// issues or from the milestone's own issue list.
    pub progress: &'a HashMap<u64, (usize, usize)>,
    /// Each milestone's own issue list, by iid, where it was fetched.
    pub issues: &'a HashMap<u64, Vec<Issue>>,
    /// The milestone whose issues are fetched for the preview.
    pub selected: Option<u64>,
}

impl MilestoneCells<'_> {
    /// `(closed, total)` issues of milestone `iid`, `None` until any are
    /// known.
    pub fn progress(&self, iid: u64) -> Option<(usize, usize)> {
        self.progress
            .get(&iid)
            .copied()
            .filter(|&(_, total)| total > 0)
            .or_else(|| {
                let issues = self.issues.get(&iid)?;
                let closed = issues.iter().filter(|i| i.state == "closed").count();
                Some((closed, issues.len())).filter(|&(_, total)| total > 0)
            })
    }

    /// What the Progress sort reads of `milestones`, the key for
    /// `ListTab::refresh_with_extra`.
    pub fn sort_key(&self, milestones: &[Milestone]) -> u64 {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        for milestone in milestones {
            self.progress(milestone.iid).hash(&mut hasher);
        }
        hasher.finish()
    }

    fn percent_done(&self, iid: u64) -> u64 {
        self.progress(iid)
            .map_or(0, |(closed, total)| (closed * 100 / total) as u64)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MilestoneColumn {
    Id,
    State,
    Title,
    Progress,
    DueDate,
}

impl ColumnDef for MilestoneColumn {
    type Row = Milestone;
    type Extra<'a> = MilestoneCells<'a>;

    const ALL: &'static [Self] = &[
        Self::Id,
        Self::State,
        Self::Title,
        Self::Progress,
        Self::DueDate,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Id => "ID",
            Self::State => "State",
            Self::Title => "Title",
            Self::Progress => "Progress",
            Self::DueDate => "Due Date",
        }
    }

    fn is_default(self) -> bool {
        true
    }

    fn width(self, _table_width: u16) -> Constraint {
        match self {
            Self::Id => Constraint::Length(8),
            Self::State => Constraint::Length(10),
            Self::Title => Constraint::Fill(1),
            Self::Progress => Constraint::Length(18),
            Self::DueDate => Constraint::Length(20),
        }
    }

    /// The Progress cell reads the milestone's issues, which the row lacks,
    /// so the column neither filters nor is searched, and sorts through
    /// `extra_sort_key`.
    fn text(self, row: &Milestone, _kind: BackendKind) -> Cow<'_, str> {
        match self {
            Self::Id => Cow::Owned(row.iid.to_string()),
            Self::State => Cow::Borrowed(milestone_state_display(&row.state)),
            Self::Title => Cow::Borrowed(&row.title),
            Self::Progress => Cow::Borrowed(""),
            Self::DueDate => Cow::Borrowed(row.due_date.as_deref().unwrap_or_default()),
        }
    }

    /// ID is found by what the cell shows (`%3`), with `#` and bare, State
    /// by the word the cell shows and by the raw state.
    fn search_text(self, row: &Milestone, kind: BackendKind) -> Cow<'_, str> {
        match self {
            Self::Id => Cow::Owned(format!("%{0} #{0}", row.iid)),
            Self::State if milestone_state_display(&row.state) != row.state => Cow::Owned(format!(
                "{} {}",
                milestone_state_display(&row.state),
                row.state
            )),
            _ => self.text(row, kind),
        }
    }

    fn sort_key(self, row: &Milestone, kind: BackendKind) -> SortKey {
        match self {
            Self::Id => SortKey::Number(row.iid),
            Self::State => SortKey::Text(row.state.clone()),
            Self::Title => {
                SortKey::Natural(crate::domain::milestones::NaturalSortKey(row.title.clone()))
            }
            _ => SortKey::Text(self.text(row, kind).into_owned()),
        }
    }

    fn extra_sort_key(self, row: &Milestone, extra: &MilestoneCells<'_>) -> Option<SortKey> {
        (self == Self::Progress).then(|| SortKey::Number(extra.percent_done(row.iid)))
    }

    fn cell(self, row: &Milestone, ctx: &CellContext<'_, MilestoneCells<'_>>) -> Cell<'static> {
        let theme = ctx.theme;
        let fuzzy = |text: &str, style: Style| {
            render_fuzzy_cell(
                text,
                ctx.query,
                ctx.is_highlighted,
                false,
                style,
                Alignment::Left,
                theme,
            )
        };
        match self {
            Self::Id => fuzzy(
                &format!("%{}", row.iid),
                Style::default().fg(theme.text_normal),
            ),
            Self::State => {
                let (text, fg, badge_bg) = if milestone_state_display(&row.state) == "ACTIVE" {
                    ("ACTIVE", theme.green, theme.green_bg)
                } else {
                    ("CLOSED", theme.red, theme.red_bg)
                };
                let bg = if ctx.is_highlighted {
                    theme.highlight_bg
                } else {
                    badge_bg
                };
                Cell::from(Line::from(text).alignment(Alignment::Center))
                    .style(Style::default().fg(fg).bg(bg).add_modifier(Modifier::BOLD))
            }
            Self::Title => fuzzy(
                &row.title,
                Style::default()
                    .fg(theme.text_normal)
                    .add_modifier(Modifier::BOLD),
            ),
            Self::Progress => {
                let (text, color) = if let Some((closed, total)) = ctx.extra.progress(row.iid) {
                    progress_bar(closed, total, theme, ctx.icons)
                } else if ctx.extra.selected == Some(row.iid)
                    && !ctx.extra.issues.contains_key(&row.iid)
                {
                    ("Loading...".to_string(), theme.text_muted)
                } else {
                    ("-".to_string(), theme.text_muted)
                };
                Cell::from(text).style(Style::default().fg(color))
            }
            Self::DueDate => fuzzy(
                row.due_date.as_deref().unwrap_or("N/A"),
                Style::default().fg(theme.yellow),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::ui::list_tab::{ListTab, ViewInputs};

    fn milestones() -> ListTab<MilestoneColumn> {
        let mut list = ListTab::default();
        list.set_items(
            serde_json::from_value(serde_json::json!([
                {"id": 101, "iid": 1, "title": "v1.0", "state": "active",
                 "due_date": "2026-07-31"},
                {"id": 102, "iid": 2, "title": "v2.0", "state": "closed"},
                {"id": 103, "iid": 3, "title": "v3.0", "state": "active",
                 "due_date": "2026-09-30"}
            ]))
            .expect("milestone fixture"),
        );
        list
    }

    fn inputs<'a>(
        query: &'a str,
        filters: Option<&'a HashMap<String, HashSet<String>>>,
        sort: Option<(&'a str, bool)>,
    ) -> ViewInputs<'a> {
        ViewInputs {
            kind: BackendKind::GitLab,
            is_group: false,
            query,
            enabled_columns: None,
            column_order: None,
            column_filters: filters,
            column_exclusions: None,
            sort,
        }
    }

    fn iids(list: &ListTab<MilestoneColumn>) -> Vec<u64> {
        list.view_rows().map(|m| m.iid).collect()
    }

    #[test]
    fn progress_sorts_by_the_share_of_closed_issues() {
        let mut list = milestones();
        let progress = HashMap::from([(1, (1, 4)), (3, (3, 4))]);
        let issues = HashMap::from([(
            2,
            serde_json::from_value::<Vec<Issue>>(serde_json::json!([
                {"iid": 7, "title": "a", "state": "closed", "updated_at": "",
                 "author": {"username": "u"}},
                {"iid": 8, "title": "b", "state": "opened", "updated_at": "",
                 "author": {"username": "u"}}
            ]))
            .expect("issue fixture"),
        )]);
        let cells = MilestoneCells {
            progress: &progress,
            issues: &issues,
            selected: None,
        };
        let key = cells.sort_key(list.items());

        list.refresh_with_extra(inputs("", None, Some(("Progress", false))), &cells, &key);

        assert_eq!(iids(&list), [3, 2, 1]);
    }

    #[test]
    fn state_filter_offers_and_matches_the_shown_word() {
        let mut list = milestones();
        assert_eq!(
            list.distinct_filter_values("State", BackendKind::GitLab),
            ["ACTIVE", "CLOSED"]
        );

        for saved in ["CLOSED", "closed"] {
            let filters =
                HashMap::from([("State".to_string(), HashSet::from([saved.to_string()]))]);
            list.reset_cursor();
            list.refresh(inputs("", Some(&filters), None));
            assert_eq!(iids(&list), [2], "saved State filter {saved:?}");
        }
    }

    #[test]
    fn search_finds_a_milestone_by_its_shown_and_its_raw_id() {
        let mut list = milestones();
        for query in ["%3", "#3"] {
            list.refresh(inputs(query, None, None));
            assert_eq!(iids(&list).first(), Some(&3), "query {query:?}");
        }
    }

    #[test]
    fn title_sort_orders_embedded_numbers_naturally() {
        let mut list = ListTab::<MilestoneColumn>::default();
        list.set_items(
            serde_json::from_value(serde_json::json!([
                {"id": 1, "iid": 1, "title": "v0.11.0", "state": "active"},
                {"id": 2, "iid": 2, "title": "v0.10.2", "state": "active"},
                {"id": 3, "iid": 3, "title": "v0.9.5", "state": "active"},
                {"id": 4, "iid": 4, "title": "v0.10.1", "state": "closed"}
            ]))
            .expect("milestone fixture"),
        );

        list.refresh(inputs("", None, Some(("Title", true))));
        assert_eq!(iids(&list), [3, 4, 2, 1]);

        list.refresh(inputs("", None, Some(("Title", false))));
        assert_eq!(iids(&list), [1, 2, 4, 3]);
    }
}

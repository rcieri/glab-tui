use std::borrow::Cow;
use std::collections::HashSet;

use ratatui::layout::{Alignment, Constraint};
use ratatui::style::{Color, Style};
use ratatui::widgets::Cell;

use super::{CellContext, ColumnDef, Row, SortKey, badge_cell};
use crate::backend::BackendKind;
use crate::domain::notifications::Notification;
use crate::ui::helpers::render_fuzzy_cell;
use crate::utils::format::{time_ago, truncate};

const TITLE_MAX_CHARS: usize = 80;
/// The ID cell of a target glab-tui has no view for.
const NO_REFERENCE: &str = "—";

impl Row for Notification {
    type Key = String;

    fn key(&self) -> String {
        self.id.clone()
    }

    fn has_key(&self, key: &String) -> bool {
        &self.id == key
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TodoColumn {
    State,
    Project,
    Type,
    Id,
    Title,
    Updated,
}

/// The word the State badge shows.
fn state_word(row: &Notification) -> &'static str {
    if row.is_unread() { "NEW" } else { "READ" }
}

impl TodoColumn {
    /// The offered filter values plus the ones older configs saved.
    fn saved_values(self, row: &Notification, kind: BackendKind) -> Vec<String> {
        let mut values = self.filter_values(row, kind);
        match self {
            Self::Type => values.push(row.target_type.clone()),
            Self::Id => values.push(row.id.clone()),
            Self::State | Self::Project | Self::Title | Self::Updated => {}
        }
        values
    }
}

impl ColumnDef for TodoColumn {
    type Row = Notification;
    type Extra<'a> = ();

    const ALL: &'static [Self] = &[
        Self::State,
        Self::Project,
        Self::Type,
        Self::Id,
        Self::Title,
        Self::Updated,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::State => "State",
            Self::Project => "Project",
            Self::Type => "Type",
            Self::Id => "ID",
            Self::Title => "Title",
            Self::Updated => "Updated",
        }
    }

    fn is_default(self) -> bool {
        true
    }

    fn shows_age(self) -> bool {
        matches!(self, Self::Updated)
    }

    fn width(self, _table_width: u16) -> Constraint {
        match self {
            Self::State | Self::Id => Constraint::Length(8),
            Self::Project => Constraint::Length(24),
            Self::Type => Constraint::Length(14),
            Self::Title => Constraint::Fill(1),
            Self::Updated => Constraint::Length(16),
        }
    }

    fn header_alignment(self) -> Alignment {
        match self {
            Self::State | Self::Type => Alignment::Center,
            Self::Project | Self::Id | Self::Title | Self::Updated => Alignment::Left,
        }
    }

    fn text(self, row: &Notification, kind: BackendKind) -> Cow<'_, str> {
        match self {
            Self::State => Cow::Borrowed(state_word(row)),
            Self::Project => Cow::Borrowed(&row.project_path),
            Self::Type => Cow::Borrowed(row.type_label(kind)),
            Self::Id => row.reference(kind).map_or(Cow::Borrowed(""), Cow::Owned),
            Self::Title => Cow::Borrowed(&row.title),
            Self::Updated => Cow::Owned(time_ago(&row.updated_at)),
        }
    }

    /// State is found by the shown word and the raw state, Type by the shown
    /// label and the raw type, ID by the reference and by `#` and the number.
    fn search_text(self, row: &Notification, kind: BackendKind) -> Cow<'_, str> {
        match self {
            Self::State => Cow::Owned(format!("{} {}", state_word(row), row.state)),
            Self::Type if row.type_label(kind) != row.target_type => {
                Cow::Owned(format!("{} {}", row.type_label(kind), row.target_type))
            }
            Self::Id => {
                let hash = format!("#{}", row.target_iid);
                match row.reference(kind) {
                    Some(reference) if reference != hash => {
                        Cow::Owned(format!("{reference} {hash}"))
                    }
                    _ => Cow::Owned(hash),
                }
            }
            _ => self.text(row, kind),
        }
    }

    fn sort_key(self, row: &Notification, kind: BackendKind) -> SortKey {
        match self {
            Self::State => SortKey::Text(row.state.clone()),
            Self::Id => SortKey::Number(row.target_iid),
            Self::Updated => SortKey::Text(row.updated_at.clone()),
            Self::Project | Self::Type | Self::Title => {
                SortKey::Text(self.text(row, kind).into_owned())
            }
        }
    }

    /// Filters saved before Type showed its label hold the raw type, and
    /// ID filters saved before ID offered the reference hold the
    /// notification id.
    fn matches_filter(
        self,
        row: &Notification,
        selected: &HashSet<String>,
        kind: BackendKind,
    ) -> bool {
        crate::app::column_filter_matches(self.label(), &self.saved_values(row, kind), selected)
    }

    fn matches_exclusion(
        self,
        row: &Notification,
        excluded: &HashSet<String>,
        kind: BackendKind,
    ) -> bool {
        crate::app::column_filter_excludes(self.label(), &self.saved_values(row, kind), excluded)
    }

    fn cell(self, row: &Notification, ctx: &CellContext) -> Cell<'static> {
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
        match self {
            Self::State => badge_cell("State", &row.state, Alignment::Center, ctx),
            Self::Project => fuzzy(&row.project_path, theme.text_muted),
            Self::Type => badge_cell("Type", row.type_label(ctx.kind), Alignment::Center, ctx),
            Self::Id => fuzzy(
                row.reference(ctx.kind).as_deref().unwrap_or(NO_REFERENCE),
                theme.blue,
            ),
            Self::Title => fuzzy(&truncate(&row.title, TITLE_MAX_CHARS), theme.text_normal),
            Self::Updated => fuzzy(&time_ago(&row.updated_at), theme.yellow),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::ui::list_tab::{ListTab, ViewInputs};

    fn todos() -> ListTab<TodoColumn> {
        let mut list = ListTab::default();
        list.set_items(
            serde_json::from_value(serde_json::json!([
                {"id": "11", "project_path": "acme/api", "title": "Fix parser",
                 "target_type": "Issue", "target_iid": 7, "state": "pending",
                 "updated_at": "2026-07-02T00:00:00Z"},
                {"id": "12", "project_path": "acme/web", "title": "Add cache",
                 "target_type": "MergeRequest", "target_iid": 3, "state": "done",
                 "updated_at": "2026-07-01T00:00:00Z"},
                {"id": "13", "project_path": "acme/api", "title": "CI",
                 "target_type": "CheckSuite", "target_iid": 0, "state": "unread",
                 "updated_at": "2026-07-03T00:00:00Z"}
            ]))
            .expect("notification fixture"),
        );
        list
    }

    fn refresh<'a>(
        list: &mut ListTab<TodoColumn>,
        kind: BackendKind,
        query: &'a str,
        filters: Option<&'a HashMap<String, HashSet<String>>>,
        sort: Option<(&'a str, bool)>,
    ) {
        list.refresh(ViewInputs {
            kind,
            is_group: false,
            query,
            enabled_columns: None,
            column_order: None,
            column_filters: filters,
            column_exclusions: None,
            sort,
        });
    }

    fn ids(list: &ListTab<TodoColumn>) -> Vec<&str> {
        list.view_rows().map(|todo| todo.id.as_str()).collect()
    }

    #[test]
    fn type_and_id_read_the_host() {
        let list = todos();
        assert_eq!(
            list.distinct_filter_values("Type", BackendKind::GitLab),
            ["CheckSuite", "Issue", "MR"]
        );
        assert_eq!(
            list.distinct_filter_values("Type", BackendKind::GitHub),
            ["CheckSuite", "Issue", "PR"]
        );
        assert_eq!(
            list.distinct_filter_values("ID", BackendKind::GitLab),
            ["!3", "#7"]
        );
        assert_eq!(
            list.distinct_filter_values("ID", BackendKind::GitHub),
            ["#3", "#7"]
        );
    }

    #[test]
    fn filters_saved_with_the_raw_type_or_the_notification_id_still_match() {
        let mut list = todos();
        for (column, saved) in [
            ("Type", "MergeRequest"),
            ("Type", "MR"),
            ("ID", "12"),
            ("ID", "!3"),
        ] {
            let filters = HashMap::from([(column.to_string(), HashSet::from([saved.to_string()]))]);
            refresh(&mut list, BackendKind::GitLab, "", Some(&filters), None);
            assert_eq!(ids(&list), ["12"], "{column} filter {saved}");
        }
    }

    #[test]
    fn state_filter_offers_and_matches_the_shown_word() {
        let mut list = todos();
        assert_eq!(
            list.distinct_filter_values("State", BackendKind::GitLab),
            ["NEW", "READ"]
        );
        let filters = HashMap::from([("State".to_string(), HashSet::from(["READ".to_string()]))]);
        refresh(&mut list, BackendKind::GitLab, "", Some(&filters), None);
        assert_eq!(ids(&list), ["12"]);
    }

    #[test]
    fn a_search_finds_todos_by_the_shown_and_the_raw_words() {
        let mut list = todos();
        for (query, expected) in [
            ("READ", "12"),
            ("MergeRequest", "12"),
            ("Fix", "11"),
            ("!3", "12"),
        ] {
            refresh(&mut list, BackendKind::GitLab, query, None, None);
            assert_eq!(ids(&list), [expected], "query {query:?}");
        }
    }

    #[test]
    fn id_sorts_by_number_and_updated_by_time() {
        let mut list = todos();
        refresh(&mut list, BackendKind::GitLab, "", None, Some(("ID", true)));
        assert_eq!(ids(&list), ["13", "12", "11"]);
        refresh(
            &mut list,
            BackendKind::GitLab,
            "",
            None,
            Some(("Updated", false)),
        );
        assert_eq!(ids(&list), ["13", "11", "12"]);
    }
}

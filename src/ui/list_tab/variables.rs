//! The Variables tab's columns. No column reads a value: a `Variable` has
//! none.

use std::borrow::Cow;
use std::collections::HashSet;

use ratatui::layout::{Alignment, Constraint};
use ratatui::style::Style;
use ratatui::widgets::Cell;

use super::{CellContext, ColumnDef, Row, SortKey};
use crate::backend::BackendKind;
use crate::domain::variables::{Variable, VariableId, VariableKind};
use crate::ui::helpers::render_fuzzy_cell;

const NO_FLAGS: &str = "-";

impl Row for Variable {
    type Key = VariableId;

    fn key(&self) -> VariableId {
        self.id()
    }

    fn has_key(&self, key: &VariableId) -> bool {
        self.has_id(key)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VariableColumn {
    Key,
    Kind,
    Environment,
    Flags,
    Updated,
}

impl ColumnDef for VariableColumn {
    type Row = Variable;
    type Extra<'a> = ();

    const ALL: &'static [Self] = &[
        Self::Key,
        Self::Kind,
        Self::Environment,
        Self::Flags,
        Self::Updated,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Key => "Key",
            Self::Kind => "Kind",
            Self::Environment => "Environment",
            Self::Flags => "Flags",
            Self::Updated => "Updated",
        }
    }

    fn is_default(self) -> bool {
        true
    }

    /// GitLab's variable API reports no update time.
    fn only_on(self) -> Option<BackendKind> {
        match self {
            Self::Updated => Some(BackendKind::GitHub),
            Self::Key | Self::Kind | Self::Environment | Self::Flags => None,
        }
    }

    fn width(self, _table_width: u16) -> Constraint {
        match self {
            Self::Key => Constraint::Length(32),
            Self::Kind => Constraint::Length(10),
            Self::Environment => Constraint::Length(16),
            Self::Flags => Constraint::Fill(1),
            Self::Updated => Constraint::Length(16),
        }
    }

    fn text(self, row: &Variable, _kind: BackendKind) -> Cow<'_, str> {
        match self {
            Self::Key => Cow::Borrowed(&row.key),
            Self::Kind => Cow::Borrowed(row.kind.label()),
            Self::Environment => Cow::Borrowed(row.environment_label()),
            Self::Flags => {
                let flags = row.flags();
                if flags.is_empty() {
                    Cow::Borrowed(NO_FLAGS)
                } else {
                    Cow::Owned(flags.join(" "))
                }
            }
            Self::Updated => row.updated_at.as_deref().map_or(Cow::Borrowed(""), |at| {
                Cow::Owned(crate::utils::format::time_ago(at))
            }),
        }
    }

    fn shows_age(self) -> bool {
        matches!(self, Self::Updated)
    }

    fn sort_key(self, row: &Variable, kind: BackendKind) -> SortKey {
        match self {
            Self::Updated => SortKey::Text(row.updated_at.clone().unwrap_or_default()),
            Self::Key | Self::Kind | Self::Environment | Self::Flags => {
                SortKey::Text(self.text(row, kind).into_owned())
            }
        }
    }

    fn cell(self, row: &Variable, ctx: &CellContext) -> Cell<'static> {
        let theme = ctx.theme;
        let style = match self {
            Self::Key => Style::default().fg(theme.text_normal),
            Self::Kind if row.kind == VariableKind::Secret => Style::default().fg(theme.purple),
            Self::Flags if row.is_masked || row.is_hidden => Style::default().fg(theme.yellow),
            Self::Environment if row.environment.is_none() => Style::default().fg(theme.text_muted),
            Self::Environment => Style::default().fg(theme.text_normal),
            Self::Kind | Self::Flags | Self::Updated => Style::default().fg(theme.text_muted),
        };
        render_fuzzy_cell(
            &self.text(row, ctx.kind),
            ctx.query,
            ctx.is_highlighted,
            false,
            style,
            Alignment::Left,
            theme,
        )
    }

    fn filter_values(self, row: &Variable, kind: BackendKind) -> Vec<String> {
        match self {
            Self::Flags => row.flags().into_iter().map(str::to_string).collect(),
            Self::Key | Self::Kind | Self::Environment | Self::Updated => {
                let text = self.text(row, kind);
                if text.is_empty() {
                    Vec::new()
                } else {
                    vec![text.into_owned()]
                }
            }
        }
    }

    fn matches_filter(self, row: &Variable, selected: &HashSet<String>, kind: BackendKind) -> bool {
        match self {
            Self::Flags => row.flags().iter().any(|flag| selected.contains(*flag)),
            Self::Key | Self::Kind | Self::Environment | Self::Updated => {
                crate::app::column_filter_matches(
                    self.label(),
                    &self.filter_values(row, kind),
                    selected,
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::variables::parse_gitlab_variables;
    use crate::ui::list_tab::{ListTab, ViewInputs};

    fn gitlab_rows() -> ListTab<VariableColumn> {
        let mut list = ListTab::default();
        list.set_items(
            parse_gitlab_variables(
                r#"[
                    {"key": "DEPLOY_TOKEN", "value": "s3cr3t-token", "masked": true,
                     "protected": true, "raw": true, "environment_scope": "production"},
                    {"key": "CARGO_TERM_COLOR", "value": "always", "raw": true,
                     "environment_scope": "*"}
                ]"#,
            )
            .unwrap(),
        );
        list
    }

    fn view_rows(
        list: &mut ListTab<VariableColumn>,
        query: &str,
        filters: Option<&std::collections::HashMap<String, HashSet<String>>>,
    ) -> Vec<String> {
        list.refresh(ViewInputs {
            kind: BackendKind::GitLab,
            is_group: false,
            query,
            enabled_columns: None,
            column_order: None,
            column_filters: filters,
            column_exclusions: None,
            sort: None,
        });
        list.view_rows().map(|row| row.key.clone()).collect()
    }

    #[test]
    fn updated_is_left_out_on_gitlab_and_drawn_on_github() {
        let mut list = gitlab_rows();
        let refresh = |list: &mut ListTab<VariableColumn>, kind| {
            list.refresh(ViewInputs {
                kind,
                is_group: false,
                query: "",
                enabled_columns: None,
                column_order: None,
                column_filters: None,
                column_exclusions: None,
                sort: None,
            });
        };

        refresh(&mut list, BackendKind::GitLab);
        assert_eq!(
            list.visible_columns(),
            [
                VariableColumn::Key,
                VariableColumn::Kind,
                VariableColumn::Environment,
                VariableColumn::Flags
            ]
        );
        refresh(&mut list, BackendKind::GitHub);
        assert!(list.visible_columns().contains(&VariableColumn::Updated));
    }

    #[test]
    fn updated_sorts_by_time_not_by_the_age_text() {
        let stamp = |minutes_ago| {
            (chrono::Utc::now() - chrono::Duration::minutes(minutes_ago))
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
        };
        let rows = [("RECENT", 2), ("MIDDLE", 10), ("OLDEST", 30)]
            .map(|(name, minutes_ago)| {
                format!(
                    r#"{{"name": "{name}", "updated_at": "{}"}}"#,
                    stamp(minutes_ago)
                )
            })
            .join("\n");
        let mut list = ListTab::<VariableColumn>::default();
        list.set_items(
            crate::domain::variables::parse_github_variables(&rows, VariableKind::Variable, None)
                .unwrap(),
        );
        list.refresh(ViewInputs {
            kind: BackendKind::GitHub,
            is_group: false,
            query: "",
            enabled_columns: None,
            column_order: None,
            column_filters: None,
            column_exclusions: None,
            sort: Some(("Updated", true)),
        });
        let keys: Vec<&str> = list.view_rows().map(|row| row.key.as_str()).collect();
        assert_eq!(keys, ["OLDEST", "MIDDLE", "RECENT"]);
    }

    #[test]
    fn the_search_matches_a_key_by_fuzzy_text() {
        let mut list = gitlab_rows();
        assert_eq!(view_rows(&mut list, "deplo", None), ["DEPLOY_TOKEN"]);
    }

    #[test]
    fn the_search_reads_flags_and_environments() {
        let mut list = gitlab_rows();
        assert_eq!(view_rows(&mut list, "masked", None), ["DEPLOY_TOKEN"]);
        assert_eq!(view_rows(&mut list, "production", None), ["DEPLOY_TOKEN"]);
    }

    #[test]
    fn a_flag_filter_keeps_the_rows_that_have_the_flag() {
        let mut list = gitlab_rows();
        let filters = std::collections::HashMap::from([(
            "Flags".to_string(),
            HashSet::from(["protected".to_string()]),
        )]);
        assert_eq!(view_rows(&mut list, "", Some(&filters)), ["DEPLOY_TOKEN"]);
    }

    #[test]
    fn the_flag_filter_offers_each_flag_once() {
        let mut list = gitlab_rows();
        view_rows(&mut list, "", None);
        assert_eq!(
            list.distinct_filter_values("Flags", BackendKind::GitLab),
            ["masked", "protected"]
        );
    }

    #[test]
    fn a_row_without_flags_shows_a_dash() {
        let list = gitlab_rows();
        let plain = &list.items()[1];
        assert_eq!(VariableColumn::Flags.text(plain, BackendKind::GitLab), "-");
    }
}

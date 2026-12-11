use std::borrow::Cow;

use ratatui::layout::{Alignment, Constraint};
use ratatui::style::Style;
use ratatui::widgets::Cell;

use super::{CellContext, ColumnDef, Row, SortKey};
use crate::backend::BackendKind;
use crate::domain::projects::ProjectItem;
use crate::ui::helpers::render_fuzzy_cell;
use crate::utils::format::sanitize_untrusted;

/// What an estimate sorts by: hundredths, so `2.5 pts` follows `2 pts`.
const ESTIMATE_SORT_SCALE: f64 = 100.0;

impl Row for ProjectItem {
    type Key = String;

    fn key(&self) -> String {
        self.id.clone()
    }

    fn has_key(&self, key: &String) -> bool {
        self.id == *key
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectItemColumn {
    Id,
    Type,
    Title,
    Status,
    Priority,
    Assignees,
    Estimate,
    Repository,
}

impl ColumnDef for ProjectItemColumn {
    type Row = ProjectItem;
    type Extra<'a> = ();

    const ALL: &'static [Self] = &[
        Self::Id,
        Self::Type,
        Self::Title,
        Self::Status,
        Self::Priority,
        Self::Assignees,
        Self::Estimate,
        Self::Repository,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Id => "ID",
            Self::Type => "Type",
            Self::Title => "Title",
            Self::Status => "Status",
            Self::Priority => "Priority",
            Self::Assignees => "Assignees",
            Self::Estimate => "Estimate",
            Self::Repository => "Repository",
        }
    }

    fn is_default(self) -> bool {
        !matches!(self, Self::Type | Self::Repository)
    }

    fn width(self, _table_width: u16) -> Constraint {
        match self {
            Self::Id => Constraint::Length(8),
            Self::Type => Constraint::Length(7),
            Self::Title => Constraint::Fill(1),
            Self::Status => Constraint::Length(16),
            Self::Priority => Constraint::Length(10),
            Self::Assignees => Constraint::Length(20),
            Self::Estimate => Constraint::Length(10),
            Self::Repository => Constraint::Length(24),
        }
    }

    fn text(self, row: &ProjectItem, _kind: BackendKind) -> Cow<'_, str> {
        match self {
            Self::Id => Cow::Owned(row.reference()),
            Self::Type => Cow::Borrowed(row.kind.label()),
            Self::Title => Cow::Borrowed(&row.title),
            Self::Status => Cow::Borrowed(row.status.as_deref().unwrap_or_default()),
            Self::Priority => Cow::Borrowed(row.priority.as_deref().unwrap_or_default()),
            Self::Assignees => Cow::Owned(row.assignees.join(", ")),
            Self::Estimate => Cow::Borrowed(row.estimate.as_deref().unwrap_or_default()),
            Self::Repository => Cow::Borrowed(&row.repository),
        }
    }

    fn cell(self, row: &ProjectItem, ctx: &CellContext) -> Cell<'static> {
        let theme = ctx.theme;
        let style = match self {
            Self::Id => Style::default().fg(theme.purple),
            Self::Type | Self::Estimate | Self::Repository => Style::default().fg(theme.text_muted),
            Self::Title => ctx.row_style,
            Self::Status => Style::default().fg(theme.blue),
            Self::Priority => Style::default().fg(theme.yellow),
            Self::Assignees => Style::default().fg(theme.green),
        };
        render_fuzzy_cell(
            &sanitize_untrusted(&self.text(row, ctx.kind)),
            ctx.query,
            ctx.is_highlighted,
            false,
            style,
            Alignment::Left,
            theme,
        )
    }

    fn sort_key(self, row: &ProjectItem, kind: BackendKind) -> SortKey {
        match self {
            Self::Id => SortKey::Number(row.number.unwrap_or(u64::MAX)),
            Self::Estimate => SortKey::Number(
                row.estimate
                    .as_deref()
                    .and_then(|estimate| estimate.split_whitespace().next())
                    .and_then(|number| number.parse::<f64>().ok())
                    .map_or(u64::MAX, |number| {
                        (number * ESTIMATE_SORT_SCALE).round() as u64
                    }),
            ),
            _ => SortKey::Text(self.text(row, kind).into_owned()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::projects::ProjectBoard;

    fn estimate_item(estimate: &str) -> ProjectItem {
        let fields = r#"{"fields":[{"id":"F_e","name":"Estimate","type":"ProjectV2Field"}]}"#;
        let items = format!(
            r#"{{"items":[{{"id":"PVTI_1","content":null,"title":"x","estimate":{estimate}}}]}}"#
        );
        ProjectBoard::parse(
            r#"{"id":"PVT_1","number":1,"title":"p","shortDescription":"","url":"","items":{"totalCount":0}}"#,
            fields,
            &items,
        )
        .unwrap()
        .items
        .remove(0)
    }

    #[test]
    fn close_estimates_do_not_collide_on_the_sort_key() {
        let low = estimate_item("0.28");
        let high = estimate_item("0.29");
        let low_key = ProjectItemColumn::Estimate.sort_key(&low, BackendKind::GitHub);
        let high_key = ProjectItemColumn::Estimate.sort_key(&high, BackendKind::GitHub);
        assert!(
            low_key < high_key,
            "{low_key:?} should sort before {high_key:?}"
        );
    }
}

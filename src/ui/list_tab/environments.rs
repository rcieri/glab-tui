use std::borrow::Cow;

use ratatui::layout::{Alignment, Constraint};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;
use ratatui::widgets::Cell;

use super::{CellContext, ColumnDef, Row};
use crate::backend::BackendKind;
use crate::domain::deployments::Environment;
use crate::ui::helpers::{badge_style_for, render_fuzzy_cell};
use crate::utils::format::sanitize_untrusted;

/// `value` as the pill `badge_style_for` gives `label`, or plain text for
/// a value it has no pill for.
fn badge_cell(label: &str, value: &str, ctx: &CellContext) -> Cell<'static> {
    let row_bg = ctx.row_style.bg.unwrap_or(Color::Reset);
    let (fg, bg, is_bold, text) = badge_style_for(
        label,
        value,
        ctx.is_highlighted,
        row_bg,
        ctx.theme,
        ctx.icons,
    );
    let mut style = ctx.row_style.fg(fg).bg(bg.unwrap_or(row_bg));
    if is_bold {
        style = style.add_modifier(Modifier::BOLD);
    }
    render_fuzzy_cell(
        &text.unwrap_or_else(|| value.to_string()),
        ctx.query,
        ctx.is_highlighted,
        false,
        style,
        Alignment::Left,
        ctx.theme,
    )
}

impl Row for Environment {
    type Key = u64;

    fn key(&self) -> u64 {
        self.id
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnvironmentColumn {
    Name,
    State,
    DeploymentStatus,
    Url,
}

impl ColumnDef for EnvironmentColumn {
    type Row = Environment;

    const ALL: &'static [Self] = &[Self::Name, Self::State, Self::DeploymentStatus, Self::Url];

    fn label(self) -> &'static str {
        match self {
            Self::Name => "Name",
            Self::State => "State",
            Self::DeploymentStatus => "Deployment Status",
            Self::Url => "URL",
        }
    }

    fn is_default(self) -> bool {
        !matches!(self, Self::Url)
    }

    fn only_on(self) -> Option<BackendKind> {
        match self {
            Self::DeploymentStatus => Some(BackendKind::GitLab),
            Self::Name | Self::State | Self::Url => None,
        }
    }

    fn width(self) -> Constraint {
        match self {
            Self::Name => Constraint::Length(24),
            Self::State => Constraint::Length(12),
            Self::DeploymentStatus => Constraint::Length(20),
            Self::Url => Constraint::Fill(1),
        }
    }

    fn text(self, row: &Environment, _kind: BackendKind) -> Cow<'_, str> {
        Cow::Borrowed(match self {
            Self::Name => &row.name,
            Self::State => &row.state,
            Self::DeploymentStatus => row
                .last_deployment
                .as_ref()
                .map_or("N/A", |d| d.status.as_str()),
            Self::Url => row.external_url.as_deref().unwrap_or("-"),
        })
    }

    fn cell(self, row: &Environment, ctx: &CellContext) -> Cell<'static> {
        match self {
            Self::Url => Cell::from(Span::styled(
                sanitize_untrusted(&self.text(row, ctx.kind)).into_owned(),
                Style::default().fg(ctx.theme.blue),
            )),
            Self::Name => render_fuzzy_cell(
                &self.text(row, ctx.kind),
                ctx.query,
                ctx.is_highlighted,
                false,
                ctx.row_style,
                Alignment::Left,
                ctx.theme,
            ),
            Self::State => badge_cell("State", &row.state, ctx),
            Self::DeploymentStatus => badge_cell("Deploy Status", &self.text(row, ctx.kind), ctx),
        }
    }

    fn searchable(self) -> bool {
        !matches!(self, Self::Url)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::list_tab::{ListTab, ViewInputs};

    #[test]
    fn deployment_status_is_left_out_on_github() {
        let mut list: ListTab<EnvironmentColumn> = ListTab::default();
        list.set_items(
            serde_json::from_value(serde_json::json!([
                {"id": 1, "name": "production", "state": "available"}
            ]))
            .expect("environment fixture"),
        );
        let refresh = |list: &mut ListTab<EnvironmentColumn>, kind| {
            list.refresh(ViewInputs {
                kind,
                query: "",
                enabled_columns: None,
                column_order: None,
                column_filters: None,
                sort: None,
            });
        };

        refresh(&mut list, BackendKind::GitHub);
        assert!(
            !list
                .visible_columns()
                .contains(&EnvironmentColumn::DeploymentStatus)
        );
        refresh(&mut list, BackendKind::GitLab);
        assert!(
            list.visible_columns()
                .contains(&EnvironmentColumn::DeploymentStatus)
        );
    }
}

use std::borrow::Cow;

use ratatui::layout::{Alignment, Constraint};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;
use ratatui::widgets::Cell;

use super::{CellContext, ColumnDef, Row, SortKey, cell_filter_values};
use crate::backend::BackendKind;
use crate::config::{Icons, Theme};
use crate::domain::pipelines::{Job, status_display};
use crate::ui::helpers::render_fuzzy_cell;
use crate::utils::format::truncate;

const RUNNER_MAX_CHARS: usize = 20;
const NEEDS_MAX_CHARS: usize = 25;
const NO_VALUE: &str = "-";

impl Row for Job {
    type Key = u64;

    fn key(&self) -> u64 {
        self.id
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobColumn {
    Id,
    Stage,
    Status,
    Name,
    Matrix,
    Runner,
    Needs,
    Duration,
}

/// The status cell's text, foreground and badge background. The text is
/// the word the Status filter matches.
fn status_badge(status: &str, theme: &Theme, icons: &Icons) -> (String, Color, Color) {
    let word = status_display(status);
    let (icon, fg, bg) = match word {
        "SUCCESS" => (&icons.status_success, theme.green, theme.green_bg),
        "FAILED" => (&icons.status_failed, theme.red, theme.red_bg),
        "RUNNING" => (&icons.status_running, theme.blue, theme.blue_bg),
        "CANCEL" => (&icons.status_canceled, theme.text_muted, theme.inactive_bg),
        "PENDING" => (&icons.status_pending, theme.yellow, theme.yellow_bg),
        "SKIP" => (&icons.status_skipped, theme.text_muted, theme.inactive_bg),
        "MANUAL" => (&icons.status_manual, theme.text_muted, theme.inactive_bg),
        _ => (&icons.status_unknown, theme.text_muted, theme.inactive_bg),
    };
    (format!("{icon} {word}"), fg, bg)
}

fn duration_text(seconds: u64) -> String {
    format!("{}m {}s", seconds / 60, seconds % 60)
}

impl ColumnDef for JobColumn {
    type Row = Job;

    const ALL: &'static [Self] = &[
        Self::Id,
        Self::Stage,
        Self::Status,
        Self::Name,
        Self::Matrix,
        Self::Runner,
        Self::Needs,
        Self::Duration,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Id => "ID",
            Self::Stage => "Stage",
            Self::Status => "Status",
            Self::Name => "Name",
            Self::Matrix => "Matrix",
            Self::Runner => "Runner",
            Self::Needs => "Needs",
            Self::Duration => "Duration",
        }
    }

    fn is_default(self) -> bool {
        matches!(
            self,
            Self::Id | Self::Stage | Self::Status | Self::Name | Self::Matrix
        )
    }

    fn only_on(self) -> Option<BackendKind> {
        match self {
            Self::Stage => Some(BackendKind::GitLab),
            Self::Runner | Self::Needs => Some(BackendKind::GitHub),
            Self::Id | Self::Status | Self::Name | Self::Matrix | Self::Duration => None,
        }
    }

    fn width(self) -> Constraint {
        match self {
            Self::Id => Constraint::Length(8),
            Self::Stage => Constraint::Length(14),
            Self::Status => Constraint::Length(12),
            Self::Name => Constraint::Fill(1),
            Self::Matrix => Constraint::Length(20),
            Self::Runner => Constraint::Length(18),
            Self::Needs => Constraint::Length(14),
            Self::Duration => Constraint::Length(14),
        }
    }

    fn header_alignment(self) -> Alignment {
        match self {
            Self::Status => Alignment::Center,
            _ => Alignment::Left,
        }
    }

    fn text(self, row: &Job) -> Cow<'_, str> {
        match self {
            Self::Id => Cow::Owned(row.id().to_string()),
            Self::Stage => Cow::Borrowed(row.stage()),
            Self::Status => Cow::Borrowed(status_display(row.status())),
            Self::Name => Cow::Borrowed(row.name()),
            Self::Matrix => Cow::Borrowed(row.matrix().unwrap_or_default()),
            Self::Runner => Cow::Borrowed(row.runner().unwrap_or(NO_VALUE)),
            Self::Needs => Cow::Owned(row.needs().join(", ")),
            Self::Duration => row
                .duration_seconds()
                .map_or(Cow::Borrowed(NO_VALUE), |seconds| {
                    Cow::Owned(duration_text(seconds))
                }),
        }
    }

    /// Status is found by the word the cell shows and by the raw status.
    fn search_text(self, row: &Job) -> Cow<'_, str> {
        match self {
            Self::Status if status_display(row.status()) != row.status() => {
                Cow::Owned(format!("{} {}", status_display(row.status()), row.status()))
            }
            _ => self.text(row),
        }
    }

    fn sort_key(self, row: &Job) -> SortKey {
        match self {
            Self::Id => SortKey::Number(row.id()),
            Self::Duration => SortKey::Number(row.duration_seconds().unwrap_or(0)),
            _ => SortKey::Text(self.text(row).into_owned()),
        }
    }

    fn filter_values(self, row: &Job) -> Vec<String> {
        match self {
            Self::Needs => row.needs().to_vec(),
            // Filters hold the duration in seconds.
            Self::Duration => row
                .duration_seconds()
                .map(|seconds| vec![seconds.to_string()])
                .unwrap_or_default(),
            Self::Id | Self::Stage | Self::Status | Self::Name | Self::Matrix | Self::Runner => {
                cell_filter_values(self.text(row))
            }
        }
    }

    fn cell(self, row: &Job, ctx: &CellContext) -> Cell<'static> {
        let theme = ctx.theme;
        let fuzzy = |text: &str, style: Style, alignment: Alignment| {
            render_fuzzy_cell(
                text,
                ctx.query,
                ctx.is_highlighted,
                false,
                style,
                alignment,
                ctx.theme,
            )
        };
        match self {
            Self::Id => fuzzy(
                &format!("#{}", row.id()),
                Style::default().fg(theme.text_normal),
                Alignment::Left,
            ),
            Self::Stage => fuzzy(
                row.stage(),
                Style::default().fg(theme.purple),
                Alignment::Left,
            ),
            Self::Status => {
                let (text, fg, badge_bg) = status_badge(row.status(), theme, ctx.icons);
                let bg = if ctx.is_highlighted {
                    theme.highlight_bg
                } else {
                    badge_bg
                };
                fuzzy(
                    &text,
                    Style::default().fg(fg).bg(bg).add_modifier(Modifier::BOLD),
                    Alignment::Center,
                )
            }
            Self::Name => fuzzy(
                row.name(),
                Style::default().fg(theme.text_normal),
                Alignment::Left,
            ),
            Self::Matrix => {
                let matrix = row
                    .matrix()
                    .map(|matrix| format!("{} [{matrix}]", ctx.icons.matrix_variant))
                    .unwrap_or_default();
                fuzzy(
                    &matrix,
                    Style::default().fg(theme.text_muted),
                    Alignment::Left,
                )
            }
            Self::Runner => fuzzy(
                &truncate(&self.text(row), RUNNER_MAX_CHARS),
                Style::default().fg(theme.text_normal),
                Alignment::Left,
            ),
            Self::Needs => {
                let needs = if row.needs().is_empty() {
                    Cow::Borrowed(NO_VALUE)
                } else {
                    self.text(row)
                };
                Cell::from(Span::styled(
                    truncate(&needs, NEEDS_MAX_CHARS),
                    Style::default().fg(theme.text_muted),
                ))
            }
            Self::Duration => Cell::from(Span::styled(
                self.text(row).into_owned(),
                Style::default().fg(theme.text_normal),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::list_tab::{ListTab, ViewInputs};

    fn job(json: serde_json::Value) -> Job {
        serde_json::from_value(json).expect("job fixture")
    }

    fn jobs_view(kind: BackendKind, sort: Option<(&str, bool)>) -> ListTab<JobColumn> {
        let mut list = ListTab::default();
        list.set_items(vec![
            job(
                serde_json::json!({"id": 1, "status": "success", "stage": "build",
                "name": "slow", "duration_seconds": 600}),
            ),
            job(
                serde_json::json!({"id": 2, "status": "failed", "stage": "test",
                "name": "quick", "duration_seconds": 125}),
            ),
        ]);
        list.refresh(ViewInputs {
            kind,
            query: "",
            enabled_columns: None,
            column_order: None,
            column_filters: None,
            column_exclusions: None,
            sort,
        });
        list
    }

    #[test]
    fn stage_is_left_out_on_github_and_runner_and_needs_on_gitlab() {
        assert_eq!(
            jobs_view(BackendKind::GitHub, None).visible_columns(),
            [
                JobColumn::Id,
                JobColumn::Status,
                JobColumn::Name,
                JobColumn::Matrix,
                JobColumn::Runner,
                JobColumn::Needs,
                JobColumn::Duration
            ]
        );
        assert_eq!(
            jobs_view(BackendKind::GitLab, None).visible_columns(),
            [
                JobColumn::Id,
                JobColumn::Stage,
                JobColumn::Status,
                JobColumn::Name,
                JobColumn::Matrix,
                JobColumn::Duration
            ]
        );
    }

    #[test]
    fn status_filter_offers_the_words_the_cells_show() {
        let list = jobs_view(BackendKind::GitLab, None);
        assert_eq!(
            list.distinct_filter_values("Status", BackendKind::GitLab),
            ["FAILED", "SUCCESS"]
        );
    }

    /// Jobs with the given raw statuses, ids from 1, refreshed with `query`
    /// and `sort`.
    fn status_view(
        statuses: &[&str],
        query: &str,
        sort: Option<(&str, bool)>,
    ) -> ListTab<JobColumn> {
        let mut list = ListTab::default();
        list.set_items(
            statuses
                .iter()
                .zip(1u64..)
                .map(|(status, id)| {
                    job(
                        serde_json::json!({"id": id, "status": status, "stage": "build",
                    "name": format!("job{id}")}),
                    )
                })
                .collect(),
        );
        list.refresh(ViewInputs {
            kind: BackendKind::GitLab,
            query,
            enabled_columns: None,
            column_order: None,
            column_filters: None,
            column_exclusions: None,
            sort,
        });
        list
    }

    #[test]
    fn a_search_finds_jobs_by_the_shown_and_the_raw_status_word() {
        let statuses = ["success", "failed", "canceled"];
        for (query, expected) in [("FAILED", 2), ("canceled", 3)] {
            let list = status_view(&statuses, query, None);
            let ids: Vec<u64> = list.view_rows().map(|job| job.id()).collect();
            assert_eq!(ids, [expected], "query {query:?}");
        }
    }

    #[test]
    fn status_sorts_by_the_shown_word() {
        let list = status_view(
            &["success", "created", "failed", "preparing"],
            "",
            Some(("Status", true)),
        );
        let words: Vec<&str> = list
            .view_rows()
            .map(|job| status_display(job.status()))
            .collect();
        assert_eq!(words, ["FAILED", "PENDING", "PENDING", "SUCCESS"]);
    }

    #[test]
    fn every_status_badge_shows_the_word_its_filter_matches() {
        let theme = Theme::default();
        let icons = Icons::ascii();
        for status in [
            "success",
            "failed",
            "running",
            "canceled",
            "cancelled",
            "pending",
            "created",
            "waiting_for_resource",
            "preparing",
            "skipped",
            "manual",
        ] {
            let row = job(serde_json::json!({"id": 1, "status": status, "stage": "", "name": ""}));
            let (text, ..) = status_badge(status, &theme, &icons);
            let filter = JobColumn::Status.filter_values(&row);
            assert_eq!(
                text.split_once(' ').map(|(_, word)| word.to_string()),
                filter.first().cloned(),
                "{status}"
            );
        }
    }

    #[test]
    fn duration_sorts_and_filters_in_seconds() {
        let list = jobs_view(BackendKind::GitLab, Some(("Duration", true)));
        let names: Vec<&str> = list.view_rows().map(|job| job.name()).collect();
        assert_eq!(names, ["quick", "slow"], "125 s sorts before 600 s");
        assert_eq!(
            list.distinct_filter_values("Duration", BackendKind::GitLab),
            ["125", "600"]
        );
    }
}

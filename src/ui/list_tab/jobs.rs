use std::borrow::Cow;

use ratatui::layout::{Alignment, Constraint};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Cell;

use super::{CellContext, ColumnDef, GroupHeader, Row, SortKey, cell_filter_values};
use crate::backend::BackendKind;
use crate::domain::pipelines::{Job, status_display};
use crate::ui::helpers::{pipeline_status_badge, pipeline_status_glyph, render_fuzzy_cell};
use crate::utils::format::{sanitize_untrusted, truncate};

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

pub(crate) fn duration_text(seconds: u64) -> String {
    format!("{}m {}s", seconds / 60, seconds % 60)
}

impl ColumnDef for JobColumn {
    type Row = Job;
    type Extra<'a> = ();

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

    fn width(self, _table_width: u16) -> Constraint {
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

    fn text(self, row: &Job, _kind: BackendKind) -> Cow<'_, str> {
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
    fn search_text(self, row: &Job, kind: BackendKind) -> Cow<'_, str> {
        match self {
            Self::Status if status_display(row.status()) != row.status() => {
                Cow::Owned(format!("{} {}", status_display(row.status()), row.status()))
            }
            _ => self.text(row, kind),
        }
    }

    fn sort_key(self, row: &Job, kind: BackendKind) -> SortKey {
        match self {
            Self::Id => SortKey::Number(row.id()),
            Self::Duration => SortKey::Number(row.duration_seconds().unwrap_or(0)),
            _ => SortKey::Text(self.text(row, kind).into_owned()),
        }
    }

    fn filter_values(self, row: &Job, kind: BackendKind) -> Vec<String> {
        match self {
            Self::Needs => row.needs().to_vec(),
            // Filters hold the duration in seconds.
            Self::Duration => row
                .duration_seconds()
                .map(|seconds| vec![seconds.to_string()])
                .unwrap_or_default(),
            Self::Id | Self::Stage | Self::Status | Self::Name | Self::Matrix | Self::Runner => {
                cell_filter_values(self.text(row, kind))
            }
        }
    }

    fn group_of(row: &Job) -> Option<&str> {
        Some(row.stage()).filter(|stage| !stage.is_empty())
    }

    fn group_label_column() -> Option<Self> {
        Some(Self::Name)
    }

    fn group_cell(self, group: &GroupHeader<'_, Job>, ctx: &CellContext) -> Cell<'static> {
        if group.name.is_empty() {
            return Cell::from("");
        }
        let theme = ctx.theme;
        let icon = if group.is_folded {
            &ctx.icons.folder_collapsed
        } else {
            &ctx.icons.folder_expanded
        };
        let mut spans = vec![Span::styled(
            format!("{icon} {}", sanitize_untrusted(group.name)),
            Style::default().fg(theme.blue).add_modifier(Modifier::BOLD),
        )];
        if group.is_folded {
            let failed = group.rows.iter().filter(|job| job.is_failed()).count();
            spans.push(Span::styled(
                format!("  {} jobs", group.rows.len()),
                Style::default().fg(theme.text_muted),
            ));
            if failed > 0 {
                spans.push(Span::styled(
                    format!("  {} {failed}", ctx.icons.status_failed),
                    Style::default().fg(theme.red),
                ));
            }
        }
        Cell::from(Line::from(spans))
    }

    fn detail_line_count(row: &Job) -> usize {
        row.steps.len()
    }

    fn detail_cell(self, row: &Job, index: usize, ctx: &CellContext) -> Cell<'static> {
        let Some(step) = row.steps.get(index) else {
            return Cell::from("");
        };
        let theme = ctx.theme;
        match self {
            Self::Name => {
                let (_, icon, fg, _) = pipeline_status_glyph(&step.status, ctx.icons, theme);
                Cell::from(Line::from(vec![
                    Span::styled(format!("  {icon} "), Style::default().fg(fg)),
                    Span::styled(
                        sanitize_untrusted(&step.name).into_owned(),
                        Style::default().fg(theme.text_muted),
                    ),
                ]))
            }
            Self::Duration => Cell::from(Span::styled(
                step.duration_seconds.map_or(String::new(), duration_text),
                Style::default().fg(theme.text_muted),
            )),
            _ => Cell::from(""),
        }
    }

    fn detail_overflow_cell(self, hidden: usize, ctx: &CellContext) -> Cell<'static> {
        match self {
            Self::Name => Cell::from(Span::styled(
                format!("  {} {hidden} more steps", ctx.icons.sort_desc),
                Style::default().fg(ctx.theme.text_muted),
            )),
            _ => Cell::from(""),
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
                let (text, fg, badge_bg) = pipeline_status_badge(row.status(), ctx.icons, theme);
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
                &truncate(&self.text(row, ctx.kind), RUNNER_MAX_CHARS),
                Style::default().fg(theme.text_normal),
                Alignment::Left,
            ),
            Self::Needs => {
                let needs = if row.needs().is_empty() {
                    Cow::Borrowed(NO_VALUE)
                } else {
                    self.text(row, ctx.kind)
                };
                Cell::from(Span::styled(
                    truncate(&needs, NEEDS_MAX_CHARS),
                    Style::default().fg(theme.text_muted),
                ))
            }
            Self::Duration => Cell::from(Span::styled(
                self.text(row, ctx.kind).into_owned(),
                Style::default().fg(theme.text_normal),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Icons, Theme};
    use crate::ui::list_tab::{ListNavigation, ListTab, ViewInputs};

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
            is_group: false,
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
            is_group: false,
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
            let (text, ..) = pipeline_status_badge(status, &icons, &theme);
            let filter = JobColumn::Status.filter_values(&row, BackendKind::GitLab);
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

    /// Jobs of two stages, `build` (ids 1, 2) then `test` (ids 3, 4), refreshed
    /// with `query` and `sort`.
    fn staged_view(query: &str, sort: Option<(&str, bool)>) -> ListTab<JobColumn> {
        let mut list = ListTab::default();
        list.set_items(
            [(1u64, "build"), (2, "build"), (3, "test"), (4, "test")]
                .into_iter()
                .map(|(id, stage)| {
                    job(
                        serde_json::json!({"id": id, "status": "success", "stage": stage,
                        "name": format!("job{id}")}),
                    )
                })
                .collect(),
        );
        refresh_staged(&mut list, query, sort);
        list
    }

    fn refresh_staged(list: &mut ListTab<JobColumn>, query: &str, sort: Option<(&str, bool)>) {
        list.refresh(ViewInputs {
            kind: BackendKind::GitLab,
            is_group: false,
            query,
            enabled_columns: None,
            column_order: None,
            column_filters: None,
            column_exclusions: None,
            sort,
        });
    }

    fn cursor_job(list: &ListTab<JobColumn>) -> Option<u64> {
        list.cursor_row().map(|job| job.id())
    }

    #[test]
    fn folding_a_stage_leaves_its_first_job_under_the_cursor() {
        let mut list = staged_view("", None);
        list.select(&2);
        refresh_staged(&mut list, "", None);

        assert!(list.toggle_cursor_group());
        refresh_staged(&mut list, "", None);

        assert_eq!(cursor_job(&list), Some(1));
        assert_eq!(list.cursor_pos(), Some(0));
        let shown: Vec<u64> = (0..2)
            .filter_map(|pos| {
                list.select_visible_row(pos);
                cursor_job(&list)
            })
            .collect();
        assert_eq!(shown, [1, 3], "the folded stage is its first job only");
    }

    #[test]
    fn folding_keeps_every_job_in_the_rows_bulk_actions_read() {
        let mut list = staged_view("", None);
        assert!(list.toggle_cursor_group());
        refresh_staged(&mut list, "", None);

        let ids: Vec<u64> = list.view_rows().map(|job| job.id()).collect();
        assert_eq!(ids, [1, 2, 3, 4]);
    }

    #[test]
    fn unfolding_a_stage_lists_its_jobs_again() {
        let mut list = staged_view("", None);
        assert!(list.toggle_cursor_group());
        refresh_staged(&mut list, "", None);
        assert!(list.toggle_cursor_group());
        refresh_staged(&mut list, "", None);

        list.select_visible_row(1);
        assert_eq!(cursor_job(&list), Some(2));
    }

    #[test]
    fn toggling_every_stage_folds_them_all_and_then_unfolds_them() {
        let mut list = staged_view("", None);
        list.toggle_all_groups();
        refresh_staged(&mut list, "", None);
        list.last();
        assert_eq!(cursor_job(&list), Some(3), "one row per folded stage");

        list.toggle_all_groups();
        refresh_staged(&mut list, "", None);
        list.last();
        assert_eq!(cursor_job(&list), Some(4));
    }

    #[test]
    fn stages_are_not_foldable_while_a_search_or_a_sort_reorders_the_rows() {
        let mut searched = staged_view("job", None);
        assert!(!searched.can_fold_cursor_group());
        assert!(!searched.toggle_cursor_group());

        let mut sorted = staged_view("", Some(("Name", false)));
        assert!(!sorted.can_fold_cursor_group());
        assert!(!sorted.toggle_cursor_group());
    }

    #[test]
    fn toggling_every_stage_while_a_search_reorders_the_rows_folds_nothing() {
        let mut list = staged_view("job", None);
        list.select(&4);
        refresh_staged(&mut list, "job", None);

        list.toggle_all_groups();
        refresh_staged(&mut list, "job", None);
        assert_eq!(cursor_job(&list), Some(4), "the cursor stays on its job");

        refresh_staged(&mut list, "", None);
        list.last();
        assert_eq!(
            cursor_job(&list),
            Some(4),
            "no stage is folded once the search is cleared"
        );
    }

    #[test]
    fn a_job_without_a_stage_has_nothing_to_fold() {
        let mut stageless = ListTab::<JobColumn>::default();
        stageless.set_items(vec![job(
            serde_json::json!({"id": 1, "status": "success", "stage": "", "name": "a"}),
        )]);
        refresh_staged(&mut stageless, "", None);
        assert!(!stageless.toggle_cursor_group());
    }

    #[test]
    fn a_job_shows_one_detail_line_per_step() {
        let row = job(serde_json::json!({
            "id": 1, "status": "failed", "stage": "", "name": "build",
            "steps": [
                {"name": "Set up job", "status": "success", "duration_seconds": 2},
                {"name": "Run tests", "status": "failed"}
            ]
        }));
        assert_eq!(JobColumn::detail_line_count(&row), 2);
    }
}

use std::borrow::Cow;
use std::collections::HashSet;
use std::hash::{Hash, Hasher};

use ratatui::layout::{Alignment, Constraint};
use ratatui::style::{Modifier, Style};
use ratatui::text::Span;
use ratatui::widgets::Cell;

use super::{CellContext, ColumnDef, Row, SortKey, cell_filter_values, col_w};
use crate::backend::BackendKind;
use crate::domain::pipelines::{Pipeline, status_display};
use crate::pipeline_jobs::PipelineJobs;
use crate::ui::helpers::{get_stages_dots, pipeline_status_badge, render_fuzzy_cell};
use crate::utils::format::{format_ref, time_ago, truncate};

impl Row for Pipeline {
    type Key = u64;

    fn key(&self) -> u64 {
        self.id
    }
}

/// App state the Pipelines cells read beyond the pipeline.
pub struct PipelineCells<'a> {
    /// The jobs drawn as the Stages cell's dots and searched by name, stage
    /// and status.
    pub pipeline_jobs: &'a PipelineJobs,
    /// The watched pipelines, whose Status cell leads with an eye.
    pub watches: &'a crate::pipeline_watch::PipelineWatches,
}

impl PipelineCells<'_> {
    /// What the search reads of the jobs of `pipelines`, the key for
    /// `ListTab::refresh_with_extra`.
    pub fn search_key(&self, pipelines: &[Pipeline]) -> u64 {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        for pipeline in pipelines {
            if let Some(jobs) = self.pipeline_jobs.get(pipeline.id()) {
                pipeline.id().hash(&mut hasher);
                for job in jobs {
                    (job.name(), job.stage(), job.status()).hash(&mut hasher);
                }
            }
        }
        hasher.finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PipelineColumn {
    Project,
    Id,
    Status,
    Stages,
    Source,
    /// The workflow name, on GitHub.
    Name,
    Event,
    Sha,
    Actor,
    Created,
    Duration,
    Ref,
}

fn duration_text(seconds: u64) -> String {
    format!("{}m {}s", seconds / 60, seconds % 60)
}

impl ColumnDef for PipelineColumn {
    type Row = Pipeline;
    type Extra<'a> = PipelineCells<'a>;

    const ALL: &'static [Self] = &[
        Self::Project,
        Self::Id,
        Self::Status,
        Self::Stages,
        Self::Source,
        Self::Name,
        Self::Event,
        Self::Sha,
        Self::Actor,
        Self::Created,
        Self::Duration,
        Self::Ref,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Project => "Project",
            Self::Id => "ID",
            Self::Status => "Status",
            Self::Stages => "Stages",
            Self::Source => "Source",
            Self::Name => "Name",
            Self::Event => "Event",
            Self::Sha => "SHA",
            Self::Actor => "Actor",
            Self::Created => "Created",
            Self::Duration => "Duration",
            Self::Ref => "Ref",
        }
    }

    fn is_default(self) -> bool {
        !matches!(self, Self::Sha | Self::Actor)
    }

    fn only_on(self) -> Option<BackendKind> {
        match self {
            Self::Stages | Self::Source => Some(BackendKind::GitLab),
            Self::Name | Self::Event | Self::Sha => Some(BackendKind::GitHub),
            _ => None,
        }
    }

    fn only_in_group(self) -> bool {
        self == Self::Project
    }

    fn shows_age(self) -> bool {
        matches!(self, Self::Created)
    }

    fn width(self, table_width: u16) -> Constraint {
        match self {
            Self::Project => col_w(table_width, 30),
            Self::Id | Self::Sha => Constraint::Length(8),
            Self::Status => Constraint::Length(12),
            Self::Stages | Self::Event | Self::Duration => Constraint::Length(14),
            Self::Source => Constraint::Length(16),
            Self::Name => Constraint::Length(22),
            Self::Actor => Constraint::Length(18),
            Self::Created => Constraint::Length(15),
            Self::Ref => Constraint::Fill(1),
        }
    }

    fn header_alignment(self) -> Alignment {
        match self {
            Self::Status => Alignment::Center,
            _ => Alignment::Left,
        }
    }

    /// The Stages cell reads the pipeline's jobs, which the row lacks, so
    /// the column neither filters nor sorts, and the search reads the jobs
    /// through `extra_search_texts`.
    fn text(self, row: &Pipeline, _kind: BackendKind) -> Cow<'_, str> {
        match self {
            Self::Project => Cow::Borrowed(&row.project_path),
            Self::Id => Cow::Owned(row.id().to_string()),
            Self::Status => Cow::Borrowed(status_display(row.status())),
            Self::Stages => Cow::Borrowed(""),
            Self::Source => Cow::Borrowed(row.source().unwrap_or_default()),
            Self::Name => Cow::Borrowed(row.name()),
            Self::Event => Cow::Borrowed(row.event()),
            Self::Sha => Cow::Borrowed(row.head_sha()),
            Self::Actor => Cow::Borrowed(row.actor_login()),
            Self::Created => row
                .created_at()
                .map_or(Cow::Borrowed(""), |created| Cow::Owned(time_ago(created))),
            Self::Duration => row.duration_seconds().map_or(Cow::Borrowed(""), |seconds| {
                Cow::Owned(duration_text(seconds))
            }),
            Self::Ref => Cow::Owned(format_ref(row.ref_branch())),
        }
    }

    /// ID is found with and without `#`, Status by the word the cell shows
    /// and by the raw status, Ref by what the cell shows and by the raw ref.
    fn search_text(self, row: &Pipeline, kind: BackendKind) -> Cow<'_, str> {
        match self {
            Self::Id => Cow::Owned(format!("#{} {}", row.id(), row.id())),
            Self::Status if status_display(row.status()) != row.status() => {
                Cow::Owned(format!("{} {}", status_display(row.status()), row.status()))
            }
            Self::Ref if format_ref(row.ref_branch()) != row.ref_branch() => Cow::Owned(format!(
                "{} {}",
                format_ref(row.ref_branch()),
                row.ref_branch()
            )),
            _ => self.text(row, kind),
        }
    }

    fn extra_search_texts<'e>(self, row: &Pipeline, extra: &'e PipelineCells<'_>) -> Vec<&'e str> {
        match (self, extra.pipeline_jobs.get(row.id())) {
            (Self::Stages, Some(jobs)) => jobs
                .iter()
                .flat_map(|job| [job.name(), job.stage(), job.status()])
                .collect(),
            _ => Vec::new(),
        }
    }

    fn sort_key(self, row: &Pipeline, kind: BackendKind) -> SortKey {
        match self {
            Self::Id => SortKey::Number(row.id()),
            Self::Status => SortKey::Text(row.status().to_string()),
            Self::Created => SortKey::Text(row.created_at().unwrap_or_default().to_string()),
            Self::Duration => SortKey::Number(row.duration_seconds().unwrap_or(0)),
            Self::Ref => SortKey::Text(row.ref_branch().to_string()),
            _ => SortKey::Text(self.text(row, kind).into_owned()),
        }
    }

    /// The Ref filter offers what the cell shows; `matches_filter` also
    /// takes the raw ref of filters saved before the cell showed
    /// `format_ref`.
    fn filter_values(self, row: &Pipeline, kind: BackendKind) -> Vec<String> {
        cell_filter_values(self.text(row, kind))
    }

    fn matches_filter(self, row: &Pipeline, selected: &HashSet<String>, kind: BackendKind) -> bool {
        let mut values = self.filter_values(row, kind);
        if self == Self::Ref && format_ref(row.ref_branch()) != row.ref_branch() {
            values.push(row.ref_branch().to_string());
        }
        crate::app::column_filter_matches(self.label(), &values, selected)
    }

    fn cell(self, row: &Pipeline, ctx: &CellContext<'_, PipelineCells<'_>>) -> Cell<'static> {
        let theme = ctx.theme;
        let fuzzy = |text: &str, style: Style, alignment: Alignment| {
            render_fuzzy_cell(
                text,
                ctx.query,
                ctx.is_highlighted,
                false,
                style,
                alignment,
                theme,
            )
        };
        let plain = |text: &str, fg| fuzzy(text, Style::default().fg(fg), Alignment::Left);
        match self {
            Self::Project => plain(&truncate(&row.project_path, 35), theme.badge_group_bg),
            // A trigger that has not spawned has no pipeline to identify.
            Self::Id if row.id() == 0 => plain("—", theme.text_normal),
            Self::Id => plain(&format!("#{}", row.id()), theme.text_normal),
            Self::Status => {
                let (text, fg, badge_bg) = pipeline_status_badge(row.status(), ctx.icons, theme);
                let text = if ctx.extra.watches.is_watched(row.id()) {
                    format!("{} {text}", ctx.icons.watching)
                } else {
                    text
                };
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
            Self::Stages => {
                let dots = match ctx.extra.pipeline_jobs.get(row.id()) {
                    Some(jobs) => get_stages_dots(jobs, ctx.icons),
                    None if ctx.extra.pipeline_jobs.has_failed(row.id()) => "?".to_string(),
                    None => ctx.icons.label_loading.clone(),
                };
                plain(&dots, theme.text_normal)
            }
            Self::Source => plain(
                &truncate(row.source().unwrap_or_default(), 18),
                theme.text_muted,
            ),
            Self::Name => plain(&truncate(row.name(), 30), theme.text_normal),
            Self::Event => plain(&truncate(row.event(), 15), theme.text_normal),
            Self::Sha => plain(&truncate(row.head_sha(), 8), theme.text_muted),
            Self::Actor => plain(&truncate(row.actor_login(), 20), theme.text_normal),
            Self::Created => Cell::from(Span::styled(
                truncate(&self.text(row, ctx.kind), 15),
                Style::default().fg(theme.yellow),
            )),
            Self::Duration => Cell::from(Span::styled(
                row.duration_seconds()
                    .map_or_else(|| "-".to_string(), duration_text),
                Style::default().fg(theme.text_normal),
            )),
            Self::Ref => plain(&truncate(&self.text(row, ctx.kind), 100), theme.purple),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::list_tab::{ListTab, ViewInputs};
    use std::collections::HashMap;

    fn pipelines_view(
        kind: BackendKind,
        is_group: bool,
        filters: Option<&HashMap<String, HashSet<String>>>,
    ) -> ListTab<PipelineColumn> {
        let mut list = ListTab::default();
        list.set_items(
            serde_json::from_value(serde_json::json!([
                {"id": 1, "status": "success", "ref": "refs/merge-requests/2208/head",
                 "updated_at": ""},
                {"id": 2, "status": "failed", "ref": "main", "updated_at": ""}
            ]))
            .expect("pipeline fixture"),
        );
        list.refresh(ViewInputs {
            kind,
            is_group,
            query: "",
            enabled_columns: None,
            column_order: None,
            column_filters: filters,
            column_exclusions: None,
            sort: None,
        });
        list
    }

    #[test]
    fn each_host_and_scope_shows_only_the_columns_its_listing_carries() {
        use PipelineColumn::*;
        assert_eq!(
            pipelines_view(BackendKind::GitLab, false, None).visible_columns(),
            [Id, Status, Stages, Source, Actor, Created, Duration, Ref]
        );
        assert_eq!(
            pipelines_view(BackendKind::GitHub, true, None).visible_columns(),
            [
                Project, Id, Status, Name, Event, Sha, Actor, Created, Duration, Ref
            ]
        );
    }

    #[test]
    fn ref_filter_offers_the_shown_ref_and_keeps_a_saved_raw_ref() {
        let list = pipelines_view(BackendKind::GitLab, false, None);
        assert_eq!(
            list.distinct_filter_values("Ref", BackendKind::GitLab),
            ["MR !2208", "main"]
        );

        let filters = HashMap::from([(
            "Ref".to_string(),
            HashSet::from(["refs/merge-requests/2208/head".to_string()]),
        )]);
        let list = pipelines_view(BackendKind::GitLab, false, Some(&filters));
        let shown: Vec<u64> = list.view_rows().map(|p| p.id).collect();
        assert_eq!(shown, [1]);
    }

    #[test]
    fn search_finds_a_pipeline_by_its_loaded_jobs() {
        let mut list = pipelines_view(BackendKind::GitLab, false, None);
        let search = |list: &mut ListTab<PipelineColumn>, jobs: &PipelineJobs| {
            let watches = crate::pipeline_watch::PipelineWatches::default();
            let cells = PipelineCells {
                pipeline_jobs: jobs,
                watches: &watches,
            };
            let key = cells.search_key(list.items());
            list.refresh_with_extra(
                ViewInputs {
                    kind: BackendKind::GitLab,
                    is_group: false,
                    query: "rspec",
                    enabled_columns: None,
                    column_order: None,
                    column_filters: None,
                    column_exclusions: None,
                    sort: None,
                },
                &cells,
                &key,
            );
            list.view_rows().map(|p| p.id).collect::<Vec<u64>>()
        };

        let mut jobs = PipelineJobs::default();
        assert!(search(&mut list, &jobs).is_empty());

        jobs.hold(
            2,
            serde_json::from_value(serde_json::json!([
                {"id": 7, "status": "failed", "stage": "test", "name": "rspec"}
            ]))
            .expect("job fixture"),
        );
        assert_eq!(search(&mut list, &jobs), [2]);
    }
}

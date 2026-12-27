//! The two tables of the Files tab: secure files and the artifacts of one
//! pipeline. Both put the download state of a row (queued, downloading, done,
//! failed) in the `Expires` cell, where the mockup draws the progress bar, so
//! a row shows its expiry again once it has no download state.
//!
//! Columns of one tab share the tab's column picker and saved order by label:
//! `Name`, `Size` and `Expires` name a column in both tables, so one toggle
//! acts on both.

use std::borrow::Cow;

use chrono::Utc;
use ratatui::layout::{Alignment, Constraint};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Cell;

use super::{CellContext, ColumnDef, Row, SortKey};
use crate::backend::BackendKind;
use crate::domain::files::{Artifact, DownloadState, Expiry, SecureFile, expiry_date, format_size};
use crate::ui::helpers::render_fuzzy_cell;
use crate::utils::format::time_ago;

/// Cells of the sweeping download bar.
const PROGRESS_CELLS: usize = 8;
/// Filled cells of the bar at any moment.
const PROGRESS_SWEEP_CELLS: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecureFileRow {
    pub file: SecureFile,
    pub download: Option<DownloadState>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactRow {
    pub artifact: Artifact,
    pub download: Option<DownloadState>,
}

impl Row for SecureFileRow {
    type Key = u64;

    fn key(&self) -> u64 {
        self.file.id
    }
}

impl Row for ArtifactRow {
    type Key = u64;

    fn key(&self) -> u64 {
        self.artifact.id
    }
}

/// Which cells of the sweeping bar are filled at `frame`: a run of
/// `PROGRESS_SWEEP_CELLS` that moves one cell per frame and wraps around.
pub fn progress_sweep(frame: usize) -> [bool; PROGRESS_CELLS] {
    let start = frame % PROGRESS_CELLS;
    let mut cells = [false; PROGRESS_CELLS];
    for offset in 0..PROGRESS_SWEEP_CELLS {
        cells[(start + offset) % PROGRESS_CELLS] = true;
    }
    cells
}

fn download_cell(state: DownloadState, ctx: &CellContext) -> Cell<'static> {
    let theme = ctx.theme;
    let icons = ctx.icons;
    let line = match state {
        DownloadState::Queued => Line::from(Span::styled(
            format!("{} queued", icons.status_pending),
            Style::default().fg(theme.text_muted),
        )),
        DownloadState::Downloading { frame } => Line::from(
            progress_sweep(frame)
                .into_iter()
                .map(|filled| {
                    if filled {
                        Span::styled(
                            icons.progress_filled.clone(),
                            Style::default().fg(theme.green),
                        )
                    } else {
                        Span::styled(
                            icons.progress_empty.clone(),
                            Style::default().fg(theme.text_muted),
                        )
                    }
                })
                .collect::<Vec<_>>(),
        ),
        DownloadState::Done => Line::from(Span::styled(
            format!("{} saved", icons.status_success),
            Style::default().fg(theme.green),
        )),
        DownloadState::Failed => Line::from(Span::styled(
            format!("{} failed", icons.status_failed),
            Style::default().fg(theme.red).add_modifier(Modifier::BOLD),
        )),
    };
    Cell::from(line).style(ctx.row_style)
}

/// The expiry as text, red once expired and in the warning color when it
/// is close.
fn expiry_cell(text: &str, expiry: Expiry, ctx: &CellContext) -> Cell<'static> {
    let theme = ctx.theme;
    let style = match expiry {
        Expiry::Expired => Style::default().fg(theme.red),
        expiry if expiry.is_soon() => Style::default()
            .fg(theme.yellow)
            .add_modifier(Modifier::BOLD),
        Expiry::Never => Style::default().fg(theme.text_muted),
        _ => Style::default().fg(theme.text_normal),
    };
    render_fuzzy_cell(
        text,
        ctx.query,
        ctx.is_highlighted,
        false,
        style,
        Alignment::Left,
        theme,
    )
}

fn plain_cell(text: &str, style: Style, ctx: &CellContext) -> Cell<'static> {
    render_fuzzy_cell(
        text,
        ctx.query,
        ctx.is_highlighted,
        false,
        style,
        Alignment::Left,
        ctx.theme,
    )
}

/// When the expiry sorts: soonest first, never last.
fn expiry_sort_key(expires_at: Option<&str>) -> SortKey {
    let at = expires_at
        .and_then(crate::utils::format::parse_rfc3339)
        .map_or(u64::MAX, |at| u64::try_from(at.timestamp()).unwrap_or(0));
    SortKey::Number(at)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecureFileColumn {
    Name,
    Sha256,
    Expires,
    Uploaded,
}

impl ColumnDef for SecureFileColumn {
    type Row = SecureFileRow;
    type Extra<'a> = ();

    const ALL: &'static [Self] = &[Self::Name, Self::Sha256, Self::Expires, Self::Uploaded];

    fn label(self) -> &'static str {
        match self {
            Self::Name => "Name",
            Self::Sha256 => "SHA256",
            Self::Expires => "Expires",
            Self::Uploaded => "Uploaded",
        }
    }

    fn is_default(self) -> bool {
        true
    }

    fn only_on(self) -> Option<BackendKind> {
        Some(BackendKind::GitLab)
    }

    fn shows_age(self) -> bool {
        matches!(self, Self::Uploaded)
    }

    fn width(self, _table_width: u16) -> Constraint {
        match self {
            Self::Name => Constraint::Fill(2),
            Self::Sha256 => Constraint::Length(14),
            Self::Expires => Constraint::Length(16),
            Self::Uploaded => Constraint::Length(14),
        }
    }

    fn text(self, row: &SecureFileRow, _kind: BackendKind) -> Cow<'_, str> {
        match self {
            Self::Name => Cow::Borrowed(&row.file.name),
            Self::Sha256 => Cow::Owned(row.file.short_checksum()),
            Self::Expires => Cow::Owned(expiry_date(row.file.expires_at.as_deref())),
            Self::Uploaded => Cow::Owned(
                row.file
                    .created_at
                    .as_deref()
                    .map(time_ago)
                    .unwrap_or_default(),
            ),
        }
    }

    fn search_text(self, row: &SecureFileRow, kind: BackendKind) -> Cow<'_, str> {
        match self {
            Self::Sha256 => Cow::Borrowed(&row.file.checksum),
            _ => self.text(row, kind),
        }
    }

    fn cell(self, row: &SecureFileRow, ctx: &CellContext) -> Cell<'static> {
        let normal = Style::default().fg(ctx.theme.text_normal);
        match self {
            Self::Name => plain_cell(&row.file.name, normal, ctx),
            Self::Sha256 => plain_cell(
                &self.text(row, ctx.kind),
                Style::default().fg(ctx.theme.text_muted),
                ctx,
            ),
            Self::Expires => match row.download {
                Some(state) => download_cell(state, ctx),
                None => expiry_cell(&self.text(row, ctx.kind), row.file.expiry(Utc::now()), ctx),
            },
            Self::Uploaded => plain_cell(
                &self.text(row, ctx.kind),
                Style::default().fg(ctx.theme.text_muted),
                ctx,
            ),
        }
    }

    fn sort_key(self, row: &SecureFileRow, kind: BackendKind) -> SortKey {
        match self {
            Self::Expires => expiry_sort_key(row.file.expires_at.as_deref()),
            Self::Uploaded => SortKey::Text(row.file.created_at.clone().unwrap_or_default()),
            Self::Name | Self::Sha256 => SortKey::Text(self.text(row, kind).into_owned()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtifactColumn {
    Job,
    Name,
    Size,
    Expires,
}

impl ColumnDef for ArtifactColumn {
    type Row = ArtifactRow;
    type Extra<'a> = ();

    const ALL: &'static [Self] = &[Self::Job, Self::Name, Self::Size, Self::Expires];

    fn label(self) -> &'static str {
        match self {
            Self::Job => "Job",
            Self::Name => "Name",
            Self::Size => "Size",
            Self::Expires => "Expires",
        }
    }

    fn is_default(self) -> bool {
        true
    }

    fn shows_age(self) -> bool {
        matches!(self, Self::Expires)
    }

    /// GitHub ties an artifact to its run, not to a job.
    fn only_on(self) -> Option<BackendKind> {
        match self {
            Self::Job => Some(BackendKind::GitLab),
            Self::Name | Self::Size | Self::Expires => None,
        }
    }

    fn width(self, _table_width: u16) -> Constraint {
        match self {
            Self::Job => Constraint::Fill(1),
            Self::Name => Constraint::Fill(2),
            Self::Size => Constraint::Length(10),
            Self::Expires => Constraint::Length(16),
        }
    }

    fn text(self, row: &ArtifactRow, _kind: BackendKind) -> Cow<'_, str> {
        match self {
            Self::Job => Cow::Borrowed(&row.artifact.job_name),
            Self::Name => Cow::Borrowed(&row.artifact.name),
            Self::Size => Cow::Owned(format_size(row.artifact.size_bytes)),
            Self::Expires => Cow::Owned(row.artifact.expiry(Utc::now()).label()),
        }
    }

    fn cell(self, row: &ArtifactRow, ctx: &CellContext) -> Cell<'static> {
        let normal = Style::default().fg(ctx.theme.text_normal);
        match self {
            Self::Job => plain_cell(&row.artifact.job_name, normal, ctx),
            Self::Name => plain_cell(&row.artifact.name, normal, ctx),
            Self::Size => plain_cell(&self.text(row, ctx.kind), normal, ctx),
            Self::Expires => match row.download {
                Some(state) => download_cell(state, ctx),
                None => {
                    let expiry = row.artifact.expiry(Utc::now());
                    expiry_cell(&expiry.label(), expiry, ctx)
                }
            },
        }
    }

    fn sort_key(self, row: &ArtifactRow, kind: BackendKind) -> SortKey {
        match self {
            Self::Size => SortKey::Number(row.artifact.size_bytes),
            Self::Expires => expiry_sort_key(row.artifact.expires_at.as_deref()),
            Self::Job | Self::Name => SortKey::Text(self.text(row, kind).into_owned()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::list_tab::{ListTab, ViewInputs};

    fn artifact_row(json: serde_json::Value) -> ArtifactRow {
        ArtifactRow {
            artifact: Artifact {
                id: json["id"].as_u64().expect("id"),
                job_name: json["job"].as_str().unwrap_or_default().to_string(),
                name: json["name"].as_str().expect("name").to_string(),
                size_bytes: json["size"].as_u64().unwrap_or_default(),
                expires_at: json["expires"].as_str().map(str::to_string),
                is_expired: false,
            },
            download: None,
        }
    }

    /// The foreground color `needle` is drawn in when `list` is rendered.
    fn drawn_foreground(
        list: &mut ListTab<ArtifactColumn>,
        theme: &crate::config::Theme,
        needle: &str,
    ) -> ratatui::style::Color {
        let icons = crate::config::Icons::ascii();
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 8)).expect("terminal");
        terminal
            .draw(|frame| {
                list.render(
                    frame,
                    frame.area(),
                    crate::ui::list_tab::TableContext {
                        kind: BackendKind::GitLab,
                        block: ratatui::widgets::Block::default(),
                        header_style: Style::default(),
                        highlight_style: Style::default(),
                        theme,
                        icons: &icons,
                        query: "",
                        is_checked: None,
                        cursor: crate::ui::list_tab::Cursor::Hidden,
                        extra: (),
                    },
                );
            })
            .expect("draw");
        let buffer = terminal.backend().buffer();
        for y in 0..buffer.area.height {
            let row: Vec<&str> = (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect();
            let text = row.concat();
            if let Some(x) = text.find(needle) {
                return buffer[(u16::try_from(x).expect("column"), y)].fg;
            }
        }
        panic!("{needle:?} is not drawn");
    }

    #[test]
    fn an_artifact_expiring_within_a_week_is_drawn_in_the_warning_color() {
        let in_hours = |hours: i64| {
            (Utc::now() + chrono::Duration::hours(hours))
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
        };
        let mut list: ListTab<ArtifactColumn> = ListTab::default();
        list.set_items(vec![
            artifact_row(serde_json::json!(
                {"id": 1, "name": "soon.zip", "expires": in_hours(2 * 24 + 1)}
            )),
            artifact_row(serde_json::json!(
                {"id": 2, "name": "later.zip", "expires": in_hours(30 * 24 + 1)}
            )),
            artifact_row(serde_json::json!(
                {"id": 3, "name": "gone.zip", "expires": in_hours(-2)}
            )),
            artifact_row(serde_json::json!({"id": 4, "name": "kept.zip"})),
        ]);
        list.refresh(ViewInputs {
            kind: BackendKind::GitLab,
            is_group: false,
            query: "",
            enabled_columns: None,
            column_order: None,
            column_filters: None,
            column_exclusions: None,
            sort: None,
        });
        let theme = crate::config::Theme::default();

        assert_eq!(drawn_foreground(&mut list, &theme, "in 2d"), theme.yellow);
        assert_eq!(
            drawn_foreground(&mut list, &theme, "in 30d"),
            theme.text_normal
        );
        assert_eq!(drawn_foreground(&mut list, &theme, "expired"), theme.red);
        assert_eq!(drawn_foreground(&mut list, &theme, "--"), theme.text_muted);
    }

    #[test]
    fn the_sweep_moves_one_cell_per_frame_and_wraps() {
        assert_eq!(
            progress_sweep(0),
            [true, true, true, false, false, false, false, false]
        );
        assert_eq!(
            progress_sweep(1),
            [false, true, true, true, false, false, false, false]
        );
        assert_eq!(
            progress_sweep(7),
            [true, true, false, false, false, false, false, true]
        );
        assert_eq!(progress_sweep(8), progress_sweep(0));
    }

    #[test]
    fn the_job_column_is_left_out_on_github() {
        let mut list: ListTab<ArtifactColumn> = ListTab::default();
        list.set_items(vec![artifact_row(serde_json::json!(
            {"id": 1, "name": "dist", "size": 10}
        ))]);
        list.refresh(ViewInputs {
            kind: BackendKind::GitHub,
            is_group: false,
            query: "",
            enabled_columns: None,
            column_order: None,
            column_filters: None,
            column_exclusions: None,
            sort: None,
        });

        assert_eq!(
            list.visible_columns(),
            vec![
                ArtifactColumn::Name,
                ArtifactColumn::Size,
                ArtifactColumn::Expires
            ]
        );
    }

    #[test]
    fn sorting_by_expires_puts_the_soonest_first_and_never_last() {
        let mut list: ListTab<ArtifactColumn> = ListTab::default();
        list.set_items(vec![
            artifact_row(serde_json::json!({"id": 1, "name": "never"})),
            artifact_row(
                serde_json::json!({"id": 2, "name": "later", "expires": "2099-02-01T00:00:00Z"}),
            ),
            artifact_row(
                serde_json::json!({"id": 3, "name": "sooner", "expires": "2099-01-01T00:00:00Z"}),
            ),
        ]);
        list.refresh(ViewInputs {
            kind: BackendKind::GitLab,
            is_group: false,
            query: "",
            enabled_columns: None,
            column_order: None,
            column_filters: None,
            column_exclusions: None,
            sort: Some(("Expires", true)),
        });

        let names: Vec<&str> = list
            .view_rows()
            .map(|row| row.artifact.name.as_str())
            .collect();
        assert_eq!(names, ["sooner", "later", "never"]);
    }

    #[test]
    fn the_search_matches_the_whole_checksum_not_its_shortened_cell() {
        let mut list: ListTab<SecureFileColumn> = ListTab::default();
        list.set_items(vec![SecureFileRow {
            file: serde_json::from_value(serde_json::json!(
                {"id": 1, "name": "ios.p12", "checksum": "3f9a0000deadbeef0000c21e"}
            ))
            .expect("secure file fixture"),
            download: None,
        }]);
        list.refresh(ViewInputs {
            kind: BackendKind::GitLab,
            is_group: false,
            query: "deadbeef",
            enabled_columns: None,
            column_order: None,
            column_filters: None,
            column_exclusions: None,
            sort: None,
        });

        assert_eq!(list.view_rows().count(), 1);
    }
}

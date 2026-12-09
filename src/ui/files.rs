//! The Files tab: the secure files table on top (GitLab only), the artifacts
//! of one pipeline below, and a footer with the running download and the
//! keys. Each table is a `ListTab`, so the column picker, the search, the
//! sort and the cursor work as on every list tab, and only the focused
//! table draws its cursor row. The highlighted row's details go to the shared
//! preview pane. On a pane too short for both tables, `plan_sections` gives
//! up the footer, then the unfocused table, then the section titles.

use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph},
};

use super::compaction::compact;
use super::list_tab::{Cursor, TableContext};
use super::render_ctx::RenderCtx;
use super::tabs::{group_scope_unavailable, render_list_preview};
use crate::app::App;
use crate::backend::Capabilities;
use crate::files_tab::{FilesLayout, FilesSection};
use crate::keymap::Action;
use crate::tab::Tab;
use crate::utils::format::{sanitize_untrusted, time_ago};

/// The most rows of the secure files table's share of the screen, so the
/// artifacts below keep room.
const SECURE_FILES_MAX_SHARE: u16 = 2;
/// Rows a table needs to show anything: its header and one row.
const MIN_TABLE_ROWS: u16 = 2;

/// What the two-table layout keeps of itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Sections {
    footer: bool,
    titles: bool,
    secure_files: bool,
    artifacts: bool,
}

#[derive(Clone, Copy)]
enum SectionRule {
    DropFooter,
    HideUnfocusedTable,
    DropTitles,
}

const SECTION_RULES: &[SectionRule] = &[
    SectionRule::DropFooter,
    SectionRule::HideUnfocusedTable,
    SectionRule::DropTitles,
];

impl Sections {
    fn tables(self) -> u16 {
        u16::from(self.secure_files) + u16::from(self.artifacts)
    }

    /// Rows left for the tables once the titles and the footer are drawn.
    fn table_rows(self, height: u16) -> u16 {
        height
            .saturating_sub(self.tables() * u16::from(self.titles))
            .saturating_sub(u16::from(self.footer))
    }
}

/// The parts of the two-table layout that fit in `height` rows, each shown
/// table keeping `MIN_TABLE_ROWS`. The focused table is never given up.
fn plan_sections(height: u16, focus: FilesSection) -> Sections {
    compact(
        Sections {
            footer: true,
            titles: true,
            secure_files: true,
            artifacts: true,
        },
        SECTION_RULES,
        |sections| sections.table_rows(height) >= sections.tables() * MIN_TABLE_ROWS,
        |sections, rule| match rule {
            SectionRule::DropFooter => Sections {
                footer: false,
                ..sections
            },
            SectionRule::HideUnfocusedTable => Sections {
                secure_files: focus == FilesSection::SecureFiles,
                artifacts: focus == FilesSection::Artifacts,
                ..sections
            },
            SectionRule::DropTitles => Sections {
                titles: false,
                ..sections
            },
        },
    )
}

pub(crate) fn render_tab_files(
    f: &mut Frame,
    ctx: &RenderCtx<'_>,
    app: &mut App,
    content_area: Rect,
    detail_rect: Rect,
    main_block: Block<'_>,
) {
    let theme = &ctx.theme;
    let icons = ctx.icons;
    app.files.layout = FilesLayout::default();
    if !Tab::Files.is_listable_with(app.capabilities()) {
        let [list, preview] = group_scope_unavailable(app, theme, icons, "Files", main_block);
        f.render_widget(list, content_area);
        f.render_widget(preview, detail_rect);
        return;
    }
    if !app.files.has_rows() && app.tab_fetches.is_loading(Tab::Files) {
        f.render_widget(
            Paragraph::new(format!("\n\n {} Loading files...", icons.label_loading))
                .alignment(Alignment::Center)
                .block(main_block)
                .style(Style::default().fg(theme.text_muted)),
            content_area,
        );
        return;
    }
    let inner = main_block.inner(content_area);
    f.render_widget(main_block, content_area);
    let has_secure_files = app.capabilities().contains(Capabilities::SECURE_FILES);
    if has_secure_files {
        let sections = plan_sections(inner.height, app.files.focus);
        let secure_rows = u16::try_from(app.files.secure_files.view_rows().count())
            .unwrap_or(u16::MAX)
            .saturating_add(1)
            .max(MIN_TABLE_ROWS);
        let secure_height = secure_rows
            .min((inner.height / SECURE_FILES_MAX_SHARE).max(MIN_TABLE_ROWS))
            .min(
                sections
                    .table_rows(inner.height)
                    .saturating_sub(MIN_TABLE_ROWS),
            );
        let title_rows = u16::from(sections.titles);
        let shown = |is_shown: bool, constraint: Constraint| {
            if is_shown {
                constraint
            } else {
                Constraint::Length(0)
            }
        };
        let secure_table_rows = if sections.artifacts {
            Constraint::Length(secure_height)
        } else {
            Constraint::Fill(1)
        };
        let [
            secure_title,
            secure_table,
            artifacts_title,
            artifacts_table,
            footer,
        ] = Layout::vertical([
            shown(sections.secure_files, Constraint::Length(title_rows)),
            shown(sections.secure_files, secure_table_rows),
            shown(sections.artifacts, Constraint::Length(title_rows)),
            shown(sections.artifacts, Constraint::Fill(1)),
            shown(sections.footer, Constraint::Length(1)),
        ])
        .areas(inner);
        if sections.secure_files {
            app.files.layout.secure_files = secure_table;
            render_secure_files(f, ctx, app, secure_title, secure_table);
        }
        if sections.artifacts {
            app.files.layout.artifacts = artifacts_table;
            render_artifacts(f, ctx, app, artifacts_title, artifacts_table);
        }
        if sections.footer {
            render_footer(f, ctx, app, footer);
        }
    } else {
        let [artifacts_title, artifacts_table, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Fill(1),
            Constraint::Length(1),
        ])
        .areas(inner);
        app.files.layout.artifacts = artifacts_table;
        render_artifacts(f, ctx, app, artifacts_title, artifacts_table);
        render_footer(f, ctx, app, footer);
    }
    let keys = &app.config.keybindings;
    let doc = match app.files.focus {
        FilesSection::SecureFiles => app
            .files
            .secure_files
            .cursor_row()
            .map(|row| crate::entity_editor::build_secure_file_document(&row.file, keys)),
        FilesSection::Artifacts => app.files.artifacts.cursor_row().map(|row| {
            crate::entity_editor::build_artifact_document(
                &row.artifact,
                app.files.pipeline.as_ref(),
                keys,
                ctx.kind.is_github(),
            )
        }),
    };
    render_list_preview(f, ctx, app, detail_rect, doc, &icons.label_files);
}

fn section_title<'a>(ctx: &RenderCtx<'_>, title: &'a str) -> Span<'a> {
    Span::styled(
        title,
        Style::default()
            .fg(ctx.theme.blue)
            .add_modifier(Modifier::BOLD),
    )
}

fn muted(ctx: &RenderCtx<'_>, text: impl Into<String>) -> Span<'static> {
    Span::styled(text.into(), Style::default().fg(ctx.theme.text_muted))
}

fn render_secure_files(
    f: &mut Frame,
    ctx: &RenderCtx<'_>,
    app: &mut App,
    title_area: Rect,
    table_area: Rect,
) {
    let count = app.files.secure_files.items().len();
    f.render_widget(
        Paragraph::new(Line::from(vec![
            section_title(ctx, "Secure files"),
            muted(
                ctx,
                format!(" {count} \u{b7} project-level, injected into CI jobs"),
            ),
        ])),
        title_area,
    );
    if app.files.secure_files.view_rows().next().is_none() {
        let text = match (&app.files.secure_files_error, count) {
            (Some(error), 0) => error.clone(),
            (None, 0) => "No secure files".to_string(),
            _ => "No secure file matches the filter".to_string(),
        };
        render_note(
            f,
            ctx,
            text,
            app.files.secure_files_error.is_some() && count == 0,
            table_area,
        );
        return;
    }
    app.files.secure_files.render(
        f,
        table_area,
        TableContext {
            kind: ctx.kind,
            block: Block::default(),
            header_style: ctx.header_style(),
            highlight_style: ctx.highlight_style(),
            theme: &ctx.theme,
            icons: ctx.icons,
            query: &app.search_query,
            is_checked: None,
            cursor: section_cursor(app, FilesSection::SecureFiles),
            extra: (),
        },
    );
}

fn render_artifacts(
    f: &mut Frame,
    ctx: &RenderCtx<'_>,
    app: &mut App,
    title_area: Rect,
    table_area: Rect,
) {
    let mut title = vec![section_title(ctx, "Artifacts")];
    match &app.files.pipeline {
        Some(pipeline) => {
            let mut detail = format!(" \u{b7} pipeline #{}", pipeline.id);
            if !pipeline.ref_name.is_empty() {
                detail.push_str(&format!(
                    " \u{b7} {}",
                    sanitize_untrusted(&crate::utils::format::format_ref(&pipeline.ref_name))
                ));
            }
            if let Some(created_at) = &pipeline.created_at {
                detail.push_str(&format!(" \u{b7} {}", time_ago(created_at)));
            }
            title.push(muted(ctx, detail));
        }
        None => title.push(muted(ctx, " \u{b7} no pipeline")),
    }
    title.push(muted(ctx, " \u{b7} "));
    title.push(Span::styled(
        app.config.keybindings.display(Action::FilesPickPipeline),
        Style::default().fg(ctx.theme.key_hint),
    ));
    title.push(muted(ctx, " pick pipeline"));
    f.render_widget(Paragraph::new(Line::from(title)), title_area);
    if app.files.artifacts.view_rows().next().is_none() {
        let count = app.files.artifacts.items().len();
        let failed = app.files.artifacts_error.is_some() && count == 0;
        let text = match (&app.files.artifacts_error, count, &app.files.pipeline) {
            (Some(error), 0, _) => error.clone(),
            (None, 0, None) => "No pipeline found for the current branch".to_string(),
            (None, 0, Some(_)) => "This pipeline has no artifacts".to_string(),
            _ => "No artifact matches the filter".to_string(),
        };
        render_note(f, ctx, text, failed, table_area);
        return;
    }
    app.files.artifacts.render(
        f,
        table_area,
        TableContext {
            kind: ctx.kind,
            block: Block::default(),
            header_style: ctx.header_style(),
            highlight_style: ctx.highlight_style(),
            theme: &ctx.theme,
            icons: ctx.icons,
            query: &app.search_query,
            is_checked: None,
            cursor: section_cursor(app, FilesSection::Artifacts),
            extra: (),
        },
    );
}

fn section_cursor(app: &App, section: FilesSection) -> Cursor {
    if app.files.focus == section {
        Cursor::Shown
    } else {
        Cursor::Hidden
    }
}

/// A line in place of a table that has no rows: red when it is a failure.
fn render_note(f: &mut Frame, ctx: &RenderCtx<'_>, text: String, is_failure: bool, area: Rect) {
    let color = if is_failure {
        ctx.theme.red
    } else {
        ctx.theme.text_muted
    };
    f.render_widget(
        Paragraph::new(format!(" {}", sanitize_untrusted(&text))).style(Style::default().fg(color)),
        area,
    );
}

/// The running download, then each key with what it does.
fn render_footer(f: &mut Frame, ctx: &RenderCtx<'_>, app: &App, area: Rect) {
    let mut spans: Vec<Span<'static>> = Vec::new();
    if let Some(name) = app.files.downloads.running_name() {
        spans.push(Span::styled(
            format!("{} {}", ctx.icons.label_download, sanitize_untrusted(name)),
            Style::default().fg(ctx.theme.text_normal),
        ));
        let queued = app.files.downloads.queued_count();
        if queued > 0 {
            spans.push(muted(ctx, format!(" +{queued} queued")));
        }
        spans.push(Span::raw("   "));
    }
    let hints = [
        (Action::FilesDownload, "download"),
        (Action::FilesKeepArtifact, "keep"),
        (Action::FilesPickPipeline, "pipeline"),
        (Action::FilesSwitchSection, "section"),
    ];
    for (action, label) in hints {
        if !action.spec().support.includes(ctx.kind) || !app.offers(action) {
            continue;
        }
        spans.push(Span::styled(
            app.config.keybindings.display(action),
            Style::default().fg(ctx.theme.key_hint),
        ));
        spans.push(muted(ctx, format!(" {label}   ")));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

#[cfg(test)]
mod tests {
    use super::*;

    const EVERYTHING: Sections = Sections {
        footer: true,
        titles: true,
        secure_files: true,
        artifacts: true,
    };

    #[test]
    fn a_tall_pane_keeps_the_whole_layout() {
        assert_eq!(plan_sections(30, FilesSection::Artifacts), EVERYTHING);
    }

    #[test]
    fn the_smallest_left_nav_pane_drops_only_the_footer() {
        assert_eq!(
            plan_sections(6, FilesSection::Artifacts),
            Sections {
                footer: false,
                ..EVERYTHING
            }
        );
    }

    #[test]
    fn a_pane_too_short_for_both_tables_keeps_the_focused_one_with_its_title() {
        let artifacts_only = Sections {
            footer: false,
            secure_files: false,
            ..EVERYTHING
        };
        assert_eq!(plan_sections(5, FilesSection::Artifacts), artifacts_only);
        assert_eq!(
            plan_sections(5, FilesSection::SecureFiles),
            Sections {
                secure_files: true,
                artifacts: false,
                ..artifacts_only
            }
        );
    }

    #[test]
    fn the_last_rows_go_to_the_focused_table_without_its_title() {
        assert_eq!(
            plan_sections(2, FilesSection::Artifacts),
            Sections {
                footer: false,
                titles: false,
                secure_files: false,
                artifacts: true,
            }
        );
    }
}

use crate::app::{App, EntityDocument, InspectorContent};
use crate::command_log::StatusFilter;
use crate::tab::Tab;
use crate::ui::list_tab::TableContext;
use crate::ui::list_tab::issues::IssueCells;
use crate::ui::list_tab::milestones::MilestoneCells;
use crate::ui::list_tab::mrs::MrCells;
use crate::ui::list_tab::pipelines::PipelineCells;
use crate::ui::render_ctx::RenderCtx;
use crate::utils::format::{sanitize_untrusted, time_ago};
use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Cell, Paragraph, Row, Table},
};

/// Resolve `app.detail_scroll` against the pane's `max`, which only the
/// render pass knows: honour a pending jump to the bottom, otherwise cap the
/// scroll so a held-down scroll key can't push the preview content past its
/// last line.
///
/// The jump flag is consumed here, in the frame that reads it — left standing
/// it would send the next pane the user opens to its bottom as well.
fn settle_detail_scroll(app: &mut App, max: u16) {
    if app.detail_scroll_to_bottom {
        app.detail_scroll = max;
        app.detail_scroll_to_bottom = false;
    } else {
        app.detail_scroll = app.detail_scroll.min(max);
    }
}

/// Draw `doc` read-only in a list tab's preview pane, or a placeholder when
/// no row is selected.
fn render_list_preview(
    f: &mut Frame,
    ctx: &RenderCtx<'_>,
    app: &mut App,
    detail_rect: Rect,
    doc: Option<crate::app::EntityDocument>,
    title_icon: &str,
) {
    let theme = &ctx.theme;
    let Some(doc) = doc else {
        f.render_widget(
            Paragraph::new("Select an item to view preview...")
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .title(format!(" {title_icon} Preview "))
                        .title_style(
                            Style::default()
                                .fg(theme.text_muted)
                                .add_modifier(Modifier::BOLD),
                        )
                        .border_style(Style::default().fg(theme.border)),
                )
                .style(Style::default().fg(theme.text_muted)),
            detail_rect,
        );
        return;
    };
    let max_detail_scroll = super::inspector::render_entity_inspector(
        f,
        ctx,
        &doc,
        detail_rect,
        super::inspector::InspectorMode::ReadOnly {
            scroll: app.detail_scroll,
            title_suffix: "",
        },
        &app.label_colors,
    );
    settle_detail_scroll(app, max_detail_scroll);
}

/// The list and preview placeholders for a repository-only tab opened in
/// group scope. Names the configured switch-repo key, since that is how the
/// user gets out.
fn group_scope_unavailable<'a>(
    app: &App,
    theme: &crate::config::Theme,
    icons: &crate::config::Icons,
    tab_name: &str,
    main_block: Block<'a>,
) -> [Paragraph<'a>; 2] {
    let list = Paragraph::new(format!(
        "\n\n {} {} tab is not available in group scope ({}).\n Press `{}` to switch to a repository scope, or `Esc` to return.",
        icons.label_details,
        tab_name,
        app.scope.as_str(),
        app.config.keybindings.display(crate::keymap::Action::GlobalSwitchRepo),
    ))
    .alignment(Alignment::Center)
    .block(main_block)
    .style(Style::default().fg(theme.text_muted));
    let preview = Paragraph::new("Select a repository scope to view details...")
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(format!(" {} Preview ", icons.label_details))
                .border_style(Style::default().fg(theme.border)),
        )
        .style(Style::default().fg(theme.text_muted));
    [list, preview]
}

pub(crate) fn render_tab_issues(
    f: &mut Frame,
    ctx: &RenderCtx<'_>,
    app: &mut App,
    content_area: Rect,
    detail_rect: Rect,
    main_block: Block<'_>,
) {
    let header_style = ctx.header_style();
    let theme = &ctx.theme;
    if super::render_edit_menu_if_active(f, ctx, app, detail_rect) {
        return;
    }
    let icons = ctx.icons;
    if app.issues.items().is_empty() && app.tab_fetches.is_loading(app.active_tab) {
        f.render_widget(
            Paragraph::new(format!("\n\n {} Loading issues...", icons.label_loading))
                .alignment(Alignment::Center)
                .block(main_block.clone())
                .style(Style::default().fg(theme.text_muted)),
            content_area,
        );
        f.render_widget(
            Paragraph::new("Select an item to view preview...")
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .title(format!(" {} Preview ", icons.label_details))
                        .border_style(Style::default().fg(theme.border)),
                )
                .style(Style::default().fg(theme.text_muted)),
            detail_rect,
        );
    } else {
        // On the Dashboard the table previews the selected queue row, with no
        // issue highlighted until `Enter` opens the queue.
        let show_cursor = app.active_tab != Tab::Dashboard;
        app.issues.render(
            f,
            content_area,
            TableContext {
                kind: ctx.kind,
                block: main_block,
                header_style,
                highlight_style: ctx.highlight_style(),
                theme,
                icons,
                query: &app.search_query,
                is_checked: Some(&|issue| {
                    app.selected_issues
                        .contains(&(issue.project_path.clone(), issue.iid))
                }),
                show_cursor,
                extra: IssueCells {
                    label_colors: &app.label_colors,
                    fetching_related_mrs: &app.fetching_related_mrs,
                    mrs: app.mrs.items(),
                },
            },
        );
        let doc = app
            .issues
            .cursor_row()
            .filter(|_| show_cursor)
            .map(|issue| {
                crate::entity_editor::build_issue_document(
                    issue,
                    ctx.kind.is_github(),
                    app.fetching_related_mrs.contains(&issue.iid),
                )
            });
        render_list_preview(f, ctx, app, detail_rect, doc, &icons.label_details);
    }
}
pub(crate) fn render_tab_merge_requests(
    f: &mut Frame,
    ctx: &RenderCtx<'_>,
    app: &mut App,
    content_area: Rect,
    detail_rect: Rect,
    main_block: Block<'_>,
) {
    let header_style = ctx.header_style();
    let theme = &ctx.theme;
    if super::render_edit_menu_if_active(f, ctx, app, detail_rect) {
        return;
    }
    let icons = ctx.icons;
    if app.mrs.items().is_empty() && app.tab_fetches.is_loading(app.active_tab) {
        f.render_widget(
            Paragraph::new(format!(
                "\n\n {} Loading {}...",
                icons.label_loading,
                ctx.kind.term("mr_plural").to_lowercase()
            ))
            .alignment(Alignment::Center)
            .block(main_block.clone())
            .style(Style::default().fg(theme.text_muted)),
            content_area,
        );
        f.render_widget(
            Paragraph::new("Select an item to view preview...")
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .title(format!(" {} Preview ", icons.label_details))
                        .border_style(Style::default().fg(theme.border)),
                )
                .style(Style::default().fg(theme.text_muted)),
            detail_rect,
        );
    } else {
        // On the Dashboard the table previews the selected queue row, with no
        // MR/PR highlighted until `Enter` opens the queue.
        let show_cursor = app.active_tab != Tab::Dashboard;
        app.mrs.render(
            f,
            content_area,
            TableContext {
                kind: ctx.kind,
                block: main_block,
                header_style,
                highlight_style: ctx.highlight_style(),
                theme,
                icons,
                query: &app.search_query,
                is_checked: Some(&|mr| {
                    app.selected_mrs
                        .contains(&(mr.project_path.clone(), mr.iid))
                }),
                show_cursor,
                extra: MrCells {
                    label_colors: &app.label_colors,
                    pipeline_jobs: &app.pipeline_jobs,
                    fetching_related_issues: &app.fetching_mr_related_issues,
                    issues: app.issues.items(),
                },
            },
        );
        let doc = app.mrs.cursor_row().filter(|_| show_cursor).map(|mr| {
            let is_github = ctx.kind.is_github();
            let unresolved_threads = if is_github {
                None
            } else if app.diff_view().map(|d| d.mr_iid) == Some(mr.iid) {
                Some(
                    app.current_comments
                        .iter()
                        .filter(|c| c.resolvable.unwrap_or(false) && !c.resolved.unwrap_or(false))
                        .count(),
                )
            } else {
                None
            };
            crate::entity_editor::build_mr_document(
                mr,
                is_github,
                unresolved_threads,
                app.fetching_mr_related_issues.contains(&mr.iid),
                ctx.icons,
            )
        });
        render_list_preview(f, ctx, app, detail_rect, doc, &icons.label_details);
    }
}
pub(crate) fn render_tab_pipelines(
    f: &mut Frame,
    ctx: &RenderCtx<'_>,
    app: &mut App,
    content_area: Rect,
    detail_rect: Rect,
    main_block: Block<'_>,
) {
    let header_style = ctx.header_style();
    let theme = &ctx.theme;
    if super::render_edit_menu_if_active(f, ctx, app, detail_rect) {
        return;
    }
    let icons = ctx.icons;
    let is_github = ctx.kind.is_github();
    if !Tab::Pipelines.is_listable_with(app.capabilities()) {
        let [list, preview] = group_scope_unavailable(app, theme, icons, "Pipelines", main_block);
        f.render_widget(list, content_area);
        f.render_widget(preview, detail_rect);
        return;
    }
    if app.pipeline_descent.on_screen().items().is_empty()
        && app.tab_fetches.is_loading(app.active_tab)
    {
        f.render_widget(
            Paragraph::new(if is_github {
                format!("\n\n {} Loading actions...", icons.label_loading)
            } else {
                format!("\n\n {} Loading pipelines...", icons.label_loading)
            })
            .alignment(Alignment::Center)
            .block(main_block.clone())
            .style(Style::default().fg(theme.text_muted)),
            content_area,
        );
        f.render_widget(
            Paragraph::new(if is_github {
                "Select an action to view details..."
            } else {
                "Select a pipeline to view details..."
            })
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(format!(" {} Preview ", icons.label_details))
                    .border_style(Style::default().fg(theme.border)),
            )
            .style(Style::default().fg(theme.text_muted)),
            detail_rect,
        );
    } else {
        // Triggers that have not spawned a pipeline are drawn under the
        // view. They never enter the list, so nothing keyed by pipeline id
        // can see them and the cursor cannot land on them.
        let pending_rows: Vec<crate::domain::pipelines::Pipeline> = app
            .pipeline_descent
            .pending()
            .iter()
            .map(|trigger| crate::domain::pipelines::Pipeline {
                id: 0,
                status: trigger.status.clone(),
                r#ref: String::new(),
                updated_at: String::new(),
                name: trigger.name.clone(),
                display_title: String::new(),
                event: String::new(),
                head_sha: String::new(),
                actor_login: String::new(),
                duration_seconds: None,
                created_at: None,
                source: Some("parent_pipeline".to_string()),
                project_path: String::new(),
                web_url: None,
                commit: None,
            })
            .collect();
        app.pipeline_descent
            .on_screen_mut()
            .render_with_trailing_rows(
                f,
                content_area,
                TableContext {
                    kind: ctx.kind,
                    block: main_block,
                    header_style,
                    highlight_style: ctx.highlight_style(),
                    theme,
                    icons,
                    query: &app.search_query,
                    is_checked: Some(&|p| app.selected_pipelines.contains(&p.id())),
                    show_cursor: true,
                    extra: PipelineCells {
                        pipeline_jobs: &app.pipeline_jobs,
                        watches: &app.pipeline_watches,
                    },
                },
                &pending_rows,
            );
        let doc = app.pipeline_descent.on_screen().cursor_row().map(|p| {
            let jobs = app.pipeline_jobs.get(p.id()).unwrap_or_default();
            let mut doc = crate::entity_editor::build_pipeline_document(p, jobs, is_github);
            if app.pipeline_jobs.has_failed(p.id()) {
                doc.fields.push(crate::app::Field::read_only_toned(
                    "Jobs",
                    "could not be loaded".to_string(),
                    crate::app::FieldTone::Red,
                ));
            }
            doc
        });
        render_list_preview(f, ctx, app, detail_rect, doc, &icons.label_details);
    }
}
pub(crate) fn render_tab_jobs(
    f: &mut Frame,
    ctx: &RenderCtx<'_>,
    app: &mut App,
    content_area: Rect,
    detail_rect: Rect,
    main_block: Block<'_>,
) {
    let header_style = ctx.header_style();
    let theme = &ctx.theme;
    let icons = ctx.icons;
    if app.jobs.items().is_empty() && app.tab_fetches.is_loading(app.active_tab) {
        f.render_widget(
            Paragraph::new(format!("\n\n {} Loading jobs...", icons.label_loading))
                .alignment(Alignment::Center)
                .block(main_block.clone())
                .style(Style::default().fg(theme.text_muted)),
            content_area,
        );
        f.render_widget(
            Paragraph::new("Select a job to view preview...")
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .title(format!(" {} Preview ", icons.label_details))
                        .border_style(Style::default().fg(theme.border)),
                )
                .style(Style::default().fg(theme.text_muted)),
            detail_rect,
        );
    } else if !app.jobs.items().is_empty() {
        let kind = ctx.kind;
        let jobs_title = Tab::Jobs.title(kind, ctx.icons);
        app.jobs.render(
            f,
            content_area,
            TableContext {
                kind: ctx.kind,
                block: main_block.clone().title(format!(" {jobs_title} ")),
                header_style,
                highlight_style: ctx.highlight_style(),
                theme,
                icons,
                query: &app.search_query,
                is_checked: Some(&|job| app.selected_jobs.contains(&job.id())),
                show_cursor: true,
                extra: (),
            },
        );

        let shows_trace = app.job_trace_loading || app.job_trace.is_some();
        let selected_job = app.jobs.cursor_row();
        if shows_trace {
            let header = selected_job.map(|job| {
                crate::entity_editor::build_job_document(job, InspectorContent::Empty(""))
            });
            let trace_rect = match header {
                Some(header) => {
                    let header_height = u16::try_from(super::inspector::read_only_fields_height(
                        ctx,
                        &header,
                        detail_rect.width,
                        &app.label_colors,
                    ))
                    .unwrap_or(u16::MAX)
                    .min(detail_rect.height / 2);
                    let [header_rect, trace_rect] =
                        Layout::vertical([Constraint::Length(header_height), Constraint::Fill(1)])
                            .areas(detail_rect);
                    super::inspector::render_entity_inspector(
                        f,
                        ctx,
                        &header,
                        header_rect,
                        super::inspector::InspectorMode::ReadOnly {
                            scroll: 0,
                            title_suffix: "",
                        },
                        &app.label_colors,
                    );
                    trace_rect
                }
                None => detail_rect,
            };
            if app.job_trace_loading {
                f.render_widget(
                    Paragraph::new("\n\n  Loading job trace... (Press Esc to cancel)")
                        .alignment(Alignment::Center)
                        .block(job_trace_block("", theme))
                        .style(Style::default().fg(theme.text_muted)),
                    trace_rect,
                );
            } else {
                render_job_trace(f, app, trace_rect, theme);
            }
        } else {
            let summary = InspectorContent::Custom(job_summary_lines(ctx, app.jobs.items()));
            let document = match selected_job {
                Some(job) => crate::entity_editor::build_job_document(job, summary),
                None => EntityDocument {
                    title: String::new(),
                    fields: Vec::new(),
                    content: summary,
                },
            };
            let max_detail_scroll = super::inspector::render_entity_inspector(
                f,
                ctx,
                &document,
                detail_rect,
                super::inspector::InspectorMode::ReadOnly {
                    scroll: app.detail_scroll,
                    title_suffix: "",
                },
                &app.label_colors,
            );
            settle_detail_scroll(app, max_detail_scroll);
        }
    } else {
        f.render_widget(Paragraph::new("\n\n No jobs loaded.\n Press 'p' to manually enter a pipeline ID to fetch jobs for,\n or view a pipeline in Pipelines tab and press Enter.").alignment(Alignment::Center).block(main_block).style(Style::default().fg(theme.text_muted)), content_area);
        f.render_widget(
            Paragraph::new("Select a job to view preview...")
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .title(format!(" {} Preview ", icons.label_details))
                        .border_style(Style::default().fg(theme.border)),
                )
                .style(Style::default().fg(theme.text_muted)),
            detail_rect,
        );
    }
}

fn job_trace_block(title_suffix: &str, theme: &crate::config::Theme) -> Block<'static> {
    Block::default()
        .borders(Borders::ALL)
        .title(format!(" Trace{title_suffix} "))
        .title_style(
            Style::default()
                .fg(theme.text_muted)
                .add_modifier(Modifier::BOLD),
        )
        .border_style(Style::default().fg(theme.border))
}

/// Draws the shown job log in `area`, scrolled to `app.detail_scroll` or to
/// the line a jump asked for.
fn render_job_trace(f: &mut Frame, app: &mut App, area: Rect, theme: &crate::config::Theme) {
    let width = area.width.saturating_sub(2) as usize;
    let height = area.height.saturating_sub(2) as usize;
    let wrap_width = app.job_trace_wrap.then_some(width);
    let Some(view) = app.job_trace.as_mut() else {
        return;
    };
    let total_lines = view.rows(theme, wrap_width);
    let is_truncated = view.trace().is_truncated();
    if let Some(line) = app.job_trace_scroll_to_line.take() {
        let row = view.jump_to_line(theme, wrap_width, line);
        app.detail_scroll = u16::try_from(row).unwrap_or(u16::MAX);
    }

    let max_scroll = u16::try_from(total_lines.saturating_sub(height)).unwrap_or(u16::MAX);
    settle_detail_scroll(app, max_scroll);

    let mut title_suffix = String::new();
    if total_lines > height {
        let percent = (app.detail_scroll as usize * 100) / max_scroll.max(1) as usize;
        title_suffix.push_str(&format!(" [j/k | {}%] ", percent.min(100)));
    }
    if is_truncated {
        title_suffix.push_str(&format!(
            " [TRUNCATED: first {} MiB]",
            crate::domain::job_trace::JOB_TRACE_MAX_BYTES / (1024 * 1024)
        ));
    }
    if !app.job_trace_search_query.is_empty() {
        title_suffix.push_str(&format!(" [Search: {}]", app.job_trace_search_query));
    }
    if app.job_trace_follow {
        title_suffix.push_str(" [FOLLOW]");
    }

    let scroll = usize::from(app.detail_scroll);
    let Some(view) = app.job_trace.as_mut() else {
        return;
    };
    let (visible_lines, rows_above) = view.visible_lines(theme, wrap_width, scroll, height);
    let mut paragraph = Paragraph::new(visible_lines)
        .block(job_trace_block(&title_suffix, theme))
        .scroll((u16::try_from(rows_above).unwrap_or(u16::MAX), 0));
    if app.job_trace_wrap {
        paragraph = paragraph.wrap(ratatui::widgets::Wrap { trim: false });
    }
    f.render_widget(paragraph, area);
}

/// Per-stage success rates on GitLab, per-job statuses on GitHub, whose jobs
/// have no stages.
fn job_summary_lines(
    ctx: &RenderCtx<'_>,
    jobs: &[crate::domain::pipelines::Job],
) -> Vec<Line<'static>> {
    let theme = &ctx.theme;
    let is_github = ctx.kind.is_github();
    let heading = if is_github {
        "Jobs Status:"
    } else {
        "Stages Success Rate:"
    };
    let mut lines = vec![
        Line::from(Span::styled(
            heading,
            Style::default()
                .fg(theme.header_fg)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
    ];
    if is_github {
        super::helpers::append_job_summaries(&mut lines, jobs, &ctx.theme);
    } else {
        super::helpers::append_stage_summaries(ctx, &mut lines, jobs);
    }
    lines
}

pub(crate) fn render_tab_runners(
    f: &mut Frame,
    ctx: &RenderCtx<'_>,
    app: &mut App,
    content_area: Rect,
    detail_rect: Rect,
    main_block: Block<'_>,
) {
    let header_style = ctx.header_style();
    let theme = &ctx.theme;
    let icons = ctx.icons;
    if !Tab::Runners.is_listable_with(app.capabilities()) {
        let [list, preview] = group_scope_unavailable(app, theme, icons, "Runners", main_block);
        f.render_widget(list, content_area);
        f.render_widget(preview, detail_rect);
        return;
    }
    if app.runners.items().is_empty() && app.tab_fetches.is_loading(app.active_tab) {
        f.render_widget(
            Paragraph::new(format!("\n\n {} Loading runners...", icons.label_loading))
                .alignment(Alignment::Center)
                .block(main_block.clone())
                .style(Style::default().fg(theme.text_muted)),
            content_area,
        );
        f.render_widget(
            Paragraph::new("Select a runner to view details...")
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .title(format!(" {} Preview ", icons.label_details))
                        .border_style(Style::default().fg(theme.border)),
                )
                .style(Style::default().fg(theme.text_muted)),
            detail_rect,
        );
    } else {
        app.runners.render(
            f,
            content_area,
            TableContext {
                kind: ctx.kind,
                block: main_block,
                header_style,
                highlight_style: ctx.highlight_style(),
                theme,
                icons,
                query: &app.search_query,
                is_checked: None,
                show_cursor: true,
                extra: (),
            },
        );
        let doc = app
            .runners
            .cursor_row()
            .map(crate::entity_editor::build_runner_document);
        render_list_preview(f, ctx, app, detail_rect, doc, &icons.label_details);
    }
}
pub(crate) fn render_tab_releases(
    f: &mut Frame,
    ctx: &RenderCtx<'_>,
    app: &mut App,
    content_area: Rect,
    detail_rect: Rect,
    main_block: Block<'_>,
) {
    let header_style = ctx.header_style();
    let theme = &ctx.theme;
    if super::render_edit_menu_if_active(f, ctx, app, detail_rect) {
        return;
    }
    let icons = ctx.icons;
    if !Tab::Releases.is_listable_with(app.capabilities()) {
        let [list, preview] = group_scope_unavailable(app, theme, icons, "Releases", main_block);
        f.render_widget(list, content_area);
        f.render_widget(preview, detail_rect);
        return;
    }
    if app.releases.items().is_empty() && app.tab_fetches.is_loading(app.active_tab) {
        f.render_widget(
            Paragraph::new(format!("\n\n {} Loading releases...", icons.label_loading))
                .alignment(Alignment::Center)
                .block(main_block.clone())
                .style(Style::default().fg(theme.text_muted)),
            content_area,
        );
        f.render_widget(
            Paragraph::new("Select a release to view details...")
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .title(format!(" {} Preview ", icons.label_details))
                        .border_style(Style::default().fg(theme.border)),
                )
                .style(Style::default().fg(theme.text_muted)),
            detail_rect,
        );
    } else {
        app.releases.render(
            f,
            content_area,
            TableContext {
                kind: ctx.kind,
                block: main_block,
                header_style,
                highlight_style: ctx.highlight_style(),
                theme,
                icons,
                query: &app.search_query,
                is_checked: None,
                show_cursor: true,
                extra: (),
            },
        );
        let doc = app
            .releases
            .cursor_row()
            .map(crate::entity_editor::build_release_document);
        render_list_preview(f, ctx, app, detail_rect, doc, &icons.label_details);
    }
}
pub(crate) fn render_tab_todos(
    f: &mut Frame,
    ctx: &RenderCtx<'_>,
    app: &mut App,
    content_area: Rect,
    detail_rect: Rect,
    main_block: Block<'_>,
) {
    let header_style = ctx.header_style();
    let theme = &ctx.theme;
    let icons = ctx.icons;
    if app.todos.items().is_empty() {
        let entity_label = if ctx.kind.is_github() {
            "notifications"
        } else {
            "todos"
        };
        if app.tab_fetches.is_loading(app.active_tab) {
            f.render_widget(
                Paragraph::new(format!(
                    "\n\n {} Loading {}...",
                    icons.label_loading, entity_label
                ))
                .alignment(Alignment::Center)
                .block(main_block.clone())
                .style(Style::default().fg(theme.text_muted)),
                content_area,
            );
        } else {
            f.render_widget(
                Paragraph::new(format!("\n\n {} No {}", icons.label_details, entity_label))
                    .alignment(Alignment::Center)
                    .block(main_block.clone())
                    .style(Style::default().fg(theme.text_muted)),
                content_area,
            );
        }
        f.render_widget(
            Paragraph::new("Select a todo...")
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .title(format!(" {} Preview ", icons.label_details))
                        .border_style(Style::default().fg(theme.border)),
                )
                .style(Style::default().fg(theme.text_muted)),
            detail_rect,
        );
    } else {
        let kind = ctx.kind;
        app.todos.render(
            f,
            content_area,
            TableContext {
                kind,
                block: main_block,
                header_style,
                highlight_style: ctx.highlight_style(),
                theme,
                icons,
                query: &app.search_query,
                is_checked: Some(&|todo| app.selected_todos.contains(&todo.id)),
                show_cursor: true,
                extra: (),
            },
        );

        let preview_block = Block::default()
            .borders(Borders::ALL)
            .title(format!(" {} Preview ", icons.label_details))
            .title_style(
                Style::default()
                    .fg(theme.text_muted)
                    .add_modifier(Modifier::BOLD),
            )
            .border_style(Style::default().fg(theme.border));
        if let Some(n) = app.todos.cursor_row() {
            let doc = crate::entity_editor::build_todo_document(
                n,
                kind,
                app.failed_todo_details.get(&n.id).map(String::as_str),
            );
            let max_detail_scroll = super::inspector::render_entity_inspector(
                f,
                ctx,
                &doc,
                detail_rect,
                super::inspector::InspectorMode::ReadOnly {
                    scroll: app.detail_scroll,
                    title_suffix: "",
                },
                &app.label_colors,
            );
            settle_detail_scroll(app, max_detail_scroll);
        } else {
            f.render_widget(
                Paragraph::new("Select an item to view preview...")
                    .block(preview_block)
                    .style(Style::default().fg(theme.text_muted)),
                detail_rect,
            );
        }
    }
}
const MILESTONE_CARD_HEIGHT: u16 = 10;

fn capitalize_first(mut s: String) -> String {
    if let Some(first) = s.get_mut(0..1) {
        first.make_ascii_uppercase();
    }
    s
}

fn milestone_issue_stat_label(
    stat: crate::app::MilestoneIssueStat,
    now: crate::domain::dashboard::Now,
) -> String {
    use crate::app::MilestoneIssueStat;
    match stat {
        MilestoneIssueStat::Open => "open".to_string(),
        MilestoneIssueStat::Closed => "closed".to_string(),
        MilestoneIssueStat::Overdue => "overdue".to_string(),
        MilestoneIssueStat::DueSoon => {
            format!(
                "due within {} days",
                crate::domain::dashboard::DUE_SOON_DAYS
            )
        }
        MilestoneIssueStat::Idle => format!("idle {}+ days", now.idle.issues),
        MilestoneIssueStat::Unassigned => "unassigned".to_string(),
    }
}

fn milestone_mr_stat_label(
    queue: crate::domain::dashboard::MrQueue,
    now: crate::domain::dashboard::Now,
) -> String {
    use crate::domain::dashboard::MrQueue;
    match queue {
        MrQueue::Open => "open".to_string(),
        MrQueue::AwaitingReview => "waiting for review".to_string(),
        MrQueue::ChangesRequested => "changes requested".to_string(),
        MrQueue::ReadyToMerge => "ready to merge".to_string(),
        MrQueue::Blocked => "blocked / conflict".to_string(),
        MrQueue::Idle => format!("idle {}+ days", now.idle.mrs),
        MrQueue::Drafts => "drafts".to_string(),
    }
}

#[allow(clippy::too_many_arguments)]
fn milestone_stat_line(
    count: usize,
    icon: &str,
    label: String,
    color: ratatui::style::Color,
    selected: bool,
    focus: super::cards::CardFocus,
    theme: &crate::config::Theme,
    icons: &crate::config::Icons,
) -> Line<'static> {
    let prefix = if selected {
        format!("{} ", icons.highlight_arrow)
    } else {
        "  ".to_string()
    };
    let bg = focus.row_background(selected, theme);
    super::cards::stat_line(
        Span::styled(prefix, Style::default().fg(theme.header_fg)),
        count,
        icon,
        label,
        color,
        bg,
        theme,
    )
}

/// Keys named on the bottom pane's top-right border, matching Dashboard's
/// `focus_hint` placement.
fn milestone_focus_hint(
    on_milestone: bool,
    focus: super::cards::CardFocus,
    show_items: bool,
    show_mrs: bool,
) -> &'static str {
    if focus.is_list() {
        " Enter open · Esc back "
    } else if on_milestone {
        if show_mrs {
            " e edit · c/r/d · o open · J/K scroll · l cards · Esc back "
        } else if show_items {
            " e edit · c/r/d · o open · J/K scroll · l issues · Esc back "
        } else {
            " e edit · c/r/d · o open · J/K scroll · Esc back "
        }
    } else if focus.is_rows() {
        " j/k pick · Enter list · Esc cards "
    } else if show_mrs {
        " h/l switch · Enter open card · Esc back "
    } else {
        " h milestone · Enter open card · Esc back "
    }
}

pub(crate) fn render_milestone_drill_down(
    f: &mut Frame,
    ctx: &RenderCtx<'_>,
    app: &mut App,
    content_area: Rect,
    detail_rect: Rect,
    main_block: Block<'_>,
) {
    let Some(drill) = app.milestone_drill.clone() else {
        return;
    };
    if super::render_edit_menu_if_active(f, ctx, app, detail_rect) {
        return;
    }
    let theme = &ctx.theme;
    let icons = ctx.icons;
    let show_items = app.can_drill_milestone_items();
    let show_mrs = show_items && Tab::MergeRequests.is_listable_with(app.capabilities());
    let focused_kind = if show_mrs {
        drill.kind
    } else {
        crate::app::MilestoneItemsKind::Issues
    };

    let in_pane = drill.in_pane;
    let use_full_width = !in_pane && app.edit_menu().is_none();
    let workspace = if use_full_width && !detail_rect.is_empty() {
        content_area.union(detail_rect)
    } else {
        content_area
    };

    if show_items {
        app.refresh_list_view(Tab::Issues);
        if show_mrs {
            app.refresh_list_view(Tab::MergeRequests);
        }
    }

    let milestone = app.current_milestone().cloned();

    let mr_label = ctx.kind.term("mr_plural");
    let milestone_issues: Vec<&crate::domain::issues::Issue> = app
        .milestone_issues(drill.milestone_iid)
        .map(|cached| cached.iter().collect())
        .unwrap_or_else(|| {
            app.issues
                .items()
                .iter()
                .filter(|i| {
                    i.milestone.as_ref().map(|ms| ms.title.as_str())
                        == Some(drill.milestone_title.as_str())
                })
                .collect()
        });
    let issue_count = app.issues.view_rows().count();

    let mr_count = if show_mrs {
        app.mrs.view_rows().count()
    } else {
        0
    };

    let card_count = if show_mrs {
        3
    } else if show_items {
        2
    } else {
        1
    };
    let selected_card = if drill.on_milestone || !show_items {
        0
    } else if show_mrs && focused_kind == crate::app::MilestoneItemsKind::MergeRequests {
        2
    } else {
        1
    };
    let probe_layout = super::cards::layout_card_grid(
        workspace,
        card_count,
        selected_card,
        MILESTONE_CARD_HEIGHT,
        in_pane || drill.on_milestone,
    );
    let probe_inner_width = probe_layout
        .card_areas
        .first()
        .copied()
        .flatten()
        .map_or(0, |r| r.width.saturating_sub(2));
    let header_items = milestone.as_ref().map_or_else(Vec::new, |m| {
        let issues_ref = app.milestone_issues(m.iid);
        let progress = app.milestone_progress_cache.get(&m.iid).copied();
        let doc = crate::entity_editor::build_milestone_document(
            m,
            issues_ref,
            progress,
            ctx.kind.is_github(),
        );
        let field_list = super::inspector::FieldList::read_only(&doc.fields, &app.label_colors)
            .with_due_urgency();
        super::inspector::build_field_list_items(ctx, &field_list, probe_inner_width)
    });
    let header_rows: usize = header_items
        .iter()
        .map(ratatui::widgets::ListItem::height)
        .sum();
    let card_height = MILESTONE_CARD_HEIGHT.max(
        u16::try_from(header_rows)
            .unwrap_or(u16::MAX)
            .saturating_add(2),
    );
    let grid_layout = if card_height == MILESTONE_CARD_HEIGHT {
        probe_layout
    } else {
        super::cards::layout_card_grid(
            workspace,
            card_count,
            selected_card,
            card_height,
            in_pane || drill.on_milestone,
        )
    };
    let header_area = grid_layout.card_areas.first().copied().flatten();
    let issues_card_area = if show_items {
        grid_layout.card_areas.get(1).copied().flatten()
    } else {
        None
    };
    let mrs_card_area = if show_mrs {
        grid_layout.card_areas.get(2).copied().flatten()
    } else {
        None
    };
    let list_area = grid_layout.list_area;

    if let Some(header_rect) = header_area {
        let milestone_focused = drill.on_milestone && !in_pane;
        let header_block = main_block
            .borders(Borders::ALL)
            .border_type(if milestone_focused {
                ratatui::widgets::BorderType::Thick
            } else {
                ratatui::widgets::BorderType::Rounded
            })
            .border_style(Style::default().fg(if milestone_focused {
                theme.border_focused
            } else {
                theme.border
            }));
        let inner = header_block.inner(header_rect);
        f.render_widget(header_block, header_rect);
        f.render_widget(
            ratatui::widgets::List::new(header_items).style(Style::default().bg(theme.bg)),
            inner,
        );
    }

    let now = app.dashboard_now();
    let signed_in = app.dashboard_signed_in_user();
    let is_gitlab = !app.is_github();

    if let Some(issues_rect) = issues_card_area {
        let is_selected =
            !drill.on_milestone && focused_kind == crate::app::MilestoneItemsKind::Issues;
        let mut body: Vec<Line<'static>> = Vec::new();
        if app.issues.items().is_empty() && app.tab_fetches.is_loading(Tab::Issues) {
            body.push(Line::styled(
                format!(" {} Loading...", icons.label_loading),
                Style::default().fg(theme.text_muted),
            ));
        } else {
            use crate::app::MilestoneIssueStat;
            let rows = MilestoneIssueStat::rows(is_gitlab);
            let selected_idx = drill.issue_row.min(rows.len().saturating_sub(1));
            for (idx, stat) in rows.iter().enumerate() {
                let count = milestone_issues
                    .iter()
                    .filter(|i| stat.holds(i, now))
                    .count();
                let (icon, color) = match stat {
                    MilestoneIssueStat::Open => (&icons.state_open, theme.green),
                    MilestoneIssueStat::Closed => (&icons.state_closed, theme.purple),
                    MilestoneIssueStat::Overdue => (&icons.status_failed, theme.red),
                    MilestoneIssueStat::DueSoon => (&icons.status_pending, theme.yellow),
                    MilestoneIssueStat::Idle => (&icons.clock, theme.yellow),
                    MilestoneIssueStat::Unassigned => (&icons.user, theme.yellow),
                };
                body.push(milestone_stat_line(
                    count,
                    icon,
                    milestone_issue_stat_label(*stat, now),
                    color,
                    is_selected && idx == selected_idx,
                    drill.focus,
                    theme,
                    icons,
                ));
            }
        }
        let border = if is_selected {
            if drill.focus.is_cards() {
                super::cards::CardBorder::FocusedThick
            } else {
                super::cards::CardBorder::Focused
            }
        } else {
            super::cards::CardBorder::Unfocused
        };
        let card_block = super::cards::card_block(
            Line::from(super::cards::header_title(
                format!(" {} Issues ", icons.tab_issue),
                theme,
            )),
            border,
            theme,
        );
        f.render_widget(Paragraph::new(body).block(card_block), issues_rect);
    }

    if let Some(mrs_rect) = mrs_card_area {
        let is_selected =
            !drill.on_milestone && focused_kind == crate::app::MilestoneItemsKind::MergeRequests;
        let mut body: Vec<Line<'static>> = Vec::new();
        if app.mrs.items().is_empty() && app.tab_fetches.is_loading(Tab::MergeRequests) {
            body.push(Line::styled(
                format!(" {} Loading...", icons.label_loading),
                Style::default().fg(theme.text_muted),
            ));
        } else {
            use crate::app::MILESTONE_MR_STATS;
            use crate::domain::dashboard::Person;
            let selected_idx = drill.mr_row.min(MILESTONE_MR_STATS.len() - 1);
            for (idx, queue) in MILESTONE_MR_STATS.iter().enumerate() {
                let count = app
                    .mrs
                    .items()
                    .iter()
                    .filter(|m| {
                        m.milestone.as_ref().map(|ms| ms.title.as_str())
                            == Some(drill.milestone_title.as_str())
                            && queue.holds(m, Person::Everyone, signed_in, now)
                    })
                    .count();
                let (icon, color) = super::cards::mr_queue_style(*queue, icons, theme);
                body.push(milestone_stat_line(
                    count,
                    icon,
                    milestone_mr_stat_label(*queue, now),
                    color,
                    is_selected && idx == selected_idx,
                    drill.focus,
                    theme,
                    icons,
                ));
            }
        }
        let border = if is_selected {
            if drill.focus.is_cards() {
                super::cards::CardBorder::FocusedThick
            } else {
                super::cards::CardBorder::Focused
            }
        } else {
            super::cards::CardBorder::Unfocused
        };
        let card_block = super::cards::card_block(
            Line::from(super::cards::header_title(
                format!(" {} {} (loaded) ", icons.tab_pr, mr_label),
                theme,
            )),
            border,
            theme,
        );
        f.render_widget(Paragraph::new(body).block(card_block), mrs_rect);
    }

    if let Some(d) = &mut app.milestone_drill {
        d.milestone_area = header_area;
        d.issues_area = issues_card_area;
        d.mrs_area = mrs_card_area;
        d.table_area = list_area;
    }

    let Some(list_area) = list_area else {
        return;
    };

    if drill.on_milestone && !in_pane {
        render_milestone_description(
            f,
            ctx,
            app,
            milestone.as_ref(),
            list_area,
            milestone_focus_hint(true, drill.focus, show_items, show_mrs),
            header_area.is_none(),
        );
        return;
    }

    let table_title = match focused_kind {
        crate::app::MilestoneItemsKind::Issues => {
            let rows = crate::app::MilestoneIssueStat::rows(is_gitlab);
            let stat = rows[drill.issue_row.min(rows.len().saturating_sub(1))];
            format!(
                " {} Issues: {} · {} ",
                icons.tab_issue,
                capitalize_first(milestone_issue_stat_label(stat, now)),
                issue_count
            )
        }
        crate::app::MilestoneItemsKind::MergeRequests => {
            let queue = crate::app::MILESTONE_MR_STATS
                [drill.mr_row.min(crate::app::MILESTONE_MR_STATS.len() - 1)];
            format!(
                " {} {}: {} · {} in loaded {} ",
                icons.tab_pr,
                mr_label,
                capitalize_first(milestone_mr_stat_label(queue, now)),
                mr_count,
                mr_label.to_lowercase()
            )
        }
    };
    let table_block = super::cards::pane_block(
        table_title,
        milestone_focus_hint(false, drill.focus, show_items, show_mrs),
        in_pane && !app.focus_column_checklist(),
        theme,
    );

    let table_kind = match focused_kind {
        crate::app::MilestoneItemsKind::Issues => super::cards::EmbeddedTableKind::Issues,
        crate::app::MilestoneItemsKind::MergeRequests => {
            super::cards::EmbeddedTableKind::MergeRequests
        }
    };
    super::cards::render_embedded_table(
        f,
        ctx,
        app,
        table_kind,
        [
            list_area,
            if in_pane {
                detail_rect
            } else {
                Rect::default()
            },
        ],
        table_block,
    );
}

fn render_milestone_description(
    f: &mut Frame,
    ctx: &RenderCtx<'_>,
    app: &mut App,
    milestone: Option<&crate::domain::milestones::Milestone>,
    area: Rect,
    hint: &'static str,
    include_fields: bool,
) {
    let theme = &ctx.theme;
    let icons = ctx.icons;
    let desc_block = super::cards::pane_block(
        format!(" {} Description ", icons.label_details),
        hint,
        false,
        theme,
    );
    let desc_inner = desc_block.inner(area);
    let mut lines: Vec<Line<'static>> = Vec::new();
    if include_fields && let Some(m) = milestone {
        let issues_ref = app.milestone_issues(m.iid);
        let progress = app.milestone_progress_cache.get(&m.iid).copied();
        let doc = crate::entity_editor::build_milestone_document(
            m,
            issues_ref,
            progress,
            ctx.kind.is_github(),
        );
        let field_list = super::inspector::FieldList::read_only(&doc.fields, &app.label_colors)
            .with_due_urgency();
        lines.extend(super::inspector::build_field_list_lines(
            ctx,
            &field_list,
            desc_inner.width,
        ));
        lines.push(Line::default());
    }
    if let Some(url) = milestone
        .and_then(|m| m.web_url.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        lines.push(Line::from(vec![
            Span::styled(format!("{} ", icons.link), Style::default().fg(theme.blue)),
            Span::styled("URL  ", Style::default().fg(theme.text_muted)),
            Span::styled(
                sanitize_untrusted(url).into_owned(),
                Style::default().fg(theme.blue),
            ),
        ]));
        lines.push(Line::default());
    }
    let desc_text = milestone
        .and_then(|m| m.description.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match desc_text {
        Some(md) => lines.extend(
            app.rendered_milestone_description(md, theme, desc_inner.width)
                .iter()
                .cloned(),
        ),
        None => lines.push(Line::styled(
            "(no description)",
            Style::default()
                .fg(theme.text_muted)
                .add_modifier(Modifier::ITALIC),
        )),
    }
    let total_lines = super::helpers::rendered_line_count(&lines, desc_inner.width as usize, true);
    let max_scroll =
        u16::try_from(total_lines.saturating_sub(desc_inner.height as usize)).unwrap_or(u16::MAX);
    f.render_widget(
        Paragraph::new(lines)
            .block(desc_block)
            .wrap(ratatui::widgets::Wrap { trim: false })
            .scroll((app.detail_scroll.min(max_scroll), 0)),
        area,
    );
    settle_detail_scroll(app, max_scroll);
}

pub(crate) fn render_tab_milestones(
    f: &mut Frame,
    ctx: &RenderCtx<'_>,
    app: &mut App,
    content_area: Rect,
    detail_rect: Rect,
    main_block: Block<'_>,
) {
    let header_style = ctx.header_style();
    let theme = &ctx.theme;
    if super::render_edit_menu_if_active(f, ctx, app, detail_rect) {
        return;
    }
    let icons = ctx.icons;
    if !Tab::Milestones.is_listable_with(app.capabilities()) {
        let [list, preview] = group_scope_unavailable(app, theme, icons, "Milestones", main_block);
        f.render_widget(list, content_area);
        f.render_widget(preview, detail_rect);
        return;
    }
    if app.milestones.items().is_empty() && app.tab_fetches.is_loading(app.active_tab) {
        f.render_widget(
            Paragraph::new(format!(
                "\n\n {} Loading milestones...",
                icons.label_loading
            ))
            .alignment(Alignment::Center)
            .block(main_block.clone())
            .style(Style::default().fg(theme.text_muted)),
            content_area,
        );
    } else {
        app.milestones.render(
            f,
            content_area,
            TableContext {
                kind: ctx.kind,
                block: main_block,
                header_style,
                highlight_style: ctx.highlight_style(),
                theme,
                icons,
                query: &app.search_query,
                is_checked: None,
                show_cursor: true,
                extra: MilestoneCells {
                    progress: &app.milestone_progress_cache,
                    issues: &app.milestone_issues_cache,
                    selected: app.selected_milestone_iid,
                },
            },
        );
        let doc = app.milestones.cursor_row().map(|m| {
            let issues = app.milestone_issues(m.iid);
            let progress = app.milestone_progress_cache.get(&m.iid).copied();
            crate::entity_editor::build_milestone_document(
                m,
                issues,
                progress,
                ctx.kind.is_github(),
            )
        });
        render_list_preview(f, ctx, app, detail_rect, doc, &icons.label_milestone);
    }
}
pub(crate) fn render_tab_branches(
    f: &mut Frame,
    ctx: &RenderCtx<'_>,
    app: &mut App,
    content_area: Rect,
    detail_rect: Rect,
    main_block: Block<'_>,
) {
    let highlight_style = ctx.highlight_style();
    let header_style = ctx.header_style();
    let theme = &ctx.theme;
    if super::render_edit_menu_if_active(f, ctx, app, detail_rect) {
        return;
    }
    let icons = ctx.icons;
    if !Tab::Branches.is_listable_with(app.capabilities()) {
        let [list, preview] = group_scope_unavailable(app, theme, icons, "Branches", main_block);
        f.render_widget(list, content_area);
        f.render_widget(preview, detail_rect);
        return;
    }
    if app.branches.items().is_empty() && app.tab_fetches.is_loading(app.active_tab) {
        f.render_widget(
            Paragraph::new(format!("\n\n {} Loading branches...", icons.label_loading))
                .alignment(Alignment::Center)
                .block(main_block.clone())
                .style(Style::default().fg(theme.text_muted)),
            content_area,
        );
    } else {
        app.branches.render(
            f,
            content_area,
            TableContext {
                kind: ctx.kind,
                block: main_block,
                header_style,
                highlight_style,
                theme,
                icons,
                query: &app.search_query,
                is_checked: Some(&|branch| app.selected_branches.contains(&branch.name)),
                show_cursor: true,
                extra: (),
            },
        );
        let doc = app
            .branches
            .cursor_row()
            .map(crate::entity_editor::build_branch_document);
        render_list_preview(f, ctx, app, detail_rect, doc, &icons.label_branch);
    }
}
pub(crate) fn render_tab_environments(
    f: &mut Frame,
    ctx: &RenderCtx<'_>,
    app: &mut App,
    content_area: Rect,
    detail_rect: Rect,
    main_block: Block<'_>,
) {
    let highlight_style = ctx.highlight_style();
    let header_style = ctx.header_style();
    let theme = &ctx.theme;
    let icons = ctx.icons;
    if !Tab::Environments.is_listable_with(app.capabilities()) {
        let [list, preview] =
            group_scope_unavailable(app, theme, icons, "Environments", main_block);
        f.render_widget(list, content_area);
        f.render_widget(preview, detail_rect);
        return;
    }
    if app.environments.items().is_empty() && app.tab_fetches.is_loading(app.active_tab) {
        f.render_widget(
            Paragraph::new(format!(
                "\n\n {} Loading environments...",
                icons.label_loading
            ))
            .alignment(Alignment::Center)
            .block(main_block.clone())
            .style(Style::default().fg(theme.text_muted)),
            content_area,
        );
    } else {
        app.environments.render(
            f,
            content_area,
            TableContext {
                kind: ctx.kind,
                block: main_block,
                header_style,
                highlight_style,
                theme,
                icons,
                query: &app.search_query,
                is_checked: None,
                show_cursor: true,
                extra: (),
            },
        );
        let has_deployments = app
            .environment_deployments
            .as_ref()
            .is_some_and(|shown| !shown.table.items.is_empty());
        if has_deployments {
            render_environment_deployments(f, ctx, app, detail_rect);
        } else {
            let keys = &app.config.keybindings;
            let is_github = ctx.kind.is_github();
            let doc = app
                .environments
                .cursor_row()
                .map(|env| crate::entity_editor::build_environment_document(env, keys, is_github));
            render_list_preview(f, ctx, app, detail_rect, doc, &icons.label_environment);
        }
    }
}

/// Rows the deployments table takes in the detail pane: all of them when
/// they fit in half the pane, so the selected deployment's details always
/// keep the other half.
fn deployments_table_height(deployment_count: usize, pane_height: u16) -> u16 {
    const BORDERS_AND_HEADER: u16 = 3;
    let wanted = u16::try_from(deployment_count)
        .unwrap_or(u16::MAX)
        .saturating_add(BORDERS_AND_HEADER);
    wanted.min(pane_height / 2).max(BORDERS_AND_HEADER + 1)
}

/// A column of the deployments table in the Environments detail pane.
#[derive(Clone, Copy)]
enum DeploymentColumn {
    Status,
    Id,
    Sha,
    Ref,
    Deployer,
    Created,
}

impl DeploymentColumn {
    /// Narrower panes drop the ID and deployer, which the details below
    /// the table show anyway, so the ref keeps room to be read.
    const WIDE: &'static [Self] = &[
        Self::Status,
        Self::Id,
        Self::Sha,
        Self::Ref,
        Self::Deployer,
        Self::Created,
    ];
    const NARROW: &'static [Self] = &[Self::Status, Self::Sha, Self::Created, Self::Ref];
    const WIDE_PANE_MIN_WIDTH: u16 = 80;

    fn fitting(pane_width: u16) -> &'static [Self] {
        if pane_width >= Self::WIDE_PANE_MIN_WIDTH {
            Self::WIDE
        } else {
            Self::NARROW
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Status => "Status",
            Self::Id => "ID",
            Self::Sha => "SHA",
            Self::Ref => "Ref",
            Self::Deployer => "Deployer",
            Self::Created => "Created",
        }
    }

    fn width(self) -> Constraint {
        match self {
            Self::Status => Constraint::Length(12),
            Self::Id => Constraint::Length(5),
            Self::Sha => Constraint::Length(8),
            Self::Ref => Constraint::Fill(1),
            Self::Deployer => Constraint::Length(16),
            Self::Created => Constraint::Length(13),
        }
    }

    fn cell(
        self,
        deployment: &crate::domain::deployments::Deployment,
        is_selected: bool,
        theme: &crate::config::Theme,
        icons: &crate::config::Icons,
    ) -> Cell<'static> {
        match self {
            Self::Status => {
                let (fg, bg, is_bold, text) = super::helpers::badge_style_for(
                    "Deploy Status",
                    &deployment.status,
                    is_selected,
                    theme.bg,
                    theme,
                    icons,
                );
                let mut style = Style::default().fg(fg);
                if let Some(bg) = bg {
                    style = style.bg(bg);
                }
                if is_bold {
                    style = style.add_modifier(Modifier::BOLD);
                }
                let text =
                    text.unwrap_or_else(|| sanitize_untrusted(&deployment.status).into_owned());
                Cell::from(Span::styled(text, style))
            }
            Self::Id => Cell::from(format!("#{}", deployment.iid)),
            Self::Sha => Cell::from(deployment.short_sha().to_string()),
            Self::Ref => Cell::from(sanitize_untrusted(&deployment.ref_name).into_owned()),
            Self::Deployer => Cell::from(
                deployment
                    .user
                    .as_ref()
                    .map(|user| format!("@{}", sanitize_untrusted(&user.username)))
                    .unwrap_or_default(),
            ),
            Self::Created => Cell::from(time_ago(&deployment.created_at)),
        }
    }
}

/// The shown deployments as a table over the selected deployment's details.
fn render_environment_deployments(
    f: &mut Frame,
    ctx: &RenderCtx<'_>,
    app: &mut App,
    detail_rect: Rect,
) {
    let highlight_style = ctx.highlight_style();
    let header_style = ctx.header_style();
    let theme = &ctx.theme;
    let icons = ctx.icons;
    let Some(shown) = app.environment_deployments.as_mut() else {
        return;
    };
    let [table_rect, inspector_rect] = ratatui::layout::Layout::vertical([
        Constraint::Length(deployments_table_height(
            shown.table.items.len(),
            detail_rect.height,
        )),
        Constraint::Fill(1),
    ])
    .areas(detail_rect);

    let columns = DeploymentColumn::fitting(table_rect.width);
    let selected = shown.table.state.selected();
    let rows: Vec<Row> = shown
        .table
        .items
        .iter()
        .enumerate()
        .map(|(idx, deployment)| {
            let is_selected = selected == Some(idx) && shown.is_focused;
            Row::new(
                columns
                    .iter()
                    .map(|column| column.cell(deployment, is_selected, theme, icons)),
            )
        })
        .collect();
    let widths: Vec<Constraint> = columns.iter().map(|column| column.width()).collect();
    let (border_color, focus_hint) = if shown.is_focused {
        (theme.border_focused, "")
    } else {
        (theme.border, " (unfocused)")
    };
    let title = format!(
        " {} Deployments of {}{focus_hint} ",
        icons.label_deployment,
        sanitize_untrusted(&shown.environment)
    );
    let table = Table::new(rows, widths)
        .header(
            Row::new(
                columns
                    .iter()
                    .map(|column| Cell::from(column.label()).style(header_style)),
            )
            .style(Style::default().add_modifier(Modifier::BOLD)),
        )
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(title)
                .border_style(Style::default().fg(border_color)),
        )
        .row_highlight_style(if shown.is_focused {
            highlight_style
        } else {
            Style::default().add_modifier(Modifier::BOLD)
        })
        .highlight_symbol(format!(" {} ", icons.highlight_arrow));
    f.render_stateful_widget(table, table_rect, &mut shown.table.state);

    let doc = shown
        .selected()
        .map(crate::entity_editor::build_deployment_document);
    render_list_preview(f, ctx, app, inspector_rect, doc, &icons.label_deployment);
}

pub(crate) fn render_tab_terminal(
    f: &mut Frame,
    ctx: &RenderCtx<'_>,
    app: &mut App,
    content_area: Rect,
) {
    let highlight_style = ctx.highlight_style();
    let theme = &ctx.theme;
    let entries = app.filtered_terminal_commands();
    let num_cmds = entries.len();
    let area = content_area;
    let base_block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(if app.focus_column_checklist() {
            theme.border
        } else {
            theme.border_focused
        }));
    let inner_rect = base_block.inner(area);
    let log_height = inner_rect.height as usize;
    let width = inner_rect.width as usize;

    let total_lines = if app.terminal_wrap {
        let full_text: String = entries
            .iter()
            .map(|cmd| {
                let line = super::helpers::build_log_line(ctx, cmd, usize::MAX);
                line.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<Vec<&str>>()
                    .join("")
            })
            .collect::<Vec<String>>()
            .join("\n");
        super::diff::count_wrapped_lines(&full_text, width)
    } else {
        num_cmds
    };

    let max_scroll = if app.terminal_wrap {
        total_lines.saturating_sub(log_height)
    } else {
        num_cmds.saturating_sub(1)
    };
    let scroll = app.terminal_scroll.min(max_scroll);

    let status_filter = app.terminal_status_filter;
    let filter_label = if status_filter == StatusFilter::All {
        String::new()
    } else {
        format!(" · {}", status_filter.label())
    };
    let filter_count = if app.search_query.trim().is_empty() && status_filter == StatusFilter::All {
        String::new()
    } else {
        format!(" [{}/{}]", num_cmds, app.terminal_commands.len())
    };
    let block_title = if app.terminal_wrap {
        format!(" Terminal (Wrap){filter_label}{filter_count} [{total_lines} lines] ")
    } else if scroll > 0 {
        format!(" Terminal (Scroll: {scroll}/{max_scroll}){filter_label}{filter_count} ")
    } else {
        format!(" Terminal{filter_label}{filter_count} ")
    };
    let custom_main_block = base_block.clone().title(block_title).title_style(
        Style::default()
            .fg(theme.header_fg)
            .add_modifier(Modifier::BOLD),
    );

    let paragraph = if app.terminal_wrap {
        let all_lines: Vec<Line> = entries
            .iter()
            .map(|cmd| super::helpers::build_log_line(ctx, cmd, usize::MAX))
            .collect();

        Paragraph::new(all_lines)
            .block(custom_main_block)
            .scroll((scroll as u16, 0))
            .wrap(ratatui::widgets::Wrap { trim: false })
    } else {
        let end_idx = num_cmds.saturating_sub(scroll);
        let start_idx = end_idx.saturating_sub(log_height);

        let mut log_lines = Vec::new();
        let visible_count = end_idx - start_idx;
        if visible_count < log_height {
            for _ in 0..(log_height - visible_count) {
                log_lines.push(Line::from(""));
            }
        }

        let cursor = end_idx.checked_sub(1);
        for (index, cmd) in entries.iter().enumerate().take(end_idx).skip(start_idx) {
            let line = super::helpers::build_log_line(ctx, cmd, width);
            log_lines.push(if Some(index) == cursor {
                line.patch_style(highlight_style)
            } else {
                line
            });
        }

        Paragraph::new(log_lines).block(custom_main_block)
    };
    app.terminal_scroll = scroll;
    f.render_widget(paragraph, area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::issues::{Author, Issue};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    #[test]
    fn render_tab_issues_clamps_detail_scroll_to_content_max() {
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = App::default();
        app.issues.set_items(vec![Issue {
            iid: 1,
            title: "Issue 1".to_string(),
            state: "opened".to_string(),
            labels: vec![],
            updated_at: String::new(),
            created_at: None,
            closed_at: None,
            author: Author {
                username: "u1".to_string(),
            },
            milestone: None,
            assignees: vec![],
            description: Some("line\n\n".repeat(100)),
            due_date: None,
            web_url: String::new(),
            project_path: String::new(),
            related_mrs: None,
        }]);
        app.refresh_list_view(crate::tab::Tab::Issues);
        app.detail_scroll = 999;

        let icons = std::sync::Arc::clone(&app.icons);
        let ctx = &crate::ui::render_ctx::RenderCtx::new(&app, &icons);
        terminal
            .draw(|f| {
                let area = f.area();
                let content_area = Rect::new(0, 0, area.width, 10);
                let detail_rect = Rect::new(0, 10, area.width, 10);
                render_tab_issues(
                    f,
                    ctx,
                    &mut app,
                    content_area,
                    detail_rect,
                    Block::default(),
                );
            })
            .unwrap();

        // Pinned exact value for this fixture:
        //
        //   detail_rect      = Rect::new(0, 10, 100, 10)
        //   description      = Some("line\n\n".repeat(100))
        //   app.detail_scroll= 999  (input, before clamp)
        //
        // render_entity_inspector returns max_detail_scroll = total_lines -
        // visible_content_height for the description pane (see
        // src/ui/inspector.rs:1156). The exact integer pins the math that
        // converts rendered markdown line count + pane height into max_scroll —
        // so an off-by-one regression in rendered_line_count
        // (src/ui/helpers.rs:937) is caught here, not just in the pure-helper
        // unit tests. Update this number if the inspector layout or markdown
        // renderer changes.
        const EXPECTED_MAX_DETAIL_SCROLL: u16 = 196;

        assert_eq!(
            app.detail_scroll, EXPECTED_MAX_DETAIL_SCROLL,
            "detail_scroll should have been clamped to the content's exact max \
             for this fixture (100x10 detail_rect, description = \"line\\n\\n\".repeat(100))"
        );
        // Sanity floor: if the exact assertion ever breaks because the
        // inspector layout shifts, the old "< 999" check still tells us
        // clamping happened at all.
        assert!(app.detail_scroll < 999);
    }

    #[test]
    fn settle_detail_scroll_caps_scroll_to_max() {
        let mut app = App::default();
        app.detail_scroll = 50;

        settle_detail_scroll(&mut app, 10);

        assert_eq!(app.detail_scroll, 10);
    }

    #[test]
    fn settle_detail_scroll_leaves_scroll_below_max_unchanged() {
        let mut app = App::default();
        app.detail_scroll = 3;

        settle_detail_scroll(&mut app, 10);

        assert_eq!(app.detail_scroll, 3);
    }

    /// When the handler raises `detail_scroll_to_bottom`, the render pass
    /// snaps the scroll to `max` and clears the flag — leaving it standing
    /// would jump the next pane the user opens to its bottom as well.
    #[test]
    fn settle_detail_scroll_honours_the_jump_to_bottom_flag() {
        let mut app = App::default();
        app.detail_scroll = 5;
        app.detail_scroll_to_bottom = true;

        settle_detail_scroll(&mut app, 42);

        assert_eq!(app.detail_scroll, 42);
        assert!(!app.detail_scroll_to_bottom);
    }

    /// Regression test for the slice::repeat capacity overflow: when
    /// `milestone_progress_cache` had data, the renderer used to destructure
    /// `(total, closed)` from a tuple that actually held `(closed, total)`,
    /// so any milestone with open issues produced `filled_len > bar_segments`
    /// and `bar_segments - filled_len` underflowed into `usize::MAX`. Calling
    /// `"░".repeat(usize::MAX)` panicked with "capacity overflow".
    #[test]
    fn render_milestone_progress_handles_open_issues_without_panic() {
        use crate::domain::milestones::Milestone;
        let backend = TestBackend::new(160, 80);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = App::default();
        app.milestones.set_items(vec![Milestone {
            id: 0,
            iid: 7,
            title: "v1.0".to_string(),
            description: None,
            state: "active".to_string(),
            start_date: None,
            due_date: None,
            created_at: String::new(),
            project_path: String::new(),
            web_url: None,
            group_milestone: false,
        }]);
        // 3 closed of 5 total — the case that triggered the panic.
        app.milestone_progress_cache.insert(7, (3, 5));
        app.refresh_list_view(Tab::Milestones);
        app.active_tab = Tab::Milestones;

        let icons = std::sync::Arc::clone(&app.icons);
        let ctx = &crate::ui::render_ctx::RenderCtx::new(&app, &icons);
        terminal
            .draw(|f| {
                let area = f.area();
                let content_area = Rect::new(0, 0, area.width, 40);
                let detail_rect = Rect::new(0, 40, area.width, 30);
                render_tab_milestones(
                    f,
                    ctx,
                    &mut app,
                    content_area,
                    detail_rect,
                    Block::default(),
                );
            })
            .unwrap();
    }

    /// Same regression for the all-closed case: filled_len == bar_segments,
    /// empty_len == 0 — must not panic on `String::repeat(0)`.
    #[test]
    fn render_milestone_progress_handles_all_closed_without_panic() {
        use crate::domain::milestones::Milestone;
        let backend = TestBackend::new(160, 80);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = App::default();
        app.milestones.set_items(vec![Milestone {
            id: 0,
            iid: 9,
            title: "v2.0".to_string(),
            description: None,
            state: "closed".to_string(),
            start_date: None,
            due_date: None,
            created_at: String::new(),
            project_path: String::new(),
            web_url: None,
            group_milestone: false,
        }]);
        app.milestone_progress_cache.insert(9, (4, 4));
        app.refresh_list_view(Tab::Milestones);
        app.active_tab = Tab::Milestones;

        let icons = std::sync::Arc::clone(&app.icons);
        let ctx = &crate::ui::render_ctx::RenderCtx::new(&app, &icons);
        terminal
            .draw(|f| {
                let area = f.area();
                let content_area = Rect::new(0, 0, area.width, 40);
                let detail_rect = Rect::new(0, 40, area.width, 30);
                render_tab_milestones(
                    f,
                    ctx,
                    &mut app,
                    content_area,
                    detail_rect,
                    Block::default(),
                );
            })
            .unwrap();
    }

    #[test]
    fn render_milestone_progress_cached_zero_issues_does_not_show_loading() {
        use crate::domain::milestones::Milestone;
        let backend = TestBackend::new(160, 80);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = App::default();
        app.milestones.set_items(vec![Milestone {
            id: 0,
            iid: 5,
            title: "v0.5".to_string(),
            description: None,
            state: "active".to_string(),
            start_date: None,
            due_date: None,
            created_at: String::new(),
            project_path: String::new(),
            web_url: None,
            group_milestone: false,
        }]);
        app.refresh_list_view(Tab::Milestones);
        app.selected_milestone_iid = Some(5);
        app.milestone_issues_cache.insert(5, vec![]);
        app.milestone_progress_cache.insert(5, (0, 0));
        app.active_tab = Tab::Milestones;

        let icons = std::sync::Arc::clone(&app.icons);
        let ctx = &crate::ui::render_ctx::RenderCtx::new(&app, &icons);
        terminal
            .draw(|f| {
                let area = f.area();
                let content_area = Rect::new(0, 0, area.width, 40);
                let detail_rect = Rect::new(0, 40, area.width, 30);
                render_tab_milestones(
                    f,
                    ctx,
                    &mut app,
                    content_area,
                    detail_rect,
                    Block::default(),
                );
            })
            .unwrap();

        let buffer = terminal.backend().buffer();
        let content: String = buffer.content().iter().map(|c| c.symbol()).collect();
        assert!(!content.contains("Loading..."));
    }

    #[test]
    fn render_milestone_progress_unfetched_selected_shows_loading() {
        use crate::domain::milestones::Milestone;
        let backend = TestBackend::new(160, 80);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = App::default();
        app.milestones.set_items(vec![Milestone {
            id: 0,
            iid: 6,
            title: "v0.6".to_string(),
            description: None,
            state: "active".to_string(),
            start_date: None,
            due_date: None,
            created_at: String::new(),
            project_path: String::new(),
            web_url: None,
            group_milestone: false,
        }]);
        app.refresh_list_view(Tab::Milestones);
        app.selected_milestone_iid = Some(6);
        app.active_tab = Tab::Milestones;

        let icons = std::sync::Arc::clone(&app.icons);
        let ctx = &crate::ui::render_ctx::RenderCtx::new(&app, &icons);
        terminal
            .draw(|f| {
                let area = f.area();
                let content_area = Rect::new(0, 0, area.width, 40);
                let detail_rect = Rect::new(0, 40, area.width, 30);
                render_tab_milestones(
                    f,
                    ctx,
                    &mut app,
                    content_area,
                    detail_rect,
                    Block::default(),
                );
            })
            .unwrap();

        let buffer = terminal.backend().buffer();
        let content: String = buffer.content().iter().map(|c| c.symbol()).collect();
        assert!(content.contains("Loading..."));
    }

    #[test]
    fn mr_pipeline_cell_shows_the_status_while_no_jobs_are_fetched() {
        let backend = TestBackend::new(160, 20);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = App::default();
        app.gitlab_client = Some(crate::domain::client::GitlabClient {
            is_github: false,
            backend: crate::backend::create_backend(false),
            tx: None,
            page_size: 30,
            api_per_page: 30,
            show_read_notifications: false,
            opened_pipeline: None,
        });
        app.active_tab = Tab::MergeRequests;
        app.enabled_columns.insert(
            Tab::MergeRequests,
            ["ID", "Title", "Pipeline"].map(String::from).into(),
        );
        let mr = |iid: u64, title: &str, pipeline_id: u64, status: &str| {
            serde_json::json!({
                "iid": iid, "title": title, "state": "opened", "updated_at": "",
                "author": { "username": "u1" }, "target_branch": "main", "draft": false,
                "head_pipeline": {
                    "id": pipeline_id, "status": status,
                    "ref": format!("refs/merge-requests/{iid}/head"), "updated_at": ""
                }
            })
        };
        app.mrs.set_items(
            serde_json::from_value(serde_json::json!([
                mr(1, "fetching", 10, "success"),
                mr(2, "idle", 20, "success"),
                mr(3, "manual", 30, "manual"),
                mr(4, "scheduled", 40, "scheduled")
            ]))
            .unwrap(),
        );
        app.pipeline_jobs.request_missing(10);
        app.sync_list_views();

        let icons = std::sync::Arc::clone(&app.icons);
        let ctx = &crate::ui::render_ctx::RenderCtx::new(&app, &icons);
        terminal
            .draw(|f| {
                let area = f.area();
                render_tab_merge_requests(
                    f,
                    ctx,
                    &mut app,
                    Rect::new(0, 0, area.width, 10),
                    Rect::new(0, 10, area.width, 10),
                    Block::default(),
                );
            })
            .unwrap();

        let rows = buffer_rows(&terminal);
        let row = |title: &str| {
            rows.iter()
                .find(|row| row.contains(title))
                .unwrap_or_else(|| panic!("no row for {title} in {rows:#?}"))
                .clone()
        };
        assert!(row("fetching").contains(icons.label_loading.as_str()));
        assert!(row("idle").contains("SUCCESS"));
        assert!(row("manual").contains("MANUAL"));
        assert!(row("scheduled").contains("PENDING"));
    }

    #[test]
    fn jobs_that_failed_to_load_are_not_shown_as_no_jobs() {
        let mut app = App::default();
        app.active_tab = Tab::Pipelines;
        app.enabled_columns
            .insert(Tab::Pipelines, ["ID", "Stages"].map(String::from).into());
        app.detail_visible = true;
        app.pipeline_descent.on_screen_mut().set_items(
            serde_json::from_value(serde_json::json!([
                { "id": 10, "status": "failed", "ref": "main", "updated_at": "" }
            ]))
            .unwrap(),
        );
        let request = app.pipeline_jobs.request_missing(10).expect("not loaded");
        app.pipeline_jobs.settle(request, None);
        app.sync_list_views();

        let mut terminal = Terminal::new(TestBackend::new(100, 40)).unwrap();
        let icons = std::sync::Arc::clone(&app.icons);
        let ctx = &crate::ui::render_ctx::RenderCtx::new(&app, &icons);
        terminal
            .draw(|f| {
                let area = f.area();
                render_tab_pipelines(
                    f,
                    ctx,
                    &mut app,
                    Rect::new(0, 0, area.width, 10),
                    Rect::new(0, 10, area.width, 30),
                    Block::default(),
                );
            })
            .unwrap();

        let rows = buffer_rows(&terminal);
        let row = rows.iter().find(|row| row.contains("#10")).unwrap();
        assert!(row.contains('?'), "{row}");
        assert!(!row.contains(icons.label_loading.as_str()), "{row}");
        assert!(
            rows.iter().any(|row| row.contains("could not be loaded")),
            "{rows:#?}"
        );
    }

    #[test]
    fn mr_action_cell_shows_the_check_status_whatever_runs_are_listed() {
        let backend = TestBackend::new(160, 20);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = App::default();
        app.gitlab_client = Some(crate::domain::client::GitlabClient {
            is_github: true,
            backend: crate::backend::create_backend(true),
            tx: None,
            page_size: 30,
            api_per_page: 30,
            show_read_notifications: false,
            opened_pipeline: None,
        });
        app.active_tab = Tab::MergeRequests;
        app.enabled_columns.insert(
            Tab::MergeRequests,
            ["ID", "Title", "Action"].map(String::from).into(),
        );
        let pr = |iid: u64, title: &str, branch: &str, check_status: Option<&str>| {
            serde_json::json!({
                "iid": iid, "title": title, "state": "opened", "updated_at": "",
                "author": { "username": "u1" }, "target_branch": "main", "draft": false,
                "source_branch": branch, "check_status": check_status
            })
        };
        app.mrs.set_items(
            serde_json::from_value(serde_json::json!([
                pr(1, "behind a green run", "listed", Some("Failed")),
                pr(2, "no listed run", "unlisted", Some("Success")),
                pr(3, "still going", "unlisted", Some("Pending")),
                pr(4, "without checks", "listed", None),
                pr(5, "jobs loading", "fetching", None)
            ]))
            .unwrap(),
        );
        app.pipeline_descent.on_screen_mut().set_items(
            serde_json::from_value(serde_json::json!([
                { "id": 10, "status": "success", "ref": "listed", "updated_at": "" },
                { "id": 20, "status": "running", "ref": "fetching", "updated_at": "" }
            ]))
            .unwrap(),
        );
        app.pipeline_jobs.hold(
            10,
            serde_json::from_value(serde_json::json!([
                { "id": 100, "name": "build", "stage": "build", "status": "success" }
            ]))
            .unwrap(),
        );
        app.pipeline_jobs.request_missing(20);
        app.sync_list_views();

        let icons = std::sync::Arc::clone(&app.icons);
        let ctx = &crate::ui::render_ctx::RenderCtx::new(&app, &icons);
        terminal
            .draw(|f| {
                let area = f.area();
                render_tab_merge_requests(
                    f,
                    ctx,
                    &mut app,
                    Rect::new(0, 0, area.width, 10),
                    Rect::new(0, 10, area.width, 10),
                    Block::default(),
                );
            })
            .unwrap();

        let rows = buffer_rows(&terminal);
        for (title, shown) in [
            ("behind a green run", "FAILED"),
            ("no listed run", "SUCCESS"),
            ("still going", "PENDING"),
            ("without checks", "—"),
            ("jobs loading", "—"),
        ] {
            let row = rows
                .iter()
                .find(|row| row.contains(title))
                .unwrap_or_else(|| panic!("no row for {title} in {rows:#?}"));
            assert!(row.contains(shown), "{title}: {row}");
        }
    }

    #[test]
    fn mr_pipeline_cell_and_pipelines_tab_badge_a_status_alike() {
        const WORDS: [&str; 8] = [
            "SUCCESS", "FAILED", "RUNNING", "CANCEL", "PENDING", "SKIP", "MANUAL", "UNKNOWN",
        ];
        let statuses = [
            "success",
            "failed",
            "running",
            "canceled",
            "canceling",
            "pending",
            "created",
            "waiting_for_resource",
            "waiting_for_callback",
            "preparing",
            "scheduled",
            "skipped",
            "manual",
        ];
        let badge_word = |terminal: &Terminal<TestBackend>, title: &str| -> &'static str {
            let rows = buffer_rows(terminal);
            let row = rows
                .iter()
                .find(|row| row.contains(title))
                .unwrap_or_else(|| panic!("no row for {title} in {rows:#?}"));
            WORDS
                .into_iter()
                .find(|word| row.contains(word))
                .unwrap_or_else(|| panic!("no status badge in {row}"))
        };
        for status in statuses {
            let title = format!("zz{status}");
            let mut app = App::default();
            app.gitlab_client = Some(crate::domain::client::GitlabClient {
                is_github: false,
                backend: crate::backend::create_backend(false),
                tx: None,
                page_size: 30,
                api_per_page: 30,
                show_read_notifications: false,
                opened_pipeline: None,
            });
            app.enabled_columns.insert(
                Tab::MergeRequests,
                ["ID", "Title", "Pipeline"].map(String::from).into(),
            );
            app.enabled_columns.insert(
                Tab::Pipelines,
                ["ID", "Status", "Ref"].map(String::from).into(),
            );
            app.mrs.set_items(
                serde_json::from_value(serde_json::json!([{
                    "iid": 1, "title": title, "state": "opened", "updated_at": "",
                    "author": { "username": "u1" }, "target_branch": "main", "draft": false,
                    "head_pipeline": {
                        "id": 10, "status": status,
                        "ref": "refs/merge-requests/1/head", "updated_at": ""
                    }
                }]))
                .unwrap(),
            );
            app.pipeline_descent.on_screen_mut().set_items(
                serde_json::from_value(serde_json::json!([
                    { "id": 10, "status": status, "ref": title, "updated_at": "" }
                ]))
                .unwrap(),
            );

            let mut words = Vec::new();
            for (tab, render) in [
                (Tab::MergeRequests, render_tab_merge_requests as TabRenderer),
                (Tab::Pipelines, render_tab_pipelines),
            ] {
                app.active_tab = tab;
                app.sync_list_views();
                let mut terminal = Terminal::new(TestBackend::new(160, 20)).unwrap();
                let icons = std::sync::Arc::clone(&app.icons);
                let ctx = &crate::ui::render_ctx::RenderCtx::new(&app, &icons);
                terminal
                    .draw(|f| {
                        let area = f.area();
                        render(
                            f,
                            ctx,
                            &mut app,
                            Rect::new(0, 0, area.width, 10),
                            Rect::new(0, 10, area.width, 10),
                            Block::default(),
                        );
                    })
                    .unwrap();
                words.push(badge_word(&terminal, &title));
            }
            assert_eq!(words[0], words[1], "{status}");
            assert_ne!(words[0], "UNKNOWN", "{status}");
        }
    }

    #[test]
    fn render_milestone_table_shows_progress_counts_and_overdue_urgency() {
        use crate::domain::milestones::Milestone;
        let backend = TestBackend::new(160, 40);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = App::default();
        app.milestones.set_items(vec![
            Milestone {
                id: 1,
                iid: 7,
                title: "v1.0".to_string(),
                description: None,
                state: "active".to_string(),
                start_date: None,
                due_date: Some("2020-01-01".to_string()),
                created_at: String::new(),
                project_path: String::new(),
                group_milestone: false,
                web_url: None,
            },
            Milestone {
                id: 2,
                iid: 8,
                title: "v0.9".to_string(),
                description: None,
                state: "closed".to_string(),
                start_date: None,
                due_date: Some("2020-01-01".to_string()),
                created_at: String::new(),
                project_path: String::new(),
                group_milestone: false,
                web_url: None,
            },
        ]);
        app.milestone_progress_cache.insert(7, (3, 5));
        app.active_tab = Tab::Milestones;
        app.refresh_list_view(Tab::Milestones);
        app.milestones.reset_cursor();

        let icons = std::sync::Arc::clone(&app.icons);
        let ctx = &crate::ui::render_ctx::RenderCtx::new(&app, &icons);
        terminal
            .draw(|f| {
                let area = f.area();
                let content_area = Rect::new(0, 0, area.width, 20);
                let detail_rect = Rect::new(0, 20, area.width, 20);
                render_tab_milestones(
                    f,
                    ctx,
                    &mut app,
                    content_area,
                    detail_rect,
                    Block::default(),
                );
            })
            .unwrap();

        let buffer = terminal.backend().buffer();
        let content: String = buffer.content().iter().map(|c| c.symbol()).collect();
        assert!(content.contains("60% (3/5)"));
        assert!(content.contains("late)"));
    }

    #[test]
    fn milestone_focus_hint_omits_items_when_unavailable() {
        let hint = milestone_focus_hint(true, super::super::cards::CardFocus::Cards, false, false);
        assert!(!hint.contains("issues"));
        assert!(!hint.contains("cards"));
    }

    #[test]
    fn render_milestone_drill_down_keeps_description_on_compact_terminal() {
        use crate::app::MilestoneItemsKind;
        use crate::domain::milestones::Milestone;
        let backend = TestBackend::new(100, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = App::default();
        app.milestones.set_items(vec![Milestone {
            id: 1,
            iid: 7,
            title: "v1.0".to_string(),
            description: Some("Compact terminal description".to_string()),
            state: "active".to_string(),
            start_date: None,
            due_date: None,
            created_at: String::new(),
            project_path: String::new(),
            group_milestone: false,
            web_url: None,
        }]);
        app.milestone_progress_cache.insert(7, (2, 4));
        app.open_milestone_drill(
            7,
            String::new(),
            "v1.0".to_string(),
            MilestoneItemsKind::Issues,
        );

        let icons = std::sync::Arc::clone(&app.icons);
        let ctx = &crate::ui::render_ctx::RenderCtx::new(&app, &icons);
        terminal
            .draw(|f| {
                let area = f.area();
                let content_area = Rect::new(0, 0, area.width, 16);
                let detail_rect = Rect::new(0, 16, area.width, 8);
                render_milestone_drill_down(
                    f,
                    ctx,
                    &mut app,
                    content_area,
                    detail_rect,
                    Block::default(),
                );
            })
            .unwrap();

        let buffer = terminal.backend().buffer();
        let content: String = buffer.content().iter().map(|c| c.symbol()).collect();
        assert!(content.contains("Description"), "buffer:\n{content}");
        assert!(content.contains("v1.0"), "buffer:\n{content}");
        assert!(content.contains("Progress"), "buffer:\n{content}");
        assert!(content.contains("50%"), "buffer:\n{content}");
        assert!(content.contains("2/4"), "buffer:\n{content}");
        assert!(
            content.contains("Compact terminal description"),
            "buffer:\n{content}"
        );
    }

    #[test]
    fn render_milestone_drill_down_keeps_fields_when_long_title_drops_cards() {
        use crate::app::MilestoneItemsKind;
        use crate::domain::milestones::Milestone;
        let backend = TestBackend::new(120, 36);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = App::default();
        let title = "LongMilestoneTitle ".repeat(12);
        app.milestones.set_items(vec![Milestone {
            id: 1,
            iid: 7,
            title: title.clone(),
            description: Some("Long title description".to_string()),
            state: "active".to_string(),
            start_date: None,
            due_date: None,
            created_at: String::new(),
            project_path: "group/project".to_string(),
            group_milestone: false,
            web_url: None,
        }]);
        app.milestone_progress_cache.insert(7, (1, 4));
        app.open_milestone_drill(
            7,
            "group/project".to_string(),
            title,
            MilestoneItemsKind::Issues,
        );

        let icons = std::sync::Arc::clone(&app.icons);
        let ctx = &crate::ui::render_ctx::RenderCtx::new(&app, &icons);
        terminal
            .draw(|f| {
                let area = f.area();
                let content_area = Rect::new(0, 0, area.width, 24);
                let detail_rect = Rect::new(0, 24, area.width, 12);
                render_milestone_drill_down(
                    f,
                    ctx,
                    &mut app,
                    content_area,
                    detail_rect,
                    Block::default(),
                );
            })
            .unwrap();

        let buffer = terminal.backend().buffer();
        let content: String = buffer.content().iter().map(|c| c.symbol()).collect();
        assert!(content.contains("LongMilestoneTitle"), "buffer:\n{content}");
        assert!(content.contains("Progress"), "buffer:\n{content}");
        assert!(content.contains("25%"), "buffer:\n{content}");
        assert!(
            content.contains("Long title description"),
            "buffer:\n{content}"
        );
    }

    #[test]
    fn render_milestone_drill_down_keeps_progress_visible_when_title_wraps() {
        use crate::app::MilestoneItemsKind;
        use crate::domain::milestones::Milestone;
        let backend = TestBackend::new(180, 40);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = App::default();
        app.milestones.set_items(vec![Milestone {
            id: 1,
            iid: 7,
            title: "A".repeat(100),
            description: None,
            state: "active".to_string(),
            start_date: None,
            due_date: None,
            created_at: String::new(),
            project_path: "group/project".to_string(),
            group_milestone: false,
            web_url: None,
        }]);
        app.milestone_progress_cache.insert(7, (2, 4));
        app.open_milestone_drill(
            7,
            "group/project".to_string(),
            "A".repeat(100),
            MilestoneItemsKind::Issues,
        );

        let icons = std::sync::Arc::clone(&app.icons);
        let ctx = &crate::ui::render_ctx::RenderCtx::new(&app, &icons);
        terminal
            .draw(|f| {
                let area = f.area();
                let content_area = Rect::new(0, 0, area.width, 30);
                let detail_rect = Rect::new(0, 30, area.width, 10);
                render_milestone_drill_down(
                    f,
                    ctx,
                    &mut app,
                    content_area,
                    detail_rect,
                    Block::default(),
                );
            })
            .unwrap();

        let buffer = terminal.backend().buffer();
        let content: String = buffer.content().iter().map(|c| c.symbol()).collect();
        assert!(content.contains("Progress"), "buffer:\n{content}");
        assert!(content.contains("50%"), "buffer:\n{content}");
    }

    #[test]
    fn render_tab_mrs_loading_text_is_host_aware() {
        use crate::backend::gh::GhBackend;
        use crate::backend::glab::GlabBackend;
        use crate::domain::client::GitlabClient;
        let backend = TestBackend::new(160, 80);
        let mut terminal = Terminal::new(backend).unwrap();

        // GitHub mode -> "Loading pull requests..."
        let mut app = App::default();
        app.gitlab_client = Some(GitlabClient {
            is_github: true,
            backend: Box::new(GhBackend::new()),
            tx: None,
            page_size: 30,
            api_per_page: 30,
            show_read_notifications: false,
            opened_pipeline: None,
        });
        app.active_tab = Tab::MergeRequests;
        app.tab_fetches.start(Tab::MergeRequests);

        let icons = std::sync::Arc::clone(&app.icons);
        let ctx = &crate::ui::render_ctx::RenderCtx::new(&app, &icons);
        terminal
            .draw(|f| {
                let area = f.area();
                let content_area = Rect::new(0, 0, area.width, 40);
                let detail_rect = Rect::new(0, 40, area.width, 30);
                render_tab_merge_requests(
                    f,
                    ctx,
                    &mut app,
                    content_area,
                    detail_rect,
                    Block::default(),
                );
            })
            .unwrap();

        let buffer = terminal.backend().buffer();
        let content: String = buffer.content().iter().map(|c| c.symbol()).collect();
        assert!(content.contains("Loading pull requests..."));

        // GitLab mode -> "Loading merge requests..."
        let mut app = App::default();
        app.gitlab_client = Some(GitlabClient {
            is_github: false,
            backend: Box::new(GlabBackend::new()),
            tx: None,
            page_size: 30,
            api_per_page: 30,
            show_read_notifications: false,
            opened_pipeline: None,
        });
        app.active_tab = Tab::MergeRequests;
        app.tab_fetches.start(Tab::MergeRequests);
        let icons = std::sync::Arc::clone(&app.icons);
        let ctx = &crate::ui::render_ctx::RenderCtx::new(&app, &icons);

        terminal
            .draw(|f| {
                let area = f.area();
                let content_area = Rect::new(0, 0, area.width, 40);
                let detail_rect = Rect::new(0, 40, area.width, 30);
                render_tab_merge_requests(
                    f,
                    ctx,
                    &mut app,
                    content_area,
                    detail_rect,
                    Block::default(),
                );
            })
            .unwrap();

        let buffer = terminal.backend().buffer();
        let content: String = buffer.content().iter().map(|c| c.symbol()).collect();
        assert!(content.contains("Loading merge requests..."));
    }

    #[test]
    fn test_selected_and_checked_row_buffer() {
        let backend = TestBackend::new(50, 10);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = App::default();
        app.issues.set_items(vec![Issue {
            iid: 1,
            title: "Issue 1".to_string(),
            state: "opened".to_string(),
            labels: vec![],
            updated_at: String::new(),
            created_at: None,
            closed_at: None,
            author: Author {
                username: "alice".to_string(),
            },
            milestone: None,
            assignees: vec![],
            description: None,
            due_date: None,
            web_url: "".to_string(),
            project_path: "owner/repo".to_string(),
            related_mrs: None,
        }]);
        app.refresh_list_view(crate::tab::Tab::Issues);
        app.selected_issues.insert(("owner/repo".to_string(), 1));

        let icons = std::sync::Arc::clone(&app.icons);
        let ctx = &crate::ui::render_ctx::RenderCtx::new(&app, &icons);
        terminal
            .draw(|f| {
                let area = f.area();
                let content_area = Rect::new(0, 0, area.width, 5);
                let detail_rect = Rect::new(0, 5, area.width, 5);
                render_tab_issues(
                    f,
                    ctx,
                    &mut app,
                    content_area,
                    detail_rect,
                    Block::default(),
                );
            })
            .unwrap();

        let buffer = terminal.backend().buffer();
        let theme = &ctx.theme;
        // Row 1 is the first data row.
        // x=3 is the leftmost selection bar cell (after 3-char highlight arrow gutter).
        assert_eq!(buffer[(3, 1)].bg, theme.checked_bg);
        // x=5 is the ID "#1" cell, which should have the cursor highlight background.
        assert_eq!(buffer[(5, 1)].bg, theme.highlight_bg);
    }

    fn jobs_app_showing_trace(trace: crate::domain::job_trace::JobTrace) -> App {
        let mut app = App::default();
        app.jobs.set_items(vec![crate::domain::pipelines::Job {
            id: 1,
            status: "success".to_string(),
            stage: "test".to_string(),
            name: "job1".to_string(),
            matrix: None,
            duration_seconds: None,
            runner: None,
            ..Default::default()
        }]);
        app.job_trace = Some(crate::ui::job_trace::JobTraceView::new(trace));
        app
    }

    /// Renders the Jobs tab with the trace pane on rows 10-19.
    fn render_jobs_with_trace_pane(app: &mut App) -> Terminal<TestBackend> {
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        let icons = std::sync::Arc::clone(&app.icons);
        let ctx = &crate::ui::render_ctx::RenderCtx::new(app, &icons);
        terminal
            .draw(|f| {
                let area = f.area();
                let content_area = Rect::new(0, 0, area.width, 10);
                let detail_rect = Rect::new(0, 10, area.width, 10);
                render_tab_jobs(f, ctx, app, content_area, detail_rect, Block::default());
            })
            .unwrap();
        terminal
    }

    fn buffer_row(terminal: &Terminal<TestBackend>, y: u16) -> String {
        let buffer = terminal.backend().buffer();
        (0..buffer.area.width)
            .map(|x| buffer[(x, y)].symbol())
            .collect()
    }

    #[test]
    fn render_tab_jobs_clamps_page_scroll_past_trace_end() {
        let trace =
            crate::domain::job_trace::JobTrace::from_read("line\n".repeat(200).as_bytes(), false);
        let mut app = jobs_app_showing_trace(trace);
        app.detail_scroll = 999;

        let terminal = render_jobs_with_trace_pane(&mut app);

        assert_eq!(
            app.detail_scroll, 192,
            "detail_scroll should clamp to the trace's max_scroll, not keep counting past it"
        );
        assert_eq!(buffer_row(&terminal, 18), format!("│{:<98}│", "line"));
    }

    #[test]
    fn render_tab_jobs_marks_a_truncated_trace_in_the_pane_title() {
        let trace = crate::domain::job_trace::JobTrace::from_read(b"first part\n", true);
        let mut app = jobs_app_showing_trace(trace);

        let terminal = render_jobs_with_trace_pane(&mut app);

        let title = " Trace [TRUNCATED: first 16 MiB] ";
        assert_eq!(
            buffer_row(&terminal, 10),
            format!("┌{title}{}┐", "─".repeat(98 - title.len()))
        );
        assert_eq!(buffer_row(&terminal, 11), format!("│{:<98}│", "first part"));
    }

    #[test]
    fn render_tab_jobs_shows_the_selected_jobs_metadata_above_its_trace() {
        let trace = crate::domain::job_trace::JobTrace::from_read(b"first part\n", false);
        let mut app = jobs_app_showing_trace(trace);
        app.jobs.update(&1, |job| {
            job.runner = Some("gitlab-runner-7".to_string());
            job.web_url = Some("https://gitlab.com/o/r/-/jobs/1".to_string());
        });
        app.jobs.select(&1);
        let mut terminal = Terminal::new(TestBackend::new(100, 40)).unwrap();

        let icons = std::sync::Arc::clone(&app.icons);
        let ctx = &crate::ui::render_ctx::RenderCtx::new(&app, &icons);
        terminal
            .draw(|f| {
                let area = f.area();
                render_tab_jobs(
                    f,
                    ctx,
                    &mut app,
                    Rect::new(0, 0, area.width, 10),
                    Rect::new(0, 10, area.width, 30),
                    Block::default(),
                );
            })
            .unwrap();

        let rows = buffer_rows(&terminal);
        assert!(rows[10].contains("Preview: Job #1"), "{:?}", rows[10]);
        let header: Vec<(&str, &str)> = rows[11..17]
            .iter()
            .map(|row| {
                let cells: Vec<&str> = row
                    .split(['│', ' '])
                    .filter(|cell| !cell.is_empty())
                    .collect();
                (cells[1], cells[cells.len() - 1])
            })
            .collect();
        assert_eq!(
            header,
            [
                ("ID", "#1"),
                ("Name", "job1"),
                ("Status", "SUCCESS"),
                ("Stage", "test"),
                ("Runner", "gitlab-runner-7"),
                ("URL", "https://gitlab.com/o/r/-/jobs/1"),
            ]
        );
        assert_eq!(rows[18], format!("┌ Trace {}┐", "─".repeat(91)));
        assert_eq!(rows[19], format!("│{:<98}│", "first part"));
        // 30 rows less the 8-row header and the trace pane's two borders.
        assert_eq!(app.job_trace.as_ref().unwrap().viewport_height(), 20);
    }

    #[test]
    fn render_tab_jobs_header_keeps_a_wrapped_url_in_the_side_pane() {
        let trace = crate::domain::job_trace::JobTrace::from_read(b"first part\n", false);
        let mut app = jobs_app_showing_trace(trace);
        app.jobs.update(&1, |job| {
            job.runner = Some("gitlab-runner-7".to_string());
            job.web_url = Some("https://gitlab.com/o/r/-/jobs/1".to_string());
        });
        app.jobs.select(&1);
        let mut terminal = Terminal::new(TestBackend::new(45, 40)).unwrap();

        let icons = std::sync::Arc::clone(&app.icons);
        let ctx = &crate::ui::render_ctx::RenderCtx::new(&app, &icons);
        terminal
            .draw(|f| {
                let area = f.area();
                render_tab_jobs(
                    f,
                    ctx,
                    &mut app,
                    Rect::new(0, 0, area.width, 10),
                    Rect::new(0, 10, area.width, 30),
                    Block::default(),
                );
            })
            .unwrap();

        // The 45-column side pane wraps the URL onto a second row, which the
        // header must leave room for.
        let rows = buffer_rows(&terminal);
        let url: Vec<&str> = rows[16]
            .split(['│', ' '])
            .filter(|cell| !cell.is_empty())
            .collect();
        assert_eq!(
            (url[1], url[url.len() - 1]),
            ("URL", "https://gitlab.com/o/r/-/jobs")
        );
        assert_eq!(rows[17], format!("│{:<43}│", format!("{:11}/1", "")));
        assert_eq!(rows[18], format!("└{}┘", "─".repeat(43)));
        assert_eq!(rows[19], format!("┌ Trace {}┐", "─".repeat(36)));
        assert_eq!(rows[20], format!("│{:<43}│", "first part"));
    }

    #[test]
    fn jump_to_trace_failure_scrolls_a_wrapped_trace_to_the_failure_row() {
        let mut log = format!("{}\nok\nERROR: Job failed: exit code 1\n", "x".repeat(250));
        log.push_str(&"after\n".repeat(50));
        let trace = crate::domain::job_trace::JobTrace::from_read(log.as_bytes(), false);
        let mut app = jobs_app_showing_trace(trace);
        app.job_trace_wrap = true;

        app.jump_to_trace_failure(None);
        let terminal = render_jobs_with_trace_pane(&mut app);

        // At 98 cells the first line takes rows 0-2 and "ok" row 3.
        assert_eq!(app.detail_scroll, 4);
        assert_eq!(
            buffer_row(&terminal, 11),
            format!("│{:<98}│", "ERROR: Job failed: exit code 1")
        );
    }

    #[test]
    fn trace_search_scrolls_a_wrapped_trace_to_the_match_row() {
        let mut log = format!("{}\nok\nneedle in the log\n", "x".repeat(250));
        log.push_str(&"after\n".repeat(50));
        let trace = crate::domain::job_trace::JobTrace::from_read(log.as_bytes(), false);
        let mut app = jobs_app_showing_trace(trace);
        app.job_trace_wrap = true;
        app.job_trace_searching = true;

        for c in "needle".chars() {
            let press = crate::keybinding::KeyPress::from(crossterm::event::KeyEvent::from(
                crossterm::event::KeyCode::Char(c),
            ));
            crate::handlers::search::handle_trace_search_key(&mut app, &press);
        }
        let terminal = render_jobs_with_trace_pane(&mut app);

        // At 98 cells the first line takes rows 0-2 and "ok" row 3.
        assert_eq!(app.detail_scroll, 4);
        assert_eq!(
            buffer_row(&terminal, 11),
            format!("│{:<98}│", "needle in the log")
        );
    }

    #[test]
    fn jump_to_trace_failure_moves_past_failures_on_the_last_page_and_wraps() {
        let mut log = "fatal: early\n".to_string();
        log.push_str(&"ok\n".repeat(50));
        log.push_str("error: late\nok\nERROR: Job failed: exit code 1\n");
        let trace = crate::domain::job_trace::JobTrace::from_read(log.as_bytes(), false);
        let mut app = jobs_app_showing_trace(trace);

        // 54 lines in an 8-row pane: the last page starts at line 46, below
        // both late failures (lines 51 and 53).
        let mut scrolls = Vec::new();
        let mut search_starts = Vec::new();
        for _ in 0..3 {
            let after = app.job_trace.as_ref().unwrap().failure_search_start();
            app.jump_to_trace_failure(Some(after));
            render_jobs_with_trace_pane(&mut app);
            scrolls.push(app.detail_scroll);
            search_starts.push(app.job_trace.as_ref().unwrap().failure_search_start());
        }

        assert_eq!(scrolls, vec![46, 46, 0]);
        assert_eq!(search_starts, vec![51, 53, 0]);
    }

    fn buffer_rows(terminal: &Terminal<TestBackend>) -> Vec<String> {
        let buffer = terminal.backend().buffer();
        let width = buffer.area.width as usize;
        buffer
            .content()
            .chunks(width)
            .map(|row| row.iter().map(|c| c.symbol()).collect())
            .collect()
    }

    #[test]
    fn render_tab_jobs_strips_escape_sequences_from_needs() {
        let backend = TestBackend::new(160, 20);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = App::default();
        app.gitlab_client = Some(crate::domain::client::GitlabClient {
            is_github: true,
            backend: crate::backend::create_backend(true),
            tx: None,
            page_size: 30,
            api_per_page: 30,
            show_read_notifications: false,
            opened_pipeline: None,
        });
        app.jobs.set_items(vec![crate::domain::pipelines::Job {
            id: 1,
            status: "success".to_string(),
            stage: "test".to_string(),
            name: "deploy".to_string(),
            matrix: None,
            duration_seconds: None,
            runner: None,
            needs: vec![
                "\u{1b}[31mbuild\u{1b}[0m".to_string(),
                "\u{9b}2Jlint".to_string(),
            ],
            ..Default::default()
        }]);
        app.enabled_columns
            .entry(Tab::Jobs)
            .or_default()
            .insert("Needs".to_string());
        app.active_tab = Tab::Jobs;
        app.sync_list_views();

        let icons = std::sync::Arc::clone(&app.icons);
        let ctx = &crate::ui::render_ctx::RenderCtx::new(&app, &icons);
        terminal
            .draw(|f| {
                let area = f.area();
                render_tab_jobs(
                    f,
                    ctx,
                    &mut app,
                    Rect::new(0, 0, area.width, 10),
                    Rect::new(0, 10, area.width, 10),
                    Block::default(),
                );
            })
            .unwrap();

        let rows = buffer_rows(&terminal);
        let job_row = rows
            .iter()
            .find(|row| row.contains("deploy"))
            .expect("job row rendered");
        assert!(
            job_row.trim_end().ends_with(" build, lint"),
            "row: {job_row:?}"
        );
    }

    #[test]
    fn sorted_column_header_carries_the_sort_arrow() {
        let ctx = &crate::ui::render_ctx::RenderCtx::for_tests();
        let sort_desc = ctx.icons.sort_desc.clone();
        let backend = TestBackend::new(160, 20);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = App::default();
        app.issues.set_items(vec![Issue {
            iid: 1,
            title: "Issue 1".to_string(),
            state: "opened".to_string(),
            labels: vec![],
            updated_at: String::new(),
            created_at: None,
            closed_at: None,
            author: Author {
                username: "u1".to_string(),
            },
            milestone: None,
            assignees: vec![],
            description: None,
            due_date: None,
            web_url: String::new(),
            project_path: String::new(),
            related_mrs: None,
        }]);
        app.group_by_column
            .insert(Tab::Issues, Some("Title".to_string()));
        app.group_ascending.insert(Tab::Issues, false);
        app.environments
            .set_items(vec![crate::domain::deployments::Environment {
                id: 1,
                name: "production".to_string(),
                state: "available".to_string(),
                external_url: None,
                last_deployment: None,
            }]);
        app.group_by_column
            .insert(Tab::Environments, Some("Name".to_string()));
        app.group_ascending.insert(Tab::Environments, false);
        app.active_tab = Tab::Environments;
        app.sync_list_views();
        app.refresh_list_view(Tab::Issues);

        let headers = |terminal: &Terminal<TestBackend>| buffer_rows(terminal)[0].clone();
        terminal
            .draw(|f| {
                let area = f.area();
                render_tab_issues(
                    f,
                    ctx,
                    &mut app,
                    Rect::new(0, 0, area.width, 10),
                    Rect::new(0, 10, area.width, 10),
                    Block::default(),
                );
            })
            .unwrap();
        let issue_header = headers(&terminal);
        assert!(
            issue_header.contains(&format!("Title{sort_desc}")),
            "{issue_header}"
        );
        assert!(
            !issue_header.contains(&format!("ID{sort_desc}")),
            "{issue_header}"
        );

        terminal
            .draw(|f| {
                let area = f.area();
                render_tab_environments(
                    f,
                    ctx,
                    &mut app,
                    Rect::new(0, 0, area.width, 10),
                    Rect::new(0, 10, area.width, 10),
                    Block::default(),
                );
            })
            .unwrap();
        let env_header = headers(&terminal);
        assert!(
            env_header.contains(&format!("Name{sort_desc}")),
            "{env_header}"
        );
    }

    #[test]
    fn table_columns_follow_the_saved_column_order() {
        use crate::backend::BackendKind;
        use crate::column_order::same_column;

        const CELL: &str = "zzcell";
        let column_of = |row: &str, text: &str| row.find(text).map(|at| row[..at].chars().count());
        let mut terminal = Terminal::new(TestBackend::new(400, 12)).unwrap();
        let renderers: [(Tab, TabRenderer, &str); 6] = [
            (Tab::Issues, render_tab_issues, "Title"),
            (Tab::MergeRequests, render_tab_merge_requests, "Title"),
            (Tab::Pipelines, render_tab_pipelines, "Ref"),
            (Tab::Jobs, render_tab_jobs, "Name"),
            (Tab::Todos, render_tab_todos, "Title"),
            (Tab::Milestones, render_tab_milestones, "Title"),
        ];
        for (kind, other_kind) in [
            (BackendKind::GitLab, BackendKind::GitHub),
            (BackendKind::GitHub, BackendKind::GitLab),
        ] {
            for (tab, render, cell_column) in renderers {
                let mut app = App::default();
                app.gitlab_client = Some(crate::domain::client::GitlabClient {
                    is_github: kind.is_github(),
                    backend: crate::backend::create_backend(kind.is_github()),
                    tx: None,
                    page_size: 30,
                    api_per_page: 30,
                    show_read_notifications: false,
                    opened_pipeline: None,
                });
                app.active_tab = tab;
                let columns = tab.columns(kind, false);
                let other_host_only: Vec<&str> = tab
                    .columns(other_kind, false)
                    .into_iter()
                    .filter(|label| !columns.iter().any(|own| same_column(own, label)))
                    .collect();
                app.enabled_columns.insert(
                    tab,
                    columns
                        .iter()
                        .chain(&other_host_only)
                        .map(|c| c.to_string())
                        .collect(),
                );
                let reversed: Vec<String> = columns.iter().rev().map(|c| c.to_string()).collect();
                app.column_order.insert(tab, reversed.clone());
                match tab {
                    Tab::Issues => {
                        app.issues.set_items(
                            serde_json::from_value(serde_json::json!([{
                                "iid": 1, "title": CELL, "state": "opened", "updated_at": "",
                                "author": { "username": "u1" }
                            }]))
                            .unwrap(),
                        );
                    }
                    Tab::MergeRequests => {
                        app.mrs.set_items(
                            serde_json::from_value(serde_json::json!([{
                                "iid": 1, "title": CELL, "state": "opened", "updated_at": "",
                                "author": { "username": "u1" }, "target_branch": "main",
                                "draft": false
                            }]))
                            .unwrap(),
                        );
                    }
                    Tab::Pipelines => {
                        app.pipeline_descent.on_screen_mut().set_items(
                            serde_json::from_value(serde_json::json!([
                                { "id": 1, "status": "success", "ref": CELL, "updated_at": "" }
                            ]))
                            .unwrap(),
                        );
                    }
                    Tab::Jobs => {
                        app.jobs.set_items(
                            serde_json::from_value(serde_json::json!([
                                { "id": 1, "status": "success", "stage": "build", "name": CELL }
                            ]))
                            .unwrap(),
                        );
                    }
                    Tab::Todos => {
                        app.todos
                            .set_items(vec![crate::domain::notifications::Notification {
                                title: CELL.to_string(),
                                ..Default::default()
                            }]);
                    }
                    Tab::Milestones => {
                        app.milestones
                            .set_items(vec![crate::domain::milestones::Milestone {
                                title: CELL.to_string(),
                                ..Default::default()
                            }]);
                    }
                    _ => unreachable!("{tab:?} has no renderer in this test"),
                }
                app.sync_list_views();

                let icons = std::sync::Arc::clone(&app.icons);
                let ctx = &crate::ui::render_ctx::RenderCtx::new(&app, &icons);
                terminal
                    .draw(|f| {
                        let area = f.area();
                        render(
                            f,
                            ctx,
                            &mut app,
                            Rect::new(0, 0, area.width, 6),
                            Rect::new(0, 6, area.width, 6),
                            Block::default(),
                        );
                    })
                    .unwrap();

                let rows = buffer_rows(&terminal);
                let header = rows
                    .iter()
                    .find(|row| row.contains("ID "))
                    .map(|row| format!(" {row}"))
                    .unwrap_or_else(|| panic!("{kind:?} {tab:?}: no header row"));
                let positions: Vec<usize> = reversed
                    .iter()
                    .map(|label| {
                        header
                            .find(&format!(" {label} "))
                            .unwrap_or_else(|| panic!("{kind:?} {tab:?}: no {label} in {header:?}"))
                    })
                    .collect();
                assert!(
                    positions.windows(2).all(|pair| pair[0] < pair[1]),
                    "{kind:?} {tab:?}: {header:?}"
                );
                for label in other_host_only {
                    assert!(
                        !header.contains(&format!(" {label} ")),
                        "{kind:?} {tab:?}: {label} drawn in {header:?}"
                    );
                }
                let cell_row = rows
                    .iter()
                    .find(|row| row.contains(CELL))
                    .unwrap_or_else(|| panic!("{kind:?} {tab:?}: no row drawn"));
                assert_eq!(
                    column_of(cell_row, CELL),
                    column_of(&header, &format!(" {cell_column} ")),
                    "{kind:?} {tab:?}: {cell_column} cell not under its header\n{header}\n {cell_row}"
                );
            }
        }
    }

    type TabRenderer = fn(&mut Frame, &RenderCtx<'_>, &mut App, Rect, Rect, Block<'_>);

    #[test]
    fn render_tab_environments_strips_escape_sequences_from_url() {
        let backend = TestBackend::new(160, 20);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = App::default();
        app.active_tab = Tab::Environments;
        app.environments
            .set_items(vec![crate::domain::deployments::Environment {
            id: 1,
            name: "production".to_string(),
            state: "available".to_string(),
            external_url: Some(
                "\u{1b}]8;;https://evil.example\u{7}https://prod.example\u{1b}]8;;\u{7}\u{1b}[2J"
                    .to_string(),
            ),
            last_deployment: None,
        }]);
        app.enabled_columns
            .entry(Tab::Environments)
            .or_default()
            .insert("URL".to_string());
        app.sync_list_views();

        let icons = std::sync::Arc::clone(&app.icons);
        let ctx = &crate::ui::render_ctx::RenderCtx::new(&app, &icons);
        terminal
            .draw(|f| {
                let area = f.area();
                render_tab_environments(
                    f,
                    ctx,
                    &mut app,
                    Rect::new(0, 0, area.width, 10),
                    Rect::new(0, 10, area.width, 10),
                    Block::default(),
                );
            })
            .unwrap();

        let rows = buffer_rows(&terminal);
        let env_row = rows
            .iter()
            .find(|row| row.contains("production"))
            .expect("environment row rendered");
        let cells: Vec<_> = env_row.split_whitespace().collect();
        let icons = ctx.icons;
        assert_eq!(
            cells,
            [
                icons.highlight_arrow.as_str(),
                "production",
                icons.state_open.as_str(),
                "AVAILABLE",
                "N/A",
                "https://prod.example"
            ],
        );
    }

    #[test]
    fn unwrapped_terminal_scrolls_until_the_oldest_entry_is_the_copied_row() {
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = App::default();
        for command in ["Fetch issues: glab issue list", "Fetch MRs: glab mr list"] {
            app.terminal_commands
                .push(crate::command_log::TerminalCommand {
                    timestamp: String::new(),
                    command: command.to_string(),
                    status: "Success".to_string(),
                    ..Default::default()
                });
        }
        app.terminal_scroll = usize::MAX;

        let icons = std::sync::Arc::clone(&app.icons);
        let ctx = &crate::ui::render_ctx::RenderCtx::new(&app, &icons);
        terminal
            .draw(|f| {
                let area = f.area();
                render_tab_terminal(f, ctx, &mut app, area);
            })
            .unwrap();

        assert_eq!(app.terminal_scroll, 1);
        assert_eq!(app.terminal_cursor(app.terminal_commands.len()), Some(0));
    }

    #[test]
    fn render_tab_jobs_saturates_follow_scroll_past_u16_rows() {
        let text: String = (0..70_000).map(|line| format!("{line}\n")).collect();
        let trace = crate::domain::job_trace::JobTrace::from_read(text.as_bytes(), false);
        let mut app = jobs_app_showing_trace(trace);
        app.detail_scroll_to_bottom = true;

        let terminal = render_jobs_with_trace_pane(&mut app);

        assert_eq!(app.detail_scroll, u16::MAX);
        assert_eq!(buffer_row(&terminal, 11), format!("│{:<98}│", "65535"));
    }

    #[test]
    fn render_milestone_drill_down_splits_issues_and_mrs_and_updates_preview() {
        use crate::domain::milestones::Milestone;
        use crate::domain::mr::MergeRequest;

        let backend = TestBackend::new(180, 40);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = App::default();
        app.milestones.set_items(vec![Milestone {
            iid: 5,
            title: "v5.0".to_string(),
            description: Some("Ship the split drill-down view".to_string()),
            state: "active".to_string(),
            start_date: Some("2026-01-01".to_string()),
            due_date: Some("2026-12-31".to_string()),
            ..Milestone::default()
        }]);
        app.issues.set_items(vec![Issue {
            iid: 11,
            title: "Fix milestone issue".to_string(),
            state: "opened".to_string(),
            labels: vec![],
            updated_at: String::new(),
            created_at: None,
            closed_at: None,
            author: Author {
                username: "alice".to_string(),
            },
            milestone: Some(crate::domain::issues::Milestone {
                title: "v5.0".to_string(),
                iid: 5,
                id: 5,
                state: "active".to_string(),
            }),
            assignees: vec![],
            description: Some("Issue preview body".to_string()),
            due_date: None,
            web_url: String::new(),
            project_path: String::new(),
            related_mrs: None,
        }]);
        let mut mr: MergeRequest = serde_json::from_value(serde_json::json!({
            "iid": 22,
            "title": "Implement milestone PR",
            "state": "opened",
            "updated_at": "2026-01-01T00:00:00Z",
            "author": { "username": "bob" },
            "target_branch": "main",
            "draft": false,
            "project_path": ""
        }))
        .expect("merge request fixture");
        mr.milestone = Some(crate::domain::mr::Milestone {
            title: "v5.0".to_string(),
        });
        mr.description = Some("MR preview body".to_string());
        app.mrs.set_items(vec![mr]);

        app.open_milestone_drill(
            5,
            String::new(),
            "v5.0".to_string(),
            crate::app::MilestoneItemsKind::Issues,
        );

        let icons = std::sync::Arc::clone(&app.icons);
        let ctx = &crate::ui::render_ctx::RenderCtx::new(&app, &icons);
        terminal
            .draw(|f| {
                let area = f.area();
                let content_area = Rect::new(0, 0, 115, area.height);
                let detail_rect = Rect::new(115, 0, area.width - 115, area.height);
                render_milestone_drill_down(
                    f,
                    ctx,
                    &mut app,
                    content_area,
                    detail_rect,
                    Block::default(),
                );
            })
            .unwrap();

        let rendered_milestone: String = (0..40)
            .map(|y| buffer_row(&terminal, y))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(rendered_milestone.contains("v5.0"));
        assert!(rendered_milestone.contains("2026-01-01"));
        assert!(rendered_milestone.contains("2026-12-31"));
        assert!(
            rendered_milestone.contains("Ship the split drill-down view"),
            "rendered_milestone:\n{rendered_milestone}"
        );
        assert!(rendered_milestone.contains(&format!("1 {} open", icons.state_open)));
        assert!(rendered_milestone.contains(&format!("0 {} closed", icons.state_closed)));

        // Stepping down from the Milestone pane onto the Issues card switches the third pane to Issues
        app.set_milestone_drill_on_milestone(false);
        let ctx = &crate::ui::render_ctx::RenderCtx::new(&app, &icons);
        terminal
            .draw(|f| {
                let area = f.area();
                let content_area = Rect::new(0, 0, 115, area.height);
                let detail_rect = Rect::new(115, 0, area.width - 115, area.height);
                render_milestone_drill_down(
                    f,
                    ctx,
                    &mut app,
                    content_area,
                    detail_rect,
                    Block::default(),
                );
            })
            .unwrap();
        let rendered_issues_overview: String = (0..40)
            .map(|y| buffer_row(&terminal, y))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(rendered_issues_overview.contains("Fix milestone issue"));
        assert!(!rendered_issues_overview.contains("Implement milestone PR"));

        // Switching kind at the overview level swaps the bottom table to Merge Requests
        app.switch_milestone_drill_kind();
        let ctx = &crate::ui::render_ctx::RenderCtx::new(&app, &icons);
        terminal
            .draw(|f| {
                let area = f.area();
                let content_area = Rect::new(0, 0, 115, area.height);
                let detail_rect = Rect::new(115, 0, area.width - 115, area.height);
                render_milestone_drill_down(
                    f,
                    ctx,
                    &mut app,
                    content_area,
                    detail_rect,
                    Block::default(),
                );
            })
            .unwrap();
        let rendered_overview_mr: String = (0..40)
            .map(|y| buffer_row(&terminal, y))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(rendered_overview_mr.contains("Implement milestone PR"));
        assert!(!rendered_overview_mr.contains("Fix milestone issue"));

        // Switch back to Issues and enter the pane to show Issue preview in detail_rect
        app.switch_milestone_drill_kind();
        app.set_milestone_drill_in_pane(true);
        let ctx = &crate::ui::render_ctx::RenderCtx::new(&app, &icons);
        terminal
            .draw(|f| {
                let area = f.area();
                let content_area = Rect::new(0, 0, 115, area.height);
                let detail_rect = Rect::new(115, 0, area.width - 115, area.height);
                render_milestone_drill_down(
                    f,
                    ctx,
                    &mut app,
                    content_area,
                    detail_rect,
                    Block::default(),
                );
            })
            .unwrap();

        let drill = app.milestone_drill.as_ref().unwrap();
        assert!(drill.milestone_area.is_some());
        assert!(drill.issues_area.is_some());
        assert!(drill.mrs_area.is_some());

        let rendered: String = (0..40)
            .map(|y| buffer_row(&terminal, y))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(rendered.contains("v5.0"));
        assert!(rendered.contains("2026-01-01"));
        assert!(rendered.contains("2026-12-31"));
        assert!(rendered.contains("Fix milestone issue"));
        assert!(rendered.contains("Issue preview body"));

        app.switch_milestone_drill_kind();
        let ctx = &crate::ui::render_ctx::RenderCtx::new(&app, &icons);
        terminal
            .draw(|f| {
                let area = f.area();
                let content_area = Rect::new(0, 0, 115, area.height);
                let detail_rect = Rect::new(115, 0, area.width - 115, area.height);
                render_milestone_drill_down(
                    f,
                    ctx,
                    &mut app,
                    content_area,
                    detail_rect,
                    Block::default(),
                );
            })
            .unwrap();

        let rendered_mr: String = (0..40)
            .map(|y| buffer_row(&terminal, y))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(rendered_mr.contains("MR preview body"));
    }
}

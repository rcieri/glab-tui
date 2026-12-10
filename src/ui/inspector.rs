use std::borrow::Cow;
use std::collections::HashMap;

use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, List, ListItem, ListState, Paragraph},
};

use crate::app::{EditMenu, EntityDocument, Field, FieldTone, FieldType, InspectorContent};
use crate::config::Theme;
use crate::domain::issues::Issue;
use crate::ui::helpers::{get_label_color, rendered_line_count};
use crate::ui::render_ctx::RenderCtx;
use crate::utils::format::{sanitize_untrusted, wrap_ranges};
use crate::utils::markdown::render_markdown;

/// Map a `FieldTone` to the same `(fg, badge_bg, bold)` triple the table uses
/// for the Approval/Mergeable columns, so a toned preview field renders with a
/// colored background identical to its table cell. `is_selected` mirrors the
/// table's selection override (selected → `highlight_bg`).
fn tone_badge_style(
    tone: &FieldTone,
    is_selected: bool,
    theme: &crate::config::Theme,
) -> (Color, Option<Color>, bool) {
    let (fg, bg, bold) = match tone {
        FieldTone::Green => (theme.green, theme.green_bg, true),
        FieldTone::Red => (theme.red, theme.red_bg, true),
        FieldTone::Yellow => (theme.yellow, theme.yellow_bg, true),
        FieldTone::Blue => (theme.blue, theme.blue_bg, true),
        FieldTone::Muted => (theme.text_muted, theme.bg, false),
    };
    let badge_bg = if is_selected {
        Some(theme.highlight_bg)
    } else {
        Some(bg)
    };
    (fg, badge_bg, bold)
}

pub enum InspectorMode<'a> {
    ReadOnly { scroll: u16, title_suffix: &'a str },
    Interactive { menu: &'a mut EditMenu },
}

pub(crate) fn render_entity_inspector(
    f: &mut Frame,
    ctx: &RenderCtx<'_>,
    doc: &EntityDocument,
    area: Rect,
    mut mode: InspectorMode<'_>,
    label_colors: &HashMap<String, Color>,
) -> u16 {
    let icons = ctx.icons;
    let theme = &ctx.theme;

    // The view (ReadOnly) and edit (Interactive) modes share one render path:
    // the same outer block, the same fields/content layout, and the same field
    // list. The mode only changes (a) the title/border styling, (b) whether a
    // submit footer is shown, (c) field selection/cursor state, and (d) how the
    // content pane is drawn (read-only renderer vs. editable description).
    let (title, border_color, is_interactive) = match &mode {
        InspectorMode::Interactive { .. } => (
            if !doc.title.is_empty() {
                format!(
                    " {} {} ",
                    icons.label_details,
                    sanitize_untrusted(&doc.title)
                )
            } else {
                format!(" {} Edit ", icons.label_details)
            },
            theme.border_focused,
            true,
        ),
        InspectorMode::ReadOnly { title_suffix, .. } => (
            if !doc.title.is_empty() {
                format!(
                    " {} Preview: {} ",
                    icons.label_details,
                    sanitize_untrusted(&doc.title)
                )
            } else if title_suffix.is_empty() {
                format!(" {} Preview ", icons.label_details)
            } else {
                format!(" {} Preview{} ", icons.label_details, title_suffix)
            },
            theme.border,
            false,
        ),
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(border_color))
        .title(title)
        .title_style(
            Style::default()
                .fg(theme.header_fg)
                .add_modifier(Modifier::BOLD),
        );

    let inner = block.inner(area);
    f.render_widget(block, area);

    if inner.width == 0 || inner.height == 0 {
        return 0;
    }

    // Reserve a footer for the submit/save button in edit mode.
    let (main_area, submit_area) = if is_interactive {
        let layout = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(1), Constraint::Length(3)])
            .split(inner);
        (layout[0], layout[1])
    } else {
        (inner, Rect::default())
    };

    // Field-list parameters and "is there a content pane to draw" are the only
    // mode-driven inputs to the shared layout below.
    let (has_content, field_list) = match &mode {
        InspectorMode::Interactive { menu } => (
            matches!(&doc.content, InspectorContent::Custom(lines) if !lines.is_empty())
                || menu.fields.iter().any(|f| {
                    (f.label == "Description" || f.label == "Release Notes")
                        && f.kind == FieldType::Text
                }),
            FieldList {
                fields: &doc.fields,
                selected_idx: Some(menu.selected_idx),
                editing: menu.editing,
                cursor_pos: menu.cursor_pos,
                label_colors,
                skip_description: true,
                interactive: true,
            },
        ),
        InspectorMode::ReadOnly { .. } => (
            match &doc.content {
                InspectorContent::Empty(_) => false,
                InspectorContent::Markdown(m) => !m.trim().is_empty(),
                InspectorContent::MilestoneRelated { .. } => true,
                InspectorContent::PipelineStages(jobs) => !jobs.is_empty(),
                InspectorContent::Custom(lines) => !lines.is_empty(),
            },
            FieldList::read_only(&doc.fields, label_colors),
        ),
    };

    let has_fields = !doc.fields.is_empty();

    let max_scroll = if has_content && has_fields {
        // Single column: metadata fields on top, full-width markdown below.
        // Replaces the old side-by-side duplex (and the narrow stacked)
        // layouts — the description now owns the full width beneath the
        // metadata, which is always visible.
        let field_count = doc
            .fields
            .iter()
            .filter(|f| {
                !(f.kind == FieldType::Section
                    && (f.label.to_uppercase() == "DESCRIPTION"
                        || f.label.to_uppercase() == "RELEASE NOTES"))
            })
            .count() as u16;
        let field_height = (field_count + 1)
            .min(main_area.height.saturating_sub(4))
            .max(3);

        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(field_height), Constraint::Min(3)])
            .split(main_area);

        render_fields_list(f, ctx, &mut mode, &field_list, chunks[0]);
        render_content_pane(f, ctx, &mut mode, doc, chunks[1], Borders::TOP)
    } else if has_content {
        // Only content.
        render_content_pane(f, ctx, &mut mode, doc, main_area, Borders::NONE)
    } else {
        // Only fields.
        render_fields_list(f, ctx, &mut mode, &field_list, main_area);
        0
    };

    // Submit/save footer (edit mode only).
    if is_interactive {
        render_submit_footer(f, ctx, &mut mode, submit_area);
    }

    max_scroll
}

/// Render the shared field list. In edit mode the list is driven by the menu's
/// selection/state; in view mode a fresh state is used each frame.
fn render_fields_list(
    f: &mut Frame,
    ctx: &RenderCtx<'_>,
    mode: &mut InspectorMode<'_>,
    field_list: &FieldList,
    area: Rect,
) {
    let field_items = build_field_list_items(ctx, field_list, area.width);
    let list = List::new(field_items).style(Style::default().bg(ctx.theme.bg));

    let mut state = match mode {
        InspectorMode::Interactive { menu } => menu.state,
        InspectorMode::ReadOnly { .. } => ListState::default(),
    };
    f.render_stateful_widget(list, area, &mut state);
    if let InspectorMode::Interactive { menu } = mode {
        menu.state = state;
    }
}

/// Render the content pane. Read-only previews defer to `render_inspector_content`
/// (markdown / ansi trace / pipeline stages / custom lines); the editable form
/// draws its dedicated Description pane with an optional inline cursor. The
/// `borders` argument selects the separator orientation: `LEFT` for the
/// side-by-side layout, `TOP` for the stacked layout, `NONE` when the content
/// fills the whole pane.
fn render_content_pane(
    f: &mut Frame,
    ctx: &RenderCtx<'_>,
    mode: &mut InspectorMode<'_>,
    doc: &EntityDocument,
    area: Rect,
    borders: ratatui::widgets::Borders,
) -> u16 {
    let theme = &ctx.theme;

    match mode {
        InspectorMode::Interactive { menu } => {
            // Bulk-edit menus carry a Custom item list instead of a Description
            // document; render it verbatim rather than through markdown.
            let custom_lines = match &doc.content {
                InspectorContent::Custom(lines) => Some(lines.clone()),
                _ => None,
            };
            // Description pane is driven by the document content (the helper
            // builds the doc from the menu), keyed off the Description field.
            let is_desc_selected = menu.selected_idx < doc.fields.len()
                && (doc.fields[menu.selected_idx].label == "Description"
                    || doc.fields[menu.selected_idx].label == "Release Notes")
                && doc.fields[menu.selected_idx].kind == FieldType::Text;
            let desc_value = match &doc.content {
                InspectorContent::Markdown(m) => m.clone(),
                _ => String::new(),
            };

            // Block chrome matches the read-only preview, but the active side
            // (description selected) gets a focused border so the user can tell
            // which side of the view they're on.
            let border_color = if is_desc_selected {
                theme.border_focused
            } else {
                theme.border
            };
            let desc_block = Block::default()
                .borders(borders)
                .border_style(Style::default().fg(border_color));

            let desc_inner = desc_block.inner(area);
            f.render_widget(desc_block, area);

            if desc_inner.width == 0 || desc_inner.height == 0 {
                return 0;
            }

            let desc_lines = if is_desc_selected && menu.editing {
                let cursor_style = Style::default()
                    .fg(theme.highlight_bg)
                    .bg(theme.text_normal)
                    .add_modifier(Modifier::SLOW_BLINK);
                let block_cursor_style = Style::default()
                    .fg(theme.text_normal)
                    .add_modifier(Modifier::SLOW_BLINK);
                let text_style = Style::default().fg(theme.text_normal);

                if desc_value.is_empty() {
                    vec![Line::from(vec![Span::styled("█", block_cursor_style)])]
                } else {
                    let mut lines = Vec::new();
                    let mut line_start_offset = 0;
                    let cursor = menu.cursor_pos.min(desc_value.len());
                    let desc_lines_raw: Vec<&str> = desc_value.split('\n').collect();
                    let num_lines = desc_lines_raw.len();

                    for (i, line) in desc_lines_raw.iter().enumerate() {
                        let line_len = line.len();
                        let line_end_offset = line_start_offset + line_len;

                        let is_cursor_line = cursor >= line_start_offset
                            && (cursor < line_end_offset
                                || (cursor == line_end_offset
                                    && (i == num_lines - 1 || cursor <= line_end_offset)));

                        if is_cursor_line {
                            let col = cursor.saturating_sub(line_start_offset).min(line_len);
                            let before = &line[..col];
                            let mut spans = Vec::new();
                            if !before.is_empty() {
                                spans.push(Span::styled(before.to_string(), text_style));
                            }
                            if col < line_len {
                                let mut after_chars = line[col..].chars();
                                let cursor_ch = after_chars.next().unwrap_or(' ');
                                let rest = after_chars.as_str();
                                spans.push(Span::styled(cursor_ch.to_string(), cursor_style));
                                if !rest.is_empty() {
                                    spans.push(Span::styled(rest.to_string(), text_style));
                                }
                            } else {
                                spans.push(Span::styled("█".to_string(), block_cursor_style));
                            }
                            lines.push(Line::from(spans));
                        } else {
                            lines
                                .push(Line::from(vec![Span::styled(line.to_string(), text_style)]));
                        }
                        line_start_offset += line_len + 1;
                    }
                    lines
                }
            } else if let Some(lines) = custom_lines {
                lines
            } else if desc_value.is_empty() {
                vec![Line::from(Span::styled(
                    "Empty — press Enter to edit, Ctrl+E for editor",
                    Style::default()
                        .fg(theme.text_muted)
                        .add_modifier(Modifier::ITALIC),
                ))]
            } else {
                render_markdown(&desc_value, theme, desc_inner.width)
            };

            f.render_widget(
                Paragraph::new(desc_lines)
                    .scroll((menu.desc_scroll, 0))
                    .wrap(ratatui::widgets::Wrap { trim: false }),
                desc_inner,
            );
            0
        }
        InspectorMode::ReadOnly { scroll, .. } => {
            let content_block = Block::default()
                .borders(borders)
                .border_style(Style::default().fg(theme.border));
            let content_inner = content_block.inner(area);
            f.render_widget(content_block, area);
            render_inspector_content(f, ctx, &doc.content, content_inner, *scroll)
        }
    }
}

/// Render the submit/save button footer for the editable form.
///
/// This footer is the gating point for all mutating API calls while the
/// edit menu is open. The Enter handler in `main.rs` only dispatches the
/// create/edit API call when `selected_idx` lands on this button
/// (`fields.len() + 1`); field edits update local state via
/// `apply_field_text_change` and are held until the user explicitly
/// navigates here and presses Enter.
fn render_submit_footer(
    f: &mut Frame,
    ctx: &RenderCtx<'_>,
    mode: &mut InspectorMode<'_>,
    area: Rect,
) {
    let theme = &ctx.theme;
    let icons = ctx.icons;
    let menu = match mode {
        InspectorMode::Interactive { menu } => menu,
        _ => return,
    };

    let submit_idx = menu.fields.len() + 1;
    let btn_text = format!(" {} Submit (Ctrl+x) ", icons.check_on);
    let is_submit_selected = menu.selected_idx == submit_idx;
    let submit_fg = if is_submit_selected {
        theme.bg
    } else {
        theme.green
    };
    let submit_bg = if is_submit_selected {
        theme.green
    } else {
        theme.bg
    };
    let submit_block = Block::default()
        .borders(Borders::TOP)
        .border_style(Style::default().fg(theme.border));
    f.render_widget(
        Paragraph::new(btn_text)
            .style(Style::default().fg(submit_fg).bg(submit_bg).add_modifier(
                if is_submit_selected {
                    Modifier::BOLD
                } else {
                    Modifier::empty()
                },
            ))
            .alignment(Alignment::Center)
            .block(submit_block),
        area,
    );
}

/// The field rows of one inspector and how they are being interacted with.
#[derive(Clone, Copy)]
pub(crate) struct FieldList<'a> {
    pub fields: &'a [Field],
    pub selected_idx: Option<usize>,
    pub editing: bool,
    pub cursor_pos: usize,
    pub label_colors: &'a HashMap<String, Color>,
    pub skip_description: bool,
    pub interactive: bool,
}

impl<'a> FieldList<'a> {
    pub(crate) fn read_only(fields: &'a [Field], label_colors: &'a HashMap<String, Color>) -> Self {
        Self {
            fields,
            selected_idx: None,
            editing: false,
            cursor_pos: 0,
            label_colors,
            skip_description: false,
            interactive: false,
        }
    }
}

/// Height of a `ReadOnly` inspector `width` columns wide that shows only
/// `doc`'s fields, border included. A `List` leaves out an item that does not
/// fit whole, so a wrapped value needs all its rows counted.
pub(crate) fn read_only_fields_height(
    ctx: &RenderCtx<'_>,
    doc: &EntityDocument,
    width: u16,
    label_colors: &HashMap<String, Color>,
) -> usize {
    let field_list = FieldList::read_only(&doc.fields, label_colors);
    let rows: usize = build_field_list_items(ctx, &field_list, width.saturating_sub(2))
        .iter()
        .map(ListItem::height)
        .sum();
    rows + 2
}

pub(crate) fn build_field_list_items(
    ctx: &RenderCtx<'_>,
    field_list: &FieldList,
    pane_width: u16,
) -> Vec<ListItem<'static>> {
    let FieldList {
        fields,
        selected_idx,
        editing,
        cursor_pos,
        label_colors,
        skip_description,
        interactive,
    } = *field_list;
    let icons = ctx.icons;
    let theme = &ctx.theme;

    let label_width = fields
        .iter()
        .filter(|f| {
            if f.kind == FieldType::Section {
                return false;
            }
            if skip_description
                && f.kind == FieldType::Text
                && (f.label == "Description" || f.label == "Release Notes")
            {
                return false;
            }
            true
        })
        .map(|f| f.label.len())
        .max()
        .unwrap_or(6)
        .clamp(6, 22);

    fields
        .iter()
        .enumerate()
        .filter(|(_, f)| {
            if skip_description {
                !(f.kind == FieldType::Section
                    && (f.label.to_uppercase() == "DESCRIPTION"
                        || f.label.to_uppercase() == "RELEASE NOTES"))
                    && !(f.kind == FieldType::Text
                        && (f.label == "Description" || f.label == "Release Notes"))
            } else {
                true
            }
        })
        .map(|(i, f)| {
            let label = &f.label;
            let is_selected = selected_idx == Some(i);
            // The field being edited keeps its raw value so the cursor offset
            // still indexes the string the user is typing into.
            let sanitized_val = match sanitize_untrusted(&f.value) {
                Cow::Owned(clean) if !(is_selected && editing) => Some(clean),
                _ => None,
            };
            let val = sanitized_val.as_ref().unwrap_or(&f.value);

            if f.kind == FieldType::Section {
                // Whitespace divider between field groups — no text, just a
                // blank row that provides visual separation.
                return ListItem::new(Line::from(vec![Span::raw(" ")]))
                    .style(Style::default().bg(theme.bg));
            }

            let item_bg = if is_selected {
                theme.highlight_bg
            } else {
                theme.bg
            };

            let label_style = if is_selected {
                Style::default()
                    .fg(theme.header_fg)
                    .bg(item_bg)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme.text_normal).bg(item_bg)
            };

            let icon_style = if is_selected {
                Style::default()
                    .fg(theme.header_fg)
                    .bg(item_bg)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme.blue).bg(item_bg)
            };

            let icon = match f.kind {
                FieldType::Section => "",
                FieldType::ReadOnly if interactive => icons.readonly.as_str(),
                FieldType::MultiSelect => {
                    if label == "Labels" {
                        icons.tag.as_str()
                    } else if label == "Assignees" || label == "Reviewers" || label == "Author" {
                        icons.user.as_str()
                    } else {
                        icons.check_on.as_str()
                    }
                }
                FieldType::Toggle => icons.radio_on.as_str(),
                FieldType::Date => icons.date.as_str(),
                FieldType::Ref => icons.label_branch.as_str(),
                FieldType::Text | FieldType::ReadOnly => match label.as_str() {
                    "Title" | "Description" | "Name" => icons.label_details.as_str(),
                    "State" => match val.to_lowercase().as_str() {
                        "opened" | "open" | "active" => icons.state_open.as_str(),
                        "closed" | "close" => icons.state_closed.as_str(),
                        "merged" => icons.state_merged.as_str(),
                        _ => icons.label_details.as_str(),
                    },
                    "Status" | "Deploy Status" => match val.to_lowercase().as_str() {
                        "success" | "ready" => icons.status_success.as_str(),
                        "failed" => icons.status_failed.as_str(),
                        "online" => icons.runner_online.as_str(),
                        "offline" | "stale" => icons.runner_offline.as_str(),
                        "running" => icons.status_running.as_str(),
                        "pending" | "waiting" | "draft" => icons.status_pending.as_str(),
                        "canceled" | "cancelled" => icons.status_canceled.as_str(),
                        "paused" => icons.runner_paused.as_str(),
                        "never contacted" | "unknown" => icons.status_unknown.as_str(),
                        _ => icons.label_details.as_str(),
                    },
                    "Tags" => icons.tag.as_str(),
                    "Author" | "Assignees" | "Reviewers" | "Deployer" => icons.user.as_str(),
                    "Default" => icons.radio_on.as_str(),
                    "Protected" => icons.lock.as_str(),
                    "Can Push" => icons.check_on.as_str(),
                    "URL" => icons.link.as_str(),
                    "Milestone" => icons.label_milestone.as_str(),
                    "Branch" | "Source Branch" | "Target Branch" | "Ref" | "Deploy Ref" => {
                        icons.label_branch.as_str()
                    }
                    "Environment" => icons.label_environment.as_str(),
                    "Approval" => icons.approval_approved.as_str(),
                    "Mergeable" => icons.merge_clean.as_str(),
                    "Workflow" => icons.workflow_review.as_str(),
                    "Threads" => icons.thread_unresolved.as_str(),
                    "Merge Requests" | "Pull Requests" => icons.tab_pr.as_str(),
                    "Created" | "Updated" | "Date" | "Due Date" | "Start Date" | "Released"
                    | "Deployed" | "Last Contact" => icons.date.as_str(),
                    "Duration" | "Avg Wait" => icons.clock.as_str(),
                    "ID" | "SHA" | "Commit" | "Deploy SHA" | "Deploy ID" | "Runner" | "Tag"
                    | "Version" | "IP Address" => icons.identifier.as_str(),
                    "Metrics" | "Utilization" | "Queue Depth" | "Active Jobs" | "Progress" => {
                        icons.chart.as_str()
                    }
                    _ => icons.label_details.as_str(),
                },
            };

            if label == "Title"
                || label == "Name"
                || label == "Branch"
                || label == "Source Branch"
                || label == "Target Branch"
                || label == "Commit"
                || label == "SHA"
                || label == "URL"
            {
                let available_width = (pane_width as usize)
                    .saturating_sub(label_width + 8)
                    .max(12);
                let val_style = Style::default()
                    .fg(theme.text_normal)
                    .bg(item_bg)
                    .add_modifier(if is_selected {
                        Modifier::BOLD
                    } else {
                        Modifier::empty()
                    });
                let cursor_style = Style::default()
                    .fg(theme.highlight_bg)
                    .bg(theme.text_normal)
                    .add_modifier(Modifier::SLOW_BLINK);

                let wrapped_lines = build_wrapped_text_lines(
                    val,
                    is_selected && editing,
                    cursor_pos,
                    available_width,
                    &FieldLabel {
                        icon,
                        label,
                        width: label_width,
                        icon_style,
                        label_style,
                    },
                    val_style,
                    cursor_style,
                );

                if wrapped_lines.len() > 1 || (is_selected && editing) {
                    return ListItem::new(wrapped_lines).style(Style::default().bg(item_bg));
                }
            }

            let mut val_spans = Vec::new();
            if val.is_empty() && f.kind != FieldType::Text && f.kind != FieldType::ReadOnly {
                val_spans.push(Span::styled(
                    " --",
                    Style::default()
                        .fg(theme.text_muted)
                        .bg(item_bg)
                        .add_modifier(Modifier::ITALIC),
                ));
            } else if !val.is_empty() {
                let truncated = val.clone();
                match f.kind {
                    FieldType::Section => {}
                    FieldType::MultiSelect => {
                        if val == "--" {
                            val_spans.push(Span::styled(
                                " --",
                                Style::default()
                                    .fg(theme.text_muted)
                                    .bg(item_bg)
                                    .add_modifier(Modifier::ITALIC),
                            ));
                        } else {
                            val_spans.push(Span::styled(" ", Style::default().bg(item_bg)));
                            let parts: Vec<&str> = truncated.split(',').collect();
                            for (idx, part) in parts.iter().enumerate() {
                                if idx > 0 {
                                    val_spans.push(Span::styled(
                                        ", ",
                                        Style::default().fg(theme.text_normal).bg(item_bg),
                                    ));
                                }
                                let trimmed = part.trim();
                                let color = if label == "Labels" {
                                    get_label_color(trimmed, label_colors, &ctx.theme)
                                } else {
                                    theme.blue
                                };
                                let mut style = Style::default()
                                    .fg(color)
                                    .bg(item_bg)
                                    .add_modifier(Modifier::BOLD);
                                if is_selected {
                                    style = style.add_modifier(Modifier::UNDERLINED);
                                }
                                val_spans.push(Span::styled(trimmed.to_string(), style));
                            }
                        }
                    }
                    FieldType::Toggle => {
                        let (display, fg, bg) = match val.to_lowercase().as_str() {
                            "yes" | "true" | "confidential" => (
                                format!(" {} YES ", icons.check_on),
                                theme.green,
                                if is_selected {
                                    theme.highlight_bg
                                } else {
                                    theme.green_bg
                                },
                            ),
                            "no" | "false" | "public" => (
                                format!(" {} NO ", icons.check_off),
                                theme.text_muted,
                                item_bg,
                            ),
                            "draft" => (
                                format!(" {} DRAFT ", icons.status_draft),
                                theme.yellow,
                                if is_selected {
                                    theme.highlight_bg
                                } else {
                                    theme.yellow_bg
                                },
                            ),
                            "ready" => (
                                format!(" {} READY ", icons.status_ready),
                                theme.green,
                                if is_selected {
                                    theme.highlight_bg
                                } else {
                                    theme.green_bg
                                },
                            ),
                            _ => (format!(" {val} "), theme.text_muted, item_bg),
                        };
                        val_spans.push(Span::styled(
                            display,
                            Style::default().fg(fg).bg(bg).add_modifier(Modifier::BOLD),
                        ));
                    }
                    FieldType::Date => {
                        if val == "Set" {
                            val_spans.push(Span::styled(
                                " Not set",
                                Style::default()
                                    .fg(theme.text_muted)
                                    .bg(item_bg)
                                    .add_modifier(Modifier::ITALIC),
                            ));
                        } else if !interactive && label == "Due Date" {
                            let is_closed = fields.iter().any(|fld| {
                                fld.label == "State" && fld.value.eq_ignore_ascii_case("closed")
                            });
                            let today = chrono::Local::now().date_naive();
                            let urgency = if is_closed {
                                crate::domain::milestones::DueUrgency::Closed
                            } else {
                                match crate::domain::dashboard::days_until(Some(val), today) {
                                    Some(days) if days < 0 => {
                                        crate::domain::milestones::DueUrgency::Overdue(-days)
                                    }
                                    Some(0) => crate::domain::milestones::DueUrgency::DueToday,
                                    Some(days)
                                        if days <= crate::domain::milestones::DUE_SOON_DAYS =>
                                    {
                                        crate::domain::milestones::DueUrgency::DueSoon(days)
                                    }
                                    Some(days) => {
                                        crate::domain::milestones::DueUrgency::Upcoming(days)
                                    }
                                    None => crate::domain::milestones::DueUrgency::NoDueDate,
                                }
                            };
                            let fg = crate::ui::helpers::due_urgency_color(urgency, theme);
                            let display = match urgency.short_label() {
                                Some(short) => format!(" {val} ({short})"),
                                None => format!(" {val}"),
                            };
                            val_spans.push(Span::styled(
                                display,
                                Style::default()
                                    .fg(fg)
                                    .bg(item_bg)
                                    .add_modifier(Modifier::BOLD),
                            ));
                        } else {
                            val_spans.push(Span::styled(
                                format!(" {val}"),
                                Style::default()
                                    .fg(theme.yellow)
                                    .bg(item_bg)
                                    .add_modifier(Modifier::BOLD),
                            ));
                        }
                    }
                    FieldType::Ref => {
                        val_spans.push(Span::styled(
                            format!(" {truncated}"),
                            Style::default()
                                .fg(theme.purple)
                                .bg(item_bg)
                                .add_modifier(Modifier::BOLD),
                        ));
                    }
                    FieldType::Text | FieldType::ReadOnly => {
                        if label == "Progress" && val.contains('[') && val.contains(']') {
                            if let (Some(open_b), Some(close_b)) = (val.find('['), val.find(']')) {
                                if open_b >= close_b {
                                    // A `]` before a `[` (or the two coinciding)
                                    // means this isn't actually a progress bar in
                                    // the expected `[####    ]` shape; slicing on
                                    // these indices would panic. Fall back to
                                    // showing the raw value, the same as the
                                    // non-bracket case below.
                                    val_spans.push(Span::styled(
                                        format!(" {truncated}"),
                                        Style::default().fg(theme.text_normal).bg(item_bg),
                                    ));
                                } else {
                                    let before_b = &val[..open_b];
                                    let bar_inner = &val[open_b + 1..close_b];
                                    let after_b = &val[close_b + 1..];

                                    let filled_count =
                                        bar_inner.chars().filter(|&c| c == '█').count();
                                    let total_count = bar_inner.chars().count();
                                    let pct = if total_count > 0 {
                                        (filled_count as f32 / total_count as f32) * 100.0
                                    } else {
                                        0.0
                                    };
                                    let bar_color = if pct <= 33.0 {
                                        theme.red
                                    } else if pct <= 66.0 {
                                        theme.yellow
                                    } else {
                                        theme.green
                                    };

                                    let mut spans = Vec::new();
                                    if !before_b.is_empty() {
                                        spans.push(Span::styled(
                                            format!(" {before_b}"),
                                            Style::default().fg(theme.text_normal).bg(item_bg),
                                        ));
                                    }
                                    spans.push(Span::styled(
                                        " [",
                                        Style::default().fg(theme.border).bg(item_bg),
                                    ));
                                    let filled_str: String =
                                        bar_inner.chars().filter(|&c| c == '█').collect();
                                    let empty_str: String =
                                        bar_inner.chars().filter(|&c| c != '█').collect();
                                    if !filled_str.is_empty() {
                                        spans.push(Span::styled(
                                            filled_str,
                                            Style::default()
                                                .fg(bar_color)
                                                .bg(item_bg)
                                                .add_modifier(Modifier::BOLD),
                                        ));
                                    }
                                    if !empty_str.is_empty() {
                                        spans.push(Span::styled(
                                            empty_str,
                                            Style::default().fg(theme.text_muted).bg(item_bg),
                                        ));
                                    }
                                    spans.push(Span::styled(
                                        "]",
                                        Style::default().fg(theme.border).bg(item_bg),
                                    ));
                                    if !after_b.is_empty() {
                                        spans.push(Span::styled(
                                            after_b.to_string(),
                                            Style::default()
                                                .fg(theme.text_normal)
                                                .bg(item_bg)
                                                .add_modifier(Modifier::BOLD),
                                        ));
                                    }
                                    val_spans = spans;
                                }
                            }
                        } else if (label == "Merge Requests" || label == "Pull Requests")
                            && (val.contains("[OPEN]")
                                || val.contains("[CLOSED]")
                                || val.contains("[MERGED]"))
                        {
                            // Render each !iid [STATE] title as a colored span.
                            val_spans.push(Span::styled(" ", Style::default().bg(item_bg)));
                            for (idx, item) in val.split(", ").enumerate() {
                                if idx > 0 {
                                    val_spans.push(Span::styled(
                                        ", ",
                                        Style::default().fg(theme.text_muted).bg(item_bg),
                                    ));
                                }
                                if let (Some(open), Some(close)) = (item.find('['), item.find(']'))
                                    && close > open
                                {
                                    let before_bracket = &item[..open];
                                    let num = before_bracket.trim().trim_start_matches(['!', '#']);
                                    let state = &item[open + 1..close];
                                    let title = &item[close + 1..];
                                    let (state_fg, state_bg, state_icon) =
                                        match state.to_uppercase().as_str() {
                                            "OPEN" => (
                                                theme.green,
                                                if is_selected {
                                                    theme.highlight_bg
                                                } else {
                                                    theme.green_bg
                                                },
                                                icons.state_open.as_str(),
                                            ),
                                            "CLOSED" => (
                                                theme.red,
                                                if is_selected {
                                                    theme.highlight_bg
                                                } else {
                                                    theme.red_bg
                                                },
                                                icons.state_closed.as_str(),
                                            ),
                                            "MERGED" => (
                                                theme.purple,
                                                if is_selected {
                                                    theme.highlight_bg
                                                } else {
                                                    theme.purple_bg
                                                },
                                                icons.state_merged.as_str(),
                                            ),
                                            _ => (theme.text_muted, item_bg, ""),
                                        };
                                    val_spans.push(Span::styled(
                                        format!("!{num} "),
                                        Style::default()
                                            .fg(theme.text_normal)
                                            .bg(item_bg)
                                            .add_modifier(Modifier::BOLD),
                                    ));
                                    val_spans.push(Span::styled(
                                        format!(" {state_icon} {state} "),
                                        Style::default()
                                            .fg(state_fg)
                                            .bg(state_bg)
                                            .add_modifier(Modifier::BOLD),
                                    ));
                                    val_spans.push(Span::styled(
                                        format!(
                                            " {} ",
                                            if title.chars().count() > 40 {
                                                let truncated: String =
                                                    title.chars().take(39).collect();
                                                format!("{truncated}…")
                                            } else {
                                                title.to_string()
                                            }
                                        ),
                                        Style::default().fg(theme.text_normal).bg(item_bg),
                                    ));
                                } else {
                                    let trimmed = item.trim();
                                    let num = trimmed.trim_start_matches(['!', '#']);
                                    if num.chars().all(|c| c.is_ascii_digit()) && !num.is_empty() {
                                        val_spans.push(Span::styled(
                                            format!("!{num}"),
                                            Style::default().fg(theme.text_normal).bg(item_bg),
                                        ));
                                    } else {
                                        val_spans.push(Span::styled(
                                            item.to_string(),
                                            Style::default().fg(theme.text_normal).bg(item_bg),
                                        ));
                                    }
                                }
                            }
                        } else if val == "--" {
                            val_spans.push(Span::styled(
                                " --",
                                Style::default()
                                    .fg(theme.text_muted)
                                    .bg(item_bg)
                                    .add_modifier(Modifier::ITALIC),
                            ));
                        } else if label == "Tags" {
                            let pill_style = Style::default()
                                .fg(theme.purple)
                                .bg(if is_selected {
                                    theme.highlight_bg
                                } else {
                                    theme.purple_bg
                                })
                                .add_modifier(Modifier::BOLD);
                            for tag in val.split(", ") {
                                val_spans.push(Span::styled(" ", Style::default().bg(item_bg)));
                                val_spans.push(Span::styled(
                                    format!(" {} {tag} ", icons.tag),
                                    pill_style,
                                ));
                            }
                        } else {
                            let (val_fg, badge_bg, is_bold, formatted_val) =
                                if let Some(tone) = &f.tone {
                                    let (_, _, _, pill_text) = crate::ui::helpers::badge_style_for(
                                        label,
                                        val,
                                        is_selected,
                                        item_bg,
                                        theme,
                                        icons,
                                    );
                                    let (fg, bg, bold) = tone_badge_style(tone, is_selected, theme);
                                    (fg, bg, bold, pill_text)
                                } else {
                                    crate::ui::helpers::badge_style_for(
                                        label,
                                        val,
                                        is_selected,
                                        item_bg,
                                        theme,
                                        icons,
                                    )
                                };

                            let current_bg = badge_bg.unwrap_or(item_bg);
                            let mut style = Style::default().fg(val_fg).bg(current_bg);
                            if is_selected || is_bold {
                                style = style.add_modifier(Modifier::BOLD);
                            }

                            let display_text =
                                formatted_val.unwrap_or_else(|| format!(" {truncated}"));
                            val_spans.push(Span::styled(display_text, style));
                        }
                    }
                }
            }

            let mut line_spans = vec![
                Span::styled(format!(" {icon} "), icon_style),
                Span::styled(format!("{label:<label_width$.label_width$} "), label_style),
            ];
            // Mute ReadOnly field values in interactive mode so they recede.
            if interactive && f.kind == crate::app::FieldType::ReadOnly {
                for span in val_spans.iter_mut() {
                    span.style = span.style.fg(theme.text_muted);
                }
            }
            line_spans.extend(val_spans);
            ListItem::new(Line::from(line_spans)).style(Style::default().bg(item_bg))
        })
        .collect()
}

/// The icon and padded label that lead the first line of a wrapped field.
#[derive(Clone, Copy)]
struct FieldLabel<'a> {
    icon: &'a str,
    label: &'a str,
    width: usize,
    icon_style: Style,
    label_style: Style,
}

fn build_wrapped_text_lines(
    text: &str,
    is_editing: bool,
    cursor_pos: usize,
    max_width: usize,
    field_label: &FieldLabel,
    val_style: Style,
    cursor_style: Style,
) -> Vec<Line<'static>> {
    let FieldLabel {
        icon,
        label,
        width: label_width,
        icon_style,
        label_style,
    } = *field_label;
    let chunks = wrap_text_with_offsets(text, max_width);
    let block_cursor_style = val_style.add_modifier(Modifier::SLOW_BLINK);

    if chunks.is_empty() {
        let mut spans = vec![Span::styled(
            format!(" {icon} {label:<label_width$}  "),
            label_style,
        )];
        if is_editing {
            spans.push(Span::styled("█", block_cursor_style));
        }
        return vec![Line::from(spans)];
    }

    let mut lines = Vec::new();
    let num_chunks = chunks.len();

    let active_cursor_chunk = if is_editing {
        let mut found = None;
        for (i, (start, chunk)) in chunks.iter().enumerate() {
            let end = start + chunk.len();
            // A cursor on a newline belongs to the row before it: the next
            // chunk starts past the newline, so no chunk contains that
            // position. At a plain wrap boundary the next chunk starts
            // exactly at the cursor and keeps it.
            let at_row_end = cursor_pos == end && (i == num_chunks - 1 || chunks[i + 1].0 > end);
            if cursor_pos >= *start && (cursor_pos < end || at_row_end) {
                found = Some(i);
                break;
            }
        }
        found.or(Some(num_chunks.saturating_sub(1)))
    } else {
        None
    };

    for (idx, (start_offset, chunk)) in chunks.into_iter().enumerate() {
        let mut line_spans = Vec::new();

        if idx == 0 {
            line_spans.push(Span::styled(format!(" {icon} "), icon_style));
            line_spans.push(Span::styled(
                format!("{label:<label_width$}  "),
                label_style,
            ));
        } else {
            // Continuation line indentation that aligns exactly under the
            // value column of the first line.
            line_spans.push(Span::styled(
                format!("{:<width$}", "", width = label_width + 5),
                label_style,
            ));
        }

        if is_editing && active_cursor_chunk == Some(idx) {
            let chunk_len = chunk.len();
            let relative_cursor = cursor_pos.saturating_sub(start_offset).min(chunk_len);
            let before = &chunk[..relative_cursor];
            if !before.is_empty() {
                line_spans.push(Span::styled(before.to_string(), val_style));
            }
            if relative_cursor < chunk_len {
                let mut after_chars = chunk[relative_cursor..].chars();
                let cursor_ch = after_chars.next().unwrap_or(' ');
                let rest = after_chars.as_str();
                line_spans.push(Span::styled(cursor_ch.to_string(), cursor_style));
                if !rest.is_empty() {
                    line_spans.push(Span::styled(rest.to_string(), val_style));
                }
            } else {
                line_spans.push(Span::styled("█".to_string(), block_cursor_style));
            }
        } else {
            line_spans.push(Span::styled(chunk, val_style));
        }

        lines.push(Line::from(line_spans));
    }

    lines
}

fn wrap_text_with_offsets(text: &str, max_width: usize) -> Vec<(usize, String)> {
    if max_width == 0 {
        return vec![(0, text.to_string())];
    }
    wrap_ranges(text, max_width)
        .into_iter()
        .map(|range| (range.start, text[range].to_string()))
        .collect()
}

/// One styled line per related milestone issue: `[STATE] #iid Title`. Mirrors
/// the bulk-edit descriptor (`#iid` purple-bold, title plain) but adds a
/// colored state badge that matches the Progress column on the left side of
/// the preview. Issue titles occasionally carry a `#NN` prefix from the backend
/// projection — strip it so the row doesn't read `#12 #12 Fix thing`.
fn milestone_related_issue_lines(issues: &[Issue], theme: &Theme) -> Vec<Line<'static>> {
    issues
        .iter()
        .map(|i| {
            let (badge_text, badge_style) =
                if i.state.eq_ignore_ascii_case("opened") || i.state.eq_ignore_ascii_case("open") {
                    (
                        "OPEN",
                        Style::default()
                            .fg(theme.green)
                            .add_modifier(Modifier::BOLD),
                    )
                } else if i.state.eq_ignore_ascii_case("closed")
                    || i.state.eq_ignore_ascii_case("close")
                {
                    (
                        "CLOSED",
                        Style::default().fg(theme.red).add_modifier(Modifier::BOLD),
                    )
                } else {
                    (i.state.as_str(), Style::default().fg(theme.text_normal))
                };
            Line::from(vec![
                Span::styled(format!("[{badge_text}] "), badge_style),
                Span::styled(
                    format!("#{} ", i.iid),
                    Style::default()
                        .fg(theme.purple)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    strip_leading_issue_marker(&i.title),
                    Style::default().fg(theme.text_normal),
                ),
            ])
        })
        .collect()
}

fn strip_leading_issue_marker(title: &str) -> String {
    let trimmed = title.trim_start();
    let bytes = trimmed.as_bytes();
    if bytes.first() == Some(&b'#')
        && bytes
            .iter()
            .skip(1)
            .take_while(|b| b.is_ascii_digit())
            .any(|_| true)
    {
        let digits_end = bytes
            .iter()
            .skip(1)
            .take_while(|b| b.is_ascii_digit())
            .count()
            + 1;
        trimmed[digits_end..].trim_start().to_string()
    } else {
        trimmed.to_string()
    }
}

pub(crate) fn render_inspector_content(
    f: &mut Frame,
    ctx: &RenderCtx<'_>,
    content: &InspectorContent,
    area: Rect,
    scroll: u16,
) -> u16 {
    let icons = ctx.icons;
    let theme = &ctx.theme;

    match content {
        InspectorContent::Markdown(md) => {
            let lines = if md.trim().is_empty() {
                vec![Line::from(Span::styled(
                    "No description provided.",
                    Style::default()
                        .fg(theme.text_muted)
                        .add_modifier(Modifier::ITALIC),
                ))]
            } else {
                render_markdown(md, theme, area.width)
            };
            let total_lines = rendered_line_count(&lines, area.width as usize, true);
            let max_scroll =
                u16::try_from(total_lines.saturating_sub(area.height as usize)).unwrap_or(u16::MAX);
            f.render_widget(
                Paragraph::new(lines)
                    .scroll((scroll, 0))
                    .wrap(ratatui::widgets::Wrap { trim: false }),
                area,
            );
            max_scroll
        }
        InspectorContent::MilestoneRelated {
            description,
            issues,
        } => {
            let mut lines: Vec<Line<'static>> = if description.trim().is_empty() {
                Vec::new()
            } else {
                render_markdown(description, theme, area.width)
            };
            if !lines.is_empty() {
                lines.push(Line::from(""));
            }
            let header_text = match issues {
                Some(iss) if !iss.is_empty() => {
                    let closed = iss
                        .iter()
                        .filter(|i| {
                            i.state.eq_ignore_ascii_case("closed")
                                || i.state.eq_ignore_ascii_case("close")
                        })
                        .count();
                    let open = iss.len().saturating_sub(closed);
                    format!("Related Issues ({open} open, {closed} closed)")
                }
                _ => "Related Issues".to_string(),
            };
            lines.push(Line::from(vec![Span::styled(
                header_text,
                Style::default()
                    .fg(theme.header_fg)
                    .add_modifier(Modifier::BOLD),
            )]));
            match issues {
                Some(iss) if !iss.is_empty() => {
                    lines.push(Line::from(""));
                    lines.extend(milestone_related_issue_lines(iss, theme));
                }
                Some(_) => {
                    lines.push(Line::from(""));
                    lines.push(Line::from(Span::styled(
                        "No issues in this milestone.",
                        Style::default().fg(theme.text_muted),
                    )));
                }
                None => {
                    lines.push(Line::from(""));
                    lines.push(Line::from(Span::styled(
                        "(loading issues…)",
                        Style::default().fg(theme.text_muted),
                    )));
                }
            }
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "Enter: drill down",
                Style::default()
                    .fg(theme.text_muted)
                    .add_modifier(Modifier::ITALIC),
            )));
            let total_lines = rendered_line_count(&lines, area.width as usize, true);
            let max_scroll =
                u16::try_from(total_lines.saturating_sub(area.height as usize)).unwrap_or(u16::MAX);
            f.render_widget(
                Paragraph::new(lines)
                    .scroll((scroll, 0))
                    .wrap(ratatui::widgets::Wrap { trim: true }),
                area,
            );
            max_scroll
        }
        InspectorContent::PipelineStages(jobs) => {
            let mut lines = Vec::new();
            let header_style = Style::default()
                .fg(theme.header_fg)
                .add_modifier(Modifier::BOLD);
            let mut failed_jobs = jobs.iter().filter(|job| job.is_failed()).peekable();
            if failed_jobs.peek().is_some() {
                lines.push(Line::from(Span::styled("Failed Jobs:", header_style)));
                lines.push(Line::from(""));
                for job in failed_jobs {
                    lines.push(failed_job_line(job, theme, icons));
                }
                lines.push(Line::from(""));
            }
            lines.push(Line::from(Span::styled(
                "Pipeline Jobs & Stages:",
                header_style,
            )));
            lines.push(Line::from(""));
            for job in jobs {
                lines.push(stage_job_line(job, theme, icons));
            }
            let total_lines = rendered_line_count(&lines, area.width as usize, true);
            let max_scroll =
                u16::try_from(total_lines.saturating_sub(area.height as usize)).unwrap_or(u16::MAX);
            f.render_widget(
                Paragraph::new(lines)
                    .scroll((scroll, 0))
                    .wrap(ratatui::widgets::Wrap { trim: true }),
                area,
            );
            max_scroll
        }
        InspectorContent::Custom(lines) => {
            let total_lines = rendered_line_count(lines, area.width as usize, true);
            let max_scroll =
                u16::try_from(total_lines.saturating_sub(area.height as usize)).unwrap_or(u16::MAX);
            f.render_widget(
                Paragraph::new(lines.clone())
                    .scroll((scroll, 0))
                    .wrap(ratatui::widgets::Wrap { trim: true }),
                area,
            );
            max_scroll
        }
        InspectorContent::Empty(msg) => {
            f.render_widget(
                Paragraph::new(Span::styled(
                    *msg,
                    Style::default()
                        .fg(theme.text_muted)
                        .add_modifier(Modifier::ITALIC),
                ))
                .alignment(Alignment::Center),
                area,
            );
            0
        }
    }
}

fn stage_job_line(
    job: &crate::domain::pipelines::Job,
    theme: &Theme,
    icons: &crate::config::Icons,
) -> Line<'static> {
    let status = sanitize_untrusted(&job.status);
    let (status_text, status_style) = match status.as_ref() {
        "success" => (
            format!("{} SUCCESS", icons.status_success),
            Style::default()
                .fg(theme.green)
                .add_modifier(Modifier::BOLD),
        ),
        "failed" => (
            format!("{} FAILED", icons.status_failed),
            Style::default().fg(theme.red).add_modifier(Modifier::BOLD),
        ),
        "running" => (
            format!("{} RUNNING", icons.status_running),
            Style::default().fg(theme.blue).add_modifier(Modifier::BOLD),
        ),
        "pending" | "waiting" => (
            format!("{} PENDING", icons.status_pending),
            Style::default()
                .fg(theme.yellow)
                .add_modifier(Modifier::BOLD),
        ),
        "canceled" | "cancelled" => (
            format!("{} CANCELED", icons.status_canceled),
            Style::default().fg(theme.text_muted),
        ),
        _ => (
            status.to_uppercase(),
            Style::default().fg(theme.text_normal),
        ),
    };
    Line::from(vec![
        Span::styled(
            format!("[{}] ", sanitize_untrusted(&job.stage)),
            Style::default().fg(theme.purple),
        ),
        Span::styled(
            format!("{:<24} ", sanitize_untrusted(&job.name)),
            Style::default().fg(theme.text_normal),
        ),
        Span::styled(status_text, status_style),
    ])
}

fn failed_job_line(
    job: &crate::domain::pipelines::Job,
    theme: &Theme,
    icons: &crate::config::Icons,
) -> Line<'static> {
    let failed_style = Style::default().fg(theme.red).add_modifier(Modifier::BOLD);
    let mut spans = vec![Span::styled(
        format!("{} ", icons.status_failed),
        failed_style,
    )];
    if !job.stage.is_empty() {
        spans.push(Span::styled(
            format!("[{}] ", sanitize_untrusted(&job.stage)),
            Style::default().fg(theme.purple),
        ));
    }
    spans.push(Span::styled(
        sanitize_untrusted(&job.name).into_owned(),
        Style::default().fg(theme.text_normal),
    ));
    if let Some(matrix) = job.matrix() {
        spans.push(Span::styled(
            format!(" ({})", sanitize_untrusted(matrix)),
            Style::default().fg(theme.text_muted),
        ));
    }
    let reason = job
        .failure_reason
        .as_deref()
        .map_or(Cow::Borrowed("no reason reported"), sanitize_untrusted);
    spans.push(Span::styled(format!(" — {reason}"), failed_style));
    Line::from(spans)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{EditEntityKind, EditMenu, EntityDocument, Field, InspectorContent};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::collections::HashMap;

    fn unselected_field_list<'a>(
        fields: &'a [Field],
        label_colors: &'a HashMap<String, Color>,
    ) -> FieldList<'a> {
        FieldList {
            fields,
            selected_idx: None,
            editing: false,
            cursor_pos: 0,
            label_colors,
            skip_description: true,
            interactive: true,
        }
    }

    fn editing_first_field<'a>(
        fields: &'a [Field],
        cursor_pos: usize,
        label_colors: &'a HashMap<String, Color>,
    ) -> FieldList<'a> {
        FieldList {
            fields,
            selected_idx: Some(0),
            editing: true,
            cursor_pos,
            label_colors,
            skip_description: true,
            interactive: true,
        }
    }

    #[test]
    fn interactive_content_pane_renders_custom_lines() {
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();

        let doc = EntityDocument {
            title: "Bulk Edit 2 Issues".to_string(),
            fields: vec![Field::multi_select("Labels", String::new())],
            content: InspectorContent::Custom(vec![
                ratatui::text::Line::from("#12 Fix login flow"),
                ratatui::text::Line::from("#34 Update docs"),
            ]),
        };
        let label_colors = HashMap::new();
        let mut menu = EditMenu {
            title: doc.title.clone(),
            entity_project: String::new(),
            fields: vec![Field::multi_select("Labels", String::new())],
            initial_fields: HashMap::new(),
            selected_idx: 0,
            entity_iid: 0,
            entity_kind: EditEntityKind::BulkEditIssues,
            state: Default::default(),
            workflow_inputs: vec![],
            cursor_pos: 0,
            editing: false,
            desc_scroll: 0,
            source_on_forge: false,
        };

        let ctx = &crate::ui::render_ctx::RenderCtx::for_tests();
        terminal
            .draw(|f| {
                render_entity_inspector(
                    f,
                    ctx,
                    &doc,
                    f.area(),
                    InspectorMode::Interactive { menu: &mut menu },
                    &label_colors,
                );
            })
            .unwrap();

        let buffer = terminal.backend().buffer();
        let width = buffer.area().width as usize;
        let rendered = buffer
            .content()
            .chunks(width)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");

        assert!(rendered.contains("#12 Fix login flow"), "{rendered}");
        assert!(rendered.contains("#34 Update docs"), "{rendered}");
    }

    #[test]
    fn test_build_field_list_items_read_only() {
        let fields = vec![
            Field::read_only("Title", "Fix bug in parser".to_string()),
            Field::read_only("State", "OPEN".to_string()),
            Field::section("Details"),
            Field::multi_select("Labels", "bug, urgent".to_string()),
        ];
        let label_colors = HashMap::new();
        let ctx = &crate::ui::render_ctx::RenderCtx::for_tests();
        let items = build_field_list_items(ctx, &unselected_field_list(&fields, &label_colors), 80);
        assert_eq!(items.len(), 4);
    }

    #[test]
    fn test_render_entity_inspector_read_only() {
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();

        let doc = EntityDocument {
            title: "Issue #42".to_string(),
            fields: vec![
                Field::read_only("Title", "Test Issue".to_string()),
                Field::read_only("State", "OPEN".to_string()),
            ],
            content: InspectorContent::Markdown("This is test markdown content.".to_string()),
        };
        let label_colors = HashMap::new();

        let ctx = &crate::ui::render_ctx::RenderCtx::for_tests();
        terminal
            .draw(|f| {
                render_entity_inspector(
                    f,
                    ctx,
                    &doc,
                    f.area(),
                    InspectorMode::ReadOnly {
                        scroll: 0,
                        title_suffix: "",
                    },
                    &label_colors,
                );
            })
            .unwrap();
    }

    #[test]
    fn test_render_entity_inspector_progress_bracket_out_of_order_does_not_panic() {
        // Regression test: a "Progress" value with `]` before `[` (e.g. "] [")
        // used to panic slicing `&val[open_b + 1..close_b]` with open_b > close_b.
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();

        let doc = EntityDocument {
            title: "Milestone".to_string(),
            fields: vec![Field::read_only("Progress", "] [".to_string())],
            content: InspectorContent::Empty(""),
        };
        let label_colors = HashMap::new();

        let ctx = &crate::ui::render_ctx::RenderCtx::for_tests();
        terminal
            .draw(|f| {
                render_entity_inspector(
                    f,
                    ctx,
                    &doc,
                    f.area(),
                    InspectorMode::ReadOnly {
                        scroll: 0,
                        title_suffix: "",
                    },
                    &label_colors,
                );
            })
            .unwrap();

        let buffer = terminal.backend().buffer();
        let width = buffer.area().width as usize;
        let rendered = buffer
            .content()
            .chunks(width)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");

        assert!(rendered.contains("] ["), "{rendered}");
    }

    #[test]
    fn test_render_inspector_content_preserves_markdown_indentation() {
        let backend = TestBackend::new(40, 8);
        let mut terminal = Terminal::new(backend).unwrap();
        let content = InspectorContent::Markdown("- Parent\n    - Nested\n\n> Quoted".to_string());

        let ctx = &crate::ui::render_ctx::RenderCtx::for_tests();
        terminal
            .draw(|f| {
                render_inspector_content(f, ctx, &content, f.area(), 0);
            })
            .unwrap();

        let buffer = terminal.backend().buffer();
        let width = buffer.area().width as usize;
        let rendered = buffer
            .content()
            .chunks(width)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");

        assert!(rendered.contains("• Parent"));
        assert!(rendered.contains("  • Nested"));
        assert!(rendered.contains("  ▌ Quoted"));
    }

    #[test]
    fn test_render_inspector_content_returns_max_scroll_for_custom_lines() {
        let backend = TestBackend::new(20, 5);
        let mut terminal = Terminal::new(backend).unwrap();
        let content = InspectorContent::Custom(vec![
            Line::from("one"),
            Line::from("two"),
            Line::from("three"),
            Line::from("four"),
            Line::from("five"),
            Line::from("six"),
            Line::from("seven"),
        ]);

        let mut max_scroll = 0;
        let ctx = &crate::ui::render_ctx::RenderCtx::for_tests();
        terminal
            .draw(|f| {
                max_scroll = render_inspector_content(f, ctx, &content, f.area(), 0);
            })
            .unwrap();

        // 7 lines in a 5-row area: 2 rows can't be scrolled into view.
        assert_eq!(max_scroll, 2);
    }

    fn stage_list_job(stage: &str, name: &str, status: &str) -> crate::domain::pipelines::Job {
        crate::domain::pipelines::Job {
            stage: stage.to_string(),
            name: name.to_string(),
            status: status.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn stage_list_strips_escape_sequences_and_colors_by_the_real_status() {
        let theme = Theme::default();
        let icons = crate::config::Icons::ascii();
        let job = stage_list_job("\u{1b}[31mbuild", "\u{1b}[31mcompile", "\u{1b}[31msuccess");
        let line = stage_job_line(&job, &theme, &icons);

        assert_eq!(line.spans[0].content, "[build] ");
        assert_eq!(line.spans[1].content.trim_end(), "compile");
        assert_eq!(
            line.spans[2].content,
            format!("{} SUCCESS", icons.status_success)
        );
        assert_eq!(line.spans[2].style.fg, Some(theme.green));
    }

    #[test]
    fn stage_list_strips_escape_sequences_from_an_unknown_status() {
        let theme = Theme::default();
        let icons = crate::config::Icons::ascii();
        let job = stage_list_job("test", "unit", "\u{1b}[31mmanual");
        let line = stage_job_line(&job, &theme, &icons);

        assert_eq!(line.spans[2].content, "MANUAL");
    }

    #[test]
    fn test_render_entity_inspector_empty_content() {
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();

        let doc = EntityDocument {
            title: "Runner #1".to_string(),
            fields: vec![
                Field::read_only("ID", "#1".to_string()),
                Field::read_only("Status", "ONLINE".to_string()),
            ],
            content: InspectorContent::Empty("Runner metrics"),
        };
        let label_colors = HashMap::new();

        let ctx = &crate::ui::render_ctx::RenderCtx::for_tests();
        terminal
            .draw(|f| {
                render_entity_inspector(
                    f,
                    ctx,
                    &doc,
                    f.area(),
                    InspectorMode::ReadOnly {
                        scroll: 0,
                        title_suffix: "",
                    },
                    &label_colors,
                );
            })
            .unwrap();
    }

    #[test]
    fn test_wrap_text_with_offsets() {
        let text = "This is a very long title that should wrap across several lines when rendered";
        let wrapped = wrap_text_with_offsets(text, 20);
        assert!(wrapped.len() >= 4);
        assert!(wrapped.iter().all(|(_, l)| l.len() <= 20));
    }

    #[test]
    fn wrap_text_with_offsets_returns_text_unwrapped_at_width_zero() {
        assert_eq!(
            wrap_text_with_offsets("one two", 0),
            vec![(0, "one two".to_string())]
        );
    }

    #[test]
    fn wrap_text_with_offsets_splits_long_non_ascii_words_between_characters() {
        for (text, width) in [
            ("Sicherheitslückenschließung", 12),
            ("新機能の追加とバグ修正", 10),
        ] {
            let wrapped = wrap_text_with_offsets(text, width);
            assert!(wrapped.len() > 1, "{text} should wrap at {width} columns");
            assert_eq!(
                wrapped
                    .iter()
                    .map(|(_, chunk)| chunk.as_str())
                    .collect::<String>(),
                text
            );
            let mut expected_offset = 0;
            for (offset, chunk) in &wrapped {
                assert_eq!(*offset, expected_offset);
                assert!(Span::raw(chunk).width() <= width, "{chunk:?} is too wide");
                expected_offset += chunk.len();
            }
        }
    }

    #[test]
    fn cursor_on_a_newline_stays_on_the_row_before_it() {
        let label = FieldLabel {
            icon: "",
            label: "Title",
            width: 5,
            icon_style: Style::default(),
            label_style: Style::default(),
        };
        let cursor_on_first_newline = "a".len();
        let lines = build_wrapped_text_lines(
            "a\nb\nc",
            true,
            cursor_on_first_newline,
            10,
            &label,
            Style::default(),
            Style::default(),
        );
        let rendered: Vec<String> = lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect();
        assert!(
            rendered[0].ends_with("a█"),
            "cursor should draw after \"a\", got {rendered:?}"
        );
        assert!(!rendered[2].contains('█'), "got {rendered:?}");
    }

    #[test]
    fn test_build_field_list_items_wraps_long_title() {
        let fields = vec![
            Field::read_only(
                "Title",
                "Refactor UI and unify all preview components across the entire repository"
                    .to_string(),
            ),
            Field::read_only("State", "OPEN".to_string()),
        ];
        let label_colors = HashMap::new();
        // pane_width 40 will force wrapping of the long title
        let ctx = &crate::ui::render_ctx::RenderCtx::for_tests();
        let items = build_field_list_items(ctx, &unselected_field_list(&fields, &label_colors), 40);
        assert_eq!(items.len(), 2);
    }

    #[test]
    fn read_only_fields_height_counts_the_rows_of_wrapped_values() {
        let doc = EntityDocument {
            title: "Job #1".to_string(),
            fields: vec![
                Field::read_only("ID", "#1".to_string()),
                Field::read_only("URL", "https://gitlab.com/o/r/-/jobs/1".to_string()),
            ],
            content: InspectorContent::Empty(""),
        };
        let label_colors = HashMap::new();

        let ctx = &crate::ui::render_ctx::RenderCtx::for_tests();
        assert_eq!(read_only_fields_height(ctx, &doc, 100, &label_colors), 4);
        assert_eq!(read_only_fields_height(ctx, &doc, 45, &label_colors), 5);
    }

    #[test]
    fn test_build_field_list_items_editing_wrapping() {
        let fields = vec![
            Field::text(
                "Title",
                "Refactor UI and unify all preview components across the entire repository"
                    .to_string(),
            ),
            Field::read_only("State", "OPEN".to_string()),
        ];
        let label_colors = HashMap::new();
        // Active editing at cursor position 10
        let ctx = &crate::ui::render_ctx::RenderCtx::for_tests();
        let items =
            build_field_list_items(ctx, &editing_first_field(&fields, 10, &label_colors), 40);
        assert_eq!(items.len(), 2);
    }

    #[test]
    fn test_build_field_list_items_empty_title_cursor() {
        let fields = vec![
            Field::text("Title", String::new()),
            Field::read_only("State", "OPEN".to_string()),
        ];
        let label_colors = HashMap::new();
        // Editing empty Title at cursor position 0
        let ctx = &crate::ui::render_ctx::RenderCtx::for_tests();
        let items =
            build_field_list_items(ctx, &editing_first_field(&fields, 0, &label_colors), 40);
        assert_eq!(items.len(), 2);
    }

    #[test]
    fn test_build_field_list_items_spaces_cursor() {
        let fields = vec![
            Field::text("Title", "   ".to_string()),
            Field::read_only("State", "OPEN".to_string()),
        ];
        let label_colors = HashMap::new();
        // Editing spaces Title at cursor position 2
        let ctx = &crate::ui::render_ctx::RenderCtx::for_tests();
        let items =
            build_field_list_items(ctx, &editing_first_field(&fields, 2, &label_colors), 40);
        assert_eq!(items.len(), 2);
    }

    #[test]
    fn test_section_header_clean_rendering() {
        let fields = vec![
            Field::section("Details"),
            Field::read_only("State", "OPEN".to_string()),
        ];
        let label_colors = HashMap::new();
        let ctx = &crate::ui::render_ctx::RenderCtx::for_tests();
        let items = build_field_list_items(ctx, &unselected_field_list(&fields, &label_colors), 80);
        assert_eq!(items.len(), 2);
    }

    #[test]
    fn test_pull_requests_field_renders_with_exclamation_mark() {
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();

        let doc = EntityDocument {
            title: "Issue #513".to_string(),
            fields: vec![Field::read_only(
                "Pull Requests",
                "!519 [OPEN] fix linked issues".to_string(),
            )],
            content: InspectorContent::Empty(""),
        };
        let label_colors = HashMap::new();

        let ctx = &crate::ui::render_ctx::RenderCtx::for_tests();
        terminal
            .draw(|f| {
                render_entity_inspector(
                    f,
                    ctx,
                    &doc,
                    f.area(),
                    InspectorMode::ReadOnly {
                        scroll: 0,
                        title_suffix: "",
                    },
                    &label_colors,
                );
            })
            .unwrap();

        let buffer = terminal.backend().buffer();
        let width = buffer.area().width as usize;
        let rendered = buffer
            .content()
            .chunks(width)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");

        assert!(
            rendered.contains("!519"),
            "Pull requests in issue preview must render with !: got '{rendered}'"
        );
    }

    #[test]
    fn render_milestone_related_renders_issues_with_state_badges() {
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        let open = crate::domain::issues::Issue {
            iid: 12,
            title: "#12 Fix login flow".into(),
            state: "opened".into(),
            description: None,
            author: crate::domain::issues::Author {
                username: "alice".into(),
            },
            assignees: vec![],
            labels: vec![],
            milestone: None,
            due_date: None,
            created_at: None,
            closed_at: None,
            updated_at: String::new(),
            project_path: "owner/repo".into(),
            web_url: String::new(),
            related_mrs: None,
        };
        let closed = crate::domain::issues::Issue {
            iid: 34,
            title: "Update docs".into(),
            state: "closed".into(),
            description: None,
            author: crate::domain::issues::Author {
                username: "bob".into(),
            },
            assignees: vec![],
            labels: vec![],
            milestone: None,
            due_date: None,
            created_at: None,
            closed_at: None,
            updated_at: String::new(),
            project_path: "owner/repo".into(),
            web_url: String::new(),
            related_mrs: None,
        };
        let content = InspectorContent::MilestoneRelated {
            description: "Release 1.0".to_string(),
            issues: Some(vec![open, closed]),
        };

        let ctx = &crate::ui::render_ctx::RenderCtx::for_tests();
        terminal
            .draw(|f| {
                render_inspector_content(f, ctx, &content, f.area(), 0);
            })
            .unwrap();

        let buffer = terminal.backend().buffer();
        let width = buffer.area().width as usize;
        let rendered = buffer
            .content()
            .chunks(width)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");

        assert!(
            rendered.contains("Related Issues (1 open, 1 closed)"),
            "preview should contain the Related Issues header with counts: got\n{rendered}"
        );
        assert!(
            rendered.contains("Enter: drill down"),
            "preview should contain the drill-down hint: got\n{rendered}"
        );
        assert!(
            rendered.contains("[OPEN]")
                && rendered.contains("#12")
                && rendered.contains("Fix login flow"),
            "preview should render the open row once with stripped title: got\n{rendered}"
        );
        assert!(
            !rendered.contains("#12 #12"),
            "preview should not double-print the leading #NN marker: got\n{rendered}"
        );
        assert!(
            rendered.contains("[CLOSED]")
                && rendered.contains("#34")
                && rendered.contains("Update docs"),
            "preview should render the closed row: got\n{rendered}"
        );
    }

    #[test]
    fn render_milestone_related_renders_loading_state() {
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        let content = InspectorContent::MilestoneRelated {
            description: String::new(),
            issues: None,
        };

        let ctx = &crate::ui::render_ctx::RenderCtx::for_tests();
        terminal
            .draw(|f| {
                render_inspector_content(f, ctx, &content, f.area(), 0);
            })
            .unwrap();

        let buffer = terminal.backend().buffer();
        let width = buffer.area().width as usize;
        let rendered = buffer
            .content()
            .chunks(width)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");

        assert!(
            rendered.contains("(loading issues…)"),
            "preview should advertise the in-flight fetch: got\n{rendered}"
        );
    }

    #[test]
    fn render_entity_inspector_renders_milestone_related_even_with_empty_description() {
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        let doc = EntityDocument {
            title: "Milestone %19".into(),
            fields: vec![Field::read_only("State", "ACTIVE".into())],
            content: InspectorContent::MilestoneRelated {
                description: String::new(),
                issues: Some(vec![]),
            },
        };

        let ctx = &crate::ui::render_ctx::RenderCtx::for_tests();
        terminal
            .draw(|f| {
                render_entity_inspector(
                    f,
                    ctx,
                    &doc,
                    f.area(),
                    InspectorMode::ReadOnly {
                        scroll: 0,
                        title_suffix: "",
                    },
                    &HashMap::new(),
                );
            })
            .unwrap();

        let buffer = terminal.backend().buffer();
        let width = buffer.area().width as usize;
        let rendered = buffer
            .content()
            .chunks(width)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");

        assert!(
            rendered.contains("Related Issues"),
            "inspector should render Related Issues header even with empty description: got\n{rendered}"
        );
        assert!(
            rendered.contains("No issues in this milestone."),
            "inspector should render issues state even with empty description: got\n{rendered}"
        );
    }
}

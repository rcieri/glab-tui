use ratatui::{
    layout::Alignment,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::Cell,
};

use crate::config::{Icons, Theme};
use crate::domain::pipelines::status_display;
use crate::ui::render_ctx::RenderCtx;
use crate::utils::format::{sanitize_untrusted, truncate};
use fuzzy_matcher::FuzzyMatcher;
use fuzzy_matcher::skim::SkimMatcherV2;
use std::collections::HashMap;

pub(crate) fn highlight_fuzzy_match(
    text: &str,
    indices: &[usize],
    base_style: Style,
    highlight_style: Style,
) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut current_chunk = String::new();
    let mut is_highlighted = false;

    let index_set: std::collections::HashSet<usize> = indices.iter().cloned().collect();

    for (i, c) in text.chars().enumerate() {
        let char_is_highlighted = index_set.contains(&i);
        if char_is_highlighted != is_highlighted {
            if !current_chunk.is_empty() {
                spans.push(Span::styled(
                    current_chunk.clone(),
                    if is_highlighted {
                        highlight_style
                    } else {
                        base_style
                    },
                ));
                current_chunk.clear();
            }
            is_highlighted = char_is_highlighted;
        }
        current_chunk.push(c);
    }

    if !current_chunk.is_empty() {
        spans.push(Span::styled(
            current_chunk,
            if is_highlighted {
                highlight_style
            } else {
                base_style
            },
        ));
    }

    spans
}

pub(crate) fn get_label_color(
    label: &str,
    label_colors: &HashMap<String, Color>,
    theme: &Theme,
) -> Color {
    // Prefer the label's real color from the API when it is dark enough to
    // read as foreground text on the active theme background.
    if let Some(&c) = label_colors.get(label)
        && !is_light_color(c)
    {
        return c;
    }
    let mut hash: u32 = 5381;
    for c in label.bytes() {
        hash = ((hash << 5).wrapping_add(hash)).wrapping_add(c as u32);
    }
    let palette = theme.label_palette;
    let idx = (hash % (palette.len() as u32)) as usize;
    palette[idx]
}

/// GitHub label colors are designed as background fills; the lightest ones are
/// unreadable as foreground text on a dark theme, so they fall back to the
/// theme palette instead.
fn is_light_color(color: Color) -> bool {
    match color {
        Color::Rgb(r, g, b) => {
            let luminance = 0.299 * f32::from(r) + 0.587 * f32::from(g) + 0.114 * f32::from(b);
            luminance > 180.0
        }
        _ => false,
    }
}

/// The gutter for a side-by-side row whose side has no line: the marker column,
/// a blank line-number field and the separator — the same cells a row with a
/// line draws before its content begins.
///
/// `num_width` is the (dynamic) line-number column width, so the blank field
/// stays the same width as the numbered rows on either side. `sel_bg` appends
/// one further cell, so a selected or search-matched empty row still has
/// somewhere to show its highlight. That cell is deliberately absent otherwise:
/// painting it in the gutter colour ran the gutter one column past where a
/// numbered row ends it, which read as a ragged edge on every padding row.
pub(crate) fn empty_side_gutter_spans<'a>(
    marker: &'a str,
    marker_style: Style,
    num_style: Style,
    sep_style: Style,
    num_width: usize,
    sel_bg: Option<Color>,
) -> Vec<Span<'a>> {
    let mut spans = vec![
        Span::styled(marker, marker_style),
        Span::styled(" ".repeat(num_width + 1), num_style),
        Span::styled("│ ", sep_style),
    ];
    if let Some(bg) = sel_bg {
        spans.push(Span::styled(" ", Style::default().bg(bg)));
    }
    spans
}

pub(crate) fn floor_char_boundary(s: &str, mut index: usize) -> usize {
    if index >= s.len() {
        return s.len();
    }
    while !s.is_char_boundary(index) {
        index -= 1;
    }
    index
}

pub(crate) fn render_labels_cell(
    labels: &[String],
    label_colors: &HashMap<String, Color>,
    query: &str,
    is_selected: bool,
    _is_checked: bool,
    max_len: usize,
    theme: &Theme,
) -> Cell<'static> {
    if labels.is_empty() {
        let mut style = Style::default().fg(theme.text_muted);
        if is_selected {
            style = style.bg(theme.highlight_bg).add_modifier(Modifier::BOLD);
        }
        return Cell::from(Line::from("—").alignment(Alignment::Left)).style(style);
    }

    let mut char_styles: Vec<(char, Style)> = Vec::new();
    let mut current_len = 0;

    let base_bg = if is_selected {
        Some(theme.highlight_bg)
    } else {
        None
    };

    for (idx, label) in labels.iter().enumerate() {
        if current_len >= max_len {
            break;
        }
        if idx > 0 {
            let comma = ", ";
            if current_len + comma.len() > max_len {
                let mut style = Style::default().fg(theme.text_muted);
                if let Some(bg) = base_bg {
                    style = style.bg(bg);
                }
                char_styles.push(('…', style));
                break;
            }
            let mut style = Style::default().fg(theme.text_normal);
            if let Some(bg) = base_bg {
                style = style.bg(bg);
            }
            for c in comma.chars() {
                char_styles.push((c, style));
            }
            current_len += comma.len();
        }

        let label_color = get_label_color(label, label_colors, theme);
        let mut label_style = Style::default()
            .fg(label_color)
            .add_modifier(Modifier::BOLD);
        if let Some(bg) = base_bg {
            label_style = label_style.bg(bg);
        }

        let mut text_to_add = label.as_str();
        let mut truncated = false;
        if current_len + text_to_add.len() > max_len {
            let allowed = max_len - current_len;
            if allowed > 1 {
                // Snap to a valid char boundary to avoid panicking on multi-byte
                // characters (emojis, accented letters, etc.).
                let safe_end = floor_char_boundary(text_to_add, allowed - 1);
                text_to_add = &text_to_add[..safe_end];
                truncated = true;
            } else {
                let mut style = Style::default().fg(theme.text_muted);
                if let Some(bg) = base_bg {
                    style = style.bg(bg);
                }
                char_styles.push(('…', style));
                break;
            }
        }

        for c in text_to_add.chars() {
            char_styles.push((c, label_style));
        }
        current_len += text_to_add.len();

        if truncated {
            let mut style = Style::default().fg(theme.text_muted);
            if let Some(bg) = base_bg {
                style = style.bg(bg);
            }
            char_styles.push(('…', style));
            break;
        }
    }

    let concatenated_text: String = char_styles.iter().map(|(c, _)| *c).collect();
    let index_set: std::collections::HashSet<usize> = if query.trim().is_empty() {
        std::collections::HashSet::new()
    } else {
        let matcher = SkimMatcherV2::default();
        if let Some((_, indices)) = matcher.fuzzy_indices(&concatenated_text, query) {
            indices.into_iter().collect()
        } else {
            std::collections::HashSet::new()
        }
    };

    let mut spans = Vec::new();
    let mut current_chunk = String::new();
    let mut current_style = Style::default();
    let mut first = true;

    for (i, (c, mut style)) in char_styles.into_iter().enumerate() {
        if index_set.contains(&i) {
            style = style.fg(theme.yellow).add_modifier(Modifier::BOLD);
        }

        if first {
            current_style = style;
            first = false;
        }

        if style != current_style {
            if !current_chunk.is_empty() {
                spans.push(Span::styled(current_chunk.clone(), current_style));
                current_chunk.clear();
            }
            current_style = style;
        }
        current_chunk.push(c);
    }

    if !current_chunk.is_empty() {
        spans.push(Span::styled(current_chunk, current_style));
    }

    let mut cell_style = Style::default();
    if let Some(bg) = base_bg {
        cell_style = cell_style.bg(bg);
    }

    Cell::from(Line::from(spans).alignment(Alignment::Left)).style(cell_style)
}

pub(crate) struct StageSummary {
    pub(crate) name: String,
    pub(crate) success: usize,
    pub(crate) total: usize,
    pub(crate) percent: usize,
    pub(crate) status: String,
}

pub(crate) fn get_stages_summary(jobs: &[crate::domain::pipelines::Job]) -> Vec<StageSummary> {
    let mut stage_names = Vec::new();
    let mut stage_jobs = std::collections::HashMap::new();
    for j in jobs {
        let stage_name = j.stage().to_string();
        if !stage_names.contains(&stage_name) {
            stage_names.push(stage_name.clone());
        }
        stage_jobs
            .entry(stage_name)
            .or_insert_with(Vec::new)
            .push(j.status().to_string());
    }

    let mut summaries = Vec::new();
    for stage in stage_names {
        if let Some(statuses) = stage_jobs.get(&stage) {
            let total = statuses.len();
            let success = statuses
                .iter()
                .filter(|s| *s == "success" || *s == "skipped")
                .count();
            let percent = (success * 100).checked_div(total).unwrap_or(0);

            let stage_status = if statuses.iter().any(|s| s == "failed") {
                "failed".to_string()
            } else if statuses.iter().any(|s| s == "running") {
                "running".to_string()
            } else if statuses
                .iter()
                .any(|s| s == "pending" || s == "preparing" || s == "waiting_for_resource")
            {
                "pending".to_string()
            } else if statuses.iter().any(|s| s == "canceled") {
                "canceled".to_string()
            } else if statuses.iter().any(|s| s == "success") {
                "success".to_string()
            } else {
                "skipped".to_string()
            };

            summaries.push(StageSummary {
                name: stage,
                success,
                total,
                percent,
                status: stage_status,
            });
        }
    }
    summaries
}

pub(crate) fn get_stages_dots(jobs: &[crate::domain::pipelines::Job], icons: &Icons) -> String {
    get_stages_summary(jobs)
        .iter()
        .map(|s| status_dot(&s.status, icons))
        .collect()
}

/// The dot drawn for a pipeline, stage or job status. Its display width
/// depends on the icon set: the nerd font's dots are double-width emoji,
/// ascii's are single cells.
pub(crate) fn status_dot<'a>(status: &str, icons: &'a Icons) -> &'a str {
    match status {
        "success" => &icons.dot_success,
        "failed" => &icons.dot_failed,
        "running" => &icons.dot_running,
        "canceled" => &icons.dot_canceled,
        "pending" => &icons.dot_pending,
        _ => &icons.dot_skipped,
    }
}

const PROGRESS_BAR_SEGMENTS: usize = 10;
/// Width of `[██████████] 100%`, the widest progress bar.
pub(crate) const PROGRESS_BAR_WIDTH: usize = PROGRESS_BAR_SEGMENTS + "[] 100%".len();

/// `[████░░░░░░] 40%` for `closed` of `total` items, colored red up
/// to a third done, yellow up to two thirds, green above.
pub(crate) fn progress_bar(
    closed: usize,
    total: usize,
    theme: &Theme,
    icons: &Icons,
) -> (String, Color) {
    if total == 0 {
        return (
            format!(
                "[{}] 0%",
                icons.progress_empty.repeat(PROGRESS_BAR_SEGMENTS)
            ),
            theme.text_muted,
        );
    }
    let closed_clamped = closed.min(total);
    let pct = (closed_clamped as f32 / total as f32) * 100.0;
    let color = progress_bar_color(pct, theme);
    let filled_len = (closed_clamped * PROGRESS_BAR_SEGMENTS) / total;
    let empty_len = PROGRESS_BAR_SEGMENTS - filled_len;
    (
        format!(
            "[{}{}] {:.0}%",
            icons.progress_filled.repeat(filled_len),
            icons.progress_empty.repeat(empty_len),
            pct,
        ),
        color,
    )
}

fn progress_bar_color(pct: f32, theme: &Theme) -> Color {
    if pct <= 33.0 {
        theme.red
    } else if pct <= 66.0 {
        theme.yellow
    } else {
        theme.green
    }
}

/// Multi-span progress bar `[████░░░░] 50% (3/6)` with colored filled
/// segments, muted empty segments, and optional `(closed/total)` counts.
pub(crate) fn progress_bar_line(
    closed: usize,
    total: usize,
    segments: usize,
    include_counts: bool,
    bg: Option<Color>,
    theme: &Theme,
    icons: &Icons,
) -> Line<'static> {
    let style_with_bg = |fg: Color| {
        let s = Style::default().fg(fg);
        match bg {
            Some(b) => s.bg(b),
            None => s,
        }
    };

    let (pct, filled_len, bar_color) = if total == 0 {
        (0.0, 0, theme.text_muted)
    } else {
        let closed_clamped = closed.min(total);
        let pct = (closed_clamped as f32 / total as f32) * 100.0;
        let filled = (closed_clamped * segments) / total;
        (pct, filled, progress_bar_color(pct, theme))
    };
    let empty_len = segments.saturating_sub(filled_len);

    let mut spans = vec![
        Span::styled("[", style_with_bg(theme.text_muted)),
        Span::styled(
            icons.progress_filled.repeat(filled_len),
            style_with_bg(bar_color),
        ),
        Span::styled(
            icons.progress_empty.repeat(empty_len),
            style_with_bg(theme.text_muted),
        ),
        Span::styled("] ", style_with_bg(theme.text_muted)),
        Span::styled(
            format!("{pct:.0}%"),
            style_with_bg(bar_color).add_modifier(Modifier::BOLD),
        ),
    ];
    if include_counts {
        spans.push(Span::styled(
            format!(" ({closed}/{total})"),
            style_with_bg(theme.text_muted),
        ));
    }
    Line::from(spans)
}

/// Foreground color for a milestone due date based on its [`DueUrgency`].
pub(crate) fn due_urgency_color(
    urgency: crate::domain::milestones::DueUrgency,
    theme: &Theme,
) -> Color {
    use crate::domain::milestones::DueUrgency;
    match urgency {
        DueUrgency::Overdue(_) => theme.red,
        DueUrgency::DueToday | DueUrgency::DueSoon(_) => theme.yellow,
        DueUrgency::Upcoming(_) => theme.blue,
        DueUrgency::Closed | DueUrgency::NoDueDate => theme.text_muted,
    }
}

pub(crate) fn append_stage_summaries(
    ctx: &RenderCtx<'_>,
    text: &mut Vec<Line<'static>>,
    jobs: &[crate::domain::pipelines::Job],
) {
    let summaries = get_stages_summary(jobs);
    for s in summaries {
        let status_color = match s.status.as_str() {
            "success" => ctx.theme.green,
            "failed" => ctx.theme.red,
            "running" => ctx.theme.blue,
            "pending" => ctx.theme.yellow,
            _ => ctx.theme.text_muted,
        };
        text.push(Line::from(vec![
            Span::styled(
                format!("{:15} ", truncate(&s.name, 15)),
                Style::default().fg(ctx.theme.text_normal),
            ),
            Span::styled(
                format!(" {} ", ctx.icons.pointer),
                Style::default().fg(ctx.theme.text_muted),
            ),
            Span::styled(
                format!("{:>4} ", format!("{}%", s.percent)),
                Style::default()
                    .fg(status_color)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("({}/{})", s.success, s.total),
                Style::default().fg(ctx.theme.text_muted),
            ),
        ]));
    }
}

pub(crate) fn append_job_summaries(
    text: &mut Vec<Line<'static>>,
    jobs: &[crate::domain::pipelines::Job],
    theme: &Theme,
) {
    for job in jobs {
        let status = sanitize_untrusted(job.status());
        let status_color = match status.as_ref() {
            "success" => theme.green,
            "failed" => theme.red,
            "running" => theme.blue,
            "pending" => theme.yellow,
            _ => theme.text_muted,
        };
        let duration = job
            .duration_seconds()
            .map(|d| format!("{}m {}s", d / 60, d % 60))
            .unwrap_or_else(|| "-".to_string());
        let needs = if job.needs().is_empty() {
            String::new()
        } else {
            format!(" needs: {}", sanitize_untrusted(&job.needs().join(", ")))
        };
        text.push(Line::from(vec![
            Span::styled(
                format!("{} ", truncate(job.name(), 24)),
                Style::default().fg(theme.text_normal),
            ),
            Span::styled(
                status.to_uppercase(),
                Style::default()
                    .fg(status_color)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("  {duration}{needs}"),
                Style::default().fg(theme.text_muted),
            ),
        ]));
    }
}

/// The badge text, foreground and background of a pipeline or job status.
/// The text is the icon and `status_display`'s word for the status, which
/// is what the Jobs tab's Status filter matches.
pub(crate) fn pipeline_status_badge(
    status: &str,
    icons: &Icons,
    theme: &Theme,
) -> (String, Color, Color) {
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

/// Badge text and color of a terminal-log entry's status.
pub(crate) fn log_status_badge(status: &str, icons: &Icons, theme: &Theme) -> (String, Color) {
    match status {
        "Success" => (format!("{} SUCCESS", icons.status_success), theme.green),
        "Running" => (format!("{} RUNNING", icons.status_running), theme.yellow),
        s if s.starts_with("Failed") => (format!("{} FAILED ", icons.status_failed), theme.red),
        _ => (format!("{} PENDING", icons.status_pending), theme.yellow),
    }
}

pub(crate) fn build_log_line(
    ctx: &RenderCtx<'_>,
    cmd: &crate::command_log::TerminalCommand,
    width: usize,
) -> Line<'static> {
    let time_str = if cmd.timestamp.len() >= 8 {
        let parts: Vec<&str> = cmd.timestamp.split('T').collect();
        if parts.len() > 1 {
            parts[1].chars().take(8).collect::<String>()
        } else {
            cmd.timestamp.chars().take(8).collect::<String>()
        }
    } else {
        cmd.timestamp.clone()
    };

    let (status_text, status_color) = log_status_badge(&cmd.status, ctx.icons, &ctx.theme);

    let err_detail = if cmd.status.starts_with("Failed: ") {
        Some(&cmd.status[8..])
    } else if cmd.status.starts_with("Failed") && cmd.status.len() > 6 {
        Some(&cmd.status[6..])
    } else {
        None
    };

    let cmd_clean = cmd.command.trim();
    let mut desc = "";
    let mut cmd_to_run = cmd_clean;

    if let Some(pos) = cmd_clean.find(": ") {
        desc = &cmd_clean[..pos];
        cmd_to_run = &cmd_clean[pos + 2..];
    }

    let desc_str = if desc.is_empty() {
        cmd_clean.to_uppercase()
    } else {
        desc.to_uppercase()
    };

    let time_len = 11; // "[HH:MM:SS] "
    let status_len = 7; // "SUCCESS"
    let sep1_len = 3; // " • "
    let action_len = 25; // Action padded to 25 chars
    let sep2_len = 3; // " • "
    let err_len = err_detail.map(|d| d.len() + 3).unwrap_or(0); // " (Error)"

    let reserved = time_len + status_len + sep1_len + action_len + sep2_len + err_len;
    let max_api_width = width.saturating_sub(reserved);

    let truncated_api = truncate(cmd_to_run, max_api_width);

    let (cmd_bin, cmd_args) = if let Some(rest) = truncated_api.strip_prefix("glab") {
        ("glab", rest.to_string())
    } else if let Some(rest) = truncated_api.strip_prefix("gh") {
        ("gh", rest.to_string())
    } else if let Some(rest) = truncated_api.strip_prefix("git") {
        ("git", rest.to_string())
    } else {
        ("", truncated_api.clone())
    };

    let mut spans = vec![
        // 1. Time
        Span::styled(
            format!("[{time_str}] "),
            Style::default().fg(ctx.theme.text_muted),
        ),
        // 2. Status
        Span::styled(
            format!("{status_text: <7}"),
            Style::default()
                .fg(status_color)
                .add_modifier(Modifier::BOLD),
        ),
        // 3. Sep1
        Span::styled(" • ", Style::default().fg(ctx.theme.text_muted)),
        // 4. Action
        Span::styled(
            format!("{desc_str: <25}"),
            Style::default()
                .fg(ctx.theme.blue)
                .add_modifier(Modifier::BOLD),
        ),
        // 5. Sep2
        Span::styled(" • ", Style::default().fg(ctx.theme.text_muted)),
    ];

    // 6. API
    if !cmd_bin.is_empty() {
        spans.push(Span::styled(
            cmd_bin,
            Style::default()
                .fg(ctx.theme.yellow)
                .add_modifier(Modifier::BOLD),
        ));
    }
    spans.push(Span::styled(
        cmd_args,
        Style::default().fg(ctx.theme.text_normal),
    ));

    // 7. Error Detail
    if let Some(detail) = err_detail {
        spans.push(Span::styled(
            format!(" ({detail})"),
            Style::default().fg(ctx.theme.red),
        ));
    }

    Line::from(spans)
}

pub(crate) fn render_fuzzy_cell(
    text: &str,
    query: &str,
    is_selected: bool,
    _is_checked: bool,
    base_style: Style,
    alignment: Alignment,
    theme: &Theme,
) -> Cell<'static> {
    let mut styled_base = base_style;
    if is_selected {
        styled_base = styled_base
            .bg(theme.highlight_bg)
            .add_modifier(Modifier::BOLD);
    }
    let sanitized = sanitize_untrusted(text);
    let text = sanitized.as_ref();
    let line = if query.trim().is_empty() {
        Line::from(text.to_string()).alignment(alignment)
    } else {
        let matcher = SkimMatcherV2::default();
        if let Some((_, indices)) = matcher.fuzzy_indices(text, query) {
            let mut highlight_style = Style::default()
                .fg(theme.yellow)
                .add_modifier(Modifier::BOLD);
            if let Some(bg) = styled_base.bg {
                highlight_style = highlight_style.bg(bg);
            }
            Line::from(highlight_fuzzy_match(
                text,
                &indices,
                styled_base,
                highlight_style,
            ))
            .alignment(alignment)
        } else {
            Line::from(text.to_string()).alignment(alignment)
        }
    };
    Cell::from(line).style(styled_base)
}

// ── Shared rendering helpers (used by detail panes AND edit menus) ──

/// Single source of truth for badge styling shared by the inspector preview and
/// the table column renderers. Maps a field `label`/`val` pair to its
/// `(fg, badge_background, bold, formatted_text)` so the two render paths can
/// never drift apart.
///
/// `item_bg` is the fallback background used by neutral badges (e.g. "canceled"
/// or a NO toggle); `is_selected` swaps the active badge background for the
/// highlighted background. `formatted_text` is `None` when the caller should
/// fall back to its own default display.
pub(crate) fn badge_style_for(
    label: &str,
    val: &str,
    is_selected: bool,
    item_bg: Color,
    theme: &Theme,
    icons: &Icons,
) -> (Color, Option<Color>, bool, Option<String>) {
    let active_bg = |color: Color| -> Option<Color> {
        if is_selected {
            Some(theme.highlight_bg)
        } else {
            Some(color)
        }
    };
    match label {
        "State" => match val.to_lowercase().as_str() {
            "active" => (
                theme.green,
                active_bg(theme.green_bg),
                true,
                Some(format!(" {} ACTIVE ", icons.state_open)),
            ),
            "opened" | "open" => (
                theme.green,
                active_bg(theme.green_bg),
                true,
                Some(format!(" {} OPEN ", icons.state_open)),
            ),
            "closed" | "close" => (
                theme.red,
                active_bg(theme.red_bg),
                true,
                Some(format!(" {} CLOSED ", icons.state_closed)),
            ),
            "merged" => (
                theme.purple,
                active_bg(theme.purple_bg),
                true,
                Some(format!(" {} MERGED ", icons.state_merged)),
            ),
            "unread" | "pending" => (
                theme.green,
                active_bg(theme.green_bg),
                true,
                Some(format!(" {} NEW ", icons.todo_unread)),
            ),
            "read" | "done" => (
                theme.text_muted,
                Some(item_bg),
                false,
                Some(format!(" {} READ ", icons.todo_read)),
            ),
            "available" => (
                theme.green,
                active_bg(theme.green_bg),
                true,
                Some(format!(" {} AVAILABLE ", icons.state_open)),
            ),
            "stopping" => (
                theme.yellow,
                active_bg(theme.yellow_bg),
                true,
                Some(format!(" {} STOPPING ", icons.status_pending)),
            ),
            "stopped" => (
                theme.text_muted,
                Some(item_bg),
                false,
                Some(format!(" {} STOPPED ", icons.state_closed)),
            ),
            _ => (theme.text_normal, None, false, None),
        },
        "Type" => match val {
            "MR" | "PR" => (
                theme.purple,
                active_bg(theme.purple_bg),
                true,
                Some(format!(" {} {val} ", icons.tab_pr)),
            ),
            "Issue" => (
                theme.blue,
                active_bg(theme.blue_bg),
                true,
                Some(format!(" {} Issue ", icons.tab_issue)),
            ),
            _ => (
                theme.text_muted,
                Some(item_bg),
                false,
                Some(format!(" {val} ")),
            ),
        },
        "Status" | "Deploy Status" => match val.to_lowercase().as_str() {
            "success" | "ready" => (
                theme.green,
                active_bg(theme.green_bg),
                true,
                Some(format!(" {} SUCCESS ", icons.status_success)),
            ),
            "failed" => (
                theme.red,
                active_bg(theme.red_bg),
                true,
                Some(format!(" {} FAILED ", icons.status_failed)),
            ),
            "error" => (
                theme.red,
                active_bg(theme.red_bg),
                true,
                Some(format!(" {} ERROR ", icons.status_failed)),
            ),
            "inactive" => (
                theme.text_muted,
                active_bg(theme.inactive_bg),
                true,
                Some(format!(" {} INACTIVE ", icons.status_canceled)),
            ),
            "online" => (
                theme.green,
                active_bg(theme.green_bg),
                true,
                Some(format!(" {} ONLINE ", icons.runner_online)),
            ),
            "offline" => (
                theme.red,
                active_bg(theme.red_bg),
                true,
                Some(format!(" {} OFFLINE ", icons.runner_offline)),
            ),
            "stale" => (
                theme.text_muted,
                active_bg(theme.inactive_bg),
                true,
                Some(format!(" {} STALE ", icons.runner_offline)),
            ),
            "never contacted" => (
                theme.text_muted,
                active_bg(theme.inactive_bg),
                true,
                Some(format!(" {} NEVER CONTACTED ", icons.status_unknown)),
            ),
            "unknown" => (
                theme.text_muted,
                active_bg(theme.inactive_bg),
                true,
                Some(format!(" {} UNKNOWN ", icons.status_unknown)),
            ),
            "running" => (
                theme.blue,
                active_bg(theme.blue_bg),
                true,
                Some(format!(" {} RUNNING ", icons.status_running)),
            ),
            "pending" | "waiting" | "draft" => (
                theme.yellow,
                active_bg(theme.yellow_bg),
                true,
                Some(format!(" {} PENDING ", icons.status_pending)),
            ),
            "created" => (
                theme.yellow,
                active_bg(theme.yellow_bg),
                true,
                Some(format!(" {} CREATED ", icons.status_pending)),
            ),
            "blocked" => (
                theme.yellow,
                active_bg(theme.yellow_bg),
                true,
                Some(format!(" {} BLOCKED ", icons.status_pending)),
            ),
            "skipped" => (
                theme.text_muted,
                Some(item_bg),
                false,
                Some(format!(" {} SKIPPED ", icons.status_canceled)),
            ),
            "canceled" | "cancelled" => (
                theme.text_muted,
                Some(item_bg),
                false,
                Some(format!(" {} CANCELED ", icons.status_canceled)),
            ),
            "paused" => (
                theme.yellow,
                active_bg(theme.yellow_bg),
                true,
                Some(format!(" {} PAUSED ", icons.runner_paused)),
            ),
            _ => (theme.text_normal, None, false, None),
        },
        "Approval" => match val.to_uppercase().as_str() {
            "APPROVED" => (
                theme.green,
                active_bg(theme.green_bg),
                true,
                Some(format!(" {} APPROVED ", icons.approval_approved)),
            ),
            "CHANGES" => (
                theme.red,
                active_bg(theme.red_bg),
                true,
                Some(format!(" {} CHANGES ", icons.approval_changes)),
            ),
            "YOURS" => (
                theme.blue,
                active_bg(theme.blue_bg),
                true,
                Some(format!(" {} YOURS ", icons.user)),
            ),
            "AWAITING" => (
                theme.yellow,
                active_bg(theme.yellow_bg),
                true,
                Some(format!(" {} AWAITING ", icons.approval_pending)),
            ),
            _ => (theme.text_normal, None, false, None),
        },
        "Mergeable" => match val.to_uppercase().as_str() {
            "CLEAN" => (
                theme.green,
                active_bg(theme.green_bg),
                true,
                Some(format!(" {} CLEAN ", icons.merge_clean)),
            ),
            "CONFLICT" | "BLOCKED" => (
                theme.red,
                active_bg(theme.red_bg),
                true,
                Some(format!(" {} CONFLICT ", icons.merge_conflict)),
            ),
            "REBASE" | "BEHIND" => (
                theme.yellow,
                active_bg(theme.yellow_bg),
                true,
                Some(format!(" {} REBASE ", icons.merge_rebase)),
            ),
            _ => (theme.text_normal, None, false, None),
        },
        "Workflow" => match val.to_uppercase().as_str() {
            "APPROVED" => (
                theme.green,
                active_bg(theme.green_bg),
                true,
                Some(format!(" {} APPROVED ", icons.approval_approved)),
            ),
            "REVIEW" => (
                theme.blue,
                active_bg(theme.blue_bg),
                true,
                Some(format!(" {} REVIEW ", icons.workflow_review)),
            ),
            "CHANGES" => (
                theme.red,
                active_bg(theme.red_bg),
                true,
                Some(format!(" {} CHANGES ", icons.approval_changes)),
            ),
            "DRAFT" => (
                theme.yellow,
                active_bg(theme.yellow_bg),
                true,
                Some(format!(" {} DRAFT ", icons.status_draft)),
            ),
            _ => (theme.text_normal, None, false, None),
        },
        "Default" | "Protected" | "Can Push" | "Active" | "Confidential" => {
            if val == "YES" || val == "Yes" || val == "true" {
                (
                    theme.green,
                    active_bg(theme.green_bg),
                    true,
                    Some(format!(" {} YES ", icons.check_on)),
                )
            } else {
                (
                    theme.text_muted,
                    Some(item_bg),
                    false,
                    Some(format!(" {} NO ", icons.check_off)),
                )
            }
        }
        "Milestone" | "Branch" | "Source Branch" | "Target Branch" | "Ref" | "Deploy Ref"
        | "Stage" => (theme.purple, None, false, None),
        "Author" | "Assignees" | "Reviewers" | "Deployer" | "Target" | "Project" => {
            (theme.blue, None, false, None)
        }
        "Updated" | "Created" | "Duration" | "Released" | "Deployed" | "Date" | "Due Date"
        | "Start Date" | "Avg Wait" | "Last Contact" => (theme.yellow, None, false, None),
        "ID" | "SHA" | "Commit" | "Runner" | "Tag" | "Deploy SHA" | "Deploy ID" | "Version"
        | "IP Address" => (theme.blue, None, false, None),
        _ => (theme.text_normal, None, false, None),
    }
}

/// Lays out one row of the diff file tree: truncates `name` to what is left
/// after the prefix and the trailing stats, and returns it with the padding
/// that pushes those stats flush against the panel's right edge.
///
/// Every width here is counted in **characters, not bytes**. The folder icons
/// and the reviewed-file check are multi-byte but occupy one column each, so
/// byte lengths overstate the row and shorten the padding — which pulls the
/// `+N -M` stats away from the border, and moves them the moment a file is
/// marked as reviewed and its indicator changes.
pub(crate) fn diff_tree_row_layout(
    panel_inner_width: usize,
    prefix: &str,
    name: &str,
    stats_width: usize,
) -> (String, String) {
    let prefix_width = prefix.chars().count();
    let name_avail = panel_inner_width
        .saturating_sub(prefix_width)
        .saturating_sub(stats_width);
    let name_display = truncate(name, name_avail.max(8));
    let padding = " ".repeat(
        panel_inner_width.saturating_sub(prefix_width + name_display.chars().count() + stats_width),
    );
    (name_display, padding)
}

/// Label of a renamed file in the diff tree, whose row already sits under the
/// new directory:
/// - moved, same name: `moved.txt ← old/dir/`
/// - renamed in place: `old.rs → new.rs`
/// - moved and renamed: `old/dir/old.rs → new.rs`
///
/// The old location loses characters from the left (`…`) to fit `max_chars`,
/// so the part next to the file name stays readable.
pub(crate) fn rename_label(old_path: &str, new_path: &str, max_chars: usize) -> String {
    let (old_dir, old_name) = old_path.rsplit_once('/').unwrap_or(("", old_path));
    let (new_dir, new_name) = new_path.rsplit_once('/').unwrap_or(("", new_path));
    if old_name == new_name {
        let head = format!("{new_name} ← ");
        let from = if old_dir.is_empty() {
            "./".to_string()
        } else {
            format!("{old_dir}/")
        };
        let room = max_chars.saturating_sub(head.chars().count());
        return format!("{head}{}", truncate_left(&from, room));
    }
    if old_dir == new_dir {
        return format!("{old_name} → {new_name}");
    }
    let suffix = format!(" → {new_name}");
    let room = max_chars.saturating_sub(suffix.chars().count());
    format!("{}{suffix}", truncate_left(old_path, room))
}

fn truncate_left(text: &str, max_chars: usize) -> String {
    let len = text.chars().count();
    if len <= max_chars {
        return text.to_string();
    }
    let kept: String = text
        .chars()
        .skip(len - max_chars.saturating_sub(1))
        .collect();
    format!("…{kept}")
}

/// Count the rows `Paragraph` renders for `lines`: `lines.len()` unwrapped,
/// or per-`Line` word-wrapping at `width` (via `count_wrapped_lines`) when
/// `wrap` is set — the same approximation the job-trace path already uses,
/// since `Paragraph::line_count` needs ratatui's `unstable-rendered-line-info`
/// feature, which this project doesn't enable.
pub(crate) fn rendered_line_count(lines: &[Line], width: usize, wrap: bool) -> usize {
    if !wrap {
        return lines.len();
    }
    lines
        .iter()
        .map(|line| {
            let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
            super::diff::count_wrapped_lines(&text, width).max(1)
        })
        .sum()
}

pub(crate) fn sort_header_label(label: &str, sort: Option<(&str, bool)>, icons: &Icons) -> String {
    match sort {
        Some((col, ascending)) if col == label => {
            let arrow = if ascending {
                &icons.sort_asc
            } else {
                &icons.sort_desc
            };
            format!("{label}{arrow}")
        }
        _ => label.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::pipelines::Job;
    use crate::ui::diff::count_wrapped_lines;
    use crate::ui::diff::{CommentAnchor, format_comment_with_suggestions};

    #[test]
    fn sort_header_label_marks_only_the_sorted_column() {
        let icons = Icons::ascii();
        assert_eq!(
            sort_header_label("State", Some(("State", true)), &icons),
            "State^"
        );
        assert_eq!(
            sort_header_label("State", Some(("State", false)), &icons),
            "Statev"
        );
        assert_eq!(
            sort_header_label("Title", Some(("State", true)), &icons),
            "Title"
        );
        assert_eq!(sort_header_label("Title", None, &icons), "Title");
    }

    #[test]
    fn github_deployment_errors_and_inactive_deployments_get_badges() {
        let theme = Theme::default();
        let icons = Icons::ascii();
        let badge = |val| badge_style_for("Deploy Status", val, false, theme.bg, &theme, &icons);

        let (fg, _, _, text) = badge("error");
        assert_eq!(fg, theme.red);
        assert!(text.is_some_and(|t| t.contains("ERROR")));
        let (fg, _, _, text) = badge("inactive");
        assert_eq!(fg, theme.text_muted);
        assert!(text.is_some_and(|t| t.contains("INACTIVE")));
    }

    fn make_job(id: u64, stage: &str, name: &str, status: &str) -> Job {
        Job {
            id,
            stage: stage.to_string(),
            name: name.to_string(),
            status: status.to_string(),
            matrix: None,
            duration_seconds: None,
            runner: None,
            ..Default::default()
        }
    }

    #[test]
    fn job_summaries_strip_escape_sequences_from_needs_and_status() {
        let mut job = make_job(1, "", "deploy", "\u{1b}[31mfailed");
        job.needs = vec!["\u{1b}[31mbuild".to_string(), "lint".to_string()];
        let mut lines = Vec::new();
        append_job_summaries(&mut lines, &[job], &Theme::default());

        let text: String = lines[0].spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(text, "deploy FAILED  - needs: build, lint");
        assert_eq!(lines[0].spans[1].style.fg, Some(Theme::default().red));
    }

    #[test]
    fn test_get_stages_summary() {
        // Test case 1: Stage with mixed success and skipped jobs
        // This stage should be reported as "success" status, and 100% success rate.
        let jobs = vec![
            make_job(1, "build", "compile", "success"),
            make_job(2, "build", "cache", "skipped"),
            make_job(3, "test", "unit", "failed"),
            make_job(4, "test", "integration", "success"),
        ];

        let summaries = get_stages_summary(&jobs);
        assert_eq!(summaries.len(), 2);

        // Build stage verification (success + skipped = success/100%)
        let build = summaries.iter().find(|s| s.name == "build").unwrap();
        assert_eq!(build.status, "success");
        assert_eq!(build.success, 2);
        assert_eq!(build.total, 2);
        assert_eq!(build.percent, 100);

        // Test stage verification (failed + success = failed/50%)
        let test = summaries.iter().find(|s| s.name == "test").unwrap();
        assert_eq!(test.status, "failed");
        assert_eq!(test.success, 1);
        assert_eq!(test.total, 2);
        assert_eq!(test.percent, 50);
    }

    #[test]
    fn test_count_wrapped_lines() {
        assert_eq!(count_wrapped_lines("", 10), 0);
        assert_eq!(count_wrapped_lines("", 0), 0);
        assert_eq!(count_wrapped_lines("hello", 10), 1);
        assert_eq!(count_wrapped_lines("hello", 5), 1);
        assert_eq!(count_wrapped_lines("hello", 3), 2);
        assert_eq!(count_wrapped_lines("hello world", 5), 2);
        assert_eq!(count_wrapped_lines("a b c", 3), 2);
        assert_eq!(count_wrapped_lines("hello\nworld", 10), 2);
        assert_eq!(count_wrapped_lines("hello\nworld", 10), 2);
    }

    #[test]
    fn test_get_label_color() {
        let colors = HashMap::new();
        let ctx = &crate::ui::render_ctx::RenderCtx::for_tests();
        let color1 = get_label_color("bug", &colors, &ctx.theme);
        let _color2 = get_label_color("feature", &colors, &ctx.theme);
        let color3 = get_label_color("bug", &colors, &ctx.theme);

        assert_eq!(color1, color3);
        match color1 {
            Color::Rgb(_, _, _) => {}
            _ => panic!("Expected Rgb color"),
        }
    }

    #[test]
    fn test_get_label_color_uses_api_color() {
        let mut colors = HashMap::new();
        colors.insert("bug".to_string(), Color::Rgb(215, 58, 74));
        let ctx = &crate::ui::render_ctx::RenderCtx::for_tests();
        assert_eq!(
            get_label_color("bug", &colors, &ctx.theme),
            Color::Rgb(215, 58, 74)
        );
    }

    #[test]
    fn test_get_label_color_ignores_light_api_color() {
        let mut colors = HashMap::new();
        // GitHub yellow (fbca04) is too light to read as foreground text.
        colors.insert("bug".to_string(), Color::Rgb(251, 202, 4));
        let ctx = &crate::ui::render_ctx::RenderCtx::for_tests();
        let fallback = get_label_color("bug", &HashMap::new(), &ctx.theme);
        assert_eq!(get_label_color("bug", &colors, &ctx.theme), fallback);
    }

    #[test]
    fn test_render_labels_cell() {
        let labels = vec!["bug".to_string(), "backend".to_string()];
        let colors = HashMap::new();
        let ctx = &crate::ui::render_ctx::RenderCtx::for_tests();
        let cell_empty = render_labels_cell(&[], &colors, "", false, false, 24, &ctx.theme);
        let cell_str_empty = format!("{cell_empty:?}");
        assert!(cell_str_empty.contains("—"));

        let cell_normal = render_labels_cell(&labels, &colors, "", false, false, 24, &ctx.theme);
        let cell_str = format!("{cell_normal:?}");
        assert!(cell_str.contains("bug"));
        assert!(cell_str.contains("backend"));
    }

    #[test]
    fn test_render_fuzzy_cell_applies_highlight_bg_when_selected() {
        let badge_bg = Color::Rgb(10, 50, 10);
        let base = Style::default().fg(Color::Green).bg(badge_bg);
        let ctx = &crate::ui::render_ctx::RenderCtx::for_tests();
        let cell = render_fuzzy_cell("OPEN", "", true, false, base, Alignment::Center, &ctx.theme);
        let cell_str = format!("{cell:?}");
        let highlight_bg = ctx.theme.highlight_bg;
        if let Color::Rgb(r, g, b) = highlight_bg {
            assert!(cell_str.contains(&format!("{r}, {g}, {b}")));
        }
    }

    #[test]
    fn test_render_fuzzy_cell_applies_highlight_bg_when_no_badge_bg() {
        let base = Style::default().fg(Color::White);
        let ctx = &crate::ui::render_ctx::RenderCtx::for_tests();
        let cell = render_fuzzy_cell(
            "Some title",
            "",
            true,
            false,
            base,
            Alignment::Left,
            &ctx.theme,
        );
        let cell_str = format!("{cell:?}");
        let highlight_bg = ctx.theme.highlight_bg;
        if let Color::Rgb(r, g, b) = highlight_bg {
            assert!(cell_str.contains(&format!("{r}, {g}, {b}")));
        }
    }

    #[test]
    fn test_format_comment_with_suggestions() {
        let body = "This is a comment\n```suggestion\nnew line content\n```\noutside suggestion";
        let file_path = "src/app.rs";
        let all_lines = vec![crate::app::DiffLine {
            content: "old line content".to_string(),
            line_type: crate::app::DiffLineType::Deletion,
            file_path: "src/app.rs".to_string(),
            old_line_num: Some(1),
            new_line_num: None,
            syntax_highlighted: None,
            changed_ranges: Vec::new(),
            fuzzy_indices: None,
        }];
        let prefix = "prefix";
        let prefix_style = Style::default();

        let ctx = &crate::ui::render_ctx::RenderCtx::for_tests();
        let formatted = format_comment_with_suggestions(
            ctx,
            body,
            &CommentAnchor {
                file_path,
                start_new: None,
                end_new: None,
                start_old: Some(1),
                end_old: Some(1),
            },
            &all_lines,
            prefix,
            prefix_style,
        );

        assert_eq!(formatted.len(), 6);
        assert_eq!(formatted[0].2[0].1, "This is a comment");
        let icons = ctx.icons;
        assert_eq!(formatted[1].2[0].1, icons.suggestion_start);
        assert_eq!(formatted[2].2[0].1, "│ - ");
        assert_eq!(formatted[2].2[1].1, "old line content");
        assert_eq!(formatted[3].2[0].1, "│ + ");
        assert_eq!(formatted[3].2[1].1, "new line content");
        assert_eq!(formatted[4].2[0].1, icons.suggestion_end);
        assert_eq!(formatted[5].2[0].1, "outside suggestion");
    }

    #[test]
    fn test_floor_char_boundary() {
        let s = "👕hello";
        assert_eq!(floor_char_boundary(s, 0), 0);
        assert_eq!(floor_char_boundary(s, 1), 0);
        assert_eq!(floor_char_boundary(s, 2), 0);
        assert_eq!(floor_char_boundary(s, 3), 0);
        assert_eq!(floor_char_boundary(s, 4), 4);
        assert_eq!(floor_char_boundary(s, 5), 5);
        assert_eq!(floor_char_boundary(s, 999), s.len());
    }

    /// Width of a laid-out row as the terminal draws it.
    fn row_width(prefix: &str, name: &str, padding: &str, stats_width: usize) -> usize {
        prefix.chars().count() + name.chars().count() + padding.chars().count() + stats_width
    }

    #[test]
    fn test_diff_tree_row_layout_fills_the_panel_width() {
        let (name, padding) = diff_tree_row_layout(40, "     ", "app.rs", 7);
        assert_eq!(name, "app.rs");
        assert_eq!(row_width("     ", &name, &padding, 7), 40);
    }

    #[test]
    fn test_diff_tree_row_layout_is_unmoved_by_the_reviewed_indicator() {
        // The two indicators differ in bytes (2 vs 4) but not in columns, so a
        // file must lay out identically before and after it is marked reviewed
        // — otherwise its +N -M stats jump sideways on every `m`.
        // Both prefixes are " " + a 2-column indent + a 2-column indicator:
        // 5 columns each, but 5 bytes vs 7.
        let pending = diff_tree_row_layout(40, "     ", "app.rs", 7);
        let reviewed = diff_tree_row_layout(40, "   \u{f4a7} ", "app.rs", 7);
        assert_eq!(pending.0.chars().count(), reviewed.0.chars().count());
        assert_eq!(pending, reviewed);
    }

    #[test]
    fn test_diff_tree_row_layout_multibyte_prefix_reaches_the_border() {
        // A directory row: the folder icon is three bytes wide and one column.
        let prefix = format!("  {} ", "\u{f07c}");
        let (name, padding) = diff_tree_row_layout(40, &prefix, "src", 0);
        assert_eq!(row_width(&prefix, &name, &padding, 0), 40);
    }

    #[test]
    fn test_diff_tree_row_layout_truncates_a_long_name() {
        let (name, padding) = diff_tree_row_layout(30, "   ", "a_very_long_file_name_indeed.rs", 8);
        assert!(name.ends_with("..."));
        assert!(row_width("   ", &name, &padding, 8) <= 30 + 3);
    }

    #[test]
    fn rename_label_names_where_a_file_came_from() {
        assert_eq!(
            rename_label("old/moved.txt", "docs/moved.txt", 40),
            "moved.txt ← old/"
        );
        assert_eq!(
            rename_label("moved.txt", "docs/moved.txt", 40),
            "moved.txt ← ./"
        );
        assert_eq!(rename_label("docs/a.rs", "docs/b.rs", 40), "a.rs → b.rs");
        assert_eq!(rename_label("old/a.rs", "docs/b.rs", 40), "old/a.rs → b.rs");
    }

    #[test]
    fn rename_label_trims_the_old_location_from_the_left_to_fit() {
        assert_eq!(
            rename_label("very/long/old/dir/moved.txt", "docs/moved.txt", 20),
            "moved.txt ← …ld/dir/"
        );
        assert_eq!(
            rename_label("very/long/old/a.rs", "docs/b.rs", 16),
            "…old/a.rs → b.rs"
        );
    }

    /// Rendered width of a span run, in cells.
    fn spans_width(spans: &[Span<'static>]) -> usize {
        spans.iter().map(|s| s.content.chars().count()).sum()
    }

    /// The gutter a side-by-side row with a line draws: marker, line number,
    /// separator. Kept here as the reference width an empty row must match.
    // 3 marker cells + a 4-wide number and its trailing space + separator and
    // its trailing space.
    const OCCUPIED_ROW_GUTTER_WIDTH: usize = 3 + 5 + 2;

    #[test]
    fn test_empty_side_gutter_matches_an_occupied_row() {
        let spans = empty_side_gutter_spans(
            "   ",
            Style::default(),
            Style::default(),
            Style::default(),
            4,
            None,
        );
        assert_eq!(
            spans_width(&spans),
            OCCUPIED_ROW_GUTTER_WIDTH,
            "a padding row must end its gutter where a numbered row does"
        );
        assert!(
            spans.iter().all(|s| s.style.bg.is_none()),
            "nothing here may paint a background of its own"
        );
    }

    #[test]
    fn test_empty_side_gutter_still_shows_a_selection() {
        // The reason the extra cell exists: a selected empty row needs
        // somewhere to show the highlight, or it reads as unselected.
        let spans = empty_side_gutter_spans(
            " ▐ ",
            Style::default(),
            Style::default(),
            Style::default(),
            4,
            Some(Color::Rgb(1, 2, 3)),
        );
        assert_eq!(spans_width(&spans), OCCUPIED_ROW_GUTTER_WIDTH + 1);
        assert_eq!(
            spans.last().map(|s| s.style.bg),
            Some(Some(Color::Rgb(1, 2, 3))),
            "the highlight colour must reach the appended cell"
        );
    }

    #[test]
    fn test_empty_side_gutter_keeps_its_styles_on_the_right_cells() {
        let marker = Style::default().fg(Color::Rgb(9, 9, 9));
        let num = Style::default().fg(Color::Rgb(8, 8, 8));
        let sep = Style::default().fg(Color::Rgb(7, 7, 7));
        let spans = empty_side_gutter_spans(" ❯ ", marker, num, sep, 4, None);

        assert_eq!(spans.len(), 3);
        assert_eq!(spans[0].content, " ❯ ");
        assert_eq!(spans[0].style, marker);
        assert_eq!(spans[1].style, num);
        assert_eq!(spans[2].content, "│ ");
        assert_eq!(spans[2].style, sep);
    }

    #[test]
    fn rendered_line_count_wraps_only_when_asked() {
        let lines = vec![
            Line::from("short line"),
            Line::from("abcdefghijklmnopqrst"),
            Line::from("other"),
        ];

        assert_eq!(rendered_line_count(&lines, 10, true), 4);
        assert_eq!(rendered_line_count(&lines, 10, false), 3);
    }

    #[test]
    fn rendered_line_count_counts_blank_lines_as_one_row() {
        let lines = vec![Line::from("a"), Line::from(""), Line::from("b")];

        assert_eq!(rendered_line_count(&lines, 10, true), 3);
    }

    #[test]
    fn progress_bar_handles_zero_total_without_panic() {
        let theme = Theme::default();
        let icons = Icons::ascii();
        let (text, color) = progress_bar(0, 0, &theme, &icons);
        assert!(text.contains("0%"));
        assert_eq!(color, theme.text_muted);
    }

    #[test]
    fn progress_bar_line_renders_segments_percentage_and_counts() {
        let theme = Theme::default();
        let icons = Icons::ascii();
        let line = progress_bar_line(3, 5, 8, true, None, &theme, &icons);
        let rendered: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(rendered.contains("60%"));
        assert!(rendered.contains("(3/5)"));
    }

    #[test]
    fn due_urgency_color_maps_severity() {
        use crate::domain::milestones::DueUrgency;
        let theme = Theme::default();
        assert_eq!(due_urgency_color(DueUrgency::Overdue(2), &theme), theme.red);
        assert_eq!(
            due_urgency_color(DueUrgency::DueToday, &theme),
            theme.yellow
        );
        assert_eq!(
            due_urgency_color(DueUrgency::DueSoon(4), &theme),
            theme.yellow
        );
        assert_eq!(
            due_urgency_color(DueUrgency::Upcoming(15), &theme),
            theme.blue
        );
        assert_eq!(
            due_urgency_color(DueUrgency::Closed, &theme),
            theme.text_muted
        );
        assert_eq!(
            due_urgency_color(DueUrgency::NoDueDate, &theme),
            theme.text_muted
        );
    }
}

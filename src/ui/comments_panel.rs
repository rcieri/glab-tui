use super::helpers::rendered_line_count;
use super::modal::clear_area;
use super::review_threads::{location, pluralize_reply, review_state_badge};
use crate::app::{App, OverlayKind};
use crate::comments_panel::{CommentsPanel, Compose, LoadState, PanelGeometry};
use crate::config::Theme;
use crate::domain::comments::is_settled;
use crate::domain::mr::DiscussionNote;
use crate::domain::review_threads::{ReviewThread, ThreadAnchor};
use crate::keymap::Action;
use crate::ui::compaction::{self, MIN_PREVIEW_COLUMNS};
use crate::ui::render_ctx::RenderCtx;
use crate::utils::format::{
    displayable, prefix_within, sanitize_untrusted, suffix_within, time_ago,
};
use crate::utils::markdown::render_markdown;
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph, Wrap},
};

/// Share of a splittable area the panel takes, on its right.
const PANEL_SHARE_PERCENT: u16 = 50;
/// Columns the panel keeps beside the inspector before it takes the whole
/// pane: a thread header with its path and the hint row's first keys.
const MIN_PANEL_COLUMNS: u16 = 48;
/// Rendered lines of a thread's first comment shown while it is not selected.
const COLLAPSED_BODY_LINES: usize = 3;
/// Columns before a comment's text: the thread glyph and a space.
const TEXT_INDENT: usize = 2;
/// Longest file path shown in a thread's header.
const MAX_PATH_CHARS: usize = 28;
const PROMPT: &str = "›";

/// The keys the panel's hint row and input row name, as the keymap binds them.
struct KeyLabels {
    thread: String,
    reply: String,
    editor: String,
    new_comment: String,
    resolve: String,
    diff: String,
    visibility: String,
    close: String,
}

impl KeyLabels {
    fn new(app: &App) -> Self {
        let keys = &app.config.keybindings;
        let first = |action: Action| {
            keys.bindings(action)
                .iter()
                .map(|key| key.trim())
                .find(|key| !key.is_empty())
                .unwrap_or_default()
                .to_string()
        };
        Self {
            thread: format!(
                "{}/{}",
                first(Action::CommentsNextThread),
                first(Action::CommentsPreviousThread)
            ),
            reply: first(Action::CommentsReply),
            editor: first(Action::CommentsReplyInEditor),
            new_comment: first(Action::CommentsNewComment),
            resolve: first(Action::CommentsToggleResolved),
            diff: first(Action::CommentsOpenDiff),
            visibility: first(Action::CommentsToggleResolvedVisible),
            close: first(Action::CommentsClose),
        }
    }
}

pub(crate) fn render_comments_panel(f: &mut Frame, ctx: &RenderCtx<'_>, app: &mut App) {
    if app.comments_panel().is_none() {
        return;
    }
    let Some(base) = app.detail_rect.or(app.content_rect) else {
        return;
    };
    let labels = KeyLabels::new(app);
    let area = panel_area(base);
    let Some(panel) = app.comments_panel_mut() else {
        return;
    };
    let geometry = draw(f, ctx, panel, &labels, area);
    panel.geometry = geometry;
    app.overlay_stack.push((OverlayKind::Comments, area));
}

/// What the panel gives up when `base`, the pane the inspector draws in, is
/// too narrow to share.
#[derive(Clone, Copy)]
enum PanelRule {
    TakeWholePane,
}

/// Where the panel goes inside `base`: its right share while it keeps
/// `MIN_PANEL_COLUMNS` and the inspector keeps `MIN_PREVIEW_COLUMNS`, else
/// all of `base`.
fn panel_area(base: Rect) -> Rect {
    let width = base.width * PANEL_SHARE_PERCENT / 100;
    let split = Rect::new(base.x + base.width - width, base.y, width, base.height);
    compaction::compact(
        split,
        &[PanelRule::TakeWholePane],
        |area| area.width >= MIN_PANEL_COLUMNS && base.width - area.width >= MIN_PREVIEW_COLUMNS,
        |_, PanelRule::TakeWholePane| base,
    )
}

fn draw(
    f: &mut Frame,
    ctx: &RenderCtx<'_>,
    panel: &mut CommentsPanel,
    labels: &KeyLabels,
    area: Rect,
) -> PanelGeometry {
    let theme = &ctx.theme;
    clear_area(f, ctx, area);
    let block = Block::default()
        .borders(Borders::LEFT | Borders::TOP)
        .border_style(Style::default().fg(theme.border_focused))
        .title(title_line(panel, theme))
        .style(Style::default().bg(theme.bg));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let [body_area, input_area, hints_area] = Layout::vertical([
        Constraint::Fill(1),
        Constraint::Length(2),
        Constraint::Length(1),
    ])
    .areas(inner);
    let body_area = Rect::new(
        body_area.x + 1,
        body_area.y,
        body_area.width.saturating_sub(1),
        body_area.height,
    );

    let geometry = draw_body(f, ctx, panel, labels, body_area);
    draw_input(f, ctx, panel, labels, input_area);
    f.render_widget(
        Paragraph::new(hint_line(panel, labels, theme)).style(Style::default().bg(theme.bg)),
        hints_area,
    );
    PanelGeometry { area, ..geometry }
}

fn title_line(panel: &CommentsPanel, theme: &Theme) -> Line<'static> {
    let title_style = Style::default()
        .fg(theme.border_focused)
        .add_modifier(Modifier::BOLD);
    let mut spans = vec![Span::styled(" Comments ", title_style)];
    if panel.load == LoadState::Loaded {
        let mut counts = format!(
            "{} · {} unresolved",
            panel.comment_count(),
            panel.unresolved_count()
        );
        if panel.hidden_count() > 0 {
            counts.push_str(&format!(" · {} hidden", panel.hidden_count()));
        }
        spans.push(Span::styled(
            format!("{counts} "),
            Style::default().fg(theme.text_muted),
        ));
    }
    Line::from(spans)
}

fn draw_body(
    f: &mut Frame,
    ctx: &RenderCtx<'_>,
    panel: &mut CommentsPanel,
    labels: &KeyLabels,
    area: Rect,
) -> PanelGeometry {
    let theme = &ctx.theme;
    let muted = Style::default().fg(theme.text_muted).bg(theme.bg);
    let message = match &panel.load {
        LoadState::Loading => Some((
            format!("{} Loading comments…", ctx.icons.label_loading),
            muted.add_modifier(Modifier::ITALIC),
        )),
        LoadState::Failed(error) => Some((
            format!("Failed to load comments: {}", sanitize_untrusted(error)),
            Style::default().fg(theme.red).bg(theme.bg),
        )),
        LoadState::Loaded if panel.visible_threads().next().is_none() => {
            let text = if panel.has_threads() {
                format!(
                    "No open threads. Press {} to show resolved ones.",
                    labels.visibility
                )
            } else {
                format!(
                    "No comments yet. Press {} to write the first one.",
                    labels.new_comment
                )
            };
            Some((text, muted.add_modifier(Modifier::ITALIC)))
        }
        LoadState::Loaded => None,
    };
    if let Some((text, style)) = message {
        f.render_widget(
            Paragraph::new(text).wrap(Wrap { trim: false }).style(style),
            area,
        );
        return PanelGeometry::default();
    }

    let width = area.width as usize;
    let selected = panel.selected_index();
    let blocks: Vec<Vec<Line<'static>>> = panel
        .visible_threads()
        .enumerate()
        .map(|(index, thread)| thread_lines(thread, index == selected, ctx, area.width))
        .collect();
    let mut spans: Vec<(usize, usize)> = Vec::with_capacity(blocks.len());
    let mut total_rows = 0;
    for block in &blocks {
        let rows = rendered_line_count(block, width, true);
        spans.push((total_rows, rows));
        total_rows += rows;
    }

    let height = area.height as usize;
    let shows_more_row = total_rows > height;
    let view_rows = if shows_more_row {
        height.saturating_sub(1)
    } else {
        height
    };
    if panel.follows_selection
        && let Some(&(start, rows)) = spans.get(selected)
    {
        if start < panel.scroll {
            panel.scroll = start;
        } else if start + rows > panel.scroll + view_rows {
            panel.scroll = start.min((start + rows).saturating_sub(view_rows));
        }
    }
    panel.scroll = panel.scroll.min(total_rows.saturating_sub(view_rows));
    panel.follows_selection = false;
    let scroll = panel.scroll;

    let lines: Vec<Line<'static>> = blocks.into_iter().flatten().collect();
    let body = Rect::new(area.x, area.y, area.width, view_rows as u16);
    f.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((u16::try_from(scroll).unwrap_or(u16::MAX), 0))
            .style(Style::default().bg(theme.bg)),
        body,
    );

    let hidden_below = spans
        .iter()
        .filter(|(start, _)| *start >= scroll + view_rows)
        .count();
    if shows_more_row && hidden_below > 0 {
        let more = Rect::new(area.x, area.y + view_rows as u16, area.width, 1);
        f.render_widget(
            Paragraph::new(format!("{} {hidden_below} more", ctx.icons.more_below)).style(muted),
            more,
        );
    }

    let rects = spans
        .iter()
        .enumerate()
        .filter_map(|(index, &(start, rows))| {
            let first = start.max(scroll);
            let last = (start + rows).min(scroll + view_rows);
            (first < last).then(|| {
                (
                    Rect::new(
                        area.x,
                        area.y + (first - scroll) as u16,
                        area.width,
                        (last - first) as u16,
                    ),
                    index,
                )
            })
        })
        .collect();
    PanelGeometry {
        area,
        threads: rects,
    }
}

fn draw_input(
    f: &mut Frame,
    ctx: &RenderCtx<'_>,
    panel: &CommentsPanel,
    labels: &KeyLabels,
    area: Rect,
) {
    let theme = &ctx.theme;
    let block = Block::default()
        .borders(Borders::TOP)
        .border_style(Style::default().fg(theme.border_focused))
        .style(Style::default().bg(theme.bg));
    let row = block.inner(area);
    f.render_widget(block, area);
    f.render_widget(
        Paragraph::new(input_line(panel, labels, ctx, row.width as usize))
            .style(Style::default().bg(theme.bg)),
        row,
    );
}

fn input_line(
    panel: &CommentsPanel,
    labels: &KeyLabels,
    ctx: &RenderCtx<'_>,
    width: usize,
) -> Line<'static> {
    let theme = &ctx.theme;
    let prompt = Span::styled(
        format!("{PROMPT} "),
        Style::default().fg(theme.border_focused),
    );
    let muted = Style::default().fg(theme.text_muted);
    match &panel.compose {
        Some(compose) => {
            let mut spans = vec![prompt];
            spans.extend(typed_spans(
                compose,
                ctx,
                width.saturating_sub(PROMPT.chars().count() + 1),
            ));
            if compose.sending {
                spans.push(Span::styled(" sending …", muted));
            } else if compose.buffer.value().is_empty() {
                spans.push(Span::styled(format!(" {} …", compose.prompt), muted));
            }
            Line::from(spans)
        }
        None => {
            let (placeholder, editor_hint) = match panel.selected_thread() {
                Some(thread) => (
                    format!(
                        "reply to @{} …",
                        sanitize_untrusted(&thread.root().author.username)
                    ),
                    true,
                ),
                None => (format!("{} new comment", labels.new_comment), false),
            };
            let mut spans = vec![prompt, Span::styled(placeholder, muted)];
            if editor_hint {
                spans.push(Span::styled(
                    format!(" {}", labels.editor),
                    Style::default().fg(theme.key_hint),
                ));
                spans.push(Span::styled(" $EDITOR", muted));
            }
            Line::from(spans)
        }
    }
}

/// The typed text with the cursor drawn in it, cut to the last `columns`
/// columns that end at the cursor so what is being typed stays visible.
fn typed_spans(compose: &Compose, ctx: &RenderCtx<'_>, columns: usize) -> Vec<Span<'static>> {
    let text_style = Style::default().fg(ctx.theme.text_normal);
    let (raw_head, raw_tail) = compose
        .buffer
        .value()
        .split_at(compose.buffer.cursor_byte_offset());
    let (head, tail) = (displayable(raw_head), displayable(raw_tail));
    let room = columns.saturating_sub(1);
    let head = suffix_within(&head, room);
    let tail = prefix_within(&tail, room.saturating_sub(Span::raw(head).width()));
    vec![
        Span::styled(head.to_string(), text_style),
        Span::styled(
            ctx.icons.input_cursor.clone(),
            Style::default().fg(ctx.theme.border_focused),
        ),
        Span::styled(tail.to_string(), text_style),
    ]
}

fn hint_line(panel: &CommentsPanel, labels: &KeyLabels, theme: &Theme) -> Line<'static> {
    let key = Style::default().fg(theme.key_hint);
    let text = Style::default().fg(theme.text_muted);
    let visibility = if panel.hides_resolved() {
        "show all"
    } else {
        "open only"
    };
    let hints = [
        (&labels.thread, "thread"),
        (&labels.reply, "reply"),
        (&labels.new_comment, "new"),
        (&labels.resolve, "resolve"),
        (&labels.diff, "diff"),
        (&labels.visibility, visibility),
        (&labels.close, "close"),
    ];
    let mut spans = Vec::new();
    for (name, label) in hints {
        spans.push(Span::styled(name.clone(), key));
        spans.push(Span::styled(format!(" {label}  "), text));
    }
    Line::from(spans)
}

fn thread_lines(
    thread: &ReviewThread,
    is_selected: bool,
    ctx: &RenderCtx<'_>,
    width: u16,
) -> Vec<Line<'static>> {
    let theme = &ctx.theme;
    let is_dimmed = is_settled(thread);
    let text_width = width.saturating_sub(TEXT_INDENT as u16).max(1);
    let mut lines = vec![note_header(
        thread.root(),
        Some(thread),
        thread_glyph(thread, ctx),
        theme,
    )];

    let root_body = render_markdown(&thread.root().body, theme, text_width);
    let collapsed = !is_selected && root_body.len() > COLLAPSED_BODY_LINES;
    let shown = if collapsed {
        COLLAPSED_BODY_LINES
    } else {
        root_body.len()
    };
    lines.extend(
        root_body
            .into_iter()
            .take(shown)
            .map(|line| indented(line, TEXT_INDENT)),
    );
    if collapsed {
        lines.push(muted_line(format!("{:TEXT_INDENT$}…", ""), theme));
    }

    if is_selected {
        for reply in thread.notes.iter().skip(1) {
            lines.push(note_header(
                reply,
                None,
                Span::raw(format!("{} ", ctx.icons.reply_branch)),
                theme,
            ));
            lines.extend(
                render_markdown(&reply.body, theme, text_width)
                    .into_iter()
                    .map(|line| indented(line, TEXT_INDENT)),
            );
        }
    } else if thread.reply_count() > 0 {
        lines.push(muted_line(
            format!(
                "{:TEXT_INDENT$}{} {} {}",
                "",
                ctx.icons.reply_branch,
                thread.reply_count(),
                pluralize_reply(thread.reply_count())
            ),
            theme,
        ));
    }
    lines.push(Line::default());

    if is_dimmed {
        for line in &mut lines {
            for span in &mut line.spans {
                span.style = span.style.fg(theme.text_muted);
            }
        }
    }
    if is_selected {
        for line in &mut lines {
            *line = std::mem::take(line).style(Style::default().bg(theme.highlight_bg));
        }
    }
    lines
}

fn thread_glyph(thread: &ReviewThread, ctx: &RenderCtx<'_>) -> Span<'static> {
    let theme = &ctx.theme;
    let (glyph, color) = if thread.is_unresolved() {
        (&ctx.icons.thread_unresolved, theme.yellow)
    } else if thread.is_resolvable() {
        (&ctx.icons.thread_resolved, theme.green)
    } else {
        (&ctx.icons.comment, theme.text_muted)
    };
    Span::styled(format!("{glyph} "), Style::default().fg(color))
}

/// `<marker> @author · age · where`. `thread` adds the anchor and, for a
/// review summary, its verdict to the root note's header.
fn note_header(
    note: &DiscussionNote,
    thread: Option<&ReviewThread>,
    marker: Span<'static>,
    theme: &Theme,
) -> Line<'static> {
    let muted = Style::default().fg(theme.text_muted);
    let mut spans = vec![
        marker,
        Span::styled(
            format!("@{}", sanitize_untrusted(&note.author.username)),
            Style::default().fg(theme.blue).add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!(" · {}", time_ago(&note.created_at)), muted),
    ];
    if let Some(thread) = thread {
        spans.push(Span::styled(
            format!(" · {}", anchor_label(&thread.anchor)),
            muted,
        ));
        spans.extend(review_state_badge(thread, theme));
    }
    Line::from(spans)
}

fn anchor_label(anchor: &ThreadAnchor) -> String {
    match anchor {
        ThreadAnchor::General => "general".to_string(),
        ThreadAnchor::InDiff { file_path, line } => short_location(file_path, *line),
        ThreadAnchor::Outdated { file_path, line } => {
            format!("outdated {}", short_location(file_path, *line))
        }
    }
}

/// `path:line`, the path cut from the left when it is long: its end is what
/// tells files apart.
fn short_location(file_path: &str, line: Option<u64>) -> String {
    let path = sanitize_untrusted(file_path);
    let count = path.chars().count();
    let path = if count > MAX_PATH_CHARS {
        let tail: String = path.chars().skip(count - (MAX_PATH_CHARS - 1)).collect();
        format!("…{tail}")
    } else {
        path.into_owned()
    };
    location(&path, line)
}

fn indented(line: Line<'static>, columns: usize) -> Line<'static> {
    let mut spans = vec![Span::raw(" ".repeat(columns))];
    spans.extend(line.spans);
    Line { spans, ..line }
}

fn muted_line(text: String, theme: &Theme) -> Line<'static> {
    Line::from(Span::styled(text, Style::default().fg(theme.text_muted)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Icons;
    use ratatui::{Terminal, backend::TestBackend};

    fn ascii_ctx() -> (Icons, Theme) {
        (Icons::ascii(), Theme::default())
    }

    fn panel(notes: &str) -> CommentsPanel {
        use crate::domain::comments::{CommentEntity, CommentTarget};
        let mut panel = CommentsPanel::new(CommentTarget {
            entity: CommentEntity::MergeRequest,
            project: "group/repo".to_string(),
            iid: 42,
        });
        let notes: Vec<DiscussionNote> = serde_json::from_str(notes).expect("notes parse");
        panel.apply_notes(&notes);
        panel
    }

    const NOTES: &str = r#"[
        {"id": 1, "body": "Renamed per review.", "author": {"username": "ana"},
         "created_at": "2026-01-01T00:00:00Z", "system": false, "discussion_id": "d1",
         "resolvable": true, "resolved": true,
         "position": {"new_path": "login.rs", "old_path": "login.rs", "new_line": 12}},
        {"id": 2, "body": "Can this fail open if the token is empty?",
         "author": {"username": "sam"},
         "created_at": "2026-01-02T00:00:00Z", "system": false, "discussion_id": "d2",
         "resolvable": true, "resolved": false,
         "position": {"new_path": "src/auth.rs", "old_path": "src/auth.rs", "new_line": 41}},
        {"id": 3, "body": "It cannot, the guard above returns early.",
         "author": {"username": "ana"},
         "created_at": "2026-01-03T00:00:00Z", "system": false, "discussion_id": "d2",
         "resolvable": true, "resolved": false,
         "position": {"new_path": "src/auth.rs", "old_path": "src/auth.rs", "new_line": 41}},
        {"id": 4, "body": "Please squash the fixup commits before merge.",
         "author": {"username": "li"},
         "created_at": "2026-01-04T00:00:00Z", "system": false, "discussion_id": "d3"}
    ]"#;

    fn screen(panel: &mut CommentsPanel, width: u16, height: u16) -> Vec<String> {
        let (icons, theme) = ascii_ctx();
        let ctx = RenderCtx {
            theme,
            icons: &icons,
            kind: crate::backend::BackendKind::GitLab,
        };
        let labels = KeyLabels::new(&App::default());
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|f| {
                draw(f, &ctx, panel, &labels, f.area());
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| buffer[(x, y)].symbol().to_string())
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect()
    }

    fn title(rows: &[String]) -> &str {
        rows[0].trim_matches(['┌', '─', ' '])
    }

    #[test]
    fn the_panel_splits_a_pane_wide_enough_for_both_halves_and_takes_a_narrower_one() {
        let shared = 2 * MIN_PANEL_COLUMNS;
        assert_eq!(
            panel_area(Rect::new(10, 2, shared, 30)),
            Rect::new(10 + MIN_PANEL_COLUMNS, 2, MIN_PANEL_COLUMNS, 30)
        );
        assert_eq!(
            panel_area(Rect::new(10, 2, shared - 1, 30)),
            Rect::new(10, 2, shared - 1, 30)
        );
    }

    #[test]
    fn open_threads_are_listed_before_resolved_ones_with_counts_in_the_title() {
        let mut panel = panel(NOTES);

        let rows = screen(&mut panel, 60, 24);

        assert_eq!(title(&rows), "Comments 4 · 1 unresolved");
        let headers: Vec<&str> = rows
            .iter()
            .skip(1)
            .map(|row| row.trim_start_matches(['│', ' ']))
            .filter(|row| row.contains(" @") && row.contains(" · "))
            .collect();
        let starts: Vec<&str> = headers
            .iter()
            .map(|row| row.split(" · ").next().unwrap_or_default())
            .collect();
        assert_eq!(
            starts,
            ["o @sam", "> @ana", "\" @li", "+ @ana"],
            "{rows:#?}"
        );
        assert!(headers[0].ends_with("src/auth.rs:41"), "{headers:?}");
        assert!(headers[2].ends_with("general"), "{headers:?}");
        assert!(headers[3].ends_with("login.rs:12"), "{headers:?}");
    }

    #[test]
    fn only_the_selected_thread_shows_its_replies() {
        let mut panel = panel(NOTES);

        let selected = screen(&mut panel, 60, 24).join("\n");
        assert!(selected.contains("It cannot, the guard above returns early."));

        panel.select(1);
        let moved = screen(&mut panel, 60, 24).join("\n");
        assert!(!moved.contains("It cannot, the guard above returns early."));
        assert!(moved.contains("> 1 reply"), "{moved}");
    }

    #[test]
    fn hiding_resolved_threads_drops_them_and_names_how_many() {
        let mut panel = panel(NOTES);
        panel.toggle_hide_resolved();

        let rows = screen(&mut panel, 60, 24);

        assert_eq!(title(&rows), "Comments 4 · 1 unresolved · 1 hidden");
        assert!(!rows.join("\n").contains("Renamed per review."));
    }

    #[test]
    fn a_short_panel_counts_the_threads_below_the_fold() {
        let mut panel = panel(NOTES);

        let rows = screen(&mut panel, 60, 12);

        assert!(
            rows.iter()
                .any(|row| row.trim_start_matches(['│', ' ']).starts_with("v 1 more")),
            "{rows:#?}"
        );
    }

    #[test]
    fn selecting_a_thread_below_the_fold_scrolls_it_into_view() {
        let mut panel = panel(NOTES);
        screen(&mut panel, 60, 12);

        panel.last();
        let rows = screen(&mut panel, 60, 12).join("\n");

        assert!(rows.contains("Renamed per review."), "{rows}");
    }

    #[test]
    fn a_long_typed_reply_keeps_the_cursor_end_in_view() {
        let (icons, theme) = ascii_ctx();
        let ctx = RenderCtx {
            theme,
            icons: &icons,
            kind: crate::backend::BackendKind::GitLab,
        };
        let mut panel = panel(NOTES);
        panel.begin_reply();
        if let Some(compose) = panel.compose.as_mut() {
            compose.buffer.set_value("a".repeat(40) + "END");
        }
        let labels = KeyLabels::new(&App::default());

        let text: String = input_line(&panel, &labels, &ctx, 20)
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();

        assert_eq!(text, format!("› {}END_", "a".repeat(14)));
    }

    #[test]
    fn a_stripped_control_before_the_cursor_keeps_the_cursor_between_characters() {
        let (icons, theme) = ascii_ctx();
        let ctx = RenderCtx {
            theme,
            icons: &icons,
            kind: crate::backend::BackendKind::GitLab,
        };
        let mut panel = panel(NOTES);
        panel.begin_reply();
        if let Some(compose) = panel.compose.as_mut() {
            compose.buffer.set_value("\u{85}€€".to_string());
            compose.buffer.move_cursor_left();
        }
        let labels = KeyLabels::new(&App::default());

        let text: String = input_line(&panel, &labels, &ctx, 20)
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();

        assert_eq!(text, "› €_€");
    }

    fn typed(value: &str, lefts: usize, columns: usize) -> (String, String) {
        let (icons, theme) = ascii_ctx();
        let ctx = RenderCtx {
            theme,
            icons: &icons,
            kind: crate::backend::BackendKind::GitLab,
        };
        let mut panel = panel(NOTES);
        panel.begin_reply();
        let compose = panel.compose.as_mut().expect("compose open");
        compose.buffer.set_value(value.to_string());
        for _ in 0..lefts {
            compose.buffer.move_cursor_left();
        }
        let spans = typed_spans(compose, &ctx, columns);
        (spans[0].content.to_string(), spans[2].content.to_string())
    }

    #[test]
    fn typing_wide_characters_keeps_the_row_within_its_columns() {
        let (head, tail) = typed(&"日".repeat(9), 0, 10);
        assert_eq!(head, "日".repeat(4));
        assert_eq!(tail, "");
    }

    #[test]
    fn a_cursor_inside_wide_text_bounds_the_tail_by_cells() {
        let (head, tail) = typed(&"日".repeat(9), 4, 13);
        assert_eq!(head, "日".repeat(5));
        assert_eq!(tail, "日");
    }
}

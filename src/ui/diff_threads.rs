//! The review threads of the diff view, drawn under their anchor lines: an
//! unresolved thread open, with its notes and the keys that act on it, a
//! resolved one collapsed to a single muted line.

use super::diff::{CommentAnchor, format_comment_with_suggestions};
use crate::app::DiffLine;
use crate::domain::mr::DiscussionNote;
use crate::domain::review_threads::{ResolutionState, ReviewThread};
use crate::keymap::{Action, Keymap};
use crate::ui::render_ctx::RenderCtx;
use crate::utils::format::{sanitize_untrusted, time_ago};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

const HINT_GAP: &str = "  ";
/// Cells before a thread's frame: the cursor column and the status glyph.
const GLYPH_INDENT: &str = "   ";

/// The keys a thread's hints name, as the keymap binds them.
pub(crate) struct ThreadKeys {
    resolve: String,
    reopen: String,
    reply: String,
    toggle: String,
}

impl ThreadKeys {
    pub(crate) fn new(keymap: &Keymap) -> Self {
        Self {
            resolve: keymap.display(Action::DiffResolveThread),
            reopen: keymap.display(Action::DiffReopenThread),
            reply: keymap.display(Action::DiffReplyThread),
            toggle: keymap.display(Action::DiffToggleThread),
        }
    }
}

/// One thread and how it is shown.
pub(crate) struct ThreadView<'a> {
    pub thread: &'a ReviewThread,
    pub expanded: bool,
    /// The thread the thread keys act on.
    pub focused: bool,
}

/// One screen row of a thread. Side by side, `glyph` fills the old side's
/// row and `body` the new side's.
pub(crate) struct ThreadRow {
    pub glyph: Line<'static>,
    pub body: Line<'static>,
    pub style: Style,
}

impl ThreadRow {
    /// The whole row as one line, for the unified layout.
    pub(crate) fn unified(&self) -> Line<'static> {
        let spans = self.glyph.spans.iter().chain(&self.body.spans).cloned();
        Line::from(spans.collect::<Vec<_>>()).style(self.style)
    }
}

pub(crate) fn thread_rows(
    ctx: &RenderCtx<'_>,
    view: &ThreadView<'_>,
    keys: &ThreadKeys,
    all_lines: &[DiffLine],
) -> Vec<ThreadRow> {
    let state = view.thread.resolution_state();
    let background = if view.focused {
        ctx.theme.highlight_bg
    } else {
        ctx.theme.comment_bg
    };
    let style = Style::default().bg(background);
    let (glyph, glyph_color) = match state {
        ResolutionState::Unresolved => (&ctx.icons.thread_unresolved, ctx.theme.yellow),
        ResolutionState::Resolved => (&ctx.icons.thread_resolved, ctx.theme.green),
        ResolutionState::NotResolvable => (&ctx.icons.comment_bubble, ctx.theme.blue),
    };
    let frame_color = match state {
        ResolutionState::Unresolved => ctx.theme.yellow,
        ResolutionState::Resolved => ctx.theme.text_muted,
        ResolutionState::NotResolvable => ctx.theme.blue,
    };
    let frame = Style::default().fg(frame_color);
    let muted = Style::default().fg(ctx.theme.text_muted);
    let author_style = Style::default()
        .fg(ctx.theme.blue)
        .add_modifier(Modifier::BOLD);

    let glyph_line = |text: Option<&str>| {
        Line::from(vec![
            Span::raw(GLYPH_INDENT),
            Span::styled(
                format!("{} ", text.unwrap_or_default()),
                Style::default().fg(glyph_color),
            ),
        ])
    };
    let row = |first: bool, body: Vec<Span<'static>>| ThreadRow {
        glyph: glyph_line(first.then_some(glyph.as_str())),
        body: Line::from(body),
        style,
    };

    let separator = format!(" {} ", ctx.icons.inline_separator);
    let frame_side = format!("{} ", ctx.icons.thread_frame_side);
    let frame_top = if view.expanded {
        format!("{} ", ctx.icons.thread_frame_top)
    } else {
        String::new()
    };
    let root = view.thread.root();
    let mut header = vec![
        Span::styled(frame_top, frame),
        Span::styled(format!("@{}", author_of(root)), author_style),
        Span::styled(format!("{separator}{}", time_ago(&root.created_at)), muted),
    ];
    match state {
        ResolutionState::Unresolved => header.push(Span::styled(
            format!("{separator}unresolved"),
            Style::default().fg(ctx.theme.yellow),
        )),
        ResolutionState::Resolved => header.push(Span::styled(
            format!("{separator}resolved"),
            Style::default().fg(ctx.theme.green),
        )),
        ResolutionState::NotResolvable => {}
    }

    if !view.expanded {
        let notes = view.thread.notes.len();
        header.push(Span::styled(
            format!(
                "{separator}{notes} note{}",
                if notes == 1 { "" } else { "s" }
            ),
            muted,
        ));
        header.extend(hint_spans(ctx, &hints(state, false, keys), separator));
        return vec![row(true, header)];
    }

    let mut rows = vec![row(true, header)];
    for (index, note) in view.thread.notes.iter().enumerate() {
        let author_prefix = if index == 0 {
            String::new()
        } else {
            format!(
                "@{}{separator}{}  ",
                author_of(note),
                time_ago(&note.created_at)
            )
        };
        let prefix = format!("{frame_side}{author_prefix}");
        for (line_index, (line_prefix, prefix_style, content)) in
            note_rows(ctx, note, all_lines, &prefix)
                .into_iter()
                .enumerate()
        {
            let line_prefix = if line_index == 0 {
                line_prefix
            } else {
                continuation_prefix(&frame_side, &line_prefix)
            };
            let mut spans = vec![Span::styled(line_prefix, prefix_style)];
            spans.extend(
                content
                    .into_iter()
                    .map(|(style, text)| Span::styled(text, style)),
            );
            rows.push(row(false, spans));
        }
    }
    let mut footer = vec![Span::styled(
        format!("{} ", ctx.icons.thread_frame_bottom),
        frame,
    )];
    footer.extend(hint_spans(ctx, &hints(state, true, keys), String::new()));
    rows.push(row(false, footer));
    rows
}

fn author_of(note: &DiscussionNote) -> String {
    sanitize_untrusted(&note.author.username).into_owned()
}

/// The rows of one note's body, each with the prefix to draw before it.
fn note_rows(
    ctx: &RenderCtx<'_>,
    note: &DiscussionNote,
    all_lines: &[DiffLine],
    prefix: &str,
) -> Vec<super::diff::CommentRow> {
    let (start_new, end_new, start_old, end_old, file_path) = match &note.position {
        Some(position) => {
            let (start_new, end_new, start_old, end_old) = position.get_line_range();
            let file_path = position
                .new_path
                .as_deref()
                .or(position.old_path.as_deref())
                .unwrap_or_default();
            (start_new, end_new, start_old, end_old, file_path)
        }
        None => (None, None, None, None, ""),
    };
    format_comment_with_suggestions(
        ctx,
        &note.body,
        &CommentAnchor {
            file_path,
            start_new,
            end_new,
            start_old,
            end_old,
        },
        all_lines,
        prefix,
        Style::default().fg(ctx.theme.text_muted),
    )
}

/// The prefix of a body row after the first: the frame's side, then blanks
/// as wide as the rest of the first row's prefix.
fn continuation_prefix(frame_side: &str, blank_prefix: &str) -> String {
    let rest: String = blank_prefix
        .chars()
        .skip(frame_side.chars().count())
        .collect();
    format!("{frame_side}{rest}")
}

/// What each key does on a thread in `state`, in display order.
fn hints(state: ResolutionState, expanded: bool, keys: &ThreadKeys) -> Vec<(&str, &'static str)> {
    let mut hints = Vec::new();
    match state {
        ResolutionState::Unresolved => hints.push((keys.resolve.as_str(), "resolve")),
        ResolutionState::Resolved => hints.push((keys.reopen.as_str(), "reopen")),
        ResolutionState::NotResolvable => {}
    }
    if expanded {
        hints.push((keys.reply.as_str(), "reply"));
    }
    hints.push((
        keys.toggle.as_str(),
        if expanded { "collapse" } else { "expand" },
    ));
    hints.retain(|(key, _)| !key.is_empty());
    hints
}

/// `key label` pairs, each preceded by `lead` then `HINT_GAP`.
fn hint_spans(
    ctx: &RenderCtx<'_>,
    hints: &[(&str, &'static str)],
    lead: String,
) -> Vec<Span<'static>> {
    let key_style = Style::default().fg(ctx.theme.key_hint);
    let label_style = Style::default().fg(ctx.theme.text_muted);
    let mut spans = Vec::new();
    for (index, (key, label)) in hints.iter().enumerate() {
        let gap = if index == 0 {
            lead.clone()
        } else {
            HINT_GAP.to_string()
        };
        spans.push(Span::styled(gap, label_style));
        spans.push(Span::styled(
            sanitize_untrusted(key).into_owned(),
            key_style,
        ));
        spans.push(Span::styled(format!(" {label}"), label_style));
    }
    spans
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Icons;
    use crate::domain::review_threads::group_threads;

    /// Two notes made just now, so both read "just now" whenever the test runs.
    fn thread(resolved: bool) -> ReviewThread {
        let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let notes = format!(
            r#"[
              {{"id":1,"body":"Can this fail open?","author":{{"username":"sam"}},
               "created_at":"{now}","system":false,"discussion_id":"d1",
               "resolved":{resolved},"resolvable":true,
               "position":{{"new_path":"a.rs","old_path":"a.rs","new_line":3}}}},
              {{"id":2,"body":"Fixed in 38.\nReturns EmptyToken now.","author":{{"username":"ana"}},
               "created_at":"{now}","system":false,"discussion_id":"d1",
               "resolved":{resolved},"resolvable":true,
               "position":{{"new_path":"a.rs","old_path":"a.rs","new_line":3}}}}
            ]"#
        );
        let notes: Vec<DiscussionNote> = serde_json::from_str(&notes).unwrap();
        group_threads(&notes, |_| true).remove(0)
    }

    fn render(thread: &ReviewThread, expanded: bool) -> Vec<String> {
        render_with(&RenderCtx::for_tests(), thread, expanded)
    }

    fn render_with(ctx: &RenderCtx<'_>, thread: &ReviewThread, expanded: bool) -> Vec<String> {
        let keys = ThreadKeys::new(&Keymap::default());
        let view = ThreadView {
            thread,
            expanded,
            focused: false,
        };
        thread_rows(ctx, &view, &keys, &[])
            .iter()
            .map(|row| {
                row.unified()
                    .spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect()
            })
            .collect()
    }

    #[test]
    fn an_unresolved_thread_is_open_with_its_notes_and_the_keys_that_act_on_it() {
        let glyph = RenderCtx::for_tests().icons.thread_unresolved.clone();

        assert_eq!(
            render(&thread(false), true),
            [
                format!("   {glyph} ┌ @sam · just now · unresolved"),
                "    │ Can this fail open?".to_string(),
                "    │ @ana · just now  Fixed in 38.".to_string(),
                "    │                  Returns EmptyToken now.".to_string(),
                "    └ x resolve  R reply  t collapse".to_string(),
            ]
        );
    }

    #[test]
    fn the_ascii_icon_set_draws_threads_in_ascii_only() {
        let icons = Icons::ascii();
        let ctx = RenderCtx {
            icons: &icons,
            ..RenderCtx::for_tests()
        };

        assert_eq!(
            render_with(&ctx, &thread(false), true),
            [
                "   o + @sam - just now - unresolved",
                "    | Can this fail open?",
                "    | @ana - just now  Fixed in 38.",
                "    |                  Returns EmptyToken now.",
                "    + x resolve  R reply  t collapse",
            ]
        );
        assert_eq!(
            render_with(&ctx, &thread(true), false),
            ["   * @sam - just now - resolved - 2 notes - u reopen  t expand"]
        );
    }

    #[test]
    fn a_resolved_thread_collapses_to_one_line_naming_how_to_reopen_it() {
        let glyph = RenderCtx::for_tests().icons.thread_resolved.clone();

        assert_eq!(
            render(&thread(true), false),
            [format!(
                "   {glyph} @sam · just now · resolved · 2 notes · u reopen  t expand"
            )]
        );
    }

    #[test]
    fn an_expanded_resolved_thread_offers_reopen_instead_of_resolve() {
        let rows = render(&thread(true), true);

        assert_eq!(
            rows.last().map(String::as_str),
            Some("    └ u reopen  R reply  t collapse")
        );
    }

    #[test]
    fn an_unbound_key_leaves_its_hint_out() {
        let ctx = RenderCtx::for_tests();
        let mut keymap = Keymap::default();
        keymap.set(Action::DiffResolveThread, &[]);
        let thread = thread(false);
        let view = ThreadView {
            thread: &thread,
            expanded: false,
            focused: false,
        };

        let rows = thread_rows(&ctx, &view, &ThreadKeys::new(&keymap), &[]);

        let row: String = rows[0]
            .unified()
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert!(row.ends_with("2 notes · t expand"), "{row}");
    }
}

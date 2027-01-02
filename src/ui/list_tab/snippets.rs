use std::borrow::Cow;

use fuzzy_matcher::FuzzyMatcher;
use ratatui::layout::Constraint;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::Cell;

use super::{CellContext, ColumnDef, Row, SortKey};
use crate::backend::BackendKind;
use crate::config::{Icons, Theme};
use crate::domain::snippets::{Snippet, SnippetVisibility};
use crate::ui::helpers::highlight_fuzzy_match;
use crate::utils::format::{compact_age, sanitize_untrusted};

impl Row for Snippet {
    type Key = String;

    fn key(&self) -> String {
        self.id.clone()
    }

    fn has_key(&self, key: &String) -> bool {
        self.id == *key
    }
}

/// The glyph of `visibility` and the theme color it is drawn in: open
/// snippets stand out, closed ones recede.
pub fn visibility_glyph<'a>(
    visibility: SnippetVisibility,
    icons: &'a Icons,
    theme: &Theme,
) -> (&'a str, Color) {
    match visibility {
        SnippetVisibility::Public => (&icons.snippet_public, theme.green),
        SnippetVisibility::Internal => (&icons.snippet_internal, theme.yellow),
        SnippetVisibility::Private => (&icons.snippet_private, theme.text_muted),
        SnippetVisibility::Secret => (&icons.snippet_secret, theme.text_muted),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnippetColumn {
    Id,
    Visibility,
    Title,
    Files,
    Updated,
}

impl SnippetColumn {
    /// A two line cell: `first`, then `second` (empty for no second line).
    fn two_lines(first: Line<'static>, second: Line<'static>, ctx: &CellContext) -> Cell<'static> {
        Cell::from(Text::from(vec![first, second])).style(ctx.row_style)
    }

    fn base_style(ctx: &CellContext) -> Style {
        if ctx.is_highlighted {
            ctx.row_style.add_modifier(Modifier::BOLD)
        } else {
            ctx.row_style
        }
    }

    fn title_line(row: &Snippet, ctx: &CellContext) -> Line<'static> {
        let base = Self::base_style(ctx);
        let title = sanitize_untrusted(&row.title);
        let query = ctx.query.trim();
        let indices = (!query.is_empty())
            .then(|| crate::app::FUZZY_MATCHER.fuzzy_indices(&title, query))
            .flatten();
        match indices {
            Some((_, indices)) => {
                let mut highlight = Style::default()
                    .fg(ctx.theme.yellow)
                    .add_modifier(Modifier::BOLD);
                if let Some(bg) = base.bg {
                    highlight = highlight.bg(bg);
                }
                Line::from(highlight_fuzzy_match(&title, &indices, base, highlight))
            }
            None => Line::from(Span::styled(title.into_owned(), base)),
        }
    }

    /// The muted second line of the Title cell. File names come from the
    /// host, so their extensions are untrusted.
    fn detail_line(row: &Snippet, ctx: &CellContext) -> Line<'static> {
        let detail = row.detail_line(chrono::Utc::now());
        Line::from(Span::styled(
            sanitize_untrusted(&detail).into_owned(),
            ctx.row_style.fg(ctx.theme.text_muted),
        ))
    }
}

impl ColumnDef for SnippetColumn {
    type Row = Snippet;
    type Extra<'a> = ();

    const ALL: &'static [Self] = &[
        Self::Id,
        Self::Visibility,
        Self::Title,
        Self::Files,
        Self::Updated,
    ];

    const ROW_HEIGHT: u16 = 2;

    fn label(self) -> &'static str {
        match self {
            Self::Id => "ID",
            Self::Visibility => "Visibility",
            Self::Title => "Title",
            Self::Files => "Files",
            Self::Updated => "Updated",
        }
    }

    fn is_default(self) -> bool {
        matches!(self, Self::Id | Self::Visibility | Self::Title)
    }

    fn width(self, _table_width: u16) -> Constraint {
        match self {
            Self::Id => Constraint::Length(9),
            Self::Visibility => Constraint::Length(10),
            Self::Title => Constraint::Fill(1),
            Self::Files => Constraint::Length(7),
            Self::Updated => Constraint::Length(9),
        }
    }

    fn text(self, row: &Snippet, _kind: BackendKind) -> Cow<'_, str> {
        match self {
            Self::Id => Cow::Owned(row.display_id()),
            Self::Visibility => Cow::Borrowed(row.visibility.label()),
            Self::Title => Cow::Borrowed(&row.title),
            Self::Files => Cow::Owned(row.file_count.to_string()),
            Self::Updated => Cow::Borrowed(&row.updated_at),
        }
    }

    fn cell(self, row: &Snippet, ctx: &CellContext) -> Cell<'static> {
        let base = Self::base_style(ctx);
        let empty = Line::default();
        match self {
            Self::Id => Self::two_lines(
                Line::from(Span::styled(row.display_id(), base.fg(ctx.theme.purple))),
                empty,
                ctx,
            ),
            Self::Visibility => {
                let (glyph, color) = visibility_glyph(row.visibility, ctx.icons, ctx.theme);
                Self::two_lines(
                    Line::from(Span::styled(glyph.to_string(), base.fg(color))),
                    empty,
                    ctx,
                )
            }
            Self::Title => {
                Self::two_lines(Self::title_line(row, ctx), Self::detail_line(row, ctx), ctx)
            }
            Self::Files => Self::two_lines(
                Line::from(Span::styled(row.file_count.to_string(), base)),
                empty,
                ctx,
            ),
            Self::Updated => Self::two_lines(
                Line::from(Span::styled(
                    compact_age(&row.updated_at, chrono::Utc::now()),
                    base,
                )),
                empty,
                ctx,
            ),
        }
    }

    fn sort_key(self, row: &Snippet, kind: BackendKind) -> SortKey {
        match self {
            Self::Files => SortKey::Number(row.file_count as u64),
            Self::Id | Self::Visibility | Self::Title | Self::Updated => {
                SortKey::Text(self.text(row, kind).into_owned())
            }
        }
    }

    fn searchable(self) -> bool {
        matches!(self, Self::Id | Self::Visibility | Self::Title)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::list_tab::{ListTab, ViewInputs};

    fn snippets(json: serde_json::Value) -> Vec<Snippet> {
        crate::domain::snippets::parse_gitlab_snippets(&json.to_string(), None)
            .expect("snippet fixture")
    }

    fn refresh(list: &mut ListTab<SnippetColumn>, query: &str) {
        list.refresh(ViewInputs {
            kind: BackendKind::GitLab,
            is_group: false,
            query,
            enabled_columns: None,
            column_order: None,
            column_filters: None,
            column_exclusions: None,
            sort: None,
        });
    }

    #[test]
    fn searching_matches_the_title_and_the_visibility() {
        let mut list: ListTab<SnippetColumn> = ListTab::default();
        list.set_items(snippets(serde_json::json!([
            {"id": 1, "title": "ci cache cleanup script", "visibility": "private", "files": []},
            {"id": 2, "title": "token map", "visibility": "public", "files": []}
        ])));

        refresh(&mut list, "cleanup");
        assert_eq!(
            list.view_rows().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            ["1"]
        );

        refresh(&mut list, "public");
        assert_eq!(
            list.view_rows().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            ["2"]
        );
    }

    #[test]
    fn only_id_visibility_and_title_show_by_default() {
        let defaults: Vec<&str> = SnippetColumn::ALL
            .iter()
            .filter(|column| column.is_default())
            .map(|column| column.label())
            .collect();

        assert_eq!(defaults, ["ID", "Visibility", "Title"]);
    }

    #[test]
    fn escape_sequences_in_file_names_never_reach_the_detail_line() {
        let rows = snippets(serde_json::json!([
            {"id": 1, "title": "t", "visibility": "public", "files": [{"path": "a.rs\u{1b}[31m"}]}
        ]));
        let theme = Theme::default();
        let icons = Icons::ascii();
        let ctx = CellContext {
            kind: BackendKind::GitLab,
            theme: &theme,
            icons: &icons,
            query: "",
            is_highlighted: false,
            row_style: Style::default(),
            extra: &(),
        };

        assert_eq!(
            SnippetColumn::detail_line(&rows[0], &ctx).to_string(),
            "1 file · rs"
        );
    }
}

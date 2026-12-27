use std::borrow::Cow;

use chrono::Utc;
use ratatui::layout::{Alignment, Constraint};
use ratatui::widgets::Cell;

use super::{CellContext, ColumnDef, Row, SortKey};
use crate::backend::BackendKind;
use crate::domain::ci_caches::{CiCache, format_bytes};
use crate::ui::helpers::render_fuzzy_cell;
use crate::utils::format::parse_rfc3339;

/// The leading characters of an RFC 3339 timestamp: its date.
const DATE_CHARS: usize = 10;

impl Row for CiCache {
    type Key = u64;

    fn key(&self) -> u64 {
        self.id
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheColumn {
    Key,
    Ref,
    Size,
    Used,
    Created,
}

impl ColumnDef for CacheColumn {
    type Row = CiCache;
    type Extra<'a> = ();

    const ALL: &'static [Self] = &[Self::Key, Self::Ref, Self::Size, Self::Used, Self::Created];

    fn label(self) -> &'static str {
        match self {
            Self::Key => "Key",
            Self::Ref => "Ref",
            Self::Size => "Size",
            Self::Used => "Used",
            Self::Created => "Created",
        }
    }

    fn is_default(self) -> bool {
        !matches!(self, Self::Created)
    }

    fn shows_age(self) -> bool {
        matches!(self, Self::Used)
    }

    fn width(self, _table_width: u16) -> Constraint {
        match self {
            Self::Key => Constraint::Fill(1),
            Self::Ref => Constraint::Length(24),
            Self::Size => Constraint::Length(10),
            Self::Used => Constraint::Length(8),
            Self::Created => Constraint::Length(12),
        }
    }

    fn text(self, row: &CiCache, _kind: BackendKind) -> Cow<'_, str> {
        match self {
            Self::Key => Cow::Borrowed(&row.key),
            Self::Ref => Cow::Borrowed(&row.ref_name),
            Self::Size => Cow::Owned(format_bytes(row.size_in_bytes)),
            Self::Used => Cow::Owned(row.idle_label(Utc::now())),
            Self::Created => {
                Cow::Borrowed(row.created_at.get(..DATE_CHARS).unwrap_or(&row.created_at))
            }
        }
    }

    fn cell(self, row: &CiCache, ctx: &CellContext) -> Cell<'static> {
        let style = match self {
            Self::Used if row.is_near_eviction(Utc::now()) => ctx.row_style.fg(ctx.theme.yellow),
            _ => ctx.row_style,
        };
        render_fuzzy_cell(
            &self.text(row, ctx.kind),
            ctx.query,
            ctx.is_highlighted,
            false,
            style,
            Alignment::Left,
            ctx.theme,
        )
    }

    /// Sizes sort by bytes and the Used column by how long the cache sat
    /// idle, so the order matches what the cells say instead of their text.
    fn sort_key(self, row: &CiCache, kind: BackendKind) -> SortKey {
        match self {
            Self::Size => SortKey::Number(row.size_in_bytes),
            Self::Used => SortKey::Number(
                row.idle_for(Utc::now())
                    .map_or(0, |idle| u64::try_from(idle.num_seconds()).unwrap_or(0)),
            ),
            Self::Created => SortKey::Number(
                parse_rfc3339(&row.created_at)
                    .map_or(0, |at| u64::try_from(at.timestamp()).unwrap_or(0)),
            ),
            Self::Key | Self::Ref => SortKey::Text(self.text(row, kind).into_owned()),
        }
    }

    fn searchable(self) -> bool {
        matches!(self, Self::Key | Self::Ref)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::ui::list_tab::{ListTab, ViewInputs};

    fn caches() -> ListTab<CacheColumn> {
        let mut list = ListTab::default();
        list.set_items(
            serde_json::from_value(serde_json::json!([
                {"id": 1, "key": "cargo-linux", "ref": "refs/heads/main", "sizeInBytes": 2000,
                 "createdAt": "2020-03-01T00:00:00Z", "lastAccessedAt": "2020-03-05T00:00:00Z"},
                {"id": 2, "key": "node-modules", "ref": "refs/pull/42/merge", "sizeInBytes": 9000,
                 "createdAt": "2020-01-01T00:00:00Z", "lastAccessedAt": "2020-01-05T00:00:00Z"},
                {"id": 3, "key": "pip", "ref": "refs/heads/main", "sizeInBytes": 500,
                 "createdAt": "2020-02-01T00:00:00Z", "lastAccessedAt": "2020-02-05T00:00:00Z"}
            ]))
            .expect("cache fixture"),
        );
        list
    }

    fn view(list: &mut ListTab<CacheColumn>, query: &str, sort: Option<(&str, bool)>) -> Vec<u64> {
        list.refresh(ViewInputs {
            kind: BackendKind::GitHub,
            is_group: false,
            query,
            enabled_columns: None,
            column_order: None,
            column_filters: None,
            column_exclusions: None,
            sort,
        });
        list.view_rows().map(|cache| cache.id).collect()
    }

    #[test]
    fn size_sorts_by_bytes_not_by_text() {
        let mut list = caches();
        assert_eq!(view(&mut list, "", Some(("Size", false))), [2, 1, 3]);
    }

    #[test]
    fn used_sorts_by_idle_time_with_the_longest_idle_last_when_ascending() {
        let mut list = caches();
        assert_eq!(view(&mut list, "", Some(("Used", true))), [1, 3, 2]);
    }

    #[test]
    fn created_sorts_by_creation_time() {
        let mut list = caches();
        assert_eq!(view(&mut list, "", Some(("Created", true))), [2, 3, 1]);
    }

    #[test]
    fn search_matches_the_key_and_the_ref_only() {
        let mut list = caches();
        assert_eq!(view(&mut list, "node", None), [2]);
        assert_eq!(view(&mut list, "pull/42", None), [2]);
        assert!(view(&mut list, "2020", None).is_empty());
    }

    #[test]
    fn a_column_filter_on_the_ref_keeps_only_that_ref() {
        let mut list = caches();
        let filters = std::collections::HashMap::from([(
            "Ref".to_string(),
            HashSet::from(["refs/heads/main".to_string()]),
        )]);
        list.refresh(ViewInputs {
            kind: BackendKind::GitHub,
            is_group: false,
            query: "",
            enabled_columns: None,
            column_order: None,
            column_filters: Some(&filters),
            column_exclusions: None,
            sort: Some(("Size", false)),
        });
        let ids: Vec<u64> = list.view_rows().map(|cache| cache.id).collect();
        assert_eq!(ids, [1, 3]);
    }

    #[test]
    fn the_created_cell_shows_the_date_only() {
        let list = caches();
        let first = &list.items()[0];
        assert_eq!(
            CacheColumn::Created.text(first, BackendKind::GitHub),
            "2020-03-01"
        );
        assert_eq!(CacheColumn::Size.text(first, BackendKind::GitHub), "2 KB");
    }

    #[test]
    fn created_is_the_one_column_hidden_by_default() {
        let defaults: Vec<&str> = CacheColumn::ALL
            .iter()
            .filter(|column| column.is_default())
            .map(|column| column.label())
            .collect();
        assert_eq!(defaults, ["Key", "Ref", "Size", "Used"]);
    }
}

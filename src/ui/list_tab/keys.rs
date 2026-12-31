//! The two tables of the Keys tab: the account's SSH keys and its GPG keys.
//! Both are shown by the one `Tab::Keys`, so their column labels share its
//! column picker and must not repeat across the two sets.

use std::borrow::Cow;

use chrono::Utc;
use ratatui::layout::{Alignment, Constraint};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Cell;

use super::{CellContext, ColumnDef, Row, SortKey};
use crate::backend::BackendKind;
use crate::domain::keys::abbreviate_ssh_fingerprint;
use crate::domain::keys::{GpgKey, GpgKeyStatus, KeyExpiry, SshKey, SshKeyUsage};
use crate::ui::helpers::render_fuzzy_cell;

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

impl Row for SshKey {
    type Key = (SshKeyUsage, u64);

    fn key(&self) -> Self::Key {
        self.row_key()
    }

    fn has_key(&self, key: &Self::Key) -> bool {
        self.usage == key.0 && self.id == key.1
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SshKeyColumn {
    Title,
    Type,
    Fingerprint,
    Usage,
    Expires,
}

impl ColumnDef for SshKeyColumn {
    type Row = SshKey;
    type Extra<'a> = ();

    const ALL: &'static [Self] = &[
        Self::Title,
        Self::Type,
        Self::Fingerprint,
        Self::Usage,
        Self::Expires,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Title => "Title",
            Self::Type => "Type",
            Self::Fingerprint => "Fingerprint",
            Self::Usage => "Usage",
            Self::Expires => "Expires",
        }
    }

    fn shows_age(self) -> bool {
        matches!(self, Self::Expires)
    }

    fn is_default(self) -> bool {
        true
    }

    fn width(self, _table_width: u16) -> Constraint {
        match self {
            Self::Title => Constraint::Length(20),
            Self::Type => Constraint::Length(10),
            Self::Fingerprint => Constraint::Length(24),
            Self::Usage => Constraint::Length(11),
            Self::Expires => Constraint::Fill(1),
        }
    }

    fn text(self, row: &SshKey, _kind: BackendKind) -> Cow<'_, str> {
        match self {
            Self::Title => Cow::Borrowed(&row.title),
            Self::Type => Cow::Borrowed(&row.key_type),
            Self::Fingerprint => Cow::Borrowed(&row.fingerprint),
            Self::Usage => Cow::Borrowed(row.usage.label()),
            Self::Expires => Cow::Owned(row.expiry(Utc::now()).label()),
        }
    }

    fn sort_key(self, row: &SshKey, kind: BackendKind) -> SortKey {
        match self {
            Self::Expires => SortKey::Number(
                row.expires_at
                    .map_or(u64::MAX, |at| u64::try_from(at.timestamp()).unwrap_or(0)),
            ),
            _ => SortKey::Text(self.text(row, kind).into_owned()),
        }
    }

    fn cell(self, row: &SshKey, ctx: &CellContext) -> Cell<'static> {
        match self {
            Self::Fingerprint => plain_cell(
                &abbreviate_ssh_fingerprint(&row.fingerprint),
                ctx.row_style,
                ctx,
            ),
            Self::Expires => {
                let expiry = row.expiry(Utc::now());
                let color = match expiry {
                    KeyExpiry::Never => ctx.theme.text_muted,
                    KeyExpiry::Expired => ctx.theme.red,
                    _ if expiry.is_soon() => ctx.theme.yellow,
                    _ => ctx.theme.text_normal,
                };
                plain_cell(&expiry.label(), ctx.row_style.fg(color), ctx)
            }
            Self::Title | Self::Type | Self::Usage => {
                plain_cell(&self.text(row, ctx.kind), ctx.row_style, ctx)
            }
        }
    }
}

impl Row for GpgKey {
    type Key = String;

    fn key(&self) -> String {
        self.id.clone()
    }

    fn has_key(&self, key: &String) -> bool {
        self.id == *key
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpgKeyColumn {
    KeyId,
    Email,
    Created,
    Status,
}

impl ColumnDef for GpgKeyColumn {
    type Row = GpgKey;
    type Extra<'a> = ();

    const ALL: &'static [Self] = &[Self::KeyId, Self::Email, Self::Created, Self::Status];

    fn label(self) -> &'static str {
        match self {
            Self::KeyId => "Key ID",
            Self::Email => "Email",
            Self::Created => "Created",
            Self::Status => "Status",
        }
    }

    fn is_default(self) -> bool {
        true
    }

    fn width(self, _table_width: u16) -> Constraint {
        match self {
            Self::KeyId => Constraint::Length(20),
            Self::Email => Constraint::Min(34),
            Self::Created => Constraint::Length(12),
            Self::Status => Constraint::Fill(1),
        }
    }

    fn text(self, row: &GpgKey, _kind: BackendKind) -> Cow<'_, str> {
        match self {
            Self::KeyId => Cow::Owned(row.display_id()),
            Self::Email => Cow::Owned(
                row.emails
                    .iter()
                    .map(|email| email.email.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
            Self::Created => Cow::Owned(
                row.created_at
                    .map(|at| at.format("%Y-%m").to_string())
                    .unwrap_or_default(),
            ),
            Self::Status => Cow::Borrowed(row.status.label()),
        }
    }

    fn sort_key(self, row: &GpgKey, kind: BackendKind) -> SortKey {
        match self {
            Self::Created => SortKey::Number(
                row.created_at
                    .map_or(0, |at| u64::try_from(at.timestamp()).unwrap_or(0)),
            ),
            _ => SortKey::Text(self.text(row, kind).into_owned()),
        }
    }

    fn cell(self, row: &GpgKey, ctx: &CellContext) -> Cell<'static> {
        match self {
            Self::Email => email_cell(row, ctx),
            Self::Status => {
                let color = match row.status {
                    GpgKeyStatus::Valid => ctx.theme.green,
                    GpgKeyStatus::Expired | GpgKeyStatus::Revoked => ctx.theme.red,
                };
                plain_cell(row.status.label(), ctx.row_style.fg(color), ctx)
            }
            Self::KeyId | Self::Created => {
                plain_cell(&self.text(row, ctx.kind), ctx.row_style, ctx)
            }
        }
    }
}

/// The first address, marked verified when the host says so, and how many
/// more the key carries.
fn email_cell(row: &GpgKey, ctx: &CellContext) -> Cell<'static> {
    let Some(first) = row.emails.first() else {
        return plain_cell("", ctx.row_style, ctx);
    };
    if ctx.query.trim().is_empty() {
        let mut spans = vec![Span::styled(
            crate::utils::format::sanitize_untrusted(&first.email).into_owned(),
            ctx.row_style,
        )];
        if first.is_verified == Some(true) {
            spans.push(Span::styled(
                format!(" {} verified", ctx.icons.status_success),
                ctx.row_style.fg(ctx.theme.green),
            ));
        }
        if row.emails.len() > 1 {
            spans.push(Span::styled(
                format!(" +{}", row.emails.len() - 1),
                ctx.row_style.fg(ctx.theme.text_muted),
            ));
        }
        Cell::from(Line::from(spans)).style(ctx.row_style)
    } else {
        plain_cell(&GpgKeyColumn::Email.text(row, ctx.kind), ctx.row_style, ctx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::keys::{parse_github_gpg_keys, parse_gitlab_ssh_keys};
    use crate::ui::list_tab::{ListTab, ViewInputs};

    const ED25519_LINE: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl rc@laptop";

    fn inputs(sort: Option<(&'static str, bool)>) -> ViewInputs<'static> {
        ViewInputs {
            kind: BackendKind::GitLab,
            is_group: false,
            query: "",
            enabled_columns: None,
            column_order: None,
            column_filters: None,
            column_exclusions: None,
            sort,
        }
    }

    #[test]
    fn ssh_keys_sort_by_expiry_with_keys_that_never_expire_last() {
        let json = serde_json::json!([
            {"id": 1, "title": "forever", "key": ED25519_LINE, "expires_at": null},
            {"id": 2, "title": "later", "key": ED25519_LINE, "expires_at": "2099-01-01T00:00:00Z"},
            {"id": 3, "title": "sooner", "key": ED25519_LINE, "expires_at": "2098-01-01T00:00:00Z"}
        ])
        .to_string();
        let mut list: ListTab<SshKeyColumn> = ListTab::default();
        list.set_items(parse_gitlab_ssh_keys(&json).unwrap());

        list.refresh(inputs(Some(("Expires", true))));

        let titles: Vec<&str> = list.view_rows().map(|key| key.title.as_str()).collect();
        assert_eq!(titles, ["sooner", "later", "forever"]);
    }

    #[test]
    fn gpg_email_column_text_lists_every_address() {
        let keys = parse_github_gpg_keys(
            r#"[{"id": 1, "key_id": "AB", "revoked": false, "emails": [
                {"email": "a@x.io", "verified": true}, {"email": "b@x.io", "verified": false}]}]"#,
            Utc::now(),
        )
        .unwrap();

        assert_eq!(
            GpgKeyColumn::Email.text(&keys[0], BackendKind::GitHub),
            "a@x.io, b@x.io"
        );
    }

    #[test]
    fn the_two_sections_share_no_column_label() {
        let ssh: Vec<&str> = SshKeyColumn::ALL.iter().map(|col| col.label()).collect();

        assert!(
            GpgKeyColumn::ALL
                .iter()
                .all(|col| !ssh.contains(&col.label()))
        );
    }

    #[test]
    fn a_filter_on_expires_rebuilds_when_the_expiry_text_changes() {
        let json = serde_json::json!([
            {"id": 1, "title": "old", "key": ED25519_LINE, "expires_at": "2020-01-01T00:00:00Z"}
        ])
        .to_string();
        let mut list: ListTab<SshKeyColumn> = ListTab::default();
        list.set_items(parse_gitlab_ssh_keys(&json).unwrap());
        let filters = std::collections::HashMap::from([(
            "Expires".to_string(),
            std::collections::HashSet::from(["expired".to_string()]),
        )]);

        list.refresh(ViewInputs {
            column_filters: Some(&filters),
            ..inputs(None)
        });

        assert_eq!(
            list.spec.as_ref().expect("built").ages,
            ["expired"],
            "the view is keyed on the Expires text, so it is rebuilt once a key expires"
        );
    }
}

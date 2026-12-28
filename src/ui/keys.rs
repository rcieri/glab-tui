//! Draws the Keys tab: the SSH keys table over the GPG keys table inside the
//! tab's block, a muted Local line comparing this machine's keys with the
//! account's, and the key hints. Only the active section shows a highlighted
//! row. See [`crate::keys_tab`].

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};

use crate::app::App;
use crate::domain::keys::{LocalNote, gpg_local_notes, ssh_local_notes};
use crate::keymap::Action;
use crate::keys_tab::KeysSection;
use crate::tab::Tab;
use crate::ui::list_tab::{ListTab, TableContext};
use crate::ui::render_ctx::RenderCtx;
use crate::utils::format::sanitize_untrusted;

const LOCAL_LINE_SEPARATOR: &str = " · ";

pub(crate) fn render_tab_keys(
    f: &mut Frame,
    ctx: &RenderCtx<'_>,
    app: &mut App,
    content_area: Rect,
    detail_rect: Rect,
    main_block: Block<'_>,
) {
    let theme = &ctx.theme;
    let icons = ctx.icons;
    let inner = main_block.inner(content_area);
    f.render_widget(main_block, content_area);

    let is_loading = app.tab_fetches.is_loading(Tab::Keys);
    let has_rows = !app.ssh_keys.items().is_empty() || !app.gpg_keys.items().is_empty();
    if is_loading && !has_rows {
        f.render_widget(
            Paragraph::new(format!("\n\n {} Loading keys...", icons.label_loading))
                .alignment(Alignment::Center)
                .style(Style::default().fg(theme.text_muted)),
            inner,
        );
        super::tabs::render_list_preview(f, ctx, app, detail_rect, None, &icons.label_details);
        return;
    }

    let (ssh_height, gpg_height) = section_heights(
        app.ssh_keys.view_rows().count(),
        app.gpg_keys.view_rows().count(),
        inner.height,
    );
    let [
        ssh_title,
        ssh_area,
        gpg_title,
        gpg_area,
        local_area,
        _,
        hint_area,
    ] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(ssh_height),
        Constraint::Length(1),
        Constraint::Length(gpg_height),
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(1),
    ])
    .areas(inner);

    let ssh_error = app.keys.ssh_error.clone();
    let gpg_error = app.keys.gpg_error.clone();
    let (ssh_note, gpg_note) = (
        empty_note(
            &app.ssh_keys,
            ssh_error.as_deref(),
            "No SSH keys on the account",
        ),
        empty_note(
            &app.gpg_keys,
            gpg_error.as_deref(),
            "No GPG keys on the account",
        ),
    );
    app.keys.ssh_rect = if ssh_note.is_none() {
        ssh_area
    } else {
        Rect::default()
    };
    app.keys.gpg_rect = if gpg_note.is_none() {
        gpg_area
    } else {
        Rect::default()
    };
    let section = app.keys.section;
    f.render_widget(section_title(ctx, app, KeysSection::Ssh), ssh_title);
    f.render_widget(section_title(ctx, app, KeysSection::Gpg), gpg_title);

    let query = app.search_query.clone();
    match ssh_note {
        Some(note) => f.render_widget(muted_note(ctx, &note, ssh_error.is_some()), ssh_area),
        None => app.ssh_keys.render(
            f,
            ssh_area,
            table_context(ctx, &query, section == KeysSection::Ssh),
        ),
    }
    match gpg_note {
        Some(note) => f.render_widget(muted_note(ctx, &note, gpg_error.is_some()), gpg_area),
        None => app.gpg_keys.render(
            f,
            gpg_area,
            table_context(ctx, &query, section == KeysSection::Gpg),
        ),
    }

    f.render_widget(local_line(ctx, app), local_area);
    f.render_widget(hint_line(ctx, app), hint_area);

    let doc = match section {
        KeysSection::Ssh => app
            .ssh_keys
            .cursor_row()
            .map(|key| crate::entity_editor::build_ssh_key_document(key, chrono::Utc::now())),
        KeysSection::Gpg => app
            .gpg_keys
            .cursor_row()
            .map(crate::entity_editor::build_gpg_key_document),
    };
    super::tabs::render_list_preview(f, ctx, app, detail_rect, doc, &icons.label_details);
}

/// Rows the SSH and GPG tables take: all they want when both fit. Otherwise
/// each keeps at least half of what the titles, Local line and hints leave,
/// and a table that needs less gives the rest to the other, which scrolls.
fn section_heights(ssh_rows: usize, gpg_rows: usize, pane_height: u16) -> (u16, u16) {
    const FIXED_ROWS: u16 = 4;
    const HEADER_ROWS: u16 = 1;
    const MIN_TABLE_HEIGHT: u16 = HEADER_ROWS + 1;
    let wanted = |rows: usize| {
        u16::try_from(rows.max(1))
            .unwrap_or(u16::MAX)
            .saturating_add(HEADER_ROWS)
    };
    let available = pane_height.saturating_sub(FIXED_ROWS);
    let (ssh_wanted, gpg_wanted) = (wanted(ssh_rows), wanted(gpg_rows));
    let ssh = ssh_wanted.min(available - gpg_wanted.min(available / 2));
    let gpg = gpg_wanted.min(available - ssh);
    (ssh.max(MIN_TABLE_HEIGHT), gpg.max(MIN_TABLE_HEIGHT))
}

/// A table without a frame, highlighting its cursor row only when `active`.
fn table_context<'a, R>(
    ctx: &'a RenderCtx<'_>,
    query: &'a str,
    active: bool,
) -> TableContext<'a, R> {
    TableContext {
        kind: ctx.kind,
        block: Block::default(),
        header_style: ctx.header_style(),
        highlight_style: if active {
            ctx.highlight_style()
        } else {
            Style::default()
        },
        theme: &ctx.theme,
        icons: ctx.icons,
        query,
        is_checked: None,
        show_cursor: true,
        extra: (),
    }
}

/// The section's name and row count, with its error when a failed refresh
/// kept the rows below it.
fn section_title(ctx: &RenderCtx<'_>, app: &App, section: KeysSection) -> Paragraph<'static> {
    let theme = &ctx.theme;
    let (count, error) = match section {
        KeysSection::Ssh => (app.ssh_keys.items().len(), app.keys.ssh_error.as_deref()),
        KeysSection::Gpg => (app.gpg_keys.items().len(), app.keys.gpg_error.as_deref()),
    };
    let title_color = if section == app.keys.section {
        theme.border_focused
    } else {
        theme.blue
    };
    let mut spans = vec![
        Span::styled(
            section.title(),
            Style::default()
                .fg(title_color)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!(" {count}"), Style::default().fg(theme.text_muted)),
    ];
    if count > 0
        && let Some(error) = error
    {
        spans.push(Span::styled(
            format!("  Could not list: {}", sanitize_untrusted(error)),
            Style::default().fg(theme.red),
        ));
    }
    Paragraph::new(Line::from(spans))
}

/// What replaces the table of a section without rows: its error, or that it
/// is empty.
fn empty_note<C: crate::ui::list_tab::ColumnDef>(
    list: &ListTab<C>,
    error: Option<&str>,
    empty: &str,
) -> Option<String> {
    list.items().is_empty().then(|| match error {
        Some(error) => format!("Could not list: {error}"),
        None => empty.to_string(),
    })
}

fn muted_note(ctx: &RenderCtx<'_>, note: &str, is_error: bool) -> Paragraph<'static> {
    let color = if is_error {
        ctx.theme.red
    } else {
        ctx.theme.text_muted
    };
    Paragraph::new(format!(" {}", sanitize_untrusted(note))).style(Style::default().fg(color))
}

fn local_line(ctx: &RenderCtx<'_>, app: &App) -> Paragraph<'static> {
    let theme = &ctx.theme;
    let muted = Style::default().fg(theme.text_muted);
    let mut notes: Vec<LocalNote> = Vec::new();
    notes.extend(ssh_local_notes(&app.keys.local_ssh, app.ssh_keys.items()));
    notes.extend(gpg_local_notes(&app.keys.local_gpg, app.gpg_keys.items()));
    if notes.is_empty() {
        return Paragraph::new(Span::styled(
            "Local: no keys in ~/.ssh or the GPG keyring",
            muted,
        ));
    }
    let mut spans = vec![Span::styled("Local: ", muted)];
    for (index, note) in notes.into_iter().enumerate() {
        if index > 0 {
            spans.push(Span::styled(LOCAL_LINE_SEPARATOR, muted));
        }
        let style = if note.is_missing {
            Style::default().fg(theme.yellow)
        } else {
            muted
        };
        spans.push(Span::styled(
            sanitize_untrusted(&note.text).into_owned(),
            style,
        ));
    }
    Paragraph::new(Line::from(spans))
}

fn hint_line(ctx: &RenderCtx<'_>, app: &App) -> Paragraph<'static> {
    let theme = &ctx.theme;
    let keybindings = &app.config.keybindings;
    let section_keys = format!(
        "{}/{}",
        keybindings.display(Action::KeysNextSection),
        keybindings.display(Action::KeysPreviousSection)
    );
    let hints = [
        (
            keybindings.display(Action::KeysAddFromFile),
            "add from file",
        ),
        (keybindings.display(Action::KeysAddFromClipboard), "paste"),
        (keybindings.display(Action::KeysDelete), "delete"),
        (
            keybindings.display(Action::KeysCopyFingerprint),
            "fingerprint",
        ),
        (section_keys, "section"),
        (keybindings.display(Action::ListOpen), "show key"),
    ];
    let mut spans = Vec::new();
    for (index, (keys, label)) in hints.into_iter().enumerate() {
        if index > 0 {
            spans.push(Span::raw("  "));
        }
        spans.push(Span::styled(keys, Style::default().fg(theme.blue)));
        spans.push(Span::styled(
            format!(" {label}"),
            Style::default().fg(theme.text_muted),
        ));
    }
    Paragraph::new(Line::from(spans))
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::*;
    use crate::domain::keys::{
        AccountKeys, LocalGpgKey, LocalSshKey, parse_github_gpg_keys, parse_gitlab_ssh_keys,
    };

    const KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIHzlhNEe/cI2qV2NKWnq5nIFBBz+8uVIw4vA1EFys22L work-laptop";

    fn rendered_rows(app: &mut App) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(150, 16)).unwrap();
        let icons = std::sync::Arc::clone(&app.icons);
        let ctx = &RenderCtx::new(app, &icons);
        terminal
            .draw(|f| {
                let area = f.area();
                render_tab_keys(
                    f,
                    ctx,
                    app,
                    Rect::new(0, 0, area.width, 14),
                    Rect::new(0, 14, area.width, 2),
                    Block::default(),
                );
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        buffer
            .content()
            .chunks(usize::from(buffer.area.width))
            .map(|row| row.iter().map(|cell| cell.symbol()).collect())
            .collect()
    }

    fn app_with_keys() -> App {
        let mut app = App::default();
        app.active_tab = Tab::Keys;
        let ssh = serde_json::json!([
            {"id": 1, "title": "\u{1b}[31mlaptop\u{1b}[0m", "key": KEY, "usage_type": "auth"}
        ])
        .to_string();
        let gpg = r#"[{"id": 301, "key_id": "3AA5C34371567BD2", "revoked": false,
            "emails": [{"email": "rc@example.com", "verified": true}], "created_at": "2024-03-01T00:00:00Z"}]"#;
        app.apply_account_keys(AccountKeys {
            identity: None,
            ssh: Ok(parse_gitlab_ssh_keys(&ssh).unwrap()),
            gpg: Ok(parse_github_gpg_keys(gpg, chrono::Utc::now()).unwrap()),
            local_ssh: vec![
                LocalSshKey::from_file(std::path::Path::new("/h/.ssh/id_ed25519.pub"), KEY)
                    .unwrap(),
            ],
            local_gpg: vec![LocalGpgKey {
                key_id: "FFFFFFFFFFFFFFFF".into(),
                fingerprint: "1234567890ABCDEF12340F0F0F0F0F0F0F0F".into(),
                emails: vec![],
            }],
        });
        app
    }

    #[tokio::test]
    async fn both_sections_the_local_line_and_the_hints_are_drawn() {
        let mut app = app_with_keys();

        let rows = rendered_rows(&mut app);

        let row_with = |needle: &str| {
            rows.iter()
                .find(|row| row.contains(needle))
                .unwrap_or_else(|| panic!("no row has {needle:?}: {rows:#?}"))
                .trim_end()
        };
        assert_eq!(row_with("SSH keys"), "SSH keys 1");
        assert_eq!(row_with("GPG keys"), "GPG keys 1");
        assert!(row_with("3AA5C34371567BD2").contains("rc@example.com"));
        assert_eq!(
            row_with("Local:"),
            "Local: id_ed25519.pub = laptop · gpg 12345678…0F0F missing"
        );
        assert_eq!(
            row_with("add from file"),
            "a add from file  A paste  d delete  y fingerprint  J/K section  Enter show key"
        );
    }

    #[tokio::test]
    async fn titles_from_the_server_lose_their_escape_sequences() {
        let mut app = app_with_keys();

        let rows = rendered_rows(&mut app);

        assert!(rows.iter().all(|row| !row.contains('\u{1b}')), "{rows:#?}");
        assert!(rows.iter().any(|row| row.contains("laptop")));
    }

    #[tokio::test]
    async fn hints_name_the_remapped_keys() {
        let mut app = app_with_keys();
        app.config
            .keybindings
            .set(Action::KeysAddFromFile, &["ctrl+o"]);

        let rows = rendered_rows(&mut app);

        assert!(
            rows.iter()
                .any(|row| row.trim_end().starts_with("ctrl+o add from file")),
            "{rows:#?}"
        );
    }

    #[tokio::test]
    async fn a_failed_refresh_keeps_the_rows_on_screen_beside_the_error() {
        let mut app = app_with_keys();
        app.keys.gpg_error = Some("HTTP 502".to_string());

        let rows = rendered_rows(&mut app);

        assert!(
            rows.iter()
                .any(|row| row.trim_end() == "GPG keys 1  Could not list: HTTP 502"),
            "{rows:#?}"
        );
        assert!(
            rows.iter().any(|row| row.contains("3AA5C34371567BD2")),
            "{rows:#?}"
        );
    }

    #[tokio::test]
    async fn a_section_without_rows_the_host_failed_to_list_shows_the_error_instead_of_a_table() {
        let mut app = app_with_keys();
        app.gpg_keys.set_items(Vec::new());
        app.keys.gpg_error = Some("HTTP 404".to_string());

        let rows = rendered_rows(&mut app);

        assert!(
            rows.iter()
                .any(|row| row.trim_end() == " Could not list: HTTP 404"),
            "{rows:#?}"
        );
    }

    #[tokio::test]
    async fn a_click_on_a_section_showing_its_error_selects_nothing() {
        let mut app = app_with_keys();
        app.gpg_keys.set_items(Vec::new());
        app.keys.gpg_error = Some("HTTP 404".to_string());
        rendered_rows(&mut app);
        // Below the SSH table come the GPG title line and its header row.
        let first_former_gpg_row = app.keys.ssh_rect.bottom() + 2;
        let column = app.keys.ssh_rect.x + 1;

        assert!(!app.click_keys_row(first_former_gpg_row, column));
        assert_eq!(app.keys.section, KeysSection::Ssh);
    }

    #[tokio::test]
    async fn two_long_lists_each_show_their_first_rows_with_the_titles_and_hints() {
        let mut app = app_with_keys();
        let ssh: Vec<_> = (1..=12)
            .map(|id| serde_json::json!({"id": id, "title": format!("key-{id}"), "key": KEY}))
            .collect();
        app.ssh_keys
            .set_items(parse_gitlab_ssh_keys(&serde_json::Value::from(ssh).to_string()).unwrap());
        let gpg: Vec<_> = (1..=12)
            .map(|id| {
                serde_json::json!({"id": id, "key_id": format!("{id:016X}"), "emails": [], "revoked": false})
            })
            .collect();
        app.gpg_keys.set_items(
            parse_github_gpg_keys(
                &serde_json::Value::from(gpg).to_string(),
                chrono::Utc::now(),
            )
            .unwrap(),
        );
        app.sync_list_views();

        let rows = rendered_rows(&mut app);

        for needle in [
            "SSH keys 12",
            "key-4",
            "GPG keys 12",
            "0000000000000004",
            "Local:",
            "add from file",
        ] {
            assert!(
                rows.iter().any(|row| row.contains(needle)),
                "{needle:?} missing: {rows:#?}"
            );
        }
    }

    #[test]
    fn each_table_gets_its_rows_until_both_no_longer_fit_and_then_they_share_the_pane() {
        assert_eq!(section_heights(3, 1, 14), (4, 2));
        assert_eq!(section_heights(12, 1, 14), (8, 2));
        assert_eq!(section_heights(12, 12, 14), (5, 5));
        assert_eq!(section_heights(12, 12, 15), (6, 5));
        assert_eq!(section_heights(1, 12, 14), (2, 8));
    }
}

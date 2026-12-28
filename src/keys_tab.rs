//! The Keys tab: the signed-in account's SSH and GPG keys on one screen, in
//! two sections.
//!
//! * The tab is account scoped. `Tab::listing_capability` takes no flag, so it
//!   is listed in every scope, and the header names `user@host`
//!   (`KeysTabState::identity`) where other tabs name the repository.
//! * `Event::KeysFetched` carries everything one refresh read
//!   (`GitlabClient::fetch_account_keys`) and `App::apply_account_keys` sets
//!   both lists, the local keys and the account. A section the host failed to
//!   list keeps its rows on screen with its error beside the section's title
//!   (in place of the table when it has no rows), and the tab counts as
//!   failed (`TabFetches::fail`), so it is retried on its backoff like any
//!   failed list. Rows are kept only within one scope:
//!   `reset_on_scope_change` calls `App::clear_account_keys`, because the
//!   next scope's client may sign in to another account, where `d` would
//!   delete whatever key carries the same id.
//!   `spawn_refresh_all_tabs` leaves the tab out, so nothing is read until it
//!   is opened.
//! * `KeysTabState::section` is the section the keys act on: the row cursor
//!   (`App::list_navigation_mut`), the preview, delete, copy and `a`. `J` and
//!   `K` flip it (`KeysSection::flip`).
//! * `a` offers `App::local_key_choices` in a selector (`SelectorPurpose::LocalKey`):
//!   `~/.ssh/*.pub` in the SSH section, the local keyring in the GPG one. The
//!   purpose carries the offered keys, since a refresh landing while the
//!   picker is open changes the labels, and the pick is checked against the
//!   lists as they are then (`App::on_server_as`). An
//!   SSH choice asks for its title next, prefilled from the key comment
//!   (`TextInputAction::KeyTitle`), a GPG one is added at once. `A` reads the
//!   clipboard (`Event::ClipboardKeyRead`) and takes whichever kind it holds.
//!   One read runs at a time, and an SSH key that arrives while a modal is
//!   open or another tab is shown is dropped, never put over what the user is
//!   typing.
//!   Both end in `GitlabClient::add_key`, which passes key material to the CLI
//!   by file path only.
//! * Delete is `Action::KeysDelete`, a destructive row, so its dialog
//!   (`ConfirmAction::DeleteKey`) always shows the key's most exact
//!   identifier under its own name (`KeyTarget::identity`): the fingerprint,
//!   else a GPG key's key ID.
//! * The Local line under the tables is `domain::keys::ssh_local_notes` and
//!   `gpg_local_notes`: what each local key is on the server, or that it is
//!   missing.
//!
//! Rendering is `ui::keys`, key handling `handlers::keys`. E2E tests:
//! `tests/e2e/keys.rs`.

use ratatui::layout::{Position, Rect};

use crate::app::App;
use crate::domain::keys::{
    AccountIdentity, AccountKeys, KeyTarget, LocalGpgKey, LocalSshKey, abbreviate_ssh_fingerprint,
};
use crate::tab::Tab;
use crate::tab_fetches::Kept;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum KeysSection {
    #[default]
    Ssh,
    Gpg,
}

impl KeysSection {
    pub fn flip(self) -> Self {
        match self {
            Self::Ssh => Self::Gpg,
            Self::Gpg => Self::Ssh,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Ssh => "SSH keys",
            Self::Gpg => "GPG keys",
        }
    }
}

#[derive(Debug, Default)]
pub struct KeysTabState {
    pub section: KeysSection,
    pub identity: Option<AccountIdentity>,
    pub local_ssh: Vec<LocalSshKey>,
    pub local_gpg: Vec<LocalGpgKey>,
    pub ssh_error: Option<String>,
    pub gpg_error: Option<String>,
    /// A clipboard read is in flight, so another `A` starts none.
    pub is_reading_clipboard: bool,
    /// Where the last draw put each section's table, header row first, for
    /// the mouse handler.
    pub ssh_rect: Rect,
    pub gpg_rect: Rect,
}

/// A key of this machine `a` offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalKeyChoice {
    /// The selector row.
    pub label: String,
    pub key: LocalKey,
    /// The title of the server key with the same fingerprint, when there is
    /// one: adding it again would fail.
    pub on_server_as: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalKey {
    Ssh(LocalSshKey),
    Gpg(LocalGpgKey),
}

impl App {
    pub fn apply_account_keys(&mut self, keys: AccountKeys) {
        self.keys.identity = keys.identity;
        self.keys.local_ssh = keys.local_ssh;
        self.keys.local_gpg = keys.local_gpg;
        let mut failure = None;
        match keys.ssh {
            Ok(listed) => {
                self.ssh_keys.set_items(listed);
                self.keys.ssh_error = None;
            }
            Err(error) => {
                let message = format!("Failed to fetch SSH keys: {error}");
                self.show_cli_error(message.clone());
                failure.get_or_insert(message);
                self.keys.ssh_error = Some(error);
            }
        }
        match keys.gpg {
            Ok(listed) => {
                self.gpg_keys.set_items(listed);
                self.keys.gpg_error = None;
            }
            Err(error) => {
                let message = format!("Failed to fetch GPG keys: {error}");
                self.show_cli_error(message.clone());
                failure.get_or_insert(message);
                self.keys.gpg_error = Some(error);
            }
        }
        match failure {
            None => self.tab_fetches.succeed(Tab::Keys),
            Some(_) if self.has_rows(Tab::Keys) => {
                self.tab_fetches.fail(Tab::Keys, Kept::Rows, self.last_tick);
            }
            Some(reason) => {
                self.tab_fetches
                    .fail(Tab::Keys, Kept::Nothing { reason }, self.last_tick);
            }
        }
        self.update_filter_selection();
    }

    /// Drops everything the previous client listed (see the module doc).
    pub(crate) fn clear_account_keys(&mut self) {
        self.ssh_keys.set_items(Vec::new());
        self.gpg_keys.set_items(Vec::new());
        self.keys = KeysTabState {
            section: self.keys.section,
            ..KeysTabState::default()
        };
    }

    /// Moves the cursor to the row of a Keys table drawn at `row`, `col`, and
    /// makes that table's section the active one. False when the click is
    /// on neither table.
    pub fn click_keys_row(&mut self, row: u16, col: u16) -> bool {
        let position = Position::new(col, row);
        for (section, rect) in [
            (KeysSection::Ssh, self.keys.ssh_rect),
            (KeysSection::Gpg, self.keys.gpg_rect),
        ] {
            if rect.contains(position) && row > rect.y {
                self.keys.section = section;
                self.click_active_table_row(usize::from(row - rect.y - 1));
                return true;
            }
        }
        false
    }

    /// The server key under the cursor of the active section.
    pub fn selected_key_target(&self) -> Option<KeyTarget> {
        match self.keys.section {
            KeysSection::Ssh => self
                .ssh_keys
                .cursor_row()
                .map(|key| KeyTarget::Ssh(Box::new(key.clone()))),
            KeysSection::Gpg => self
                .gpg_keys
                .cursor_row()
                .map(|key| KeyTarget::Gpg(Box::new(key.clone()))),
        }
    }

    pub fn local_key_choices(&self) -> Vec<LocalKeyChoice> {
        match self.keys.section {
            KeysSection::Ssh => self
                .keys
                .local_ssh
                .iter()
                .map(|key| self.local_key_choice(LocalKey::Ssh(key.clone())))
                .collect(),
            KeysSection::Gpg => self
                .keys
                .local_gpg
                .iter()
                .map(|key| self.local_key_choice(LocalKey::Gpg(key.clone())))
                .collect(),
        }
    }

    fn local_key_choice(&self, key: LocalKey) -> LocalKeyChoice {
        let on_server_as = self.on_server_as(&key);
        let label = match &key {
            LocalKey::Ssh(ssh) => format!(
                "{}  {}  {}{}",
                ssh.file_name,
                ssh.key_type,
                abbreviate_ssh_fingerprint(&ssh.fingerprint),
                on_server_as
                    .as_deref()
                    .map(|title| format!("  (on the server as {title})"))
                    .unwrap_or_default()
            ),
            LocalKey::Gpg(gpg) => format!(
                "{}  {}{}",
                gpg.key_id,
                gpg.emails.join(", "),
                if on_server_as.is_some() {
                    "  (on the server)"
                } else {
                    ""
                }
            ),
        };
        LocalKeyChoice {
            label,
            key,
            on_server_as,
        }
    }

    /// How the account lists `key` when it already has it, judged against
    /// the lists as they are now: an SSH key's title, a GPG key's key id.
    pub fn on_server_as(&self, key: &LocalKey) -> Option<String> {
        match key {
            LocalKey::Ssh(ssh) => ssh
                .on_server(self.ssh_keys.items())
                .map(|listed| listed.title.clone()),
            LocalKey::Gpg(gpg) => gpg
                .is_on_server(self.gpg_keys.items())
                .then(|| gpg.key_id.clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::TextInputAction;
    use crate::domain::keys::{
        KeyAddition, KeyMaterial, parse_github_gpg_keys, parse_gitlab_ssh_keys,
    };
    use crate::effect::Effects;
    use crossterm::event::{
        KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };

    const WORK_KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIHzlhNEe/cI2qV2NKWnq5nIFBBz+8uVIw4vA1EFys22L work-laptop";
    const NEW_KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIImL2q9YoKLUuF7pHajCMw+pLEL9ZPWqFwxWs0pDJNuq rc@example.com";

    fn account_keys() -> AccountKeys {
        let ssh = serde_json::json!([
            {"id": 1, "title": "work-laptop", "key": WORK_KEY},
            {"id": 2, "title": "other", "key": WORK_KEY.replace("IHzl", "IPv9")}
        ])
        .to_string();
        let gpg = r#"[{"id": 301, "key_id": "3AA5C34371567BD2", "emails": [], "revoked": false}]"#;
        AccountKeys {
            identity: Some(AccountIdentity {
                host: "gitlab.com".into(),
                user: "rc".into(),
            }),
            ssh: Ok(parse_gitlab_ssh_keys(&ssh).unwrap()),
            gpg: Ok(parse_github_gpg_keys(gpg, chrono::Utc::now()).unwrap()),
            local_ssh: vec![
                LocalSshKey::from_file(std::path::Path::new("/h/.ssh/id_work.pub"), WORK_KEY)
                    .unwrap(),
                LocalSshKey::from_file(std::path::Path::new("/h/.ssh/id_new.pub"), NEW_KEY)
                    .unwrap(),
            ],
            local_gpg: vec![LocalGpgKey {
                key_id: "3AA5C34371567BD2".into(),
                fingerprint: "AAAABBBBCCCCDDDDEEEE3AA5C34371567BD2".into(),
                emails: vec!["rc@example.com".into()],
            }],
        }
    }

    fn keys_app() -> App {
        let mut app = App::default();
        app.active_tab = Tab::Keys;
        app.apply_account_keys(account_keys());
        app
    }

    fn press(app: &mut App, key: char) {
        let modifiers = if key.is_uppercase() {
            KeyModifiers::SHIFT
        } else {
            KeyModifiers::NONE
        };
        crate::handlers::tabs::tests::dispatch(app, &KeyEvent::new(KeyCode::Char(key), modifiers));
    }

    #[tokio::test]
    async fn j_and_k_jump_between_the_sections_and_the_cursor_follows() {
        let mut app = keys_app();
        assert_eq!(app.keys.section, KeysSection::Ssh);

        press(&mut app, 'J');
        assert_eq!(app.keys.section, KeysSection::Gpg);
        press(&mut app, 'K');
        assert_eq!(app.keys.section, KeysSection::Ssh);
        press(&mut app, 'j');

        assert_eq!(app.ssh_keys.cursor_row().map(|key| key.id), Some(2));
        assert_eq!(
            app.gpg_keys.cursor_row().map(|key| key.id.as_str()),
            Some("301")
        );
    }

    #[tokio::test]
    async fn clicking_a_row_of_either_table_selects_it_and_its_section() {
        let mut app = keys_app();
        app.keys.ssh_rect = Rect::new(0, 3, 80, 3);
        app.keys.gpg_rect = Rect::new(0, 7, 80, 2);

        assert!(app.click_keys_row(5, 10));
        assert_eq!(app.ssh_keys.cursor_row().map(|key| key.id), Some(2));
        assert!(app.click_keys_row(8, 10));
        assert_eq!(app.keys.section, KeysSection::Gpg);
        assert!(!app.click_keys_row(6, 10));
        assert!(!app.click_keys_row(3, 10));
    }

    fn drawn_keys_app() -> App {
        let mut app = keys_app();
        app.content_rect = Some(Rect::new(0, 0, 80, 24));
        app.layout = Some(crate::ui::layout::LayoutPlan {
            detail_rect: Rect::new(80, 0, 40, 24),
            ..Default::default()
        });
        app.keys.ssh_rect = Rect::new(0, 3, 80, 3);
        app.keys.gpg_rect = Rect::new(0, 7, 80, 2);
        app
    }

    fn mouse(app: &mut App, kind: MouseEventKind, row: u16, column: u16) {
        let tx = app.tx.clone();
        let event = MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        };
        crate::handlers::mouse::handle_mouse_event(app, &event, &tx, &mut Effects::default());
    }

    #[tokio::test]
    async fn the_wheel_steps_the_active_section_and_scrolls_the_preview() {
        let mut app = drawn_keys_app();

        mouse(&mut app, MouseEventKind::ScrollDown, 4, 10);
        mouse(&mut app, MouseEventKind::ScrollDown, 10, 90);

        assert_eq!(app.ssh_keys.cursor_row().map(|key| key.id), Some(2));
        assert_eq!(app.detail_scroll, 1);
    }

    #[tokio::test]
    async fn a_left_click_on_a_gpg_row_selects_that_section() {
        let mut app = drawn_keys_app();

        mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 8, 10);

        assert_eq!(app.keys.section, KeysSection::Gpg);
    }

    #[tokio::test]
    async fn a_failed_section_keeps_its_rows_and_records_its_error() {
        let mut app = keys_app();
        let mut refresh = account_keys();
        refresh.ssh = Err("HTTP 403".to_string());

        app.apply_account_keys(refresh);

        assert_eq!(app.ssh_keys.items().len(), 2);
        assert_eq!(app.keys.ssh_error.as_deref(), Some("HTTP 403"));
        assert_eq!(app.keys.gpg_error, None);
        let longest_backoff = std::time::Duration::from_secs(15 * 60);
        assert!(
            app.tab_fetches.is_due(
                Tab::Keys,
                app.last_tick + longest_backoff,
                crate::tab_fetches::Trigger::Timer { elapsed: false }
            ),
            "a failed section is retried on the failed-tab backoff"
        );
    }

    #[tokio::test]
    async fn header_names_user_and_host_only_while_the_keys_tab_is_shown() {
        let mut app = keys_app();
        assert_eq!(app.header_context(), "rc@gitlab.com");

        app.active_tab = Tab::Issues;

        assert_eq!(app.header_context(), app.scope_label());
    }

    #[tokio::test]
    async fn local_choices_mark_the_keys_the_account_already_has() {
        let mut app = keys_app();

        let ssh: Vec<(String, Option<String>)> = app
            .local_key_choices()
            .into_iter()
            .map(|choice| (choice.label, choice.on_server_as))
            .collect();
        app.keys.section = KeysSection::Gpg;
        let gpg: Vec<Option<String>> = app
            .local_key_choices()
            .into_iter()
            .map(|choice| choice.on_server_as)
            .collect();

        assert_eq!(
            ssh,
            [
                (
                    "id_work.pub  ed25519  SHA256:Lh3yz…wvj0  (on the server as work-laptop)"
                        .to_string(),
                    Some("work-laptop".to_string())
                ),
                ("id_new.pub  ed25519  SHA256:4TRKA…AwN4".to_string(), None),
            ]
        );
        assert_eq!(gpg, [Some("3AA5C34371567BD2".to_string())]);
    }

    #[tokio::test]
    async fn a_key_the_account_gained_while_the_picker_was_open_is_refused() {
        let mut app = keys_app();
        press(&mut app, 'a');
        let mut refreshed = account_keys();
        let ssh = serde_json::json!([{"id": 3, "title": "added-elsewhere", "key": NEW_KEY}]);
        refreshed.ssh = Ok(parse_gitlab_ssh_keys(&ssh.to_string()).unwrap());
        app.apply_account_keys(refreshed);
        let tx = app.tx.clone();
        let mut fx = Effects::default();

        for code in [KeyCode::Down, KeyCode::Enter] {
            crate::handlers::overlays::selector::handle_key(
                &mut app,
                &crate::keybinding::KeyPress::from(KeyEvent::new(code, KeyModifiers::NONE)),
                &tx,
                &mut fx,
            );
        }

        assert!(app.text_input().is_none());
        assert_eq!(
            app.toast_notice().map(|notice| notice.text()),
            Some("That key is already on the account (added-elsewhere)")
        );
    }

    #[tokio::test]
    async fn a_filter_no_local_key_matches_offers_nothing_and_keeps_the_picker_open() {
        let mut app = keys_app();
        press(&mut app, 'a');
        app.selector_mut().expect("the picker opens").search_query = "zzz".to_string();
        let tx = app.tx.clone();

        crate::handlers::overlays::selector::handle_key(
            &mut app,
            &crate::keybinding::KeyPress::from(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            &tx,
            &mut Effects::default(),
        );

        let picker = app.selector().expect("the picker stays open");
        assert_eq!(picker.get_filtered_items(), Vec::<String>::new());
    }

    #[tokio::test]
    async fn pasted_ssh_key_asks_for_a_title_prefilled_from_its_comment() {
        let mut app = keys_app();
        let mut fx = Effects::default();
        let tx = app.tx.clone();

        crate::handlers::keys::apply_clipboard_key(
            &mut app,
            KeyMaterial::detect(NEW_KEY),
            &tx,
            &mut fx,
        );

        let input = app.text_input().expect("a title is asked for");
        assert_eq!(input.value(), "rc@example.com");
        assert!(matches!(
            &input.action,
            TextInputAction::KeyTitle(KeyAddition::Pasted { .. })
        ));
        assert!(fx.into_vec().is_empty());
    }

    #[tokio::test]
    async fn an_empty_title_is_asked_for_again_and_keeps_the_pasted_key() {
        let mut app = keys_app();
        let mut fx = Effects::default();
        let tx = app.tx.clone();
        let pasted = KeyAddition::Pasted {
            material: KeyMaterial::detect(NEW_KEY).unwrap(),
            title: String::new(),
        };
        app.open_text_input(crate::app::TextInput::new(
            " SSH key title ",
            "  ".to_string(),
            TextInputAction::KeyTitle(pasted.clone()),
        ));

        crate::handlers::overlays::text_input::handle_key(
            &mut app,
            &crate::keybinding::KeyPress::from(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            &tx,
            &mut fx,
        );

        let input = app.text_input().expect("the title is asked for again");
        assert!(matches!(&input.action, TextInputAction::KeyTitle(kept) if *kept == pasted));
        assert_eq!(
            app.toast_notice().map(|notice| notice.text()),
            Some("An SSH key needs a title")
        );
        assert!(fx.into_vec().is_empty());
    }

    #[tokio::test]
    async fn pasted_ssh_key_the_account_has_is_refused_without_asking_for_a_title() {
        let mut app = keys_app();
        let mut fx = Effects::default();
        let tx = app.tx.clone();

        crate::handlers::keys::apply_clipboard_key(
            &mut app,
            KeyMaterial::detect(WORK_KEY),
            &tx,
            &mut fx,
        );

        assert!(app.text_input().is_none());
        assert_eq!(
            app.toast_notice().map(|notice| notice.text()),
            Some("That key is already on the account (work-laptop)")
        );
    }

    #[tokio::test]
    async fn a_late_clipboard_key_keeps_the_title_being_typed() {
        let mut app = keys_app();
        let mut fx = Effects::default();
        let tx = app.tx.clone();
        let picked = KeyAddition::SshFile {
            path: "/h/.ssh/id_new.pub".into(),
            title: String::new(),
        };
        app.open_text_input(crate::app::TextInput::new(
            " SSH key title ",
            "typed".to_string(),
            TextInputAction::KeyTitle(picked.clone()),
        ));

        crate::handlers::keys::apply_clipboard_key(
            &mut app,
            KeyMaterial::detect(NEW_KEY),
            &tx,
            &mut fx,
        );

        let input = app.text_input().expect("the prompt stays open");
        assert_eq!(input.value(), "typed");
        assert!(matches!(&input.action, TextInputAction::KeyTitle(kept) if *kept == picked));
    }

    fn started_clipboard_reads(app: &mut App, presses: usize) -> usize {
        let mut fx = Effects::default();
        let tx = app.tx.clone();
        let paste = crate::keybinding::KeyPress::from(KeyEvent::new(
            KeyCode::Char('A'),
            KeyModifiers::SHIFT,
        ));
        for _ in 0..presses {
            assert!(crate::handlers::keys::handle_key(app, &paste, &tx, &mut fx));
        }
        fx.into_vec().len()
    }

    #[tokio::test]
    async fn a_second_paste_during_a_read_starts_no_second_read() {
        let mut app = keys_app();

        assert_eq!(started_clipboard_reads(&mut app, 2), 1);
    }

    #[tokio::test]
    async fn a_paste_reads_again_after_a_failed_read() {
        let mut app = keys_app();
        started_clipboard_reads(&mut app, 1);
        let tx = app.tx.clone();

        crate::handlers::keys::apply_clipboard_key(
            &mut app,
            Err("the clipboard is unavailable".to_string()),
            &tx,
            &mut Effects::default(),
        );

        assert_eq!(started_clipboard_reads(&mut app, 1), 1);
    }

    #[tokio::test]
    async fn a_paste_reads_again_after_a_scope_switch_dropped_the_last_read() {
        let mut app = keys_app();
        started_clipboard_reads(&mut app, 1);

        app.reset_on_scope_change();

        assert_eq!(started_clipboard_reads(&mut app, 1), 1);
    }

    #[tokio::test]
    async fn clipboard_that_is_no_public_key_raises_why() {
        let mut app = keys_app();
        let mut fx = Effects::default();
        let tx = app.tx.clone();

        crate::handlers::keys::apply_clipboard_key(
            &mut app,
            KeyMaterial::detect("-----BEGIN OPENSSH PRIVATE KEY-----"),
            &tx,
            &mut fx,
        );

        assert_eq!(
            app.toast_notice().map(|notice| notice.text()),
            Some(
                "Cannot add the clipboard key: the clipboard holds a private key, not a public one"
            )
        );
    }

    #[tokio::test]
    async fn delete_opens_a_destructive_dialog_for_the_highlighted_key() {
        let mut app = keys_app();

        press(&mut app, 'j');
        press(&mut app, 'd');

        let dialog = app.submit_dialog().expect("the delete asks first");
        assert!(dialog.action.is_destructive());
        assert!(matches!(
            &dialog.action,
            crate::app::ConfirmAction::DeleteKey(KeyTarget::Ssh(key)) if key.title == "other"
        ));
    }

    #[tokio::test]
    async fn copy_refuses_a_key_the_host_lists_without_a_fingerprint() {
        let mut app = keys_app();
        let copied = app.record_clipboard();

        press(&mut app, 'J');
        press(&mut app, 'y');

        assert_eq!(*copied.borrow(), None);
        assert_eq!(
            app.toast_notice().map(|notice| notice.text()),
            Some(
                "Failed to copy the fingerprint: the host lists none for GPG key 3AA5C34371567BD2"
            )
        );
    }

    #[tokio::test]
    async fn a_scope_switch_leaves_no_key_of_the_previous_account_to_delete() {
        let mut app = keys_app();

        app.reset_on_scope_change();
        app.apply_account_keys(AccountKeys {
            identity: Some(AccountIdentity {
                host: "github.com".into(),
                user: "octocat".into(),
            }),
            ssh: Err("HTTP 502".into()),
            gpg: Err("HTTP 502".into()),
            local_ssh: Vec::new(),
            local_gpg: Vec::new(),
        });

        assert_eq!(app.selected_key_target(), None);
        press(&mut app, 'J');
        assert_eq!(app.selected_key_target(), None);
    }
}

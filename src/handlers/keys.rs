//! Keys tab input: switching sections, the add flows and the delete.
//! Nothing here awaits: reads and CLI calls run in tasks that answer with
//! events (see [`crate::keys_tab`]).

use tokio::sync::mpsc::UnboundedSender;

use crate::app::{App, Selector, SelectorPurpose, TextInput, TextInputAction};
use crate::domain::keys::{KeyAddition, KeyMaterial, KeyTarget};
use crate::effect::Effects;
use crate::event::{CommandOutcome, Event};
use crate::keybinding::KeyPress;
use crate::keymap::Action;
use crate::keys_tab::{KeysSection, LocalKey};
use crate::tab::Tab;

const NO_LOCAL_SSH_KEYS: &str = "No public keys (*.pub) found in ~/.ssh";
const NO_LOCAL_GPG_KEYS: &str = "No local GPG keys found (gpg --list-keys)";
const NO_CLIENT: &str = "No backend client available to change the account's keys";

/// The Keys tab's own keys. `Action::KeysDelete` is destructive, so it
/// reaches [`delete_selected`] through `handlers::confirm`.
pub fn handle_key(
    app: &mut App,
    key_event: &KeyPress,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) -> bool {
    let keybindings = &app.config.keybindings;
    if keybindings.matches(Action::KeysNextSection, key_event)
        || keybindings.matches(Action::KeysPreviousSection, key_event)
    {
        app.keys.section = app.keys.section.flip();
        app.detail_scroll = 0;
    } else if keybindings.matches(Action::KeysAddFromFile, key_event) {
        offer_local_keys(app);
    } else if keybindings.matches(Action::KeysAddFromClipboard, key_event) {
        read_clipboard(app, tx, fx);
    } else {
        return false;
    }
    true
}

fn offer_local_keys(app: &mut App) {
    let choices = app.local_key_choices();
    let section = app.keys.section;
    if choices.is_empty() {
        app.show_error(
            match section {
                KeysSection::Ssh => NO_LOCAL_SSH_KEYS,
                KeysSection::Gpg => NO_LOCAL_GPG_KEYS,
            }
            .to_string(),
        );
        return;
    }
    let (labels, keys) = choices
        .into_iter()
        .map(|choice| (choice.label, choice.key))
        .unzip();
    app.open_selector(Selector {
        title: match section {
            KeysSection::Ssh => " Add SSH key from file ".to_string(),
            KeysSection::Gpg => " Add GPG key from keyring ".to_string(),
        },
        all_items: labels,
        selected_items: Default::default(),
        cursor_idx: 0,
        search_query: String::new(),
        is_filtering: false,
        is_loading: false,
        entity_iid: 0,
        entity_type: String::new(),
        purpose: SelectorPurpose::LocalKey { keys },
        multi_select: false,
        state: ratatui::widgets::ListState::default().with_selected(Some(0)),
        request: None,
    });
}

/// The selector's pick: an SSH key asks for its title first, a GPG key is
/// added at once. A key the account already has, by the lists as they are
/// now, is refused.
pub fn add_local_key(app: &mut App, key: LocalKey, tx: &UnboundedSender<Event>, fx: &mut Effects) {
    if let Some(listed_as) = app.on_server_as(&key) {
        app.show_error(format!("That key is already on the account ({listed_as})"));
        return;
    }
    match key {
        LocalKey::Ssh(key) => ask_for_title(
            app,
            key.suggested_title(),
            KeyAddition::SshFile {
                path: key.path,
                title: String::new(),
            },
        ),
        LocalKey::Gpg(key) => spawn_add(
            app,
            KeyAddition::LocalGpg {
                fingerprint: key.fingerprint,
            },
            tx,
            fx,
        ),
    }
}

fn ask_for_title(app: &mut App, suggested: String, addition: KeyAddition) {
    app.open_text_input(TextInput::new(
        " SSH key title ",
        suggested,
        TextInputAction::KeyTitle(addition),
    ));
}

/// The title the user confirmed for an SSH key.
pub fn submit_title(
    app: &mut App,
    addition: KeyAddition,
    title: &str,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) {
    let title = title.trim();
    if title.is_empty() {
        app.show_error("An SSH key needs a title".to_string());
        ask_for_title(app, String::new(), addition);
        return;
    }
    spawn_add(app, addition.with_title(title), tx, fx);
}

/// The read reports through the scoped sender of the moment `A` was pressed:
/// a result that arrives after a repository switch would otherwise add the
/// key to the next account.
fn read_clipboard(app: &mut App, tx: &UnboundedSender<Event>, fx: &mut Effects) {
    if std::mem::replace(&mut app.keys.is_reading_clipboard, true) {
        app.show_notice("Still reading the clipboard");
        return;
    }
    let tx = app.scoped_sender(tx.clone());
    fx.spawn(async move {
        let result = tokio::task::spawn_blocking(|| {
            arboard::Clipboard::new()
                .and_then(|mut clipboard| clipboard.get_text())
                .map_err(|error| format!("the clipboard is unavailable: {error}"))
        })
        .await
        .map_err(|error| error.to_string())
        .and_then(|text| text)
        .and_then(|text| KeyMaterial::detect(&text));
        let _ = tx.send(Event::ClipboardKeyRead(result));
    });
}

/// What the clipboard held when `A` was pressed.
pub fn apply_clipboard_key(
    app: &mut App,
    result: Result<KeyMaterial, String>,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) {
    app.keys.is_reading_clipboard = false;
    let material = match result {
        Ok(material) => material,
        Err(reason) => {
            app.show_error(format!("Cannot add the clipboard key: {reason}"));
            return;
        }
    };
    match &material {
        KeyMaterial::Ssh { public_key, .. } => {
            if let Some(listed) = app
                .ssh_keys
                .items()
                .iter()
                .find(|key| key.fingerprint == public_key.fingerprint)
            {
                app.show_error(format!(
                    "That key is already on the account ({})",
                    listed.title
                ));
                return;
            }
            if app.active_tab != Tab::Keys || app.has_modal() {
                return;
            }
            let suggested = if public_key.comment.is_empty() {
                "pasted-key".to_string()
            } else {
                public_key.comment.clone()
            };
            ask_for_title(
                app,
                suggested,
                KeyAddition::Pasted {
                    material,
                    title: String::new(),
                },
            );
        }
        KeyMaterial::Gpg { .. } => spawn_add(
            app,
            KeyAddition::Pasted {
                material,
                title: String::new(),
            },
            tx,
            fx,
        ),
    }
}

fn spawn_add(app: &mut App, addition: KeyAddition, tx: &UnboundedSender<Event>, fx: &mut Effects) {
    let Some(client) = app.gitlab_client.clone() else {
        app.show_error(NO_CLIENT.to_string());
        return;
    };
    let tx = tx.clone();
    let _ = tx.send(Event::CommandStarted(addition.describe()));
    fx.spawn(async move {
        let result = client.add_key(&addition).await;
        let _ = tx.send(Event::CommandCompleted(
            Tab::Keys,
            CommandOutcome::mutation(result),
        ));
    });
}

/// Opens the delete confirmation for the highlighted key.
pub fn confirm_delete(app: &mut App) {
    let Some(target) = app.selected_key_target() else {
        return;
    };
    app.open_submit_dialog(crate::app::SubmitDialog::build(
        crate::app::ConfirmAction::DeleteKey(target),
        app,
    ));
}

/// The confirmed delete.
pub fn delete_selected(
    app: &mut App,
    target: KeyTarget,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) {
    let Some(client) = app.gitlab_client.clone() else {
        app.show_error(NO_CLIENT.to_string());
        return;
    };
    let tx = tx.clone();
    let _ = tx.send(Event::CommandStarted(format!(
        "Deleting {} {}",
        target.kind_label(),
        target.name()
    )));
    fx.spawn(async move {
        let result = client.delete_key(&target).await;
        let _ = tx.send(Event::CommandCompleted(
            Tab::Keys,
            CommandOutcome::mutation(result),
        ));
    });
}

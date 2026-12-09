//! The Variables tab's keys and the create/edit overlay behind
//! `Modal::Variable`.
//!
//! * `n` opens an empty overlay. `Enter` or `e` on a row first reads the
//!   variable's current value in the background (`Event::VariableValueFetched`
//!   opens the overlay with it), except for a row whose value the host never
//!   returns, which opens at once with an empty value. The read is recorded
//!   in `App::pending_variable_edit` under a fresh `RequestTag`: a second
//!   press on the row whose read is awaited starts no second read, and
//!   `App::take_pending_variable_edit` drops a reply that is not the awaited
//!   read (an older read of any row, the same one included) or that lands
//!   once the row, the tab or the open overlay changed.
//! * Save sends the overlay's `VariableWrite` through `save_variable` and
//!   closes the overlay, so its value is overwritten even when the call
//!   fails: the error reaches the toast and the Terminal tab, never the
//!   value. The same goes for Cancel and `Esc`.
//! * Deleting is `Action::VariablesDelete`, a destructive row, so the key
//!   only opens the confirmation (`handlers::confirm`), which calls
//!   `spawn_delete`.
//! * `edit_blocker` and `delete_blocker` refuse what the CLI cannot do for
//!   one row, with the reason in a toast.

use tokio::sync::mpsc::UnboundedSender;

use crate::app::{App, PendingVariableEdit};
use crate::backend::Capabilities;
use crate::domain::variables::{self, Variable, Visibility};
use crate::effect::{EditPurpose, Effects, ForegroundJob};
use crate::event::{CommandOutcome, Event};
use crate::form::FormAction;
use crate::keybinding::KeyPress;
use crate::keymap::{Action, KeyContext};
use crate::secret::SecretText;
use crate::tab::Tab;
use crate::variable_form::VariableForm;

/// Keys on the Variables tab. Returns whether the key was taken.
pub fn handle_tab_key(
    app: &mut App,
    key_event: &KeyPress,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) -> bool {
    if app
        .config
        .keybindings
        .matches(Action::VariablesCreate, key_event)
    {
        let form = VariableForm::create(app.kind(), &app.scope);
        app.open_variable_form(form);
    } else if app
        .config
        .keybindings
        .matches(Action::VariablesEdit, key_event)
    {
        edit_selected(app, tx, fx);
    } else if app
        .config
        .keybindings
        .matches(Action::VariablesCopyKey, key_event)
    {
        match app.copy_selected_variable_key() {
            Ok(()) => app.show_notice("Copied the key name".to_string()),
            Err(error) => app.show_error(format!("Failed to copy the key name: {error}")),
        }
    } else {
        return false;
    }
    true
}

/// Why `variable` cannot be updated or deleted by name and environment in
/// this scope, if it cannot.
fn pick_blocker(app: &App, variable: &Variable) -> Option<String> {
    if app
        .capabilities()
        .contains(Capabilities::PICK_VARIABLE_ENVIRONMENT)
    {
        return None;
    }
    let is_ambiguous = variable.environment.is_some()
        || app
            .variables
            .items()
            .iter()
            .filter(|other| other.key == variable.key)
            .count()
            > 1;
    is_ambiguous.then(|| {
        format!(
            "{}: glab takes no --scope for a group variable, so edit it in GitLab's settings",
            variable.key
        )
    })
}

pub fn delete_blocker(app: &App, variable: &Variable) -> Option<String> {
    pick_blocker(app, variable)
}

fn edit_blocker(app: &App, variable: &Variable) -> Option<String> {
    if variable.visibility == Some(Visibility::Selected) {
        return Some(format!(
            "{} is shared with selected repositories, which gh cannot keep: edit it in \
             GitHub's settings",
            variable.key
        ));
    }
    pick_blocker(app, variable)
}

fn edit_selected(app: &mut App, tx: &UnboundedSender<Event>, fx: &mut Effects) {
    let Some(variable) = app.variables.cursor_row().cloned() else {
        return;
    };
    if let Some(reason) = edit_blocker(app, &variable) {
        app.show_error(reason);
        return;
    }
    if variable.is_write_only {
        open_edit_form(app, variable, Ok(SecretText::default()));
        return;
    }
    let Some(client) = app.gitlab_client.clone() else {
        return;
    };
    let id = variable.id();
    if app
        .pending_variable_edit
        .as_ref()
        .is_some_and(|pending| pending.variable == id)
    {
        return;
    }
    let request = app.next_request_tag();
    app.pending_variable_edit = Some(PendingVariableEdit {
        request,
        variable: id,
    });
    let scope = app.scope.clone();
    let tx = app.scoped_sender(tx.clone());
    fx.spawn(async move {
        let result = variables::fetch_variable_value(&client, &scope, &variable)
            .await
            .map_err(|e| e.to_string());
        let _ = tx.send(Event::VariableValueFetched {
            request,
            variable: Box::new(variable),
            result,
        });
    });
}

/// Opens the overlay on `variable` with the value the host returned, or
/// reports why there is none.
pub fn open_edit_form(app: &mut App, variable: Variable, value: Result<SecretText, String>) {
    match value {
        Ok(value) => {
            let form = VariableForm::edit(variable, &value, app.kind(), &app.scope);
            app.open_variable_form(form);
        }
        Err(error) => app.show_cli_error(format!("Failed to read {}: {error}", variable.key)),
    }
}

/// Deletes `variable` once its confirmation was accepted.
pub fn spawn_delete(
    app: &mut App,
    variable: Variable,
    tx: UnboundedSender<Event>,
    fx: &mut Effects,
) {
    let Some(client) = app.gitlab_client.clone() else {
        return;
    };
    let scope = app.scope.clone();
    let tx = app.scoped_sender(tx);
    fx.spawn(async move {
        let label = format!("{} {}", variable.kind.label(), variable.key);
        let outcome = variables::delete_variable(&client, &scope, &variable)
            .await
            .map(|()| CommandOutcome::Mutated)
            .map_err(|e| format!("Failed to delete {label}: {e}"));
        if outcome.is_ok() {
            let _ = tx.send(Event::Notice(format!("Deleted {label}")));
        }
        let _ = tx.send(Event::CommandCompleted(Tab::Variables, outcome));
    });
}

/// Keys while the overlay is open.
pub fn handle_key(
    app: &mut App,
    key_event: &KeyPress,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) {
    let resolved = app
        .config
        .keybindings
        .resolve(KeyContext::Dialog, key_event);
    let Some(overlay) = app.variable_form_mut() else {
        return;
    };
    let action = overlay.handle_form_action(|form| {
        if form.is_editing() {
            form.handle_key(key_event)
        } else {
            match resolved {
                Some(action) => form.handle_action(action),
                None => form.handle_unbound_key(key_event),
            }
        }
    });
    apply_form_action(app, action, tx, fx);
}

/// Clicks on the open overlay's rows and buttons.
pub fn click(app: &mut App, row: u16, col: u16, tx: &UnboundedSender<Event>, fx: &mut Effects) {
    let Some(overlay) = app.variable_form_mut() else {
        return;
    };
    let action = overlay.handle_form_action(|form| form.click_at(col, row));
    apply_form_action(app, action, tx, fx);
}

fn apply_form_action(
    app: &mut App,
    action: FormAction,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) {
    match action {
        FormAction::None => {}
        FormAction::Cancel => {
            app.pop_variable_form();
        }
        FormAction::OpenEditor { path, text } => {
            let is_value = app
                .variable_form()
                .is_some_and(|overlay| overlay.value_path() == Some(path));
            if is_value {
                fx.suspend(ForegroundJob::Edit {
                    text,
                    file_suffix: ".txt".to_string(),
                    purpose: EditPurpose::VariableValue,
                });
            }
        }
        FormAction::Activate(button) if button == VariableForm::SAVE_BUTTON_INDEX => {
            submit(app, tx, fx);
        }
        FormAction::Activate(_) => {
            app.pop_variable_form();
        }
    }
}

fn submit(app: &mut App, tx: &UnboundedSender<Event>, fx: &mut Effects) {
    let Some(overlay) = app.variable_form() else {
        return;
    };
    let write = match overlay.to_write() {
        Ok(write) => write,
        Err(reason) => {
            app.show_error(reason);
            return;
        }
    };
    let Some(client) = app.gitlab_client.clone() else {
        app.show_error("No forge client yet: wait for the repository to load".to_string());
        return;
    };
    app.pop_variable_form();
    let scope = app.scope.clone();
    let tx = app.scoped_sender(tx.clone());
    fx.spawn(async move {
        let label = format!("{} {}", write.variable.kind.label(), write.variable.key);
        let outcome = variables::save_variable(&client, &scope, &write)
            .await
            .map(|()| CommandOutcome::Mutated)
            .map_err(|e| format!("Failed to save {label}: {e}"));
        if outcome.is_ok() {
            let _ = tx.send(Event::Notice(format!("Saved {label}")));
        }
        let _ = tx.send(Event::CommandCompleted(Tab::Variables, outcome));
    });
}

/// Puts the text `$EDITOR` saved into the value input, then overwrites it.
pub fn apply_editor_text(app: &mut App, mut text: String) {
    if let Some(overlay) = app.variable_form_mut() {
        overlay.set_value(&text);
    }
    crate::secret::wipe(&mut text);
}

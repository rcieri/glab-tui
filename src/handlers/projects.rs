//! Projects tab keys. The board cursor and its keys are described in
//! [`crate::project_board`].
//!
//! * `m` and `f` build a `ConfirmAction::EditProjectField` dialog for the
//!   highlighted card: `m` for the `Status` field, `f` through a picker over
//!   the fields `ProjectBoard::editable_fields` offers. Its Submit runs
//!   `gh project item-edit` by node id and refetches the board.
//! * `p` opens a loading picker over the owner's projects at once, tagged
//!   with a request (see the field-value `Selector`'s own routing in
//!   AGENTS.md); `Event::ProjectListFetched` fills it in place, and a reply
//!   for a tag the picker no longer holds is dropped. Picking one
//!   (`App::pick_project`) refetches the tab.
//! * Card movement keys only act in the board view. In the table view the
//!   list's own handling takes them.

use tokio::sync::mpsc::UnboundedSender;

use crate::app::{App, ConfirmAction, Selector, SubmitDialog};
use crate::backend::WebTarget;
use crate::effect::Effects;
use crate::event::{CommandOutcome, Event};
use crate::keybinding::KeyPress;
use crate::keymap::Action;
use crate::project_board::ProjectView;
use crate::tab::Tab;

const NO_CARD: &str = "No card is selected";
const NO_STATUS_FIELD: &str = "This project has no Status field to move cards by";
const NO_EDITABLE_FIELD: &str = "This project has no field gh can edit";
const NO_PAGE: &str = "A draft card has no page to open";

pub fn handle_tab_key(
    app: &mut App,
    key_event: &KeyPress,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) -> bool {
    let keys = &app.config.keybindings;
    if keys.matches(Action::ProjectsMoveCard, key_event) {
        open_move_dialog(app);
    } else if keys.matches(Action::ProjectsEditField, key_event) {
        open_field_picker(app);
    } else if keys.matches(Action::ProjectsFlipView, key_event) {
        app.flip_project_view();
    } else if keys.matches(Action::ProjectsPickProject, key_event) {
        spawn_project_list(app, tx, fx);
    } else if keys.matches(Action::ProjectsOpenInBrowser, key_event) {
        open_in_browser(app, tx, fx);
    } else if app.projects.view == ProjectView::Board && !app.details_zoomed {
        return handle_board_key(app, key_event);
    } else {
        return false;
    }
    true
}

fn handle_board_key(app: &mut App, key_event: &KeyPress) -> bool {
    let keys = &app.config.keybindings;
    let columns = app.project_columns();
    if keys.matches(Action::ListNextRow, key_event) {
        app.projects.step_card(&columns, 1);
    } else if keys.matches(Action::ListPreviousRow, key_event) {
        app.projects.step_card(&columns, -1);
    } else if keys.matches(Action::ListFirstRow, key_event) {
        app.projects.first_card(&columns);
    } else if keys.matches(Action::ListLastRow, key_event) {
        app.projects.last_card(&columns);
    } else if keys.matches(Action::ProjectsNextColumn, key_event) {
        app.projects.step_column(&columns, 1);
    } else if keys.matches(Action::ProjectsPreviousColumn, key_event) {
        app.projects.step_column(&columns, -1);
    } else {
        return false;
    }
    app.detail_scroll = 0;
    true
}

fn open_move_dialog(app: &mut App) {
    let Some(board) = &app.projects.board else {
        return;
    };
    let Some(item) = app.selected_project_item() else {
        app.show_error(NO_CARD.to_string());
        return;
    };
    let edit = board
        .status_field()
        .and_then(|status| Some((status, board.editor(status)?)))
        .map(|(status, editor)| board.field_edit(item, status, editor));
    match edit {
        Some(edit) => open_dialog(app, edit),
        None => app.show_error(NO_STATUS_FIELD.to_string()),
    }
}

fn open_field_picker(app: &mut App) {
    let Some(board) = &app.projects.board else {
        return;
    };
    let Some(item_id) = app.selected_project_item().map(|item| item.id.clone()) else {
        app.show_error(NO_CARD.to_string());
        return;
    };
    let names: Vec<String> = board
        .editable_fields()
        .iter()
        .map(|(field, _)| field.name.clone())
        .collect();
    if names.is_empty() {
        app.show_error(NO_EDITABLE_FIELD.to_string());
        return;
    }
    app.open_selector(Selector::project_field_picker(names, item_id));
}

/// The dialog for the field the picker named, on the card its picker opened
/// for. A refresh that dropped that card while the picker was open aborts
/// instead of falling back to whatever the cursor now holds.
pub fn open_field_dialog(app: &mut App, item_id: &str, field_name: &str) {
    let Some(board) = &app.projects.board else {
        return;
    };
    let Some(item) = board.item(item_id) else {
        app.show_error("The card is no longer on the board".to_string());
        return;
    };
    let edit = board
        .editable_fields()
        .into_iter()
        .find(|(field, _)| field.name == field_name)
        .map(|(field, editor)| board.field_edit(item, field, editor));
    match edit {
        Some(edit) => open_dialog(app, edit),
        None => app.show_error(format!("{field_name} is not an editable field")),
    }
}

fn open_dialog(app: &mut App, edit: crate::domain::projects::ProjectFieldEdit) {
    let dialog = SubmitDialog::build(ConfirmAction::EditProjectField(Box::new(edit)), app);
    app.open_submit_dialog(dialog);
}

fn spawn_project_list(app: &mut App, tx: &UnboundedSender<Event>, fx: &mut Effects) {
    let Some(client) = app.gitlab_client.clone() else {
        return;
    };
    let scope = app.scope.clone();
    let request = app.next_request_tag();
    app.open_selector(Selector::loading_project_picker(request));
    let tx = app.scoped_sender(tx.clone());
    fx.spawn(async move {
        let projects = crate::domain::projects::list_projects(&client, &scope)
            .await
            .map_err(|e| e.to_string());
        let _ = tx.send(Event::ProjectListFetched { request, projects });
    });
}

/// Shows project `number` and refetches the tab for it.
pub fn pick_project(app: &mut App, number: u64, tx: &UnboundedSender<Event>, fx: &mut Effects) {
    app.pick_project(number);
    let Some(client) = app.gitlab_client.clone() else {
        return;
    };
    let scope = app.scope.clone();
    let states = app.requested_state_queries();
    let tx = app.start_tab_fetch(Tab::Projects, tx.clone());
    crate::fetch::spawn_refresh_active_tab(fx, &client, &scope, states, tx);
}

fn open_in_browser(app: &mut App, tx: &UnboundedSender<Event>, fx: &mut Effects) {
    let Some(item) = app.selected_project_item() else {
        app.show_error(NO_CARD.to_string());
        return;
    };
    if item.url.is_empty() {
        app.show_error(NO_PAGE.to_string());
        return;
    }
    let url = item.url.clone();
    let Some(client) = app.gitlab_client.clone() else {
        return;
    };
    let tx = tx.clone();
    fx.spawn(async move {
        let result = client
            .open_in_browser(WebTarget::ProjectItem { web_url: &url })
            .await;
        let _ = tx.send(Event::CommandCompleted(
            Tab::Projects,
            CommandOutcome::read_only(result),
        ));
    });
}

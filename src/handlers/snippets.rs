//! Keys and actions of the Snippets tab (Gists on GitHub).
//!
//! * `handle_key` is the tab's arm of `handlers::tabs::handle_active_tab_key`.
//!   Every action is a `keymap` row, `Delete` a destructive one that
//!   `handlers::confirm` opens the dialog for (its confirmed form is
//!   [`delete`]). The paging and edit keys act on the preview
//!   (`App::snippet_viewer`, see [`crate::snippet_viewer`]). Opening in the
//!   browser and the copy keys are shared list actions
//!   (`handlers::list_actions`).
//! * `e` hands the previewed file, as the host holds it, to `$EDITOR` through
//!   `EditPurpose::SnippetFile`. The editor keeps the text as saved, and
//!   [`push_edit`] pushes it back only when it differs from what was opened.
//!   A blank text is refused with an error, since GitLab takes no blank file.
//!   The text stays in `App::snippet_drafts` until the host took it, and the
//!   next `e` on that file opens it again (see [`crate::snippet_drafts`]).
//!   A file that is still loading, failed to load or was cut at the preview's
//!   size cap is refused, so the push can never overwrite more than was read.
//! * `n` reads the clipboard, asks for the title in a text input
//!   (`TextInputAction::CreateSnippet`) and creates a private snippet (a
//!   secret gist) with one file named [`NEW_SNIPPET_FILE_NAME`]. An empty
//!   clipboard is refused before the prompt opens.
//! * `P` (GitLab, repository scope, `Capabilities::PROJECT_SNIPPETS`: the key
//!   router drops it where `Place::offers` says no) flips
//!   `App::snippet_source` between the user's snippets and the repository's
//!   and lists again. `v` (GitLab) picks a new visibility in a selector.
//! * Every change reports through `Event::CommandCompleted` (a pushed edit
//!   through `Event::SnippetFilePushed`, which settles its draft first),
//!   whose `Mutated` outcome refetches the list. The preview follows: a
//!   changed `updated_at` in the new listing reads the file again.

use crate::app::{App, ConfirmAction, Selector, TextInput, TextInputAction};
use crate::domain::snippets::{NewSnippet, Snippet, SnippetVisibility};
use crate::effect::{EditPurpose, Effects, ForegroundJob};
use crate::event::{CommandOutcome, Event};
use crate::keybinding::KeyPress;
use crate::keymap::Action;
use crate::snippet_drafts::SnippetFileKey;
use tokio::sync::mpsc::UnboundedSender;

/// The file a snippet made from the clipboard holds.
pub const NEW_SNIPPET_FILE_NAME: &str = "snippet.txt";

/// Handles a key on the Snippets tab. Returns whether it was taken.
pub fn handle_key(
    app: &mut App,
    key_event: &KeyPress,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) -> bool {
    let keys = &app.config.keybindings;
    if keys.matches(Action::SnippetsNewFromClipboard, key_event) {
        new_from_clipboard(app);
        return true;
    }
    if keys.matches(Action::SnippetsToggleSource, key_event) {
        toggle_source(app, tx, fx);
        return true;
    }
    let Some(snippet) = app.snippets.cursor_row().cloned() else {
        return false;
    };
    if keys.matches(Action::SnippetsNextFile, key_event) {
        page(app, 1, tx, fx);
    } else if keys.matches(Action::SnippetsPreviousFile, key_event) {
        page(app, -1, tx, fx);
    } else if keys.matches(Action::SnippetsEditFile, key_event) {
        edit_file(app, snippet, fx);
    } else if keys.matches(Action::SnippetsSetVisibility, key_event) {
        choose_visibility(app, snippet);
    } else {
        return false;
    }
    true
}

/// Previews the file `steps` after (before, when negative) the one on show.
fn page(app: &mut App, steps: isize, tx: &UnboundedSender<Event>, fx: &mut Effects) {
    let Some(viewer) = app.snippet_viewer.as_mut() else {
        return;
    };
    if viewer.page(steps, &mut app.snippet_reads).is_none() {
        return;
    }
    app.detail_scroll = 0;
    crate::fetch::read_viewed_snippet_file(fx, app, tx);
}

fn toggle_source(app: &mut App, tx: &UnboundedSender<Event>, fx: &mut Effects) {
    let Some(client) = app.gitlab_client.clone() else {
        return;
    };
    app.snippet_source = app.snippet_source.toggled();
    app.snippets.set_items(Vec::new());
    app.snippets.reset_cursor();
    app.snippet_viewer = None;
    app.detail_scroll = 0;
    let sender = app.start_tab_fetch(crate::tab::Tab::Snippets, tx.clone());
    crate::fetch::spawn_refresh_active_tab(
        fx,
        &client,
        &app.scope,
        app.requested_state_queries(),
        sender,
    );
}

/// The editor's temp file suffix for `file_name`, so the editor picks the
/// file's own syntax.
fn file_suffix(file_name: &str) -> String {
    std::path::Path::new(file_name)
        .extension()
        .and_then(std::ffi::OsStr::to_str)
        .filter(|extension| !extension.is_empty())
        .map_or_else(|| ".txt".to_string(), |extension| format!(".{extension}"))
}

fn edit_file(app: &mut App, snippet: Snippet, fx: &mut Effects) {
    let Some(viewer) = app.snippet_viewer.as_ref() else {
        return;
    };
    match viewer.editable_file() {
        Ok((file, text)) => {
            let draft = app
                .snippet_drafts
                .find(&SnippetFileKey::new(&snippet, file));
            fx.suspend(ForegroundJob::Edit {
                text: draft.unwrap_or(text).to_string(),
                file_suffix: file_suffix(file),
                purpose: EditPurpose::SnippetFile {
                    snippet: Box::new(snippet),
                    file: file.to_string(),
                    original: text.to_string(),
                },
            });
        }
        Err(reason) => app.show_error(reason.to_string()),
    }
}

/// Pushes `text`, what the editor saved for `file` of `snippet`, unless it is
/// blank or `original`, the text the host holds.
pub fn push_edit(
    app: &mut App,
    snippet: Snippet,
    file: String,
    original: &str,
    text: String,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) {
    let key = SnippetFileKey::new(&snippet, &file);
    if text == original {
        app.snippet_drafts.discard(&key);
        app.show_notice(format!("No changes to {file}"));
        return;
    }
    if text.trim().is_empty() {
        app.show_error(format!("{file} was not updated: it cannot be blank"));
        return;
    }
    app.snippet_drafts.keep(key.clone(), text.clone());
    let Some(client) = app.gitlab_client.clone() else {
        return;
    };
    let _ = tx.send(Event::CommandStarted(format!("Updating {file}")));
    let tx = app.scoped_sender(tx.clone());
    fx.spawn(async move {
        let result =
            crate::domain::snippets::update_snippet_file(&client, &snippet, &file, &text).await;
        let _ = tx.send_unscoped(Event::SnippetFilePushed {
            file: key,
            text,
            result: CommandOutcome::mutation(result),
        });
    });
}

/// Drops the draft of `file` once the host took `text`. A failure keeps it
/// and says which key opens it again.
pub fn settle_push(
    app: &mut App,
    file: &SnippetFileKey,
    text: &str,
    result: Result<CommandOutcome, String>,
) -> Result<CommandOutcome, String> {
    match result {
        Ok(outcome) => {
            app.snippet_drafts.confirm(file, text);
            Ok(outcome)
        }
        Err(error) => {
            let edit_key = app.config.keybindings.display(Action::SnippetsEditFile);
            Err(format!(
                "{} was not updated, {edit_key} reopens your edit: {error}",
                file.file()
            ))
        }
    }
}

fn new_from_clipboard(app: &mut App) {
    match app.paste_text() {
        Err(error) => app.show_error(format!("Failed to read the clipboard: {error}")),
        Ok(content) if content.trim().is_empty() => {
            app.show_error("The clipboard is empty".to_string());
        }
        Ok(content) => {
            let title = if app.is_github() {
                " New Gist: Description "
            } else {
                " New Snippet: Title "
            };
            app.open_text_input(TextInput::new(
                title,
                String::new(),
                TextInputAction::CreateSnippet { content },
            ));
        }
    }
}

/// Creates the snippet holding `content` once its title is typed.
pub fn create_from_title(
    app: &mut App,
    content: String,
    title: &str,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) {
    let title = title.trim();
    if title.is_empty() {
        app.show_error("A snippet needs a title".to_string());
        return;
    }
    let Some(client) = app.gitlab_client.clone() else {
        return;
    };
    let new = NewSnippet {
        title: title.to_string(),
        file_name: NEW_SNIPPET_FILE_NAME.to_string(),
        content,
    };
    let scope = app.scope.clone();
    let source = app.snippet_source;
    let _ = tx.send(Event::CommandStarted(format!("Creating snippet {title}")));
    let tx = app.scoped_sender(tx.clone());
    fx.spawn(async move {
        let result = crate::domain::snippets::create_snippet(&client, &scope, source, &new).await;
        let _ = tx.send(Event::CommandCompleted(
            crate::tab::Tab::Snippets,
            CommandOutcome::mutation(result),
        ));
    });
}

fn choose_visibility(app: &mut App, snippet: Snippet) {
    if app.is_github() {
        return;
    }
    app.open_selector(Selector::snippet_visibility(snippet.id, snippet.visibility));
}

/// Applies the visibility picked in the selector `Selector::snippet_visibility`
/// opened.
pub fn set_visibility(
    app: &mut App,
    snippet_id: &str,
    picked: &str,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) {
    let Some(visibility) = SnippetVisibility::GITLAB_CHOICES
        .into_iter()
        .find(|visibility| visibility.label() == picked)
    else {
        return;
    };
    let (Some(client), Some(snippet)) = (
        app.gitlab_client.clone(),
        app.snippets.get(&snippet_id.to_string()).cloned(),
    ) else {
        return;
    };
    if snippet.visibility == visibility {
        return;
    }
    let _ = tx.send(Event::CommandStarted(format!(
        "Making snippet {} {}",
        snippet.display_id(),
        visibility.label().to_lowercase()
    )));
    let tx = app.scoped_sender(tx.clone());
    fx.spawn(async move {
        let result =
            crate::domain::snippets::set_snippet_visibility(&client, &snippet, visibility).await;
        let _ = tx.send(Event::CommandCompleted(
            crate::tab::Tab::Snippets,
            CommandOutcome::mutation(result),
        ));
    });
}

/// Builds the confirmation `Action::SnippetsDeleteSnippet` opens.
pub fn confirm_delete(app: &mut App) {
    let Some(snippet) = app.snippets.cursor_row().cloned() else {
        return;
    };
    let project = snippet.project_path.clone().unwrap_or_default();
    app.open_submit_dialog(crate::app::SubmitDialog::build_with_project(
        ConfirmAction::DeleteSnippet(Box::new(snippet)),
        project,
        app,
    ));
}

/// Deletes `snippet` once the dialog is confirmed.
pub fn delete(app: &mut App, snippet: Snippet, tx: &UnboundedSender<Event>, fx: &mut Effects) {
    let Some(client) = app.gitlab_client.clone() else {
        return;
    };
    let _ = tx.send(Event::CommandStarted(format!(
        "Deleting snippet {}",
        snippet.display_id()
    )));
    let tx = app.scoped_sender(tx.clone());
    fx.spawn(async move {
        let result = crate::domain::snippets::delete_snippet(&client, &snippet).await;
        let _ = tx.send(Event::CommandCompleted(
            crate::tab::Tab::Snippets,
            CommandOutcome::mutation(result),
        ));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_editor_suffix_is_the_files_extension_or_txt() {
        assert_eq!(file_suffix("merge_args.rs"), ".rs");
        assert_eq!(file_suffix("archive.tar.gz"), ".gz");
        assert_eq!(file_suffix("Makefile"), ".txt");
        assert_eq!(file_suffix(".env"), ".txt");
        assert_eq!(file_suffix("trailing."), ".txt");
        assert_eq!(file_suffix("dir.with.dot/Makefile"), ".txt");
        assert_eq!(file_suffix("scripts.d/cleanup.sh"), ".sh");
    }
}

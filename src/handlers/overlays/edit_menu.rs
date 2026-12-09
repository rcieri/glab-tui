use crate::app::App;
use crate::effect::{EditPurpose, Effects, ForegroundJob};
use crate::event::{CommandOutcome, Event};
use crate::git_helpers::get_workflow_files;
use crate::keybinding::KeyPress;
use crate::templates::{BLANK_TEMPLATE_CHOICE, list_templates};
use crossterm::event::{KeyCode, KeyModifiers};
use ratatui::widgets::ListState;
use tokio::sync::mpsc::UnboundedSender;

fn parse_key_value_pairs(input: &str) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    let mut current = String::new();
    let mut in_parens: i32 = 0;
    for c in input.chars() {
        match c {
            '(' => {
                in_parens += 1;
                current.push(c);
            }
            ')' => {
                in_parens = in_parens.saturating_sub(1);
                current.push(c);
            }
            ',' if in_parens == 0 => {
                if !current.trim().is_empty()
                    && let Some(pos) = current.find(':').or_else(|| current.find('='))
                {
                    let k = current[..pos].trim().to_string();
                    let v = current[pos + 1..].trim().to_string();
                    if !k.is_empty() {
                        pairs.push((k, v));
                    }
                }
                current.clear();
            }
            _ => {
                current.push(c);
            }
        }
    }
    if !current.trim().is_empty()
        && let Some(pos) = current.find(':').or_else(|| current.find('='))
    {
        let k = current[..pos].trim().to_string();
        let v = current[pos + 1..].trim().to_string();
        if !k.is_empty() {
            pairs.push((k, v));
        }
    }
    pairs
}

/// Resolve the project a create/edit mutation should target, and validate it
/// when the app is in group scope (where there is no implicit project).
fn resolve_target_project(
    menu: &crate::app::EditMenu,
    scope: &crate::scope::Scope,
) -> Result<String, String> {
    let project = menu
        .fields
        .iter()
        .find(|f| f.label == "Project")
        .map(|f| f.value.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if !menu.entity_project.is_empty() {
                menu.entity_project.clone()
            } else {
                scope.as_str().to_string()
            }
        });
    if scope.is_group() {
        crate::backend::glab::validate_project_path(&project).map_err(|_| {
            "Please specify a project path (e.g. owner/project) in group view".to_string()
        })?;
    }
    Ok(project)
}

/// Keys while an edit or create form is open.
pub fn handle_key(
    app: &mut App,
    key_event: &KeyPress,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) {
    let Some(mut menu) = app.pop_edit_menu() else {
        return;
    };
    let is_submit_edit = app
        .config
        .keybindings
        .matches(crate::keymap::Action::EditMenuSubmit, key_event);

    if !is_submit_edit && menu.editing {
        match key_event.code {
            KeyCode::Esc | KeyCode::Enter => {
                menu.editing = false;
                app.push_modal(crate::app::Modal::EditMenu(menu));
            }
            KeyCode::Left => {
                if menu.selected_idx < menu.fields.len()
                    && menu.fields[menu.selected_idx].kind == crate::app::FieldType::Text
                    && let Some(f) = menu.fields.get(menu.selected_idx)
                {
                    if let Some((byte_idx, _)) =
                        f.value[..menu.cursor_pos].char_indices().next_back()
                    {
                        menu.cursor_pos = byte_idx;
                    } else {
                        menu.cursor_pos = 0;
                    }
                }
                app.push_modal(crate::app::Modal::EditMenu(menu));
            }
            KeyCode::Right => {
                if menu.selected_idx < menu.fields.len()
                    && menu.fields[menu.selected_idx].kind == crate::app::FieldType::Text
                    && let Some(f) = menu.fields.get(menu.selected_idx)
                {
                    let char_len = f.value[menu.cursor_pos..]
                        .chars()
                        .next()
                        .map(|c| c.len_utf8())
                        .unwrap_or(0);
                    if char_len > 0 && menu.cursor_pos + char_len <= f.value.len() {
                        menu.cursor_pos += char_len;
                    }
                }
                app.push_modal(crate::app::Modal::EditMenu(menu));
            }
            KeyCode::Home => {
                if menu.selected_idx < menu.fields.len()
                    && menu.fields[menu.selected_idx].kind == crate::app::FieldType::Text
                {
                    menu.cursor_pos = 0;
                }
                app.push_modal(crate::app::Modal::EditMenu(menu));
            }
            KeyCode::End => {
                if menu.selected_idx < menu.fields.len()
                    && menu.fields[menu.selected_idx].kind == crate::app::FieldType::Text
                {
                    menu.cursor_pos = menu.fields[menu.selected_idx].value.len();
                }
                app.push_modal(crate::app::Modal::EditMenu(menu));
            }
            KeyCode::Backspace => {
                if let Some(f) = menu.fields.get_mut(menu.selected_idx) {
                    menu.cursor_pos = menu.cursor_pos.min(f.value.len());
                    if let Some((byte_idx, _)) =
                        f.value[..menu.cursor_pos].char_indices().next_back()
                    {
                        f.value.remove(byte_idx);
                        menu.cursor_pos = byte_idx;
                    }
                }
                app.push_modal(crate::app::Modal::EditMenu(menu));
            }
            KeyCode::Delete => {
                if let Some(f) = menu.fields.get_mut(menu.selected_idx) {
                    menu.cursor_pos = menu.cursor_pos.min(f.value.len());
                    if menu.cursor_pos < f.value.len() {
                        f.value.remove(menu.cursor_pos);
                    }
                }
                app.push_modal(crate::app::Modal::EditMenu(menu));
            }
            KeyCode::Char(c) if key_event.modifiers.contains(KeyModifiers::CONTROL) && c == 'e' => {
                let field_name = if menu.selected_idx < menu.fields.len() {
                    menu.fields[menu.selected_idx].label.clone()
                } else {
                    String::new()
                };
                if field_name == "Description" || field_name == "Release Notes" {
                    let desc = if let Some(f) = menu.fields.iter().find(|f| {
                        (f.label == "Description" || f.label == "Release Notes")
                            && f.kind == crate::app::FieldType::Text
                    }) {
                        f.value.clone()
                    } else {
                        String::new()
                    };
                    app.push_modal(crate::app::Modal::EditMenu(menu));
                    fx.suspend(ForegroundJob::Edit {
                        text: desc,
                        file_suffix: ".md".to_string(),
                        purpose: EditPurpose::MenuDescription,
                    });
                } else {
                    app.push_modal(crate::app::Modal::EditMenu(menu));
                }
            }
            KeyCode::Char(c) => {
                if menu.selected_idx < menu.fields.len()
                    && menu.fields[menu.selected_idx].kind == crate::app::FieldType::Text
                    && let Some(f) = menu.fields.get_mut(menu.selected_idx)
                {
                    f.value.insert(menu.cursor_pos, c);
                    menu.cursor_pos += c.len_utf8();
                }
                app.push_modal(crate::app::Modal::EditMenu(menu));
            }
            _ => {
                // Disable all navigation buttons in edit mode
                app.push_modal(crate::app::Modal::EditMenu(menu));
            }
        }
        return;
    }

    // Navigation mode (!menu.editing):
    match key_event.code {
        KeyCode::Esc => {
            // Close the edit form and restore the zoom state
            // captured when the menu opened: back to PREVIEW
            // if entered via double-Enter, or back to NORMAL
            // if entered via `e`.
            app.details_zoomed = app.prev_details_zoomed;
            // Close menu (drop menu by not reassigning)
        }
        KeyCode::Char('j') | KeyCode::Down | KeyCode::Tab => {
            let is_new = menu.entity_iid == 0 || menu.entity_kind.needs_submit();
            let max_idx = if is_new {
                menu.fields.len() + 1 // fields + spacer + submit
            } else {
                menu.fields.len() - 1
            };
            menu.selected_idx = if menu.selected_idx >= max_idx {
                0
            } else {
                menu.selected_idx + 1
            };
            // Skip section headers and ReadOnly fields.
            while menu.selected_idx < menu.fields.len()
                && (menu.fields[menu.selected_idx].kind == crate::app::FieldType::Section
                    || menu.fields[menu.selected_idx].kind == crate::app::FieldType::ReadOnly)
            {
                menu.selected_idx += 1;
            }
            if is_new && menu.selected_idx == menu.fields.len() {
                menu.selected_idx += 1;
            }
            menu.state.select(Some(menu.selected_idx));
            // Reset cursor for inline-editable fields
            if menu.selected_idx < menu.fields.len() {
                menu.cursor_pos = menu.fields[menu.selected_idx].value.len();
            }
            app.push_modal(crate::app::Modal::EditMenu(menu));
        }
        // J/K: scroll description pane
        KeyCode::Char('J') => {
            menu.desc_scroll = menu.desc_scroll.saturating_add(1);
            app.push_modal(crate::app::Modal::EditMenu(menu));
        }
        KeyCode::Char('K') => {
            menu.desc_scroll = menu.desc_scroll.saturating_sub(1);
            app.push_modal(crate::app::Modal::EditMenu(menu));
        }
        KeyCode::Char('k') | KeyCode::Up | KeyCode::BackTab => {
            let is_new = menu.entity_iid == 0 || menu.entity_kind.needs_submit();
            let max_idx = if is_new {
                menu.fields.len() + 1
            } else {
                menu.fields.len() - 1
            };
            menu.selected_idx = if menu.selected_idx == 0 {
                max_idx
            } else {
                menu.selected_idx - 1
            };
            // Skip section headers and ReadOnly fields.
            while menu.selected_idx < menu.fields.len()
                && (menu.fields[menu.selected_idx].kind == crate::app::FieldType::Section
                    || menu.fields[menu.selected_idx].kind == crate::app::FieldType::ReadOnly)
                && menu.selected_idx > 0
            {
                menu.selected_idx -= 1;
            }
            // Skip spacer row
            if is_new && menu.selected_idx == menu.fields.len() {
                menu.selected_idx = menu.fields.len().saturating_sub(1);
            }
            menu.state.select(Some(menu.selected_idx));
            // Reset cursor for inline-editable fields
            if menu.selected_idx < menu.fields.len() {
                menu.cursor_pos = menu.fields[menu.selected_idx].value.len();
            }
            app.push_modal(crate::app::Modal::EditMenu(menu));
        }
        _ if is_submit_edit || key_event.code == KeyCode::Enter => {
            if is_submit_edit {
                menu.editing = false;
            }
            let entity_iid = menu.entity_iid;
            let entity_type = menu.entity_kind.legacy_string();
            let is_on_submit = (menu.selected_idx == menu.fields.len() + 1) || is_submit_edit;

            if is_on_submit {
                if entity_type == "new_issue" {
                    let project = match resolve_target_project(&menu, &app.scope) {
                        Ok(p) => p,
                        Err(e) => {
                            app.show_error(e);
                            app.push_modal(crate::app::Modal::EditMenu(menu));
                            return;
                        }
                    };
                    let title = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Title")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let description = menu
                        .fields
                        .iter()
                        .find(|f| {
                            (f.label == "Description" || f.label == "Release Notes")
                                && f.kind == crate::app::FieldType::Text
                        })
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let labels = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Labels")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let assignees = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Assignees")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let milestone = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Milestone")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let due_date = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Due Date")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let weight = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Weight")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();

                    app.close_edit_menu();
                    let Some(client) = app.gitlab_client.clone() else {
                        app.show_error("Backend not initialized".to_string());
                        return;
                    };
                    let tx = tx.clone();
                    let tab = app.active_tab;
                    fx.spawn(async move {
                        match client
                            .create_issue(
                                &project,
                                &crate::backend::NewIssue {
                                    title: &title,
                                    description: &description,
                                    labels: &labels,
                                    assignees: &assignees,
                                    milestone: &milestone,
                                    due_date: &due_date,
                                    weight: &weight,
                                },
                            )
                            .await
                        {
                            Ok(_) => {
                                let _ = tx.send(Event::CommandCompleted(
                                    tab,
                                    Ok(CommandOutcome::Mutated),
                                ));
                            }
                            Err(e) => {
                                let _ = tx.send(Event::CommandCompleted(tab, Err(e.to_string())));
                            }
                        }
                    });
                    return;
                } else if entity_type == "new_mr" {
                    let project = match resolve_target_project(&menu, &app.scope) {
                        Ok(p) => p,
                        Err(e) => {
                            app.show_error(e);
                            app.push_modal(crate::app::Modal::EditMenu(menu));
                            return;
                        }
                    };
                    let title = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Title")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let source = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Source Branch")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let target = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Target Branch")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let labels = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Labels")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let assignees = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Assignees")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let reviewers = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Reviewers")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let milestone = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Milestone")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let description = menu
                        .fields
                        .iter()
                        .find(|f| {
                            (f.label == "Description" || f.label == "Release Notes")
                                && f.kind == crate::app::FieldType::Text
                        })
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();

                    let issue_iid = if menu.entity_iid > 0 {
                        Some(menu.entity_iid)
                    } else {
                        None
                    };
                    let source_on_forge = menu.source_on_forge;

                    app.close_edit_menu();
                    let Some(client) = app.gitlab_client.clone() else {
                        app.show_error("Backend not initialized".to_string());
                        return;
                    };
                    let tx = tx.clone();
                    let tab = app.active_tab;
                    fx.spawn(async move {
                        if !source.is_empty() && !source_on_forge {
                            let branch = source.clone();
                            let push_result = tokio::task::spawn_blocking(move || {
                                crate::git_helpers::ensure_source_branch_pushed(&branch)
                            })
                            .await;
                            match push_result {
                                Ok(Ok(())) => {}
                                Ok(Err(e)) => {
                                    let _ =
                                        tx.send(Event::CommandCompleted(tab, Err(e.to_string())));
                                    return;
                                }
                                Err(e) => {
                                    let _ =
                                        tx.send(Event::CommandCompleted(tab, Err(e.to_string())));
                                    return;
                                }
                            }
                        }

                        match client
                            .create_mr(
                                &project,
                                &crate::backend::NewMr {
                                    title: &title,
                                    description: &description,
                                    source_branch: &source,
                                    target_branch: &target,
                                    labels: &labels,
                                    assignees: &assignees,
                                    reviewers: &reviewers,
                                    milestone: &milestone,
                                    issue_iid,
                                    source_on_forge,
                                },
                            )
                            .await
                        {
                            Ok(_) => {
                                let _ = tx.send(Event::CommandCompleted(
                                    tab,
                                    Ok(CommandOutcome::Mutated),
                                ));
                            }
                            Err(e) => {
                                let _ = tx.send(Event::CommandCompleted(tab, Err(e.to_string())));
                            }
                        }
                    });
                    return;
                } else if entity_type == "new_bulk_edit_issues" {
                    let labels = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Labels")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let assignees = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Assignees")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let milestone = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Milestone")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();

                    let add_labels: Vec<String> = if !labels.is_empty() && labels != "--" {
                        labels
                            .split(',')
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .collect()
                    } else {
                        vec![]
                    };
                    let add_assignees: Vec<String> = if !assignees.is_empty() && assignees != "--" {
                        assignees
                            .split(',')
                            .map(|s| s.trim().trim_start_matches('@').to_string())
                            .filter(|s| !s.is_empty())
                            .collect()
                    } else {
                        vec![]
                    };
                    let milestone_opt = if milestone.is_empty() {
                        None
                    } else if milestone.eq_ignore_ascii_case("none") || milestone == "0" {
                        Some("--".to_string())
                    } else {
                        Some(milestone.clone())
                    };
                    let update = crate::backend::IssueUpdate {
                        title: None,
                        description: None,
                        add_labels,
                        remove_labels: vec![],
                        add_assignees,
                        remove_assignees: vec![],
                        milestone: milestone_opt,
                        due_date: None,
                        weight: None,
                        confidential: None,
                        issue_type: None,
                        severity: None,
                        epic: None,
                        current_labels: Vec::new(),
                    };

                    if update.is_empty() {
                        app.close_edit_menu();
                        return;
                    }

                    let selected: Vec<(String, u64)> =
                        app.selected_issues.iter().cloned().collect();
                    app.close_edit_menu();
                    app.selected_issues.clear();
                    let client = app.gitlab_client.clone().unwrap();
                    let project = app.scope.as_str().to_string();
                    let tx = tx.clone();
                    let tab = app.active_tab;
                    fx.spawn(async move {
                        for (i, (proj_path, iid)) in selected.iter().enumerate() {
                            if i > 0 {
                                crate::backend::rate_limit::pace_bulk_operation().await;
                            }
                            let p = if !proj_path.is_empty() {
                                proj_path.as_str()
                            } else {
                                &project
                            };
                            if let Err(e) = client.update_issue(p, *iid, &update).await {
                                let _ = tx.send(Event::CommandCompleted(tab, Err(e.to_string())));
                                return;
                            }
                        }
                        let _ = tx.send(Event::CommandCompleted(tab, Ok(CommandOutcome::Mutated)));
                    });
                    return;
                } else if entity_type == "new_bulk_edit_mrs" {
                    let labels = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Labels")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let assignees = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Assignees")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let milestone = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Milestone")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();

                    let add_labels: Vec<String> = if !labels.is_empty() && labels != "--" {
                        labels
                            .split(',')
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .collect()
                    } else {
                        vec![]
                    };
                    let add_assignees: Vec<String> = if !assignees.is_empty() && assignees != "--" {
                        assignees
                            .split(',')
                            .map(|s| s.trim().trim_start_matches('@').to_string())
                            .filter(|s| !s.is_empty())
                            .collect()
                    } else {
                        vec![]
                    };
                    let milestone_opt = if milestone.is_empty() {
                        None
                    } else if milestone.eq_ignore_ascii_case("none") || milestone == "0" {
                        Some("--".to_string())
                    } else {
                        Some(milestone.clone())
                    };
                    let update = crate::backend::MrUpdate {
                        title: None,
                        description: None,
                        add_labels,
                        remove_labels: vec![],
                        add_assignees,
                        remove_assignees: vec![],
                        add_reviewers: vec![],
                        remove_reviewers: vec![],
                        milestone: milestone_opt,
                        target_branch: None,
                        draft: None,
                    };

                    if update.is_empty() {
                        app.close_edit_menu();
                        return;
                    }

                    let selected: Vec<(String, u64)> = app.selected_mrs.iter().cloned().collect();
                    app.close_edit_menu();
                    app.selected_mrs.clear();
                    let client = app.gitlab_client.clone().unwrap();
                    let project = app.scope.as_str().to_string();
                    let tx = tx.clone();
                    let tab = app.active_tab;
                    fx.spawn(async move {
                        for (i, (proj_path, iid)) in selected.iter().enumerate() {
                            if i > 0 {
                                crate::backend::rate_limit::pace_bulk_operation().await;
                            }
                            let p = if !proj_path.is_empty() {
                                proj_path.as_str()
                            } else {
                                &project
                            };
                            if let Err(e) = client.update_mr(p, *iid, &update).await {
                                let _ = tx.send(Event::CommandCompleted(tab, Err(e.to_string())));
                                return;
                            }
                        }
                        let _ = tx.send(Event::CommandCompleted(tab, Ok(CommandOutcome::Mutated)));
                    });
                    return;
                } else if entity_type == "new_milestone" {
                    let project = match resolve_target_project(&menu, &app.scope) {
                        Ok(p) => p,
                        Err(e) => {
                            app.show_error(e);
                            app.push_modal(crate::app::Modal::EditMenu(menu));
                            return;
                        }
                    };
                    let title = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Title")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let description = menu
                        .fields
                        .iter()
                        .find(|f| {
                            (f.label == "Description" || f.label == "Release Notes")
                                && f.kind == crate::app::FieldType::Text
                        })
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let start_date = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Start Date")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let due_date = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Due Date")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();

                    app.close_edit_menu();
                    let Some(client) = app.gitlab_client.clone() else {
                        app.show_error("Backend not initialized".to_string());
                        return;
                    };
                    let tx = tx.clone();
                    let tab = app.active_tab;
                    fx.spawn(async move {
                        let sd = if start_date.is_empty() || start_date == "YYYY-MM-DD" {
                            None
                        } else {
                            Some(start_date.as_str())
                        };
                        let dd = if due_date.is_empty() || due_date == "YYYY-MM-DD" {
                            None
                        } else {
                            Some(due_date.as_str())
                        };
                        match client
                            .create_milestone(&project, &title, &description, sd, dd)
                            .await
                        {
                            Ok(_) => {
                                let _ = tx.send(Event::CommandCompleted(
                                    tab,
                                    Ok(CommandOutcome::Mutated),
                                ));
                                let _ = tx.send(Event::MilestoneUpdated);
                            }
                            Err(e) => {
                                let _ = tx.send(Event::CommandCompleted(tab, Err(e.to_string())));
                            }
                        }
                    });
                    return;
                } else if entity_type == "new_pipeline" {
                    let project = match resolve_target_project(&menu, &app.scope) {
                        Ok(p) => p,
                        Err(e) => {
                            app.show_error(e);
                            app.push_modal(crate::app::Modal::EditMenu(menu));
                            return;
                        }
                    };
                    let branch = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Branch / Ref")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let mr = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Merge Request Pipeline")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let variables = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Variables")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let inputs = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Inputs")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let workflow = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Workflow File")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();

                    let var_pairs = parse_key_value_pairs(&variables);
                    // Collect per-input fields when workflow_dispatch inputs
                    // were detected; otherwise fall back to the generic
                    // "Inputs" field.
                    let per_input_fields: Vec<&crate::app::Field> = menu
                        .fields
                        .iter()
                        .filter(|f| f.label.starts_with("Input: "))
                        .collect();
                    let input_pairs: Vec<(String, String)> = if !per_input_fields.is_empty() {
                        per_input_fields
                            .iter()
                            .map(|f| {
                                let name = f.label.strip_prefix("Input: ").unwrap_or(&f.label);
                                (name.to_string(), f.value.trim().to_string())
                            })
                            .filter(|(_, v)| !v.is_empty())
                            .collect()
                    } else {
                        parse_key_value_pairs(&inputs)
                    };
                    let mr_flag = mr.to_lowercase() == "yes";

                    app.close_edit_menu();
                    let Some(client) = app.gitlab_client.clone() else {
                        app.show_error("Backend not initialized".to_string());
                        return;
                    };
                    let tx = tx.clone();
                    let tab = app.active_tab;
                    fx.spawn(async move {
                        match client
                            .run_pipeline(
                                &project,
                                &branch,
                                mr_flag,
                                &var_pairs,
                                &input_pairs,
                                &workflow,
                            )
                            .await
                        {
                            Ok(_) => {
                                let _ = tx.send(Event::CommandCompleted(
                                    tab,
                                    Ok(CommandOutcome::Mutated),
                                ));
                            }
                            Err(e) => {
                                let _ = tx.send(Event::CommandCompleted(tab, Err(e.to_string())));
                            }
                        }
                    });
                } else if entity_type == "new_release" {
                    let project = match resolve_target_project(&menu, &app.scope) {
                        Ok(p) => p,
                        Err(e) => {
                            app.show_error(e);
                            app.push_modal(crate::app::Modal::EditMenu(menu));
                            return;
                        }
                    };
                    let tag = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Tag")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let name = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Release Name")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let description = menu
                        .fields
                        .iter()
                        .find(|f| {
                            f.label == "Release Notes" && f.kind == crate::app::FieldType::Text
                        })
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();

                    if tag.is_empty() {
                        app.show_error("A release needs a tag".to_string());
                        app.push_modal(crate::app::Modal::EditMenu(menu));
                        return;
                    }
                    app.close_edit_menu();
                    let Some(client) = app.gitlab_client.clone() else {
                        app.show_error("Backend not initialized".to_string());
                        return;
                    };
                    let tx = tx.clone();
                    let tab = app.active_tab;
                    fx.spawn(async move {
                        match client
                            .create_release(&project, &tag, &name, &description)
                            .await
                        {
                            Ok(_) => {
                                let _ = tx.send(Event::CommandCompleted(
                                    tab,
                                    Ok(CommandOutcome::Mutated),
                                ));
                            }
                            Err(e) => {
                                let _ = tx.send(Event::CommandCompleted(tab, Err(e.to_string())));
                            }
                        }
                    });
                    return;
                } else if entity_type == "new_branch" {
                    let project = match resolve_target_project(&menu, &app.scope) {
                        Ok(p) => p,
                        Err(e) => {
                            app.show_error(e);
                            app.push_modal(crate::app::Modal::EditMenu(menu));
                            return;
                        }
                    };
                    let branch_name = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Branch Name")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let create_from = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Create From")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();

                    app.close_edit_menu();
                    let Some(client) = app.gitlab_client.clone() else {
                        app.show_error("Backend not initialized".to_string());
                        return;
                    };
                    let tx = tx.clone();
                    let tab = app.active_tab;
                    fx.spawn(async move {
                        match crate::domain::branches::create_branch(
                            &client,
                            &project,
                            &branch_name,
                            &create_from,
                        )
                        .await
                        {
                            Ok(_) => {
                                let _ = tx.send(Event::CommandCompleted(
                                    tab,
                                    Ok(CommandOutcome::Mutated),
                                ));
                            }
                            Err(e) => {
                                let _ = tx.send(Event::CommandCompleted(tab, Err(e.to_string())));
                            }
                        }
                    });
                    return;
                } else if entity_type == "release" {
                    let tag = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Tag")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let name = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Release Name")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let description = menu
                        .fields
                        .iter()
                        .find(|f| {
                            f.label == "Release Notes" && f.kind == crate::app::FieldType::Text
                        })
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();

                    let initial_tag = menu
                        .initial_fields
                        .get("Tag")
                        .map(|s| s.trim())
                        .unwrap_or_default();
                    let initial_name = menu
                        .initial_fields
                        .get("Release Name")
                        .map(|s| s.trim())
                        .unwrap_or_default();
                    let initial_desc = menu
                        .initial_fields
                        .get("Release Notes")
                        .or_else(|| menu.initial_fields.get("Description"))
                        .map(|s| s.trim())
                        .unwrap_or_default();

                    if tag.is_empty() {
                        app.show_error("A release needs a tag".to_string());
                        app.push_modal(crate::app::Modal::EditMenu(menu));
                        return;
                    }
                    app.close_edit_menu();
                    if !menu.initial_fields.is_empty()
                        && tag == initial_tag
                        && name == initial_name
                        && description == initial_desc
                    {
                        return;
                    }
                    let Some(client) = app.gitlab_client.clone() else {
                        app.show_error("Backend not initialized".to_string());
                        return;
                    };
                    let project = if !menu.entity_project.is_empty() {
                        menu.entity_project.clone()
                    } else {
                        app.scope.as_str().to_string()
                    };
                    let tx = tx.clone();
                    let tab = app.active_tab;
                    let _ = tx.send(Event::CommandStarted(format!("Updating Release: {tag}")));
                    fx.spawn(async move {
                        match crate::domain::releases::update_release(
                            &client,
                            &project,
                            &tag,
                            &name,
                            &description,
                        )
                        .await
                        {
                            Ok(_) => {
                                let _ = tx.send(Event::CommandCompleted(
                                    tab,
                                    Ok(CommandOutcome::Mutated),
                                ));
                                let _ = tx.send(Event::ReleaseUpdated);
                            }
                            Err(e) => {
                                let _ = tx.send(Event::CommandCompleted(tab, Err(e.to_string())));
                            }
                        }
                    });
                    return;
                } else if crate::entity_editor::entity_is_issue(&entity_type) {
                    let title = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Title")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let description = menu
                        .fields
                        .iter()
                        .find(|f| {
                            (f.label == "Description" || f.label == "Release Notes")
                                && f.kind == crate::app::FieldType::Text
                        })
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let labels = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Labels")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let assignees = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Assignees")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let milestone = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Milestone")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let due_date = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Due Date")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let weight = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Weight")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let confidential = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Confidential")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();

                    let project = if !menu.entity_project.is_empty() {
                        menu.entity_project.clone()
                    } else {
                        app.scope.as_str().to_string()
                    };
                    let issue_key = app.issue_key(&project, entity_iid);
                    let listed_issue = issue_key
                        .as_ref()
                        .and_then(|key| app.issues.get(key))
                        .cloned();
                    let classification = match listed_issue.as_ref().map(|issue| {
                        crate::entity_editor::classification_edit(
                            issue,
                            &menu.fields,
                            &menu.initial_fields,
                            &app.epic_choices,
                            app.kind(),
                        )
                    }) {
                        Some(Err(reason)) => {
                            app.show_error(reason);
                            app.push_modal(crate::app::Modal::EditMenu(menu));
                            return;
                        }
                        Some(Ok(edit)) => edit,
                        None if crate::entity_editor::changes_classification(
                            &menu.fields,
                            &menu.initial_fields,
                        ) =>
                        {
                            app.show_error(format!(
                                "Issue #{entity_iid} is not listed; refresh the Issues tab to change its type, severity or epic"
                            ));
                            app.push_modal(crate::app::Modal::EditMenu(menu));
                            return;
                        }
                        None => crate::entity_editor::ClassificationEdit::default(),
                    };
                    let weight_change = match crate::entity_editor::parse_weight(&weight) {
                        Ok(to) => {
                            let from = menu.initial_fields.get("Weight").and_then(|initial| {
                                crate::entity_editor::parse_weight(initial).ok().flatten()
                            });
                            (to != from).then_some(to)
                        }
                        Err(reason) => {
                            app.show_error(reason);
                            app.push_modal(crate::app::Modal::EditMenu(menu));
                            return;
                        }
                    };

                    app.close_edit_menu();
                    let new_milestone = if milestone.is_empty() || milestone == "--" {
                        None
                    } else {
                        Some(milestone.clone())
                    };
                    if let Some(key) = &issue_key {
                        app.issues.update(key, |item| {
                            if !title.is_empty() {
                                item.title = title.clone();
                            }
                            item.description = Some(description.clone());
                            item.milestone =
                                new_milestone
                                    .clone()
                                    .map(|t| crate::domain::issues::Milestone {
                                        title: t,
                                        iid: 0,
                                        id: 0,
                                        state: String::new(),
                                    });
                        });
                    }

                    let initial_title = menu
                        .initial_fields
                        .get("Title")
                        .map(|s| s.trim())
                        .unwrap_or_default();
                    let initial_description = menu
                        .initial_fields
                        .get("Description")
                        .or_else(|| menu.initial_fields.get("Release Notes"))
                        .map(|s| s.trim())
                        .unwrap_or_default();
                    let initial_milestone = menu
                        .initial_fields
                        .get("Milestone")
                        .map(|s| s.trim())
                        .unwrap_or_default();
                    let initial_due_date = menu
                        .initial_fields
                        .get("Due Date")
                        .map(|s| s.trim())
                        .unwrap_or_default();
                    let initial_confidential = menu
                        .initial_fields
                        .get("Confidential")
                        .map(|s| s.trim())
                        .unwrap_or_default();

                    let initial_labels: std::collections::HashSet<String> = menu
                        .initial_fields
                        .get("Labels")
                        .map(|s| {
                            s.split(',')
                                .map(|x| x.trim().to_string())
                                .filter(|x| !x.is_empty() && x != "--")
                                .collect()
                        })
                        .unwrap_or_default();
                    let cur_labels: std::collections::HashSet<String> = labels
                        .split(',')
                        .map(|x| x.trim().to_string())
                        .filter(|x| !x.is_empty() && x != "--")
                        .collect();
                    let add_labels: Vec<String> =
                        cur_labels.difference(&initial_labels).cloned().collect();
                    let remove_labels: Vec<String> =
                        initial_labels.difference(&cur_labels).cloned().collect();

                    let initial_assignees: std::collections::HashSet<String> = menu
                        .initial_fields
                        .get("Assignees")
                        .map(|s| {
                            s.split(',')
                                .map(|x| x.trim().trim_start_matches('@').to_string())
                                .filter(|x| !x.is_empty() && x != "--")
                                .collect()
                        })
                        .unwrap_or_default();
                    let cur_assignees: std::collections::HashSet<String> = assignees
                        .split(',')
                        .map(|x| x.trim().trim_start_matches('@').to_string())
                        .filter(|x| !x.is_empty() && x != "--")
                        .collect();
                    let add_assignees: Vec<String> = cur_assignees
                        .difference(&initial_assignees)
                        .cloned()
                        .collect();
                    let remove_assignees: Vec<String> = initial_assignees
                        .difference(&cur_assignees)
                        .cloned()
                        .collect();

                    let update = crate::backend::IssueUpdate {
                        title: if !title.is_empty() && title != initial_title {
                            Some(title.clone())
                        } else {
                            None
                        },
                        description: if description != initial_description {
                            Some(description.clone())
                        } else {
                            None
                        },
                        add_labels,
                        remove_labels,
                        add_assignees,
                        remove_assignees,
                        milestone: if milestone != initial_milestone {
                            Some(milestone.clone())
                        } else {
                            None
                        },
                        due_date: if !due_date.is_empty()
                            && due_date != "YYYY-MM-DD"
                            && due_date != initial_due_date
                        {
                            Some(due_date.clone())
                        } else {
                            None
                        },
                        weight: weight_change,
                        confidential: if !confidential.is_empty()
                            && confidential != initial_confidential
                        {
                            Some(
                                confidential.to_lowercase() == "confidential"
                                    || confidential.to_lowercase() == "yes",
                            )
                        } else {
                            None
                        },
                        issue_type: classification.issue_type,
                        severity: classification.severity,
                        epic: classification.epic,
                        current_labels: listed_issue.map(|issue| issue.labels).unwrap_or_default(),
                    };

                    app.close_edit_menu();
                    let new_milestone = if milestone.is_empty() || milestone == "--" {
                        None
                    } else {
                        Some(milestone.clone())
                    };
                    app.issues.update_first(
                        |i| i.iid == entity_iid,
                        |item| {
                            if !title.is_empty() {
                                item.title = title.clone();
                            }
                            item.description = Some(description.clone());
                            item.milestone =
                                new_milestone
                                    .clone()
                                    .map(|t| crate::domain::issues::Milestone {
                                        title: t,
                                        iid: 0,
                                        id: 0,
                                        state: String::new(),
                                    });
                        },
                    );

                    let client = app.gitlab_client.clone().unwrap();
                    let tx = tx.clone();
                    let tab = app.active_tab;
                    fx.spawn(async move {
                        if update.is_empty() {
                            let _ =
                                tx.send(Event::CommandCompleted(tab, Ok(CommandOutcome::Mutated)));
                            return;
                        }
                        let res = client.update_issue(&project, entity_iid, &update).await;
                        let _ =
                            tx.send(Event::CommandCompleted(tab, CommandOutcome::mutation(res)));
                    });
                    return;
                } else if crate::entity_editor::entity_is_mr(&entity_type) {
                    let title = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Title")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let description = menu
                        .fields
                        .iter()
                        .find(|f| {
                            (f.label == "Description" || f.label == "Release Notes")
                                && f.kind == crate::app::FieldType::Text
                        })
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let labels = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Labels")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let assignees = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Assignees")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let reviewers = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Reviewers")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let milestone = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Milestone")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let target_branch = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Target Branch")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let status_draft = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Status (Draft/Ready)" || f.label == "Status")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();

                    let initial_title = menu
                        .initial_fields
                        .get("Title")
                        .map(|s| s.trim())
                        .unwrap_or_default();
                    let initial_description = menu
                        .initial_fields
                        .get("Description")
                        .or_else(|| menu.initial_fields.get("Release Notes"))
                        .map(|s| s.trim())
                        .unwrap_or_default();
                    let initial_milestone = menu
                        .initial_fields
                        .get("Milestone")
                        .map(|s| s.trim())
                        .unwrap_or_default();
                    let initial_target_branch = menu
                        .initial_fields
                        .get("Target Branch")
                        .map(|s| s.trim())
                        .unwrap_or_default();
                    let initial_status_draft = menu
                        .initial_fields
                        .get("Status (Draft/Ready)")
                        .or_else(|| menu.initial_fields.get("Status"))
                        .map(|s| s.trim())
                        .unwrap_or_default();

                    let initial_labels: std::collections::HashSet<String> = menu
                        .initial_fields
                        .get("Labels")
                        .map(|s| {
                            s.split(',')
                                .map(|x| x.trim().to_string())
                                .filter(|x| !x.is_empty() && x != "--")
                                .collect()
                        })
                        .unwrap_or_default();
                    let cur_labels: std::collections::HashSet<String> = labels
                        .split(',')
                        .map(|x| x.trim().to_string())
                        .filter(|x| !x.is_empty() && x != "--")
                        .collect();
                    let add_labels: Vec<String> =
                        cur_labels.difference(&initial_labels).cloned().collect();
                    let remove_labels: Vec<String> =
                        initial_labels.difference(&cur_labels).cloned().collect();

                    let initial_assignees: std::collections::HashSet<String> = menu
                        .initial_fields
                        .get("Assignees")
                        .map(|s| {
                            s.split(',')
                                .map(|x| x.trim().trim_start_matches('@').to_string())
                                .filter(|x| !x.is_empty() && x != "--")
                                .collect()
                        })
                        .unwrap_or_default();
                    let cur_assignees: std::collections::HashSet<String> = assignees
                        .split(',')
                        .map(|x| x.trim().trim_start_matches('@').to_string())
                        .filter(|x| !x.is_empty() && x != "--")
                        .collect();
                    let add_assignees: Vec<String> = cur_assignees
                        .difference(&initial_assignees)
                        .cloned()
                        .collect();
                    let remove_assignees: Vec<String> = initial_assignees
                        .difference(&cur_assignees)
                        .cloned()
                        .collect();

                    let initial_reviewers: std::collections::HashSet<String> = menu
                        .initial_fields
                        .get("Reviewers")
                        .map(|s| {
                            s.split(',')
                                .map(|x| x.trim().trim_start_matches('@').to_string())
                                .filter(|x| !x.is_empty() && x != "--")
                                .collect()
                        })
                        .unwrap_or_default();
                    let cur_reviewers: std::collections::HashSet<String> = reviewers
                        .split(',')
                        .map(|x| x.trim().trim_start_matches('@').to_string())
                        .filter(|x| !x.is_empty() && x != "--")
                        .collect();
                    let add_reviewers: Vec<String> = cur_reviewers
                        .difference(&initial_reviewers)
                        .cloned()
                        .collect();
                    let remove_reviewers: Vec<String> = initial_reviewers
                        .difference(&cur_reviewers)
                        .cloned()
                        .collect();

                    let update = crate::backend::MrUpdate {
                        title: if !title.is_empty() && title != initial_title {
                            Some(title.clone())
                        } else {
                            None
                        },
                        description: if description != initial_description {
                            Some(description.clone())
                        } else {
                            None
                        },
                        add_labels,
                        remove_labels,
                        add_assignees,
                        remove_assignees,
                        add_reviewers,
                        remove_reviewers,
                        milestone: if milestone != initial_milestone {
                            Some(milestone.clone())
                        } else {
                            None
                        },
                        target_branch: if !target_branch.is_empty()
                            && target_branch != initial_target_branch
                        {
                            Some(target_branch.clone())
                        } else {
                            None
                        },
                        draft: if !status_draft.is_empty() && status_draft != initial_status_draft {
                            Some(status_draft.to_lowercase() == "draft")
                        } else {
                            None
                        },
                    };

                    app.close_edit_menu();
                    let new_milestone = if milestone.is_empty() || milestone == "--" {
                        None
                    } else {
                        Some(milestone.clone())
                    };
                    app.mrs.update_first(
                        |m| m.iid == entity_iid,
                        |item| {
                            if !title.is_empty() {
                                item.title = title.clone();
                            }
                            item.description = Some(description.clone());
                            item.milestone = new_milestone
                                .clone()
                                .map(|t| crate::domain::mr::Milestone { title: t });
                        },
                    );

                    let client = app.gitlab_client.clone().unwrap();
                    let project = if !menu.entity_project.is_empty() {
                        menu.entity_project.clone()
                    } else {
                        app.scope.as_str().to_string()
                    };
                    let tx = tx.clone();
                    let tab = app.active_tab;
                    fx.spawn(async move {
                        if update.is_empty() {
                            let _ =
                                tx.send(Event::CommandCompleted(tab, Ok(CommandOutcome::Mutated)));
                            return;
                        }
                        let res = client.update_mr(&project, entity_iid, &update).await;
                        let _ =
                            tx.send(Event::CommandCompleted(tab, CommandOutcome::mutation(res)));
                    });
                    return;
                } else if crate::entity_editor::entity_is_milestone(&entity_type) {
                    let title = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Title")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let description = menu
                        .fields
                        .iter()
                        .find(|f| {
                            (f.label == "Description" || f.label == "Release Notes")
                                && f.kind == crate::app::FieldType::Text
                        })
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let start_date = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Start Date")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();
                    let due_date = menu
                        .fields
                        .iter()
                        .find(|f| f.label == "Due Date")
                        .map(|f| f.value.trim().to_string())
                        .unwrap_or_default();

                    let initial_title = menu
                        .initial_fields
                        .get("Title")
                        .map(|s| s.trim())
                        .unwrap_or_default();
                    let initial_desc = menu
                        .initial_fields
                        .get("Description")
                        .or_else(|| menu.initial_fields.get("Release Notes"))
                        .map(|s| s.trim())
                        .unwrap_or_default();
                    let initial_sd = menu
                        .initial_fields
                        .get("Start Date")
                        .map(|s| s.trim())
                        .unwrap_or_default();
                    let initial_dd = menu
                        .initial_fields
                        .get("Due Date")
                        .map(|s| s.trim())
                        .unwrap_or_default();

                    app.close_edit_menu();
                    if !menu.initial_fields.is_empty()
                        && title == initial_title
                        && description == initial_desc
                        && start_date == initial_sd
                        && due_date == initial_dd
                    {
                        return;
                    }

                    let client = app.gitlab_client.clone().unwrap();
                    let project = if !menu.entity_project.is_empty() {
                        menu.entity_project.clone()
                    } else {
                        app.scope.as_str().to_string()
                    };
                    let milestone = match app.listed_milestone(&project, entity_iid) {
                        Ok(milestone) => milestone,
                        Err(e) => {
                            app.show_error(e.to_string());
                            app.push_modal(crate::app::Modal::EditMenu(menu));
                            return;
                        }
                    };
                    let tx = tx.clone();
                    let tab = app.active_tab;
                    fx.spawn(async move {
                        let sd = if start_date.is_empty()
                            || start_date == "YYYY-MM-DD"
                            || start_date == "Set"
                        {
                            None
                        } else {
                            Some(start_date.as_str())
                        };
                        let dd =
                            if due_date.is_empty() || due_date == "YYYY-MM-DD" || due_date == "Set"
                            {
                                None
                            } else {
                                Some(due_date.as_str())
                            };
                        match client
                            .update_milestone(&project, &milestone, &title, &description, sd, dd)
                            .await
                        {
                            Ok(_) => {
                                let _ = tx.send(Event::CommandCompleted(
                                    tab,
                                    Ok(CommandOutcome::Mutated),
                                ));
                                let _ = tx.send(Event::MilestoneUpdated);
                            }
                            Err(e) => {
                                let _ = tx.send(Event::CommandCompleted(tab, Err(e.to_string())));
                            }
                        }
                    });
                    return;
                }
            }

            // Not on submit — act on the currently selected field.
            // Non-editable fields (ReadOnly / Section) and the
            // spacer row are no-ops: pressing Enter on them must
            // never crash and must never open an editor.
            if menu.selected_idx < menu.fields.len() {
                let f = &menu.fields[menu.selected_idx];
                if f.kind == crate::app::FieldType::ReadOnly
                    || f.kind == crate::app::FieldType::Section
                {
                    app.push_modal(crate::app::Modal::EditMenu(menu));
                    return;
                }
            } else if menu.selected_idx != menu.fields.len() + 1 {
                // Spacer row between fields and submit.
                app.push_modal(crate::app::Modal::EditMenu(menu));
                return;
            }

            let field_name = if menu.selected_idx < menu.fields.len() {
                menu.fields[menu.selected_idx].label.clone()
            } else {
                String::new()
            };

            // Text fields: Enter toggles inline edit mode. Ref rows open a selector instead.
            if menu.selected_idx < menu.fields.len()
                && menu.fields[menu.selected_idx].kind == crate::app::FieldType::Text
            {
                if menu.editing {
                    menu.editing = false;
                } else {
                    menu.editing = true;
                    if let Some(f) = menu.fields.get(menu.selected_idx) {
                        menu.cursor_pos = f.value.len();
                    }
                }
                app.push_modal(crate::app::Modal::EditMenu(menu));
                return;
            }

            let is_ref_row = menu
                .fields
                .get(menu.selected_idx)
                .is_some_and(|f| f.kind == crate::app::FieldType::Ref);
            let purpose = match field_name.as_str() {
                "Create from Issue" => Some(crate::app::SelectorPurpose::CreateMrFromIssue),
                "Description Template" => Some(crate::app::SelectorPurpose::DescriptionTemplate {
                    kind: menu.entity_kind.template_kind(),
                }),
                "Project" if !is_ref_row => None,
                _ => crate::app::SelectorField::from_label(&field_name)
                    .map(crate::app::SelectorPurpose::Field),
            };
            if let Some(purpose) = purpose {
                let mut current_set = std::collections::HashSet::new();
                let field = match &purpose {
                    crate::app::SelectorPurpose::Field(field) => Some(field.clone()),
                    _ => None,
                };
                let multi_select = matches!(
                    field,
                    Some(
                        crate::app::SelectorField::Labels
                            | crate::app::SelectorField::Assignees
                            | crate::app::SelectorField::Reviewers
                    )
                );

                let target_project = menu
                    .fields
                    .iter()
                    .find(|f| f.label == "Project")
                    .map(|f| f.value.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| {
                        if !menu.entity_project.is_empty() {
                            menu.entity_project.clone()
                        } else {
                            String::new()
                        }
                    });
                let target_cache = if !target_project.is_empty() && target_project.contains('/') {
                    Some(crate::utils::cache::load_cache(&target_project).data)
                } else {
                    None
                };

                let mut all_items = Vec::new();
                let mut is_loading = true;
                let target_scope = if field != Some(crate::app::SelectorField::Project)
                    && target_project.contains('/')
                {
                    crate::scope::Scope::Repository(target_project.clone())
                } else {
                    app.scope.clone()
                };
                let reads_checkout = matches!(
                    field,
                    Some(
                        crate::app::SelectorField::SourceBranch
                            | crate::app::SelectorField::TargetBranch
                            | crate::app::SelectorField::PipelineBranch
                            | crate::app::SelectorField::CreateFrom
                            | crate::app::SelectorField::Tag
                    )
                ) && reads_checkout_refs(
                    &target_scope,
                    crate::domain::client::get_project_context().ok().as_deref(),
                );

                if field == Some(crate::app::SelectorField::Confidential) {
                    all_items = vec!["Public".to_string(), "Confidential".to_string()];
                    is_loading = false;
                } else if field == Some(crate::app::SelectorField::Severity) {
                    all_items = crate::domain::issues::Severity::ALL
                        .iter()
                        .map(|severity| severity.label().to_string())
                        .chain(std::iter::once(crate::entity_editor::NO_VALUE.to_string()))
                        .collect();
                    is_loading = false;
                } else if field == Some(crate::app::SelectorField::DraftStatus) {
                    all_items = vec!["Draft".to_string(), "Ready".to_string()];
                    is_loading = false;
                    let is_new_entity = entity_iid == 0 || entity_type.starts_with("new_");
                    if is_new_entity {
                        let current_val = menu.fields[menu.selected_idx].value.clone();
                        if !current_val.is_empty() {
                            current_set.insert(current_val);
                        } else {
                            current_set.insert("Ready".to_string());
                        }
                    } else if let Some(mr) = app.mrs.items().iter().find(|m| m.iid == entity_iid) {
                        current_set.insert(if mr.draft {
                            "Draft".to_string()
                        } else {
                            "Ready".to_string()
                        });
                    }
                } else if field == Some(crate::app::SelectorField::MrPipeline) {
                    all_items = vec!["Yes".to_string(), "No".to_string()];
                    is_loading = false;
                    let is_new_entity = entity_iid == 0 || entity_type.starts_with("new_");
                    if is_new_entity {
                        let current_val = menu.fields[menu.selected_idx].value.clone();
                        if !current_val.is_empty() {
                            current_set.insert(current_val);
                        } else {
                            current_set.insert("No".to_string());
                        }
                    }
                } else if field == Some(crate::app::SelectorField::Labels) {
                    if let Some(ref tc) = target_cache {
                        if !tc.labels.is_empty() {
                            all_items = tc.labels.clone();
                            is_loading = false;
                        }
                    } else if !app.cached_labels.is_empty() {
                        all_items = app.cached_labels.clone();
                        is_loading = false;
                    }
                } else if matches!(
                    field,
                    Some(
                        crate::app::SelectorField::Assignees | crate::app::SelectorField::Reviewers
                    )
                ) {
                    if let Some(ref tc) = target_cache {
                        if !tc.members.is_empty() {
                            all_items = tc.members.clone();
                            is_loading = false;
                        }
                    } else if !app.cached_members.is_empty() {
                        all_items = app.cached_members.clone();
                        is_loading = false;
                    }
                } else if field == Some(crate::app::SelectorField::Milestone) {
                    if let Some(ref tc) = target_cache
                        && !tc.milestones.is_empty()
                    {
                        all_items = tc
                            .milestones
                            .iter()
                            .map(|m| m.title.clone())
                            .filter(|t| t != "--")
                            .collect();
                        is_loading = false;
                    }
                    if all_items.is_empty() {
                        all_items = app
                            .milestones
                            .items()
                            .iter()
                            .filter(|m| {
                                target_project.is_empty()
                                    || m.project_path == target_project
                                    || m.project_path.is_empty()
                            })
                            .map(|m| m.title.clone())
                            .filter(|t| t != "--")
                            .collect();
                        if !all_items.is_empty() && !target_project.contains('/') {
                            is_loading = false;
                        }
                    }
                } else if matches!(
                    field,
                    Some(
                        crate::app::SelectorField::SourceBranch
                            | crate::app::SelectorField::TargetBranch
                            | crate::app::SelectorField::PipelineBranch
                            | crate::app::SelectorField::CreateFrom
                    )
                ) {
                    let branch_names: Vec<String> = if let Some(tc) = &target_cache {
                        tc.branches.iter().map(|b| b.name.clone()).collect()
                    } else {
                        app.branches
                            .items()
                            .iter()
                            .map(|b| b.name.clone())
                            .collect()
                    };
                    let current_val = menu.fields[menu.selected_idx].value.clone();
                    if !current_val.is_empty() {
                        current_set.insert(current_val);
                    }
                    if !branch_names.is_empty() {
                        all_items = branch_names;
                        if !target_project.contains('/') {
                            is_loading = false;
                        }
                    }
                } else if field == Some(crate::app::SelectorField::WorkflowFile) {
                    all_items = get_workflow_files(app.is_github());
                    is_loading = false;
                    // Pre-select any already-typed value
                    let current_val = menu.fields[menu.selected_idx].value.clone();
                    if !current_val.is_empty() {
                        current_set.insert(current_val);
                    }
                } else if field_name.starts_with("Input: ") {
                    let input_name = field_name.strip_prefix("Input: ").unwrap_or("");
                    if let Some(input) = menu.workflow_inputs.iter().find(|i| i.name == input_name)
                    {
                        use crate::domain::workflow_inputs::WorkflowInputType;
                        match input.input_type {
                            WorkflowInputType::Choice => {
                                all_items = input.options.clone();
                            }
                            WorkflowInputType::Boolean => {
                                all_items = vec!["true".to_string(), "false".to_string()];
                            }
                            _ => {}
                        }
                        is_loading = false;
                    }
                    let current_val = menu.fields[menu.selected_idx].value.clone();
                    if !current_val.is_empty() {
                        current_set.insert(current_val);
                    }
                } else if field == Some(crate::app::SelectorField::Tag) {
                    all_items = app
                        .releases
                        .items()
                        .iter()
                        .map(|r| r.tag_name.clone())
                        .collect();
                    all_items.sort();
                    is_loading = reads_checkout && app.gitlab_client.is_some();
                    let current_val = menu.fields[menu.selected_idx].value.clone();
                    if !current_val.is_empty() {
                        current_set.insert(current_val);
                    }
                } else if matches!(purpose, crate::app::SelectorPurpose::CreateMrFromIssue) {
                    let issues: Vec<String> = app
                        .issues
                        .items()
                        .iter()
                        .filter(|i| i.state == "opened" || i.state == "open")
                        .map(|i| format!("#{} {}", i.iid, i.title))
                        .collect();
                    all_items = issues;
                    is_loading = false;
                } else if let crate::app::SelectorPurpose::DescriptionTemplate { kind } = &purpose {
                    let templates = list_templates(*kind);
                    let template_names: Vec<String> =
                        std::iter::once(BLANK_TEMPLATE_CHOICE.to_string())
                            .chain(templates.iter().map(|(n, _)| n.clone()))
                            .collect();
                    all_items = template_names;
                    is_loading = false;
                } else if field == Some(crate::app::SelectorField::Project) {
                    let mut known = Vec::new();
                    for i in app.issues.items() {
                        if !i.project_path.is_empty() {
                            known.push(i.project_path.clone());
                        }
                    }
                    for m in app.mrs.items() {
                        if !m.project_path.is_empty() {
                            known.push(m.project_path.clone());
                        }
                    }
                    for p in app.pipelines.items() {
                        if !p.project_path.is_empty() {
                            known.push(p.project_path.clone());
                        }
                    }
                    for ms in app.milestones.items() {
                        if !ms.project_path.is_empty() {
                            known.push(ms.project_path.clone());
                        }
                    }
                    known.sort();
                    known.dedup();
                    all_items = known;
                    if !app.scope.is_group() {
                        is_loading = false;
                    }
                    let current_val = menu.fields[menu.selected_idx].value.clone();
                    if !current_val.is_empty() {
                        current_set.insert(current_val);
                    }
                }

                if entity_iid == 0 || entity_type.starts_with("new_") {
                    let current_val = menu.fields[menu.selected_idx].value.clone();
                    if !current_val.is_empty()
                        && !matches!(
                            field,
                            Some(
                                crate::app::SelectorField::DraftStatus
                                    | crate::app::SelectorField::MrPipeline
                                    | crate::app::SelectorField::Project
                            )
                        )
                    {
                        if multi_select {
                            for item in current_val.split(',') {
                                let trimmed = item.trim().to_string();
                                if !trimmed.is_empty() {
                                    current_set.insert(trimmed);
                                }
                            }
                        } else {
                            current_set.insert(current_val);
                        }
                    }
                } else if entity_type == "issue"
                    && matches!(
                        field,
                        Some(
                            crate::app::SelectorField::IssueType
                                | crate::app::SelectorField::Severity
                                | crate::app::SelectorField::Epic
                        )
                    )
                {
                    let pending = menu.fields[menu.selected_idx].value.trim();
                    // An issue that opened without a type keeps the cursor on
                    // the first type: `--` is listed last.
                    let opened_without_type = field == Some(crate::app::SelectorField::IssueType)
                        && pending == crate::entity_editor::NO_VALUE
                        && menu
                            .initial_fields
                            .get(field_name.as_str())
                            .map(|v| v.trim())
                            == Some(crate::entity_editor::NO_VALUE);
                    if !opened_without_type {
                        current_set.insert(pending.to_string());
                    }
                } else if entity_type == "issue" {
                    if let Some(issue) = app.issues.items().iter().find(|i| i.iid == entity_iid) {
                        match field {
                            Some(crate::app::SelectorField::Labels) => {
                                for l in &issue.labels {
                                    current_set.insert(l.clone());
                                }
                            }
                            Some(crate::app::SelectorField::Assignees) => {
                                for a in &issue.assignees {
                                    current_set.insert(format!("@{}", a.username));
                                }
                            }
                            Some(crate::app::SelectorField::Milestone) => {
                                if let Some(m) = &issue.milestone {
                                    current_set.insert(m.title.clone());
                                }
                            }
                            _ => {}
                        }
                    }
                } else if entity_type == "mr"
                    && let Some(mr) = app.mrs.items().iter().find(|m| m.iid == entity_iid)
                {
                    match field {
                        Some(crate::app::SelectorField::Labels) => {
                            for l in &mr.labels {
                                current_set.insert(l.clone());
                            }
                        }
                        Some(crate::app::SelectorField::Assignees) => {
                            for a in &mr.assignees {
                                current_set.insert(format!("@{}", a.username));
                            }
                        }
                        Some(crate::app::SelectorField::Reviewers) => {
                            for r in &mr.reviewers {
                                current_set.insert(format!("@{}", r.username));
                            }
                        }
                        Some(crate::app::SelectorField::Milestone) => {
                            if let Some(m) = &mr.milestone {
                                current_set.insert(m.title.clone());
                            }
                        }
                        Some(crate::app::SelectorField::TargetBranch) => {
                            current_set.insert(mr.target_branch.clone());
                        }
                        _ => {}
                    }
                }

                let start_idx = if multi_select {
                    0
                } else {
                    current_set
                        .iter()
                        .next()
                        .and_then(|sel| all_items.iter().position(|a| a == sel))
                        .unwrap_or(0)
                };

                let request =
                    (is_loading && app.gitlab_client.is_some()).then(|| app.next_request_tag());
                let sel = crate::app::Selector {
                    title: format!("Select {field_name}"),
                    all_items,
                    selected_items: current_set,
                    cursor_idx: start_idx,
                    search_query: String::new(),
                    is_filtering: false,
                    is_loading,
                    entity_iid,
                    entity_type: entity_type.clone(),
                    purpose,
                    multi_select,
                    state: {
                        let mut s = ListState::default();
                        s.select(Some(0));
                        s
                    },
                    request,
                };

                app.push_modal(crate::app::Modal::EditMenu(menu));
                app.open_selector(sel);

                if let (Some(request), Some(client)) = (request, &app.gitlab_client) {
                    let client = client.clone();
                    let scope = target_scope;
                    let issue_project = if target_project.is_empty() {
                        app.scope.as_str().to_string()
                    } else {
                        target_project.clone()
                    };
                    let tx = app.scoped_sender(tx.clone());
                    fx.spawn(async move {
                        if field == Some(crate::app::SelectorField::Epic) {
                            let epics = client
                                .list_epics(&issue_project)
                                .await
                                .map_err(|e| e.to_string());
                            let _ = tx.send(Event::EpicsFetched { request, epics });
                            return;
                        }
                        let res = match field {
                            Some(crate::app::SelectorField::IssueType) => {
                                client.list_issue_types(&issue_project).await.map(|types| {
                                    types
                                        .iter()
                                        .map(|t| t.name().to_string())
                                        .chain(std::iter::once(
                                            crate::entity_editor::NO_VALUE.to_string(),
                                        ))
                                        .collect()
                                })
                            }
                            Some(crate::app::SelectorField::Labels) => client
                                .fetch_labels(&scope)
                                .await
                                .map(|labels| labels.into_iter().map(|l| l.name).collect()),
                            Some(
                                crate::app::SelectorField::Assignees
                                | crate::app::SelectorField::Reviewers,
                            ) => client.fetch_members(&scope).await,
                            Some(crate::app::SelectorField::Milestone) => {
                                client.fetch_milestones(&scope).await
                            }
                            Some(
                                crate::app::SelectorField::SourceBranch
                                | crate::app::SelectorField::TargetBranch
                                | crate::app::SelectorField::PipelineBranch
                                | crate::app::SelectorField::CreateFrom,
                            ) => {
                                let remote = client.fetch_branches(&scope).await;
                                if reads_checkout {
                                    let local =
                                        client.list_local_branches().await.unwrap_or_default();
                                    merge_branches(remote, local)
                                } else {
                                    remote
                                }
                            }
                            Some(crate::app::SelectorField::Tag) => {
                                Ok(client.list_local_tags().await.unwrap_or_default())
                            }
                            Some(crate::app::SelectorField::Project) => {
                                client.fetch_projects(&scope).await
                            }
                            _ => Ok(Vec::new()),
                        };
                        let _ = tx.send(Event::SelectorItemsFetched {
                            request,
                            items: res.map_err(|e| e.to_string()),
                        });
                    });
                }
                return;
            }

            if field_name == "Description" || field_name == "Release Notes" {
                // For new entities with empty description, show template selector
                if entity_iid == 0 || entity_type.starts_with("new_") {
                    let raw_val = menu.fields[menu.selected_idx].value.clone();
                    if raw_val.trim().is_empty() {
                        let kind = menu.entity_kind.template_kind();
                        let templates = list_templates(kind);
                        if !templates.is_empty() {
                            let template_names: Vec<String> =
                                std::iter::once(BLANK_TEMPLATE_CHOICE.to_string())
                                    .chain(templates.iter().map(|(n, _)| n.clone()))
                                    .collect();
                            let sel = crate::app::Selector {
                                title: format!(" Select {} Template ", kind.title()),
                                all_items: template_names,
                                selected_items: std::collections::HashSet::new(),
                                cursor_idx: 0,
                                search_query: String::new(),
                                is_filtering: false,
                                is_loading: false,
                                entity_iid: 0,
                                entity_type: entity_type.clone(),
                                purpose: crate::app::SelectorPurpose::DescriptionTemplate { kind },
                                multi_select: false,
                                state: {
                                    let mut s = ListState::default();
                                    s.select(Some(0));
                                    s
                                },
                                request: None,
                            };
                            app.push_modal(crate::app::Modal::EditMenu(menu));
                            app.open_selector(sel);
                            return;
                        }
                    }
                }
                // Otherwise inline editing handles Description — Enter does nothing
                app.push_modal(crate::app::Modal::EditMenu(menu));
                return;
            }

            if field_name == "Due Date" || field_name == "Start Date" {
                let current_val = if entity_iid == 0 || entity_type.starts_with("new_") {
                    menu.fields[menu.selected_idx].value.clone()
                } else if entity_type == "issue" {
                    app.issues
                        .items()
                        .iter()
                        .find(|i| i.iid == entity_iid)
                        .and_then(|i| i.due_date.clone())
                        .unwrap_or_default()
                } else if entity_type == "milestone" {
                    let m = app.milestones.items().iter().find(|m| m.iid == entity_iid);
                    if field_name == "Start Date" {
                        m.and_then(|m| m.start_date.clone()).unwrap_or_default()
                    } else {
                        m.and_then(|m| m.due_date.clone()).unwrap_or_default()
                    }
                } else {
                    String::new()
                };
                let action = if entity_iid != 0 && !entity_type.starts_with("new_") {
                    let ft = match field_name.as_str() {
                        "Due Date" => "due_date",
                        "Start Date" => "start_date",
                        _ => "",
                    };
                    crate::app::DatePickerAction::EditField {
                        entity_iid,
                        entity_type: entity_type.clone(),
                        field_type: ft.to_string(),
                    }
                } else {
                    crate::app::DatePickerAction::EditNewField {
                        field_idx: menu.selected_idx,
                    }
                };
                let dp = crate::app::DatePicker::new(
                    format!(" Select {field_name}"),
                    &current_val,
                    action,
                );
                app.push_modal(crate::app::Modal::EditMenu(menu));
                app.open_date_picker(dp);
                return;
            }

            if field_name == "Weight"
                || field_name == "Variables"
                || field_name == "Inputs"
                || field_name == "Release Name"
            {
                let current_val = if entity_iid == 0 || entity_type.starts_with("new_") {
                    menu.fields[menu.selected_idx].value.clone()
                } else {
                    let field_type = match field_name.as_str() {
                        "Title" => "title",
                        "Target Branch" => "target_branch",
                        "Weight" => "weight",
                        _ => "",
                    };
                    match field_type {
                        "title" => {
                            if entity_type == "issue" {
                                app.issues
                                    .items()
                                    .iter()
                                    .find(|i| i.iid == entity_iid)
                                    .map(|i| i.title.clone())
                                    .unwrap_or_default()
                            } else if entity_type == "milestone" {
                                app.milestones
                                    .items()
                                    .iter()
                                    .find(|m| m.iid == entity_iid)
                                    .map(|m| m.title.clone())
                                    .unwrap_or_default()
                            } else {
                                app.mrs
                                    .items()
                                    .iter()
                                    .find(|m| m.iid == entity_iid)
                                    .map(|m| m.title.clone())
                                    .unwrap_or_default()
                            }
                        }
                        "target_branch" => app
                            .mrs
                            .items()
                            .iter()
                            .find(|m| m.iid == entity_iid)
                            .map(|m| m.target_branch.clone())
                            .unwrap_or_default(),
                        "weight" => {
                            let pending = menu.fields[menu.selected_idx].value.trim();
                            if pending == crate::entity_editor::NO_VALUE {
                                String::new()
                            } else {
                                pending.to_string()
                            }
                        }
                        _ => String::new(),
                    }
                };

                let action = crate::app::TextInputAction::EditNewField {
                    field_idx: menu.selected_idx,
                };

                let ti =
                    crate::app::TextInput::new(format!("Edit {field_name}"), current_val, action);

                app.push_modal(crate::app::Modal::EditMenu(menu));
                app.open_text_input(ti);
            }
        }
        KeyCode::Backspace => {
            if menu.editing {
                let field_name = if menu.selected_idx < menu.fields.len() {
                    menu.fields[menu.selected_idx].label.clone()
                } else {
                    String::new()
                };
                if (field_name == "Title"
                    || field_name == "Name"
                    || field_name == "Release Name"
                    || field_name == "Branch Name"
                    || field_name == "Description"
                    || field_name == "Release Notes")
                    && let Some(f) = menu.fields.get_mut(menu.selected_idx)
                    && let Some((byte_idx, _)) =
                        f.value[..menu.cursor_pos].char_indices().next_back()
                {
                    f.value.remove(byte_idx);
                    menu.cursor_pos = byte_idx;
                }
            }
            app.push_modal(crate::app::Modal::EditMenu(menu));
        }
        KeyCode::Char(c) if key_event.modifiers.contains(KeyModifiers::CONTROL) && c == 'e' => {
            let field_name = if menu.selected_idx < menu.fields.len() {
                menu.fields[menu.selected_idx].label.clone()
            } else {
                String::new()
            };
            if field_name == "Description" || field_name == "Release Notes" {
                let desc = if let Some(f) = menu.fields.iter().find(|f| {
                    (f.label == "Description" || f.label == "Release Notes")
                        && f.kind == crate::app::FieldType::Text
                }) {
                    f.value.clone()
                } else {
                    String::new()
                };
                app.push_modal(crate::app::Modal::EditMenu(menu));
                fx.suspend(ForegroundJob::Edit {
                    text: desc,
                    file_suffix: ".md".to_string(),
                    purpose: EditPurpose::MenuDescription,
                });
            } else {
                app.push_modal(crate::app::Modal::EditMenu(menu));
            }
        }
        KeyCode::Char(c) => {
            if menu.editing {
                let field_name = if menu.selected_idx < menu.fields.len() {
                    menu.fields[menu.selected_idx].label.clone()
                } else {
                    String::new()
                };
                if (field_name == "Title"
                    || field_name == "Name"
                    || field_name == "Release Name"
                    || field_name == "Branch Name"
                    || field_name == "Description"
                    || field_name == "Release Notes")
                    && let Some(f) = menu.fields.get_mut(menu.selected_idx)
                {
                    f.value.insert(menu.cursor_pos, c);
                    menu.cursor_pos += c.len_utf8();
                }
            }
            app.push_modal(crate::app::Modal::EditMenu(menu));
        }
        _ => {
            app.push_modal(crate::app::Modal::EditMenu(menu));
        }
    }
}

/// Only the checkout glab-tui runs in has local refs worth offering, and only
/// when the target is that same repository.
fn reads_checkout_refs(target: &crate::scope::Scope, checkout: Option<&str>) -> bool {
    match (target, checkout) {
        (crate::scope::Scope::Repository(project), Some(checkout)) => {
            project.eq_ignore_ascii_case(checkout)
        }
        _ => false,
    }
}

/// Host branches first, then checkout branches the host does not list. A host
/// failure still yields the checkout's branches when it has any.
fn merge_branches(
    remote: anyhow::Result<Vec<String>>,
    local: Vec<String>,
) -> anyhow::Result<Vec<String>> {
    match remote {
        Ok(mut names) => {
            let local_only: Vec<String> = local
                .into_iter()
                .filter(|name| !names.contains(name))
                .collect();
            names.extend(local_only);
            Ok(names)
        }
        Err(_) if !local.is_empty() => Ok(local),
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_key_value_pairs() {
        let input = "key1:val1,key2:val2, replicas:int(3), debug:bool(false) ";
        let pairs = parse_key_value_pairs(input);
        assert_eq!(
            pairs,
            vec![
                ("key1".to_string(), "val1".to_string()),
                ("key2".to_string(), "val2".to_string()),
                ("replicas".to_string(), "int(3)".to_string()),
                ("debug".to_string(), "bool(false)".to_string())
            ]
        );
    }

    #[test]
    fn enter_on_a_selector_row_opens_the_picker_for_that_row() {
        use crate::app::{EditEntityKind, EditMenu, Field, SelectorField, SelectorPurpose};
        let rows = [
            ("Create from Issue", SelectorPurpose::CreateMrFromIssue),
            (
                "Target Branch",
                SelectorPurpose::Field(SelectorField::TargetBranch),
            ),
            ("Project", SelectorPurpose::Field(SelectorField::Project)),
        ];
        for (label, expected) in rows {
            let mut app = App::default();
            app.open_edit_menu(EditMenu {
                title: "New MR".to_string(),
                entity_project: "g/p".to_string(),
                fields: vec![Field::ref_field(label, String::new())],
                initial_fields: std::collections::HashMap::new(),
                selected_idx: 0,
                entity_iid: 0,
                entity_kind: EditEntityKind::CreateMr,
                state: ListState::default(),
                workflow_inputs: vec![],
                cursor_pos: 0,
                editing: false,
                desc_scroll: 0,
                source_on_forge: false,
            });
            let tx = app.tx.clone();
            let mut fx = Effects::default();
            let enter = KeyPress::from(crossterm::event::KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::NONE,
            ));
            handle_key(&mut app, &enter, &tx, &mut fx);
            assert_eq!(
                app.selector().map(|s| s.purpose.clone()),
                Some(expected),
                "{label}"
            );
        }
    }

    #[tokio::test]
    async fn submitting_an_unlisted_milestone_keeps_the_typed_fields() {
        let mut app = App::default();
        app.gitlab_client = Some(crate::domain::client::GitlabClient {
            is_github: false,
            backend: crate::backend::create_backend(false),
            tx: None,
            page_size: 10,
            api_per_page: 10,
            show_read_notifications: false,
            opened_pipeline: None,
        });
        app.push_modal(crate::app::Modal::EditMenu(Box::new(
            crate::app::EditMenu {
                title: "Edit Milestone %3".to_string(),
                entity_project: "acme/alpha".to_string(),
                fields: vec![
                    crate::app::Field::text("Title", "Typed title".to_string()),
                    crate::app::Field::text("Description", "Typed description".to_string()),
                ],
                initial_fields: std::collections::HashMap::new(),
                selected_idx: 0,
                entity_iid: 3,
                entity_kind: crate::app::EditEntityKind::EditMilestone,
                state: ratatui::widgets::ListState::default(),
                workflow_inputs: vec![],
                cursor_pos: 0,
                editing: false,
                desc_scroll: 0,
                source_on_forge: false,
            },
        )));
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut fx = Effects::default();
        let ctrl_x = KeyPress::from(crossterm::event::KeyEvent::new(
            KeyCode::Char('x'),
            KeyModifiers::CONTROL,
        ));

        handle_key(&mut app, &ctrl_x, &tx, &mut fx);

        let menu = app.edit_menu().expect("edit menu still open");
        let values: Vec<&str> = menu.fields.iter().map(|f| f.value.as_str()).collect();
        assert_eq!(values, vec!["Typed title", "Typed description"]);
        assert_eq!(
            app.toast_notice().map(|n| n.text()),
            Some("Milestone 3 is not listed; refresh the Milestones tab")
        );
        assert!(fx.into_vec().is_empty(), "no update may be sent");
    }

    fn listed_issue(fields: serde_json::Value) -> crate::domain::issues::Issue {
        let mut issue = serde_json::json!({
            "iid": 7, "title": "t", "state": "opened", "updated_at": "",
            "author": { "username": "u" }
        });
        issue
            .as_object_mut()
            .expect("issue fixture is an object")
            .extend(fields.as_object().expect("fields are an object").clone());
        serde_json::from_value(issue).expect("issue fixture")
    }

    /// Submits an issue edit menu on `project` whose rows went from
    /// `initial` to `now`.
    fn submit_issue_edit(
        app: &mut App,
        project: &str,
        initial: &[(&str, &str)],
        now: &[(&str, &str)],
    ) -> Effects {
        app.gitlab_client = Some(crate::domain::client::GitlabClient {
            is_github: false,
            backend: crate::backend::create_backend(false),
            tx: None,
            page_size: 10,
            api_per_page: 10,
            show_read_notifications: false,
            opened_pipeline: None,
        });
        app.push_modal(crate::app::Modal::EditMenu(Box::new(
            crate::app::EditMenu {
                title: "Edit Issue #7".to_string(),
                entity_project: project.to_string(),
                fields: now
                    .iter()
                    .map(|(label, value)| crate::app::Field::text(label, value.to_string()))
                    .collect(),
                initial_fields: initial
                    .iter()
                    .map(|(label, value)| (label.to_string(), value.to_string()))
                    .collect(),
                selected_idx: 0,
                entity_iid: 7,
                entity_kind: crate::app::EditEntityKind::EditIssue,
                state: ratatui::widgets::ListState::default(),
                workflow_inputs: vec![],
                cursor_pos: 0,
                editing: false,
                desc_scroll: 0,
                source_on_forge: false,
            },
        )));
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut fx = Effects::default();
        let ctrl_x = KeyPress::from(crossterm::event::KeyEvent::new(
            KeyCode::Char('x'),
            KeyModifiers::CONTROL,
        ));
        handle_key(app, &ctrl_x, &tx, &mut fx);
        fx
    }

    #[tokio::test]
    async fn an_issue_edit_in_a_group_is_checked_against_its_own_project_issue() {
        let mut app = App::default();
        app.scope = crate::scope::Scope::Group("acme".to_string());
        app.issues.set_items(vec![
            listed_issue(
                serde_json::json!({ "project_path": "acme/alpha", "issue_type": "issue" }),
            ),
            listed_issue(
                serde_json::json!({ "project_path": "acme/beta", "issue_type": "incident" }),
            ),
        ]);

        let fx = submit_issue_edit(
            &mut app,
            "acme/beta",
            &[("Severity", "--")],
            &[("Severity", "S1")],
        );

        assert_eq!(app.toast_notice().map(|n| n.text()), None);
        assert!(app.edit_menu().is_none(), "the edit is sent");
        assert!(!fx.into_vec().is_empty(), "the update task is queued");
    }

    #[tokio::test]
    async fn a_weight_removal_leaves_the_listed_weight_until_the_host_confirms_it() {
        let mut app = App::default();
        app.issues
            .set_items(vec![listed_issue(serde_json::json!({ "weight": 5 }))]);

        let fx = submit_issue_edit(&mut app, "", &[("Weight", "5")], &[("Weight", "")]);

        assert!(!fx.into_vec().is_empty(), "the update task is queued");
        assert_eq!(
            app.issues
                .items()
                .iter()
                .map(|i| i.weight)
                .collect::<Vec<_>>(),
            [Some(5)]
        );
    }

    #[tokio::test]
    async fn a_type_change_on_an_issue_no_longer_listed_keeps_the_menu_open() {
        let mut app = App::default();
        app.issues.set_items(vec![listed_issue(
            serde_json::json!({ "project_path": "acme/alpha" }),
        )]);

        let fx = submit_issue_edit(
            &mut app,
            "acme/beta",
            &[("Title", "t"), ("Type", "issue")],
            &[("Title", "t"), ("Type", "incident")],
        );

        let menu = app.edit_menu().expect("edit menu still open");
        let values: Vec<&str> = menu.fields.iter().map(|f| f.value.as_str()).collect();
        assert_eq!(values, vec!["t", "incident"]);
        assert_eq!(
            app.toast_notice().map(|n| n.text()),
            Some(
                "Issue #7 is not listed; refresh the Issues tab to change its type, severity or epic"
            )
        );
        assert!(fx.into_vec().is_empty(), "no update may be sent");
    }

    #[tokio::test]
    async fn a_title_change_on_an_issue_no_longer_listed_is_still_sent() {
        let mut app = App::default();

        let fx = submit_issue_edit(
            &mut app,
            "acme/beta",
            &[("Title", "t"), ("Type", "issue")],
            &[("Title", "renamed"), ("Type", "issue")],
        );

        assert_eq!(app.toast_notice().map(|n| n.text()), None);
        assert!(app.edit_menu().is_none(), "the edit is sent");
        assert!(!fx.into_vec().is_empty(), "the update task is queued");
    }

    #[test]
    fn submitting_release_with_empty_tag_keeps_menu_open_and_shows_error() {
        let mut app = App::default();
        app.push_modal(crate::app::Modal::EditMenu(Box::new(
            crate::app::EditMenu {
                title: "New Release".to_string(),
                entity_project: "acme/alpha".to_string(),
                fields: vec![
                    crate::app::Field::text("Tag", "".to_string()),
                    crate::app::Field::text("Release Name", "v1.0".to_string()),
                    crate::app::Field::text("Release Notes", "Notes".to_string()),
                ],
                initial_fields: std::collections::HashMap::new(),
                selected_idx: 0,
                entity_iid: 0,
                entity_kind: crate::app::EditEntityKind::CreateRelease,
                state: ratatui::widgets::ListState::default(),
                workflow_inputs: vec![],
                cursor_pos: 0,
                editing: false,
                desc_scroll: 0,
                source_on_forge: false,
            },
        )));
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut fx = Effects::default();
        let ctrl_x = KeyPress::from(crossterm::event::KeyEvent::new(
            KeyCode::Char('x'),
            crossterm::event::KeyModifiers::CONTROL,
        ));

        handle_key(&mut app, &ctrl_x, &tx, &mut fx);

        assert!(app.edit_menu().is_some(), "edit menu must remain open");
        assert_eq!(
            app.toast_notice().map(|n| n.text()),
            Some("A release needs a tag")
        );
    }

    fn names(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn checkout_refs_are_read_for_the_matching_repository_ignoring_case() {
        let target = crate::scope::Scope::Repository("Acme/Alpha".to_string());

        assert!(reads_checkout_refs(&target, Some("acme/alpha")));
    }

    #[test]
    fn checkout_refs_are_not_read_for_a_group_a_different_repository_or_no_checkout() {
        let repo = crate::scope::Scope::Repository("acme/alpha".to_string());
        let group = crate::scope::Scope::Group("acme/alpha".to_string());

        assert!(!reads_checkout_refs(&group, Some("acme/alpha")));
        assert!(!reads_checkout_refs(&repo, Some("acme/beta")));
        assert!(!reads_checkout_refs(&repo, None));
    }

    #[test]
    fn merged_branches_list_host_branches_then_local_only_ones() {
        let merged = merge_branches(
            Ok(names(&["main", "release"])),
            names(&["wip", "main", "fix"]),
        )
        .unwrap();

        assert_eq!(merged, names(&["main", "release", "wip", "fix"]));
    }

    #[test]
    fn merged_branches_fall_back_to_local_when_the_host_fails() {
        let merged = merge_branches(Err(anyhow::anyhow!("HTTP 502")), names(&["wip"])).unwrap();

        assert_eq!(merged, names(&["wip"]));
    }

    #[test]
    fn merged_branches_propagate_the_host_error_without_local_branches() {
        let err = merge_branches(Err(anyhow::anyhow!("HTTP 502")), Vec::new()).unwrap_err();

        assert_eq!(err.to_string(), "HTTP 502");
    }

    fn open_tag_selector(scope: crate::scope::Scope, entity_project: &str) -> (App, Effects) {
        let mut app = App::default();
        app.scope = scope;
        app.gitlab_client = Some(crate::domain::client::GitlabClient {
            is_github: false,
            backend: crate::backend::create_backend(false),
            tx: None,
            page_size: 10,
            api_per_page: 10,
            show_read_notifications: false,
            opened_pipeline: None,
        });
        app.releases.set_items(vec![
            serde_json::from_value(serde_json::json!({
                "name": "v1.0.0",
                "tag_name": "v1.0.0",
                "released_at": "2026-01-01T00:00:00Z",
                "description": "",
            }))
            .unwrap(),
        ]);
        app.push_modal(crate::app::Modal::EditMenu(Box::new(
            crate::app::EditMenu {
                title: "New Release".to_string(),
                entity_project: entity_project.to_string(),
                fields: vec![crate::app::Field::ref_field("Tag", String::new())],
                initial_fields: std::collections::HashMap::new(),
                selected_idx: 0,
                entity_iid: 0,
                entity_kind: crate::app::EditEntityKind::CreateRelease,
                state: ratatui::widgets::ListState::default(),
                workflow_inputs: vec![],
                cursor_pos: 0,
                editing: false,
                desc_scroll: 0,
                source_on_forge: false,
            },
        )));
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut fx = Effects::default();
        let enter = KeyPress::from(crossterm::event::KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        ));

        handle_key(&mut app, &enter, &tx, &mut fx);

        (app, fx)
    }

    #[tokio::test]
    async fn tag_selector_outside_the_checkout_repository_lists_only_release_tags() {
        let (app, fx) = open_tag_selector(
            crate::scope::Scope::Repository("acme/not-this-checkout".to_string()),
            "acme/not-this-checkout",
        );

        let selector = app.selector().expect("tag selector open");
        assert!(!selector.is_loading);
        assert_eq!(selector.all_items, names(&["v1.0.0"]));
        assert!(fx.into_vec().is_empty(), "no local tag read may be queued");
    }

    #[tokio::test]
    async fn tag_selector_in_group_scope_lists_only_release_tags() {
        let (app, fx) = open_tag_selector(crate::scope::Scope::Group("acme".to_string()), "");

        let selector = app.selector().expect("tag selector open");
        assert!(!selector.is_loading);
        assert_eq!(selector.all_items, names(&["v1.0.0"]));
        assert!(fx.into_vec().is_empty(), "no local tag read may be queued");
    }
}

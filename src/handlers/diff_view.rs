//! Diff view key handler, layout switching (`set_layout`), inline review
//! comments, and review threads overview.
//!
//! # Diff View & Parser Invariants
//!
//! - `DiscussionNote` / `NotePosition` live in `domain::mr`; `list_mr_notes`
//!   fetches notes via the API. Current comments live in `app.current_comments`.
//! - Diffs load through `fetch::fetch_diff_view` on a blocking thread and send
//!   `DiffFetched { diff_view, comments, viewed_files, fetched_at }`. `D`
//!   (`keybindings.mrs.view_diff`) is ignored while `app.diff_loading` is set.
//! - The parser in `DiffView::new` follows each hunk's `@@` line counts: while
//!   a hunk still owes lines, every line is content, so a removed `-- comment`
//!   or added `++ x` is never read as a file header. `\ No newline at end of
//!   file` is a `Meta` row with no line numbers. Paths are read with
//!   `parse_diff_git_paths` / `parse_patch_header_path`, keeping spaces and
//!   decoding git's C-style quoting.
//! - Gutter width is calculated in `DiffView::new` from the widest line number
//!   (floored at 4). Tabs expand to spaces at tab stops at parse time
//!   (`expand_tabs`).
//! - Leaving the diff view with pending drafts opens `SubmitDialog`
//!   (`ConfirmAction::SubmitReview(mr_iid)`) with `Submit`, `Keep drafts`,
//!   `Discard` and `Cancel`. Reviews are submitted from the dedicated
//!   submit-review overlay (`App::review_submit`, `handlers::review_submit`),
//!   never a `Selector`, so drafts are cleared only on `Event::ReviewSubmitted`.
//!
//! # Split / Unified Layout
//!
//! `App::diff_layout` (`DiffLayout`: `Auto`, `SideBySide`, `Unified`) is the
//! session's choice, never saved. `render` resolves it against the pane's
//! inner width (`DiffLayout::is_side_by_side` ->
//! `compaction::fits_side_by_side_diff`) and applies it with
//! `DiffView::set_side_by_side`, which keeps both `lines` and
//! `side_by_side_lines` built and only re-indexes the active layout
//! (`index_active_rows`). `render` leaves the layout alone while a line
//! selection is active. `1` / `2` pin side-by-side / unified, `d` pins the
//! other layout, and `0` returns to `Auto`, all via `set_layout`.
//!
//! # Word-Level Marks & Suggestions
//!
//! - `DiffView::new` pairs equal-length runs of removed/added lines in
//!   `mark_changed_words` (`mark_changed_pairs`) and stores
//!   `word_diff::changed_ranges` in `DiffLine::changed_ranges`.
//! - `format_comment_with_suggestions` in `ui::helpers` renders `` ```suggestion ``
//!   blocks as inline diffs.
//!
//! # Review Threads Overview (`T`)
//!
//! - `T` opens `App::review_threads` (`ReviewThreadsOverview`), rebuilt on
//!   every `DiffFetched`. Anchor matching goes through `DiffView::anchors_note`
//!   (old side ignored in a since-review diff); do not re-inline the predicate.
//! - `Enter` calls `DiffView::jump_to_anchor`, expanding the tree
//!   (`DiffTreeNode::expand_path_to`) or turning `hide_reviewed` off if needed.
//!   `a` reuses `Selector::comment_actions` / `Selector::comment_choice`.
//! - GitHub's `list_mr_notes` joins review comments (`pulls/{}/comments`),
//!   `reviewThreads`, and conversation comments/reviews (`gh pr view --json
//!   comments,reviews`, `parse_pr_conversation`). `NoteKind::accepts_replies`
//!   is false for `Conversation` and `ReviewSummary`.

use crate::app::App;
use crate::backend::WorktreeCheckout;
use crate::domain::review::{DraftComment, ReviewEvent};
use crate::effect::{EditPurpose, Effects, ForegroundJob};
use crate::event::{CommandOutcome, Event, WorktreeFailure};
use crate::keybinding::{KeyPress, is_shortcut};
use crate::keymap::{Action, KeyContext};
use crate::tab::Tab;
use crate::{app, handlers};
use crossterm::event::KeyCode;
use std::path::{Path, PathBuf};
use tokio::sync::mpsc::UnboundedSender;

/// Runs a review mutation in the background and reports its outcome on the
/// MRs tab.
pub(crate) fn spawn_mr_review_task(
    fx: &mut Effects,
    tx: &UnboundedSender<Event>,
    task: impl Future<Output = anyhow::Result<()>> + Send + 'static,
) {
    let tx = tx.clone();
    fx.spawn(async move {
        let result = task
            .await
            .map(|()| CommandOutcome::Mutated)
            .map_err(|e| format!("{e:#}"));
        let _ = tx.send(Event::CommandCompleted(Tab::MergeRequests, result));
    });
}

/// Posts one diff comment right away, outside review mode, as a single-comment
/// review so it lands on its line exactly like a submitted draft would.
pub(crate) fn post_review_comment(
    app: &App,
    mr_iid: u64,
    comment: DraftComment,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) {
    let Some(client) = app.gitlab_client.clone() else {
        return;
    };
    let project = app.project_path_for_open_mr(mr_iid);
    spawn_mr_review_task(fx, tx, async move {
        client
            .submit_review(
                &project,
                mr_iid,
                ReviewEvent::Comment,
                "",
                std::slice::from_ref(&comment),
            )
            .await
    });
}

/// The local file under the diff cursor and the line to open it at: in the
/// MR/PR's worktree once one was added, else in the project's checkout.
fn local_file_at_cursor(
    app: &App,
    diff_view: &crate::app::DiffView,
) -> Result<(PathBuf, Option<u32>), String> {
    let (file, line) = diff_view
        .cursor_file_position()
        .ok_or_else(|| "there is no file under the cursor".to_string())?;
    let checkout = crate::local_checkout::for_project(&app.scope, &diff_view.project_path)?;
    let root =
        crate::local_checkout::mr_files_root(Path::new(&checkout), app.kind(), diff_view.mr_iid);
    let path = crate::local_checkout::file_in(&root, &file)
        .ok_or_else(|| format!("{file} is not a path inside {}", root.display()))?;
    if !path.is_file() {
        return Err(format!("{file} is not in {}", root.display()));
    }
    Ok((path, line))
}

/// Checks the head of MR/PR `iid` of `project` out in its worktree beside the
/// project's checkout, in the background: adds the worktree, or moves the
/// existing one to the head. Refuses at once when there is no checkout or a
/// checkout into the same worktree is still running.
pub(crate) fn spawn_check_out_mr_worktree(
    app: &mut App,
    project: String,
    iid: u64,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) {
    let Some(client) = app.gitlab_client.clone() else {
        return;
    };
    let kind = app.kind();
    let reference = format!(
        "{} {}{iid}",
        kind.term("mr_short"),
        kind.mr_reference_prefix()
    );
    let paths = crate::local_checkout::for_project(&app.scope, &project).and_then(|checkout| {
        let worktree = crate::local_checkout::mr_worktree_path(Path::new(&checkout), kind, iid)
            .ok_or_else(|| format!("{checkout} has no directory name to name a worktree after"))?;
        Ok((checkout, worktree.to_string_lossy().into_owned()))
    });
    let (checkout, worktree) = match paths {
        Ok(paths) => paths,
        Err(reason) => {
            app.show_error(format!(
                "Cannot check out {reference} in a worktree: {reason}"
            ));
            return;
        }
    };
    if !app.checking_out_worktrees.insert(worktree.clone()) {
        app.show_notice(format!("Already checking out {reference} in {worktree}"));
        return;
    }
    app.show_notice(format!("Checking out {reference} in {worktree}..."));
    let tx = tx.clone();
    fx.spawn(async move {
        let result = match client
            .check_out_mr_worktree(&project, iid, &checkout, &worktree)
            .await
        {
            Ok(WorktreeCheckout::Added) => Ok(format!("Checked out {reference} in {worktree}")),
            Ok(WorktreeCheckout::Moved) => Ok(format!(
                "Moved the {reference} worktree to its head: {worktree}"
            )),
            Err(error) => Err(WorktreeFailure {
                message: format!("Could not check out {reference} in a worktree: {error:#}"),
                failed_call_logged: crate::backend::logged_command::CommandFailed::caused(&error),
            }),
        };
        let _ = tx.send(Event::MrWorktreeCheckedOut { worktree, result });
    });
}

/// Moves the diff cursor to the next (or previous) search match.
fn step_search(diff_view: &mut crate::app::DiffView, forward: bool) {
    if diff_view.focus_on_files || diff_view.search_query.is_empty() {
        return;
    }
    if forward {
        diff_view.search_next();
    } else {
        diff_view.search_prev();
    }
    diff_view.update_selected_file_from_cursor();
}

/// Asks to submit the pending review drafts, or closes the diff when there
/// are none.
fn leave_diff_view(app: &mut App, diff_view: Box<crate::app::DiffView>) {
    if app.draft_comments.is_empty() {
        app.close_diff_view();
        return;
    }
    let dialog = crate::app::SubmitDialog::build_with_project(
        crate::app::ConfirmAction::SubmitReview(diff_view.mr_iid),
        diff_view.project_path.clone(),
        app,
    );
    app.push_modal(crate::app::Modal::Diff(diff_view));
    app.open_submit_dialog(dialog);
}

/// Keys while the MR/PR diff view is open.
pub fn handle_key(
    app: &mut App,
    key_event: &KeyPress,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) {
    let Some(mut diff_view) = app.pop_diff_view() else {
        return;
    };
    let in_selection = diff_view.selection_start.is_some();
    if diff_view.search_active {
        let keys = &app.config.keybindings;
        let is_typed_text = matches!(key_event.code, KeyCode::Char(_))
            && !is_shortcut(key_event.code, key_event.modifiers);
        if !is_typed_text && keys.matches(Action::DiffSearchNext, key_event) {
            step_search(&mut diff_view, true);
        } else if !is_typed_text && keys.matches(Action::DiffSearchPrevious, key_event) {
            step_search(&mut diff_view, false);
        } else {
            match key_event.code {
                KeyCode::Esc => {
                    diff_view.search_active = false;
                    diff_view.clear_search();
                }
                KeyCode::Enter => {
                    diff_view.search_active = false;
                }
                KeyCode::Backspace => {
                    diff_view.search_query.pop();
                    if diff_view.search_query.is_empty() {
                        diff_view.clear_search();
                    } else {
                        diff_view.search(&diff_view.search_query.clone());
                    }
                }
                KeyCode::Char(c) if !is_shortcut(key_event.code, key_event.modifiers) => {
                    diff_view.search_query.push(c);
                    diff_view.search(&diff_view.search_query.clone());
                }
                _ => {}
            }
        }
        app.push_modal(crate::app::Modal::Diff(diff_view));
        return;
    }

    if app
        .config
        .keybindings
        .matches(Action::GlobalScrollHalfPageDown, key_event)
    {
        let rows = (diff_view.viewport_height / 2).max(1);
        diff_view.move_by(true, rows, in_selection);
        app.push_modal(crate::app::Modal::Diff(diff_view));
        return;
    }
    if app
        .config
        .keybindings
        .matches(Action::GlobalScrollHalfPageUp, key_event)
    {
        let rows = (diff_view.viewport_height / 2).max(1);
        diff_view.move_by(false, rows, in_selection);
        app.push_modal(crate::app::Modal::Diff(diff_view));
        return;
    }

    match app
        .config
        .keybindings
        .resolve(KeyContext::DiffView, key_event)
    {
        Some(Action::DiffSearchNext) => {
            step_search(&mut diff_view, true);
            app.push_modal(crate::app::Modal::Diff(diff_view));
        }
        Some(Action::DiffSearchPrevious) => {
            step_search(&mut diff_view, false);
            app.push_modal(crate::app::Modal::Diff(diff_view));
        }
        Some(Action::DiffBack) => {
            if in_selection {
                diff_view.selection_start = None;
                diff_view.selection_end = None;
            } else if !diff_view.search_query.is_empty() {
                diff_view.clear_search();
            } else if !diff_view.focus_on_files {
                diff_view.focus_on_files = true;
            } else if !diff_view.file_tree_visible {
                diff_view.file_tree_visible = true;
            } else {
                leave_diff_view(app, diff_view);
                return;
            }
            app.push_modal(crate::app::Modal::Diff(diff_view));
        }
        Some(Action::DiffLayoutSideBySide) => {
            set_layout(app, &mut diff_view, app::DiffLayout::SideBySide);
            app.push_modal(crate::app::Modal::Diff(diff_view));
        }
        Some(Action::DiffLayoutUnified) => {
            set_layout(app, &mut diff_view, app::DiffLayout::Unified);
            app.push_modal(crate::app::Modal::Diff(diff_view));
        }
        Some(Action::DiffLayoutAuto) => {
            set_layout(app, &mut diff_view, app::DiffLayout::Auto);
            app.push_modal(crate::app::Modal::Diff(diff_view));
        }
        Some(Action::DiffClose) => {
            if in_selection {
                diff_view.selection_start = None;
                diff_view.selection_end = None;
            } else {
                leave_diff_view(app, diff_view);
                return;
            }
            app.push_modal(crate::app::Modal::Diff(diff_view));
        }
        Some(Action::DiffToggleFocus) => {
            diff_view.focus_on_files = !diff_view.focus_on_files;
            app.push_modal(crate::app::Modal::Diff(diff_view));
        }
        Some(Action::DiffFocusFiles) => {
            if diff_view.focus_on_files {
                if !diff_view.visible_nodes.is_empty() {
                    let node = &diff_view.visible_nodes[diff_view.selected_visible_idx];
                    if node.is_dir && node.is_expanded {
                        let path_id = node.path_id.clone();
                        diff_view.root_node.toggle_expanded(&path_id, "");
                        diff_view.rebuild_visible_nodes();
                    }
                }
            } else {
                diff_view.focus_on_files = true;
            }
            app.push_modal(crate::app::Modal::Diff(diff_view));
        }
        Some(Action::DiffFocusDiff) => {
            if diff_view.focus_on_files && !diff_view.visible_nodes.is_empty() {
                let node = &diff_view.visible_nodes[diff_view.selected_visible_idx];
                if node.is_dir && !node.is_expanded {
                    diff_view.root_node.toggle_expanded(&node.path_id, "");
                    diff_view.rebuild_visible_nodes();
                } else {
                    diff_view.focus_on_files = false;
                }
            }
            app.push_modal(crate::app::Modal::Diff(diff_view));
        }
        Some(Action::DiffOpen) => {
            if diff_view.focus_on_files {
                if !diff_view.visible_nodes.is_empty() {
                    let node = &diff_view.visible_nodes[diff_view.selected_visible_idx];
                    if node.is_dir {
                        diff_view.root_node.toggle_expanded(&node.path_id, "");
                        diff_view.rebuild_visible_nodes();
                    } else {
                        diff_view.focus_on_files = false;
                    }
                }
            } else if diff_view.file_tree_visible {
                diff_view.file_tree_visible = false;
            } else {
                diff_view.file_tree_visible = true;
                diff_view.focus_on_files = true;
            }
            app.push_modal(crate::app::Modal::Diff(diff_view));
        }
        Some(Action::DiffCollapseAll) => {
            if diff_view.focus_on_files {
                diff_view.collapse_all();
            }
            app.push_modal(crate::app::Modal::Diff(diff_view));
        }
        Some(Action::DiffExpandAll) => {
            if diff_view.focus_on_files {
                diff_view.expand_all();
            }
            app.push_modal(crate::app::Modal::Diff(diff_view));
        }
        Some(Action::DiffToggleReviewed) => {
            if !diff_view.focus_on_files {
                diff_view.update_selected_file_from_cursor();
            }
            let paths = diff_view.selected_file_paths();
            let target = if paths.len() == 1 {
                paths[0].clone()
            } else {
                format!("{} files", paths.len())
            };
            if let Some((_, marked)) = diff_view.toggle_reviewed() {
                if diff_view.persists_review_marks() {
                    app.store_review_marks(
                        &diff_view.project_path,
                        diff_view.mr_iid,
                        diff_view.review_marks(),
                    );
                } else {
                    app.store_since_review_marks(&diff_view);
                }
                if let Some(pull_request_id) = diff_view.pull_request_id.clone()
                    && app.queue_viewed_sync(&pull_request_id, &paths, marked)
                {
                    crate::fetch::spawn_viewed_sync_flush(fx, pull_request_id, tx.clone());
                }
                let (reviewed, total) = diff_view.review_progress();
                app.show_notice(format!(
                    "{} {} ({}/{} reviewed)",
                    if marked { "Reviewed" } else { "Unmarked" },
                    target,
                    reviewed,
                    total
                ));
            }
            app.push_modal(crate::app::Modal::Diff(diff_view));
        }
        Some(Action::DiffToggleHunkReviewed) => {
            toggle_hunk_reviewed(app, &mut diff_view);
            app.push_modal(crate::app::Modal::Diff(diff_view));
        }
        Some(Action::DiffToggleFold) => {
            if !diff_view.focus_on_files {
                diff_view.update_selected_file_from_cursor();
            }
            if let Some((paths, folded)) = diff_view.toggle_fold() {
                app.remember_fold_choice(&diff_view.project_path, diff_view.mr_iid, &paths, folded);
                let target = match paths.as_slice() {
                    [path] => path.clone(),
                    _ => format!("{} files", paths.len()),
                };
                let verb = if folded { "Folded" } else { "Unfolded" };
                app.show_notice(format!("{verb} {target}"));
            }
            app.push_modal(crate::app::Modal::Diff(diff_view));
        }
        Some(Action::DiffExportReview) => {
            app.push_modal(crate::app::Modal::Diff(diff_view));
            match app.copy_review_markdown() {
                Ok((drafts, threads)) => app.show_notice(format!(
                    "Copied {} and {threads} open thread(s) as Markdown",
                    crate::domain::review::draft_comments_phrase(drafts)
                )),
                Err(err) => app.show_error(format!("Could not copy the review: {err:#}")),
            }
        }
        Some(Action::DiffToggleHideReviewed) => {
            let hidden = diff_view.toggle_hide_reviewed();
            app.hide_reviewed_files = hidden;
            let (reviewed, total) = diff_view.review_progress();
            app.show_notice(if hidden {
                format!("Hiding {reviewed} reviewed file(s)")
            } else {
                format!("Showing all {total} file(s)")
            });
            app.push_modal(crate::app::Modal::Diff(diff_view));
        }
        Some(Action::DiffPreviousHunk) => {
            if !diff_view.focus_on_files {
                let current = diff_view.cursor_idx;
                if let Some(&prev_hunk) = diff_view.hunks.iter().rev().find(|&&h| h < current) {
                    diff_view.cursor_idx = prev_hunk;
                    diff_view.scroll_offset = diff_view.cursor_idx.saturating_sub(5);
                    diff_view.update_selected_file_from_cursor();
                }
            }
            app.push_modal(crate::app::Modal::Diff(diff_view));
        }
        Some(Action::DiffNextHunk) => {
            if !diff_view.focus_on_files {
                let current = diff_view.cursor_idx;
                if let Some(&next_hunk) = diff_view.hunks.iter().find(|&&h| h > current) {
                    diff_view.cursor_idx = next_hunk;
                    diff_view.scroll_offset = diff_view.cursor_idx.saturating_sub(5);
                    diff_view.update_selected_file_from_cursor();
                }
            }
            app.push_modal(crate::app::Modal::Diff(diff_view));
        }
        Some(Action::DiffToggleSideBySide) => {
            let other = if diff_view.side_by_side {
                app::DiffLayout::Unified
            } else {
                app::DiffLayout::SideBySide
            };
            set_layout(app, &mut diff_view, other);
            app.push_modal(crate::app::Modal::Diff(diff_view));
        }
        Some(Action::DiffNextLine) => {
            if diff_view.focus_on_files {
                if !diff_view.visible_nodes.is_empty() {
                    let old_idx = diff_view.selected_visible_idx;
                    diff_view.selected_visible_idx =
                        (diff_view.selected_visible_idx + 1).min(diff_view.visible_nodes.len() - 1);
                    if diff_view.selected_visible_idx != old_idx {
                        diff_view.cursor_idx = 0;
                        diff_view.scroll_offset = 0;
                        diff_view.file_tree_scroll_offset = 0;
                        diff_view.update_active_lines();
                    }
                }
            } else {
                let active_len = if diff_view.side_by_side {
                    diff_view.side_by_side_lines.len()
                } else {
                    diff_view.lines.len()
                };
                if active_len > 0 {
                    let new_idx = (diff_view.cursor_idx + 1).min(active_len - 1);
                    if in_selection {
                        diff_view.selection_end = Some(new_idx);
                    }
                    diff_view.cursor_idx = new_idx;
                    diff_view.update_selected_file_from_cursor();
                }
            }
            app.push_modal(crate::app::Modal::Diff(diff_view));
        }
        Some(Action::DiffPreviousLine) => {
            if diff_view.focus_on_files {
                if diff_view.selected_visible_idx > 0 {
                    let old_idx = diff_view.selected_visible_idx;
                    diff_view.selected_visible_idx -= 1;
                    if diff_view.selected_visible_idx != old_idx {
                        diff_view.cursor_idx = 0;
                        diff_view.scroll_offset = 0;
                        diff_view.file_tree_scroll_offset = 0;
                        diff_view.update_active_lines();
                    }
                }
            } else if diff_view.cursor_idx > 0 {
                let new_idx = diff_view.cursor_idx - 1;
                if in_selection {
                    diff_view.selection_end = Some(new_idx);
                }
                diff_view.cursor_idx = new_idx;
                diff_view.update_selected_file_from_cursor();
            }
            app.push_modal(crate::app::Modal::Diff(diff_view));
        }
        Some(Action::DiffPageDown) => {
            diff_view.move_by(true, 10, in_selection);
            app.push_modal(crate::app::Modal::Diff(diff_view));
        }
        Some(Action::DiffPageUp) => {
            diff_view.move_by(false, 10, in_selection);
            app.push_modal(crate::app::Modal::Diff(diff_view));
        }
        Some(Action::DiffSearch) => {
            if !diff_view.focus_on_files && !diff_view.search_active {
                diff_view.clear_search();
                diff_view.search_active = true;
            }
            app.push_modal(crate::app::Modal::Diff(diff_view));
        }
        Some(Action::DiffToggleSelection) => {
            if !diff_view.focus_on_files {
                if in_selection {
                    diff_view.selection_start = None;
                    diff_view.selection_end = None;
                    app.show_notice("Selection cancelled.");
                } else {
                    diff_view.selection_start = Some(diff_view.cursor_idx);
                    diff_view.selection_end = Some(diff_view.cursor_idx);
                    let keys = &app.config.keybindings;
                    let notice = format!(
                        "Selection started. Use {} and {} to extend, {} to cancel, {} to comment.",
                        keys.display(Action::DiffNextLine),
                        keys.display(Action::DiffPreviousLine),
                        keys.display(Action::DiffBack),
                        keys.display(Action::DiffComment),
                    );
                    app.show_notice(notice);
                }
            }
            app.push_modal(crate::app::Modal::Diff(diff_view));
        }
        Some(Action::DiffCommentActions) => {
            let mut selector_to_open = None;
            if diff_view.focus_on_files {
                // `a` only acts on diff-side lines; the
                // tree opening with focus on files makes
                // the very first press silently no-op.
                // Surface that explicitly via the floating
                // toast (#483).
                let keys = &app.config.keybindings;
                let error = format!(
                    "Press `{}` or `{}` to focus the diff before pressing `{}` on a line.",
                    keys.display(Action::DiffFocusDiff),
                    keys.display(Action::DiffToggleFocus),
                    keys.display(Action::DiffCommentActions),
                );
                app.show_error(error);
            } else {
                let sline = if diff_view.side_by_side {
                    diff_view
                        .side_by_side_lines
                        .get(diff_view.cursor_idx)
                        .cloned()
                } else {
                    diff_view
                        .lines
                        .get(diff_view.cursor_idx)
                        .map(|l| crate::app::SideBySideLine {
                            left: Some(l.clone()),
                            right: Some(l.clone()),
                            line_type: l.line_type,
                        })
                };

                if let Some(sline) = sline {
                    let matching_current: Vec<crate::domain::mr::DiscussionNote> = app
                        .current_comments
                        .iter()
                        .filter(|c| {
                            !c.system
                                && c.position.as_ref().is_some_and(|pos| {
                                    diff_view.anchors_note(
                                        pos,
                                        sline.left.as_ref(),
                                        sline.right.as_ref(),
                                    )
                                })
                        })
                        .cloned()
                        .collect();

                    let matching_drafts: Vec<usize> = app
                        .draft_comments
                        .iter()
                        .enumerate()
                        .filter(|(_, d)| d.matches_side(&sline))
                        .map(|(idx, _)| idx)
                        .collect();

                    if matching_current.is_empty() && matching_drafts.is_empty() {
                        // The diff overlay covers the
                        // status line in the bottom bar,
                        // so surface this via the same
                        // floating toast that API errors
                        // use (#483).
                        app.show_error("No comments on this line to interact with.".to_string());
                    } else if matching_current.len() + matching_drafts.len() == 1 {
                        if let Some(comment) = matching_current.first() {
                            let selector = crate::app::Selector::comment_actions(
                                comment,
                                diff_view.mr_iid,
                                app.is_github(),
                            );
                            match selector {
                                Some(selector) => selector_to_open = Some(selector),
                                None => app.show_error(
                                    "Review summaries cannot be replied to, edited or deleted from glab-tui.".to_string(),
                                ),
                            }
                        } else if let Some(&idx) = matching_drafts.first() {
                            // Drafts only support edit and
                            // delete — the upstream API
                            // reply/resolve semantics
                            // don't apply until the draft
                            // has been pushed.
                            selector_to_open = Some(crate::app::Selector::draft_actions(idx));
                        }
                    } else {
                        let mut items: Vec<String> = matching_current
                            .iter()
                            .filter_map(crate::app::Selector::comment_choice_item)
                            .collect();
                        items.extend(matching_drafts.iter().map(|&idx| {
                            crate::app::Selector::draft_choice_item(
                                idx,
                                &app.draft_comments[idx].body,
                            )
                        }));
                        selector_to_open = Some(crate::app::Selector::comment_choice(
                            items,
                            diff_view.mr_iid,
                        ));
                    }
                }
            }
            app.push_modal(crate::app::Modal::Diff(diff_view));
            if let Some(selector) = selector_to_open {
                app.open_selector(selector);
            }
        }
        Some(Action::DiffReviewThreads) => {
            let overview =
                crate::app::ReviewThreadsOverview::new(&app.current_comments, &diff_view);
            app.push_modal(crate::app::Modal::Diff(diff_view));
            app.open_review_threads(overview);
        }
        Some(Action::DiffComment) => {
            begin_diff_comment(app, diff_view, crate::app::CommentEntry::TextBox, fx);
        }
        Some(Action::DiffCommentInEditor) => {
            begin_diff_comment(app, diff_view, crate::app::CommentEntry::Editor, fx);
        }
        Some(Action::DiffSubmitReview) => {
            let mr_iid = diff_view.mr_iid;
            let project_path = diff_view.project_path.clone();
            app.push_modal(crate::app::Modal::Diff(diff_view));
            crate::handlers::review_submit::open(app, mr_iid, project_path);
        }
        Some(Action::DiffSuggest) => {
            let entry = diff_view.get_comment_range().map(|range| {
                let code = range
                    .lines
                    .iter()
                    .map(|l| crate::app::strip_diff_marker(&l.content))
                    .collect::<Vec<_>>()
                    .join("\n");
                let extension = std::path::Path::new(&range.file_path)
                    .extension()
                    .and_then(|s| s.to_str())
                    .unwrap_or("md");
                crate::app::CommentEntry::Suggestion {
                    code,
                    file_suffix: format!(".{extension}"),
                }
            });
            match entry {
                Some(entry) => begin_diff_comment(app, diff_view, entry, fx),
                None => app.push_modal(crate::app::Modal::Diff(diff_view)),
            }
        }
        Some(Action::DiffOpenInEditor) => {
            let file = local_file_at_cursor(app, &diff_view);
            app.push_modal(crate::app::Modal::Diff(diff_view));
            match file {
                Ok((path, line)) => {
                    app.show_notice(format!("Opening {} in $EDITOR...", path.display()));
                    fx.suspend(ForegroundJob::OpenFile { path, line });
                }
                Err(reason) => app.show_error(format!("Cannot open the file: {reason}")),
            }
        }
        Some(Action::DiffAddWorktree) => {
            let project = diff_view.project_path.clone();
            let mr_iid = diff_view.mr_iid;
            app.push_modal(crate::app::Modal::Diff(diff_view));
            spawn_check_out_mr_worktree(app, project, mr_iid, tx, fx);
        }
        _ => {
            app.push_modal(crate::app::Modal::Diff(diff_view));
            handlers::custom_commands::run_bound_diff_command(app, key_event, tx, fx);
        }
    }
}

/// Sets the diff layout for the rest of the session. A pinned layout applies to
/// the open diff at once. `Auto` is resolved against the pane width on the next
/// draw.
fn set_layout(app: &mut App, diff_view: &mut app::DiffView, layout: app::DiffLayout) {
    app.diff_layout = layout;
    let auto_key = app.config.keybindings.display(Action::DiffLayoutAuto);
    let notice = match layout {
        app::DiffLayout::Auto => "Diff layout follows the diff pane width again".to_string(),
        app::DiffLayout::SideBySide => {
            diff_view.set_side_by_side(true);
            format!(
                "Diff layout pinned to side-by-side ({auto_key} follows the diff pane width again)"
            )
        }
        app::DiffLayout::Unified => {
            diff_view.set_side_by_side(false);
            format!("Diff layout pinned to unified ({auto_key} follows the diff pane width again)")
        }
    };
    app.show_notice(notice);
}

/// A draft anchored to `range`, its body still to be written.
fn draft_at(range: &crate::app::CommentRange) -> DraftComment {
    DraftComment {
        file_path: range.file_path.clone(),
        line_num: range.line_num,
        old_line_num: range.old_line_num,
        end_line_num: range.end_line_num,
        end_old_line_num: range.end_old_line_num,
        body: String::new(),
    }
}

/// Adds `comment` to the open diff's review when one is being written,
/// otherwise posts it right away. `noun` names it in the notice.
pub(crate) fn add_diff_comment(
    app: &mut App,
    comment: DraftComment,
    noun: &str,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) {
    let Some((project, mr_iid)) = app.diff_view().map(|d| (d.project_path.clone(), d.mr_iid))
    else {
        return;
    };
    if app.in_review_mode {
        app.draft_comments.push(comment);
        app.persist_draft_comments(&project, mr_iid);
        app.show_notice(format!(
            "Added {noun}. ({} pending)",
            app.draft_comments.len()
        ));
    } else {
        post_review_comment(app, mr_iid, comment, tx, fx);
    }
}

/// Starts a comment on the cursor line or the selection, asking for its type
/// first when `[review] comment_types` lists any. A since-last-review diff
/// refuses removed lines: their numbers belong to the reviewed commit, not to
/// the base the MR/PR's comments are anchored on. It also refuses lines the
/// whole diff lacks, which the host would reject, failing the whole review.
fn begin_diff_comment(
    app: &mut App,
    mut diff_view: Box<app::DiffView>,
    entry: app::CommentEntry,
    fx: &mut Effects,
) {
    let Some(range) = diff_view.get_comment_range() else {
        app.push_modal(app::Modal::Diff(diff_view));
        return;
    };
    if diff_view.since_review.is_some() && range.line_num.is_none() {
        app.push_modal(app::Modal::Diff(diff_view));
        app.show_error(
            "Removed lines cannot be commented on in a since-last-review diff. Open the whole \
             diff to comment on them."
                .to_string(),
        );
        return;
    }
    let draft = draft_at(&range);
    if !diff_view.is_in_whole_diff(&draft) {
        app.push_modal(app::Modal::Diff(diff_view));
        app.show_error(
            "This line is not part of the whole diff (a rebase or a revert brought it into \
             this range), so it cannot be commented on."
                .to_string(),
        );
        return;
    }
    diff_view.selection_start = None;
    diff_view.selection_end = None;
    app.push_modal(app::Modal::Diff(diff_view));
    let comment_types = &app.config.review.comment_types;
    if comment_types.iter().any(|tag| !tag.trim().is_empty()) {
        let selector = app::Selector::comment_type(comment_types, draft, entry);
        app.open_selector(selector);
    } else {
        start_diff_comment(app, draft, entry, None, fx);
    }
}

/// Opens where the comment anchored like `draft` gets written.
pub(crate) fn start_diff_comment(
    app: &mut App,
    draft: DraftComment,
    entry: app::CommentEntry,
    comment_type: Option<String>,
    fx: &mut Effects,
) {
    match entry {
        app::CommentEntry::TextBox => {
            let tag = comment_type
                .as_deref()
                .map(|tag| format!("[{tag}] "))
                .unwrap_or_default();
            let title = format!(" Add {tag}Comment to {} ", draft.file_path);
            app.open_text_input(app::TextInput::new(
                title,
                String::new(),
                app::TextInputAction::AddReviewComment {
                    draft,
                    comment_type,
                },
            ));
        }
        app::CommentEntry::Editor => {
            app.show_notice("Opening editor for comment...");
            fx.suspend(ForegroundJob::Edit {
                text: String::new(),
                file_suffix: ".md".to_string(),
                purpose: EditPurpose::DiffComment {
                    draft: Box::new(draft),
                    comment_type,
                },
            });
        }
        app::CommentEntry::Suggestion { code, file_suffix } => {
            app.show_notice("Opening editor for code suggestion...");
            fx.suspend(ForegroundJob::Edit {
                text: code,
                file_suffix,
                purpose: EditPurpose::DiffSuggestion {
                    draft: Box::new(draft),
                    comment_type,
                },
            });
        }
    }
}

/// `body` prefixed with the `[type]` tag picked for it. A body opening with a
/// code fence (a suggestion) gets the tag on a line of its own, since a fence
/// only opens at the start of a line.
pub(crate) fn typed_comment_body(comment_type: Option<&str>, body: &str) -> String {
    match comment_type {
        None => body.to_string(),
        Some(tag) if body.starts_with("```") => format!("[{tag}]\n{body}"),
        Some(tag) => format!("[{tag}] {body}"),
    }
}

/// Marks or unmarks the hunk under the diff cursor and saves the marks.
fn toggle_hunk_reviewed(app: &mut App, diff_view: &mut app::DiffView) {
    if diff_view.focus_on_files {
        let keys = &app.config.keybindings;
        let error = format!(
            "Press `{}` or `{}` to focus the diff before pressing `{}` in a hunk.",
            keys.display(Action::DiffFocusDiff),
            keys.display(Action::DiffToggleFocus),
            keys.display(Action::DiffToggleHunkReviewed),
        );
        app.show_error(error);
        return;
    }
    let Some(toggle) = diff_view.toggle_hunk_reviewed() else {
        app.show_error("The cursor is not inside a hunk.".to_string());
        return;
    };
    if diff_view.persists_review_marks() {
        app.store_hunk_marks(
            &diff_view.project_path,
            diff_view.mr_iid,
            diff_view.hunk_marks(),
        );
    } else {
        app.store_since_review_marks(diff_view);
    }
    let verb = if toggle.is_reviewed {
        "Reviewed"
    } else {
        "Unmarked"
    };
    app.show_notice(format!(
        "{verb} hunk in {} ({}/{} hunks of the file reviewed)",
        toggle.file_path, toggle.reviewed_in_file, toggle.hunks_in_file
    ));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyEvent, KeyModifiers};

    fn open_diff(app: &mut App) {
        let mut view = crate::app::DiffView::new(
            1,
            "owner/repo".to_string(),
            "diff --git a/a b/b\n--- a/a\n+++ b/b\n@@ -1 +1 @@\n-old\n+new\n".to_string(),
        );
        view.focus_on_files = false;
        app.open_diff_view(view);
    }

    fn press(app: &mut App, code: KeyCode) {
        let tx = app.tx.clone();
        handle_key(
            app,
            &KeyEvent::new(code, KeyModifiers::NONE).into(),
            &tx,
            &mut Effects::default(),
        );
    }

    #[test]
    fn remapping_toggle_side_by_side_off_d_stops_d_and_arms_the_new_key() {
        let mut app = App::default();
        open_diff(&mut app);
        app.config
            .keybindings
            .set(Action::DiffToggleSideBySide, &["x"]);

        press(&mut app, KeyCode::Char('d'));
        assert!(
            !app.diff_view().unwrap().side_by_side,
            "the old default key must no longer fire the remapped action"
        );

        press(&mut app, KeyCode::Char('x'));
        assert!(
            app.diff_view().unwrap().side_by_side,
            "the new key must trigger the remapped action"
        );
    }

    #[test]
    fn the_focus_hint_names_the_keys_the_config_binds() {
        let mut app = App::default();
        open_diff(&mut app);
        app.diff_view_mut().unwrap().focus_on_files = true;
        app.config
            .keybindings
            .set(Action::DiffCommentActions, &["x"]);
        app.config.keybindings.set(Action::DiffFocusDiff, &["o"]);

        press(&mut app, KeyCode::Char('x'));

        assert_eq!(
            app.toast_notice().map(|notice| notice.text()),
            Some("Press `o` or `Tab` to focus the diff before pressing `x` on a line.")
        );
    }

    fn pending_draft() -> crate::domain::review::DraftComment {
        crate::domain::review::DraftComment {
            file_path: "b".to_string(),
            line_num: Some(1),
            old_line_num: None,
            end_line_num: None,
            end_old_line_num: None,
            body: "nit".to_string(),
        }
    }

    #[test]
    fn closing_the_diff_with_drafts_asks_to_submit_them() {
        for (key, focus_on_files) in [(KeyCode::Char('q'), false), (KeyCode::Esc, true)] {
            let mut app = App::default();
            open_diff(&mut app);
            app.diff_view_mut().unwrap().focus_on_files = focus_on_files;
            app.draft_comments = vec![pending_draft()];

            press(&mut app, key);

            assert!(app.diff_view().is_some(), "{key:?} closed the diff");
            let dialog = app.submit_dialog().expect("submit review dialog");
            assert!(
                matches!(dialog.action, crate::app::ConfirmAction::SubmitReview(1)),
                "{key:?}"
            );
        }
    }

    #[test]
    fn closing_the_diff_without_drafts_leaves_it() {
        for (key, focus_on_files) in [(KeyCode::Char('q'), false), (KeyCode::Esc, true)] {
            let mut app = App::default();
            open_diff(&mut app);
            app.diff_view_mut().unwrap().focus_on_files = focus_on_files;

            press(&mut app, key);

            assert!(app.diff_view().is_none(), "{key:?} kept the diff open");
            assert!(app.submit_dialog().is_none(), "{key:?}");
        }
    }

    #[test]
    fn a_plain_key_bound_to_search_next_still_types_into_the_search() {
        let mut app = App::default();
        open_diff(&mut app);
        app.config.keybindings.set(Action::DiffSearchNext, &["n"]);
        app.diff_view_mut().unwrap().search_active = true;

        press(&mut app, KeyCode::Char('n'));

        assert_eq!(app.diff_view().unwrap().search_query, "n");
    }

    #[test]
    fn ctrl_search_next_steps_through_matches_instead_of_typing() {
        let mut app = App::default();
        let mut view = crate::app::DiffView::new(
            1,
            "owner/repo".to_string(),
            "diff --git a/b b/b\n--- a/b\n+++ b/b\n@@ -1 +1,2 @@\n-old\n+new\n+newer\n".to_string(),
        );
        view.focus_on_files = false;
        view.search_active = true;
        app.open_diff_view(view);
        press(&mut app, KeyCode::Char('n'));
        assert_eq!(app.diff_view().unwrap().search_matches.len(), 2);

        let tx = app.tx.clone();
        handle_key(
            &mut app,
            &KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL).into(),
            &tx,
            &mut Effects::default(),
        );

        let view = app.diff_view().unwrap();
        assert_eq!(view.search_query, "n");
        assert_eq!(view.search_cursor, 1);
        assert_eq!(view.cursor_idx, view.search_matches[1]);
    }

    #[test]
    fn a_comment_type_prefixes_the_body_and_sits_above_a_suggestion_fence() {
        assert_eq!(typed_comment_body(None, "looks off"), "looks off");
        assert_eq!(
            typed_comment_body(Some("nit"), "looks off"),
            "[nit] looks off"
        );
        assert_eq!(
            typed_comment_body(Some("nit"), "```suggestion\nnew\n```"),
            "[nit]\n```suggestion\nnew\n```"
        );
    }

    fn send(app: &mut App, code: KeyCode) {
        crate::update::update(
            app,
            crate::event::Event::KeyPress(KeyEvent::new(code, KeyModifiers::NONE).into()),
        );
    }

    fn diff_with_cursor_on(app: &mut App, content: &str) {
        open_diff(app);
        let view = app.diff_view_mut().unwrap();
        view.cursor_idx = view
            .lines
            .iter()
            .position(|line| line.content == content)
            .expect("line in the diff");
    }

    #[test]
    fn a_configured_comment_type_is_asked_first_and_tags_the_draft() {
        let _config = crate::config::isolate_config();
        let mut app = App::default();
        app.config.review.comment_types = vec!["nit".to_string(), "question".to_string()];
        app.in_review_mode = true;
        diff_with_cursor_on(&mut app, "+new");

        send(&mut app, KeyCode::Char('c'));
        let selector = app.selector().expect("c asks for the comment type");
        assert_eq!(
            selector.all_items,
            ["nit", "question", app::NO_COMMENT_TYPE]
        );

        send(&mut app, KeyCode::Enter);
        assert_eq!(
            app.text_input().map(|input| input.title.as_str()),
            Some(" Add [nit] Comment to b ")
        );
        for c in "ok".chars() {
            send(&mut app, KeyCode::Char(c));
        }
        send(&mut app, KeyCode::Enter);
        crate::utils::cache::flush_cache_writes();

        assert_eq!(
            app.draft_comments,
            [DraftComment {
                file_path: "b".to_string(),
                line_num: Some(1),
                old_line_num: None,
                end_line_num: None,
                end_old_line_num: None,
                body: "[nit] ok".to_string(),
            }]
        );
    }

    #[test]
    fn no_type_leaves_the_comment_untagged() {
        let _config = crate::config::isolate_config();
        let mut app = App::default();
        app.config.review.comment_types = vec!["nit".to_string()];
        app.in_review_mode = true;
        diff_with_cursor_on(&mut app, "+new");

        send(&mut app, KeyCode::Char('c'));
        send(&mut app, KeyCode::Down);
        send(&mut app, KeyCode::Enter);
        send(&mut app, KeyCode::Char('k'));
        send(&mut app, KeyCode::Enter);
        crate::utils::cache::flush_cache_writes();

        let bodies: Vec<&str> = app.draft_comments.iter().map(|d| d.body.as_str()).collect();
        assert_eq!(bodies, ["k"]);
    }

    #[test]
    fn a_type_picked_with_space_wins_over_the_highlighted_one() {
        let _config = crate::config::isolate_config();
        let mut app = App::default();
        app.config.review.comment_types = vec!["nit".to_string(), "question".to_string()];
        app.in_review_mode = true;
        diff_with_cursor_on(&mut app, "+new");

        send(&mut app, KeyCode::Char('c'));
        send(&mut app, KeyCode::Char(' '));
        send(&mut app, KeyCode::Down);
        send(&mut app, KeyCode::Enter);

        assert_eq!(
            app.text_input().map(|input| input.title.as_str()),
            Some(" Add [nit] Comment to b ")
        );
    }

    #[test]
    fn without_comment_types_the_comment_box_opens_at_once() {
        let mut app = App::default();
        diff_with_cursor_on(&mut app, "+new");

        send(&mut app, KeyCode::Char('c'));

        assert!(app.selector().is_none());
        assert_eq!(
            app.text_input().map(|input| input.title.as_str()),
            Some(" Add Comment to b ")
        );
    }

    #[test]
    fn a_since_last_review_diff_refuses_comments_on_removed_lines() {
        let mut app = App::default();
        diff_with_cursor_on(&mut app, "-old");
        app.diff_view_mut().unwrap().since_review = Some(crate::domain::review::ReviewedRange {
            reviewed_sha: "a".repeat(40),
            head_sha: "b".repeat(40),
            base_sha: "c".repeat(40),
        });

        send(&mut app, KeyCode::Char('c'));

        assert!(app.text_input().is_none());
        assert_eq!(
            app.toast_notice().map(|notice| notice.text()),
            Some(
                "Removed lines cannot be commented on in a since-last-review diff. Open the \
                 whole diff to comment on them."
            )
        );
    }

    fn since_review_diff_with_cursor_on_new(app: &mut App, whole_diff_lines_of_b: &[u32]) {
        diff_with_cursor_on(app, "+new");
        let view = app.diff_view_mut().unwrap();
        view.since_review = Some(crate::domain::review::ReviewedRange {
            reviewed_sha: "a".repeat(40),
            head_sha: "b".repeat(40),
            base_sha: "c".repeat(40),
        });
        view.whole_diff_new_lines = Some(std::collections::HashMap::from([(
            "b".to_string(),
            whole_diff_lines_of_b.iter().copied().collect(),
        )]));
    }

    #[test]
    fn a_since_last_review_diff_refuses_lines_the_whole_diff_lacks() {
        let mut app = App::default();
        since_review_diff_with_cursor_on_new(&mut app, &[7]);

        send(&mut app, KeyCode::Char('c'));

        assert!(app.text_input().is_none());
        assert_eq!(
            app.toast_notice().map(|notice| notice.text()),
            Some(
                "This line is not part of the whole diff (a rebase or a revert brought it into \
                 this range), so it cannot be commented on."
            )
        );
    }

    #[test]
    fn a_since_last_review_diff_takes_comments_on_lines_of_the_whole_diff() {
        let mut app = App::default();
        since_review_diff_with_cursor_on_new(&mut app, &[1]);

        send(&mut app, KeyCode::Char('c'));

        assert_eq!(
            app.text_input().map(|input| input.title.as_str()),
            Some(" Add Comment to b ")
        );
    }
}

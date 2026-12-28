//! The `assign` keys of the Issues and MRs/PRs tabs: `open` shows the people
//! picker over the marked rows, or the highlighted one without marks, and
//! `submit` sends the change of each row. `App::assigning` holds the rows whose
//! calls `submit` started, until `finish` or a scope change, and `open` refuses
//! them.

use crate::app::{App, EditEntityKind, Modal, Selector, SelectorPurpose};
use crate::backend::{IssueUpdate, MrUpdate};
use crate::domain::client::GitlabClient;
use crate::effect::Effects;
use crate::event::{CommandOutcome, Event};
use crate::people_picker::{Assignable, AssigneeChange, PeoplePicker, PickerRow, members_of_all};
use crate::scope::Scope;
use crate::ui::list_tab::Row;
use std::collections::HashSet;
use tokio::sync::mpsc::UnboundedSender;

/// A row whose call failed, with what `finish` gives it back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FailedRow {
    undo: AssigneeChange,
    /// Whether the row was marked when its change was submitted.
    was_marked: bool,
}

pub fn open(app: &mut App, target: Assignable, tx: &UnboundedSender<Event>, fx: &mut Effects) {
    let rows = target_rows(app, target);
    let marked = match target {
        Assignable::Issue => app.selected_issues.len(),
        Assignable::Mr => app.selected_mrs.len(),
    };
    if rows.is_empty() {
        if marked > 0 {
            app.show_error(format!(
                "The selected {} are no longer loaded",
                plural(app, target)
            ));
        }
        return;
    }
    if rows
        .iter()
        .any(|row| app.assigning.contains(&(target, row.key.clone())))
    {
        // `show_error` would mark the running call as failed.
        app.raise_error_toast("The last assignee change is still being sent".to_string());
        return;
    }
    let mut title = format!("Assignees · {}", describe(app, target, &rows));
    // Without its assignees, an unlisted row's change cannot be worked out.
    let unloaded = marked.saturating_sub(rows.len());
    if unloaded > 0 {
        title.push_str(&format!(" ({unloaded} more not loaded)"));
    }
    let picker = PeoplePicker::new(target, rows);
    let projects = picker.projects();
    let mut selector = Selector::people(title, picker);

    // `cached_members` are the members of the open scope: a group's are not
    // those of one of its projects.
    if app.scope.is_repository() && !app.cached_members.is_empty() {
        selector.show_people(app.cached_members.clone());
        app.open_selector(selector);
        return;
    }
    let Some(client) = app.gitlab_client.clone() else {
        app.show_error("Backend not initialized".to_string());
        return;
    };
    let request = app.next_request_tag();
    selector.request = Some(request);
    app.open_selector(selector);

    let tx = app.scoped_sender(tx.clone());
    fx.spawn(async move {
        let items = fetch_common_members(client, projects)
            .await
            .map_err(|e| e.to_string());
        let _ = tx.send(Event::SelectorItemsFetched { request, items });
    });
}

/// The marked rows still listed, else the highlighted one.
fn target_rows(app: &App, target: Assignable) -> Vec<PickerRow> {
    let row = |key: (String, u64), assignees: Vec<String>| PickerRow {
        project: app.scope.project_of(&key.0).to_string(),
        key,
        assignees,
    };
    match target {
        Assignable::Issue => {
            let picked: Vec<_> = if app.selected_issues.is_empty() {
                app.issues.cursor_row().into_iter().collect()
            } else {
                let is_marked =
                    |i: &&crate::domain::issues::Issue| app.selected_issues.contains(&i.key());
                app.issues.items().iter().filter(is_marked).collect()
            };
            picked
                .into_iter()
                .map(|i| {
                    let assignees = i.assignees.iter().map(|a| a.username.clone()).collect();
                    row(i.key(), assignees)
                })
                .collect()
        }
        Assignable::Mr => {
            let picked: Vec<_> = if app.selected_mrs.is_empty() {
                app.mrs.cursor_row().into_iter().collect()
            } else {
                let is_marked =
                    |m: &&crate::domain::mr::MergeRequest| app.selected_mrs.contains(&m.key());
                app.mrs.items().iter().filter(is_marked).collect()
            };
            picked
                .into_iter()
                .map(|m| {
                    let assignees = m.assignees.iter().map(|a| a.username.clone()).collect();
                    row(m.key(), assignees)
                })
                .collect()
        }
    }
}

fn plural(app: &App, target: Assignable) -> String {
    match target {
        Assignable::Issue => "issues".to_string(),
        Assignable::Mr => format!("{}s", app.kind().term("mr_short")),
    }
}

/// One row's reference, or how many rows there are.
fn describe(app: &App, target: Assignable, rows: &[PickerRow]) -> String {
    let [row] = rows else {
        return format!("{} {}", rows.len(), plural(app, target));
    };
    let prefix = match target {
        Assignable::Issue => "#",
        Assignable::Mr => app.kind().mr_reference_prefix(),
    };
    let project = if app.scope.is_group() {
        row.project.as_str()
    } else {
        ""
    };
    format!("{project}{prefix}{}", row.key.1)
}

/// The people assignable in every one of `projects`.
async fn fetch_common_members(
    client: GitlabClient,
    projects: Vec<String>,
) -> anyhow::Result<Vec<String>> {
    let fetches: Vec<_> = projects
        .into_iter()
        .map(|project| {
            let client = client.clone();
            tokio::spawn(async move { client.fetch_members(&Scope::Repository(project)).await })
        })
        .collect();
    let mut members = Vec::with_capacity(fetches.len());
    for fetch in fetches {
        members.push(fetch.await??);
    }
    Ok(members_of_all(members))
}

/// Shows the picked assignees in the list at once and sends one call per row
/// that changes. Does nothing while the people are still loading.
pub fn submit(
    app: &mut App,
    selector: Box<Selector>,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) {
    if selector.is_loading {
        app.push_modal(Modal::Selector(selector));
        return;
    }
    let SelectorPurpose::People(picker) = &selector.purpose else {
        return;
    };
    let changes = picker.changes(&selector.selected_items);
    if changes.is_empty() {
        return;
    }
    let Some(client) = app.gitlab_client.clone() else {
        app.show_error("Backend not initialized".to_string());
        return;
    };
    let target = picker.target;
    // In select mode the next cursor move marks its whole range again.
    app.select_mode = false;
    let sent = show_changes(app, picker, changes);

    let rows = picker.row_keys().len();
    let sent_keys: Vec<_> = sent.iter().map(|(change, _)| change.key.clone()).collect();
    let noun = plural(app, target);
    let tx = app.scoped_sender(tx.clone());
    fx.spawn(async move {
        let mut failed = Vec::new();
        let mut reason = None;
        for (i, (change, if_failed)) in sent.into_iter().enumerate() {
            if i > 0 {
                crate::backend::rate_limit::pace_bulk_operation().await;
            }
            if let Err(e) = send_change(&client, target, &change).await {
                failed.push(if_failed);
                reason.get_or_insert_with(|| e.to_string());
            }
        }
        let failures = failed.len();
        let _ = tx.send(Event::AssigneesSent {
            target,
            sent: sent_keys,
            failed,
        });
        // The outcome belongs to the calls just made, whatever scope is open.
        let Some(reason) = reason else {
            let _ = tx.send_unscoped(Event::CommandCompleted(
                target.tab(),
                Ok(CommandOutcome::Mutated),
            ));
            return;
        };
        let error = if rows == 1 {
            reason
        } else {
            format!("Assignees of {failures} of {rows} {noun} not changed: {reason}")
        };
        let _ = tx.send_unscoped(Event::CommandCompleted(target.tab(), Err(error)));
        // A failed call may still have reached the host: list the rows as it
        // has them.
        let _ = tx.send(Event::RefreshAfterMutation(target.tab()));
    });
}

/// Unmarks the picker's rows, shows `changes` in the list and adds their rows to
/// `App::assigning`. Pairs each change with what its row gets back if the call
/// fails.
fn show_changes(
    app: &mut App,
    picker: &PeoplePicker,
    changes: Vec<AssigneeChange>,
) -> Vec<(AssigneeChange, FailedRow)> {
    let target = picker.target;
    let marked: HashSet<(String, u64)> = picker
        .row_keys()
        .into_iter()
        .filter(|key| marks(app, target).remove(key))
        .collect();
    changes
        .into_iter()
        .map(|change| {
            let if_failed = FailedRow {
                undo: change.undo(&listed_assignees(app, target, &change.key)),
                was_marked: marked.contains(&change.key),
            };
            show_change(app, target, &change);
            app.assigning.insert((target, change.key.clone()));
            (change, if_failed)
        })
        .collect()
}

/// Takes the `sent` rows out of `App::assigning`. Takes the shown change of each
/// failed row back and marks the row again if it was marked at submit, so the
/// key acts on it again. With a bulk edit menu open the marks stay as they are.
pub fn finish(app: &mut App, target: Assignable, sent: Vec<(String, u64)>, failed: Vec<FailedRow>) {
    for key in sent {
        app.assigning.remove(&(target, key));
    }
    // A bulk edit menu changes the rows marked when it is submitted.
    let is_bulk_editing = app.edit_menu().is_some_and(|menu| {
        matches!(
            menu.entity_kind,
            EditEntityKind::BulkEditIssues | EditEntityKind::BulkEditMrs
        )
    });
    for FailedRow { undo, was_marked } in failed {
        show_change(app, target, &undo);
        if was_marked && !is_bulk_editing {
            marks(app, target).insert(undo.key);
        }
    }
}

fn marks(app: &mut App, target: Assignable) -> &mut HashSet<(String, u64)> {
    match target {
        Assignable::Issue => &mut app.selected_issues,
        Assignable::Mr => &mut app.selected_mrs,
    }
}

/// The assignees the list shows for the row, none when it is not listed.
fn listed_assignees(app: &App, target: Assignable, key: &(String, u64)) -> Vec<String> {
    match target {
        Assignable::Issue => app
            .issues
            .get(key)
            .map(|issue| issue.assignees.iter().map(|a| a.username.clone()).collect()),
        Assignable::Mr => app
            .mrs
            .get(key)
            .map(|mr| mr.assignees.iter().map(|a| a.username.clone()).collect()),
    }
    .unwrap_or_default()
}

fn show_change(app: &mut App, target: Assignable, change: &AssigneeChange) {
    match target {
        Assignable::Issue => {
            let update = IssueUpdate {
                add_assignees: change.add.clone(),
                remove_assignees: change.remove.clone(),
                ..Default::default()
            };
            let kind = app.kind();
            app.issues
                .update(&change.key, |issue| update.apply_to(issue, kind));
        }
        Assignable::Mr => {
            let update = MrUpdate {
                add_assignees: change.add.clone(),
                remove_assignees: change.remove.clone(),
                ..Default::default()
            };
            app.mrs.update(&change.key, |mr| update.apply_to(mr));
        }
    }
}

async fn send_change(
    client: &GitlabClient,
    target: Assignable,
    change: &AssigneeChange,
) -> anyhow::Result<()> {
    let AssigneeChange {
        key: (_, iid),
        project,
        add,
        remove,
    } = change;
    match target {
        Assignable::Issue => {
            client
                .update_issue_assignees(project, *iid, add, remove)
                .await
        }
        Assignable::Mr => client.update_mr_assignees(project, *iid, add, remove).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keybinding::KeyPress;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use rstest::rstest;

    /// A group with one issue, assigned to `bob`, and its picker waiting for
    /// the members.
    fn app_with_loading_picker() -> App {
        let mut app = App::default();
        app.scope = Scope::Group("acme".to_string());
        app.cached_members = vec!["@group-member".to_string()];
        app.gitlab_client = Some(GitlabClient {
            is_github: false,
            backend: crate::backend::create_backend(false),
            tx: None,
            page_size: 30,
            api_per_page: 30,
            show_read_notifications: false,
            opened_pipeline: None,
        });
        app.issues.set_items(vec![
            serde_json::from_value(serde_json::json!({
                "iid": 5,
                "title": "Crash",
                "state": "opened",
                "labels": [],
                "updated_at": "",
                "author": {"username": "ann"},
                "assignees": [{"username": "bob"}],
                "web_url": "",
                "project_path": "acme/a",
            }))
            .expect("issue fixture"),
        ]);
        app.refresh_list_view(crate::tab::Tab::Issues);
        let tx = app.tx.clone();
        open(&mut app, Assignable::Issue, &tx, &mut Effects::default());
        app
    }

    fn press(app: &mut App, code: KeyCode) {
        let key = KeyPress::from(KeyEvent::new(code, KeyModifiers::NONE));
        let tx = app.tx.clone();
        crate::handlers::overlays::selector::handle_key(app, &key, &tx, &mut Effects::default());
    }

    fn reply(app: &mut App, items: Result<Vec<String>, String>) {
        let request = app
            .open_modal_request()
            .expect("the picker waits for members");
        app.apply_selector_items(request, items);
    }

    fn listed_people(app: &App) -> Vec<String> {
        app.selector()
            .expect("the picker is open")
            .all_items
            .clone()
    }

    #[test]
    fn enter_keeps_the_picker_open_until_the_people_are_listed() {
        let mut app = app_with_loading_picker();

        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Enter);

        assert!(app.selector().is_some_and(|selector| selector.is_loading));
        assert_eq!(app.issues.items()[0].assignees[0].username, "bob");
    }

    #[test]
    fn project_members_do_not_replace_the_cached_members_of_the_group() {
        let mut app = app_with_loading_picker();

        reply(&mut app, Ok(vec!["@carla".to_string()]));

        assert_eq!(listed_people(&app), ["@bob", "@carla"]);
        assert_eq!(app.cached_members, ["@group-member"]);
    }

    #[test]
    fn a_failed_member_fetch_still_lists_the_assigned_people() {
        let mut app = app_with_loading_picker();

        reply(&mut app, Err("403 Forbidden".to_string()));

        assert_eq!(listed_people(&app), ["@bob"]);
        assert_eq!(
            app.modal_notice().map(crate::notice::Notice::text),
            Some("Failed to load members: 403 Forbidden")
        );
    }

    fn filter(app: &mut App, query: &str) {
        let selector = app.selector_mut().expect("the picker is open");
        selector.search_query = query.to_string();
        selector.cursor_idx = 0;
    }

    fn offered(app: &App) -> Vec<String> {
        app.selector()
            .expect("the picker is open")
            .get_filtered_items()
    }

    #[test]
    fn a_login_is_found_whatever_its_case() {
        let mut app = app_with_loading_picker();
        reply(&mut app, Ok(vec!["@carla".to_string()]));

        filter(&mut app, "Carla");

        assert_eq!(offered(&app), ["@carla"]);
    }

    #[test]
    fn a_lone_at_sign_is_not_offered_as_a_person() {
        let mut app = app_with_loading_picker();
        reply(&mut app, Ok(Vec::new()));

        filter(&mut app, "@");

        assert_eq!(offered(&app), ["@bob"]);
    }

    #[test]
    fn enter_assigns_a_typed_name_only_once_it_is_toggled() {
        let mut app = app_with_loading_picker();
        reply(&mut app, Ok(Vec::new()));
        filter(&mut app, "zoe");

        press(&mut app, KeyCode::Enter);

        assert!(app.selector().is_none());
        assert_eq!(app.issues.items()[0].assignees.len(), 1);
    }

    #[test]
    fn applying_a_change_ends_select_mode() {
        let mut app = app_with_loading_picker();
        app.toggle_select_mode();
        reply(&mut app, Ok(Vec::new()));

        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Enter);

        assert!(app.issues.items()[0].assignees.is_empty());
        assert!(!app.select_mode);
    }

    /// The issue #5 of `app_with_loading_picker`, assigned to `assignees`.
    fn set_assignees(app: &mut App, assignees: &[&str]) {
        let mut issue = app.issues.items()[0].clone();
        issue.assignees = assignees
            .iter()
            .map(|login| crate::domain::issues::Assignee {
                username: login.to_string(),
            })
            .collect();
        app.issues.set_items(vec![issue]);
        app.refresh_list_view(crate::tab::Tab::Issues);
    }

    fn assignees(app: &App) -> Vec<&str> {
        app.issues.items()[0]
            .assignees
            .iter()
            .map(|assignee| assignee.username.as_str())
            .collect()
    }

    fn issue_key() -> (String, u64) {
        ("acme/a".to_string(), 5)
    }

    fn second_issue_key() -> (String, u64) {
        ("acme/a".to_string(), 6)
    }

    /// Lists issue #6 below the listed one.
    fn list_second_issue(app: &mut App) {
        let mut issues = app.issues.items().to_vec();
        let mut second = issues[0].clone();
        second.iid = 6;
        issues.push(second);
        app.issues.set_items(issues);
        app.refresh_list_view(crate::tab::Tab::Issues);
    }

    /// Toggles `people` in the loading picker and submits it up to the calls.
    fn submit_toggled(app: &mut App, people: &[&str]) -> Vec<(AssigneeChange, FailedRow)> {
        reply(app, Ok(Vec::new()));
        let mut selector = app.selector().expect("the picker is open").clone();
        app.close_selector();
        let SelectorPurpose::People(picker) = &mut selector.purpose else {
            panic!("the people picker is open");
        };
        for person in people {
            picker.toggle(person, &mut selector.selected_items);
        }
        let changes = picker.changes(&selector.selected_items);
        show_changes(app, picker, changes)
    }

    fn reopen(app: &mut App) {
        let tx = app.tx.clone();
        open(app, Assignable::Issue, &tx, &mut Effects::default());
    }

    /// The reply to the calls of `sent`, with `failed` as the failed rows.
    fn finish_calls(app: &mut App, sent: Vec<(String, u64)>, failed: Vec<FailedRow>) {
        let target = Assignable::Issue;
        let reply = Event::AssigneesSent {
            target,
            sent,
            failed,
        };
        crate::update::update(app, reply);
    }

    /// The reply to calls that all failed.
    fn fail(app: &mut App, sent: Vec<(AssigneeChange, FailedRow)>) {
        let (sent, failed) = sent
            .into_iter()
            .map(|(change, if_failed)| (change.key, if_failed))
            .unzip();
        finish_calls(app, sent, failed);
    }

    /// The reply to calls that all succeeded.
    fn succeed(app: &mut App, sent: Vec<(AssigneeChange, FailedRow)>) {
        let sent = sent.into_iter().map(|(change, _)| change.key).collect();
        finish_calls(app, sent, Vec::new());
    }

    #[test]
    fn a_failed_change_is_taken_back_and_can_be_sent_again() {
        let mut app = app_with_loading_picker();
        let sent = submit_toggled(&mut app, &["@bob", "@carla"]);
        let first = sent[0].0.clone();
        assert_eq!(assignees(&app), ["carla"]);

        fail(&mut app, sent);

        assert_eq!(assignees(&app), ["bob"]);
        reopen(&mut app);
        let again = submit_toggled(&mut app, &["@bob", "@carla"]);
        assert_eq!(again[0].0, first);
    }

    #[test]
    fn what_a_refetch_made_true_before_submit_is_not_undone() {
        let mut app = app_with_loading_picker();
        // Listed again while the picker is open: carla came, bob went.
        set_assignees(&mut app, &["carla"]);
        let sent = submit_toggled(&mut app, &["@bob", "@carla", "@dan"]);
        assert_eq!(assignees(&app), ["carla", "dan"]);

        fail(&mut app, sent);

        assert_eq!(assignees(&app), ["carla"]);
    }

    #[test]
    fn a_mark_set_while_the_calls_run_survives_a_successful_reply() {
        let mut app = app_with_loading_picker();
        app.selected_issues.insert(issue_key());
        let sent = submit_toggled(&mut app, &["@bob"]);
        app.selected_issues.insert(issue_key());

        succeed(&mut app, sent);

        assert_eq!(app.selected_issues, HashSet::from([issue_key()]));
    }

    #[test]
    fn a_row_whose_call_runs_is_refused_and_stays_marked() {
        let mut app = app_with_loading_picker();
        submit_toggled(&mut app, &["@bob"]);
        // One row of the selection is enough to refuse all of it.
        list_second_issue(&mut app);
        let marked = HashSet::from([issue_key(), second_issue_key()]);
        app.selected_issues = marked.clone();
        app.start_command("glab issue update 5".to_string());

        reopen(&mut app);

        assert!(app.selector().is_none());
        assert_eq!(app.selected_issues, marked);
        assert_eq!(
            app.toast_notice().map(crate::notice::Notice::text),
            Some("The last assignee change is still being sent")
        );
        assert!(app.latest_running_cli_command().is_some());
    }

    #[rstest]
    #[case::success(succeed)]
    #[case::failure(fail)]
    fn the_reply_lets_the_picker_open_on_its_rows_again(
        #[case] reply_with: fn(&mut App, Vec<(AssigneeChange, FailedRow)>),
    ) {
        let mut app = app_with_loading_picker();
        let sent = submit_toggled(&mut app, &["@bob"]);
        reopen(&mut app);
        assert!(app.selector().is_none());

        reply_with(&mut app, sent);
        reopen(&mut app);

        assert!(app.selector().is_some());
    }

    #[test]
    fn a_scope_change_lets_the_picker_open_on_every_row_again() {
        let mut app = app_with_loading_picker();
        submit_toggled(&mut app, &["@bob"]);
        reopen(&mut app);
        assert!(app.selector().is_none());

        app.reset_on_scope_change();
        // The new scope lists the same row.
        set_assignees(&mut app, &["bob"]);
        reopen(&mut app);

        assert!(app.selector().is_some());
    }

    #[test]
    fn a_row_without_a_running_call_opens_while_another_rows_call_runs() {
        let mut app = app_with_loading_picker();
        submit_toggled(&mut app, &["@bob"]);
        reopen(&mut app);
        assert!(app.selector().is_none());
        list_second_issue(&mut app);
        app.selected_issues.insert(second_issue_key());

        reopen(&mut app);

        assert!(app.selector().is_some());
    }

    #[rstest]
    #[case::create('n', EditEntityKind::CreateIssue)]
    #[case::single_row('e', EditEntityKind::EditIssue)]
    fn a_failed_row_is_marked_again_under_an_edit_menu_that_reads_no_marks(
        #[case] key: char,
        #[case] kind: EditEntityKind,
    ) {
        let mut app = app_with_loading_picker();
        app.selected_issues.insert(issue_key());
        let sent = submit_toggled(&mut app, &["@bob"]);
        app.active_tab = crate::tab::Tab::Issues;
        let key = KeyEvent::new(KeyCode::Char(key), KeyModifiers::NONE);
        crate::update::update(&mut app, Event::KeyPress(key.into()));
        assert_eq!(app.edit_menu().map(|menu| &menu.entity_kind), Some(&kind));

        fail(&mut app, sent);

        assert_eq!(app.selected_issues, HashSet::from([issue_key()]));
    }

    #[test]
    fn a_failed_row_does_not_join_an_open_bulk_edit() {
        let mut app = app_with_loading_picker();
        app.selected_issues.insert(issue_key());
        let sent = submit_toggled(&mut app, &["@bob"]);
        let edited = HashSet::from([6, 7].map(|iid| ("acme/a".to_string(), iid)));
        app.selected_issues = edited.clone();
        app.active_tab = crate::tab::Tab::Issues;
        let edit = KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE);
        crate::update::update(&mut app, Event::KeyPress(edit.into()));
        assert!(matches!(app.top_modal(), Some(Modal::EditMenu(_))));

        fail(&mut app, sent);

        assert_eq!(app.selected_issues, edited);
    }

    #[test]
    fn a_failed_highlighted_row_is_not_marked() {
        let mut app = app_with_loading_picker();
        let sent = submit_toggled(&mut app, &["@bob"]);

        fail(&mut app, sent);

        assert!(app.selected_issues.is_empty());
    }

    #[test]
    fn the_title_counts_selected_rows_that_are_no_longer_loaded() {
        let mut app = app_with_loading_picker();
        app.close_selector();
        app.selected_issues = [5, 6, 7].map(|iid| ("acme/a".to_string(), iid)).into();
        let tx = app.tx.clone();

        open(&mut app, Assignable::Issue, &tx, &mut Effects::default());

        assert_eq!(
            app.selector().map(|selector| selector.title.as_str()),
            Some("Assignees · acme/a#5 (2 more not loaded)")
        );
    }
}

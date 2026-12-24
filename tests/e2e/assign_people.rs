//! End-to-end coverage for `Alt+a` on the Issues and MRs/PRs tabs: the people
//! picker and the `glab` / `gh` calls its `Enter` leads to.
//!
//! The mock `glab` serves `tests/fixtures/members.json` (`test-user`,
//! `reviewer-user`, `other-user`) as the members of every project. The mock
//! `gh` lists nobody, so the GitHub tests type the login.

use crate::{Sandbox, TestSession};

const ALT_A: &[u8] = b"\x1ba";
const PICKER: &str = "Assignees ·";

/// Launches with `envs` and waits for `row` on the Issues tab.
fn issues_tab(is_github: bool, envs: &[(&str, &str)], row: &str) -> TestSession {
    let mut session = TestSession::with_envs(is_github, 40, 140, envs);
    session
        .wait_for_screen_contains(row, 30000)
        .expect("issues listed");
    session
}

/// Launches and waits for `row` on the MRs/PRs tab.
fn mrs_tab(is_github: bool, row: &str) -> TestSession {
    let mut session = TestSession::new(is_github, 40, 140);
    session
        .wait_for_screen_contains("Issues", 30000)
        .expect("app reaches the Issues tab");
    session.send_input(b"l");
    session
        .wait_for_screen_contains(row, 15000)
        .expect("MRs/PRs listed");
    session
}

/// Opens the picker and waits until its title names `target` and it lists
/// `person`.
fn open_picker(session: &mut TestSession, target: &str, person: &str) {
    session.send_input(ALT_A);
    session
        .wait_for_screen_contains(&format!("{PICKER} {target}"), 5000)
        .expect("Alt+a opens the people picker");
    session
        .wait_for_screen_contains(person, 5000)
        .expect("the picker lists the people");
}

/// Toggles the person `query` finds and clears the filter again.
fn toggle(session: &mut TestSession, query: &str) {
    session.press_keys(b"/");
    session.press_keys(query.as_bytes());
    session.press_keys(b"\r ");
    session.press_keys(b"\x1b");
}

fn apply(session: &mut TestSession) {
    session.press_keys(b"\r");
    session
        .wait_for_screen_without(PICKER, 5000)
        .expect("Enter closes the picker");
}

/// Every recorded call starting with `prefix`, sorted, once `count` ran.
fn calls(session: &mut TestSession, prefix: &str, count: usize) -> Vec<String> {
    session
        .wait_for_cli_call_count(prefix, count, 10000)
        .expect("the assignee calls run");
    let mut calls: Vec<String> = session
        .get_cli_calls()
        .lines()
        .filter(|line| line.starts_with(prefix))
        .map(|line| line.trim().to_string())
        .collect();
    calls.sort();
    calls
}

#[test]
fn assigning_an_issue_from_the_list_adds_only_the_picked_person() {
    let mut session = issues_tab(
        false,
        &[("TEST_GLAB_ISSUES", "assigned_issues.json")],
        "Assigned to test-user",
    );
    open_picker(&mut session, "#7", "@other-user");
    toggle(&mut session, "other");
    apply(&mut session);

    assert_eq!(
        calls(&mut session, "glab issue update", 1),
        ["glab issue update 7 -R test-owner/test-repo --assignee=+other-user"]
    );
}

#[test]
fn deselecting_an_assigned_person_removes_only_them() {
    let mut session = issues_tab(
        false,
        &[("TEST_GLAB_ISSUES", "assigned_issues.json")],
        "Assigned to test-user",
    );
    open_picker(&mut session, "#7", "@other-user");
    toggle(&mut session, "test-user");
    apply(&mut session);

    assert_eq!(
        calls(&mut session, "glab issue update", 1),
        ["glab issue update 7 -R test-owner/test-repo --assignee=!test-user"]
    );
}

#[test]
fn assigning_an_mr_from_the_list_adds_only_the_picked_person() {
    let mut session = mrs_tab(false, "Feature: Add pagination support");
    open_picker(&mut session, "!2", "@other-user");
    toggle(&mut session, "other");
    apply(&mut session);

    assert_eq!(
        calls(&mut session, "glab mr update", 1),
        ["glab mr update 2 -R test-owner/test-repo --assignee=+other-user"]
    );
}

#[test]
fn assigning_a_github_issue_from_the_list_sends_one_edit() {
    let mut session = issues_tab(true, &[], "Bug: Crash on startup");
    open_picker(&mut session, "#7", "No matching options found.");
    toggle(&mut session, "carla");
    apply(&mut session);

    assert_eq!(
        calls(&mut session, "gh issue edit", 1),
        ["gh issue edit 7 -R test-owner/test-repo --add-assignee carla"]
    );
}

#[test]
fn assigning_a_github_pr_from_the_list_sends_one_edit() {
    let mut session = mrs_tab(true, "Stack top");
    open_picker(&mut session, "#11", "No matching options found.");
    toggle(&mut session, "carla");
    apply(&mut session);

    assert_eq!(
        calls(&mut session, "gh pr edit", 1),
        ["gh pr edit 11 -R test-owner/test-repo --add-assignee carla"]
    );
}

#[test]
fn enter_without_a_change_and_esc_send_no_call() {
    let mut session = issues_tab(
        false,
        &[("TEST_GLAB_ISSUES", "assigned_issues.json")],
        "Assigned to test-user",
    );
    open_picker(&mut session, "#7", "@other-user");
    apply(&mut session);

    open_picker(&mut session, "#7", "@other-user");
    toggle(&mut session, "other");
    session.press_keys(b"\x1b");
    session
        .wait_for_screen_without(PICKER, 5000)
        .expect("Esc closes the picker");

    session.settle(500);
    let calls = session.get_cli_calls();
    assert!(!calls.contains("glab issue update"), "calls:\n{calls}");
}

/// Lists issues #7 (assigned to `bob`, who is no project member), #8 and #9
/// and marks all three.
fn three_marked_issues(envs: &[(&str, &str)]) -> TestSession {
    let envs = [&[("TEST_GLAB_ISSUES", "triage_issues.json")], envs].concat();
    let mut session = issues_tab(false, &envs, "Triage nine");
    session.press_keys(b" j j ");
    session
}

#[test]
fn bulk_assigning_leaves_a_mixed_assignee_on_their_own_row() {
    let mut session = three_marked_issues(&[]);
    open_picker(&mut session, "3 issues", "@bob");
    toggle(&mut session, "other");
    apply(&mut session);

    assert_eq!(
        calls(&mut session, "glab issue update", 3),
        [7, 8, 9].map(|iid| format!(
            "glab issue update {iid} -R test-owner/test-repo --assignee=+other-user"
        ))
    );
}

#[test]
fn an_assignee_missing_from_the_member_list_can_be_removed_in_bulk() {
    let mut session = three_marked_issues(&[]);
    open_picker(&mut session, "3 issues", "@bob");
    // The assigned people lead the list. The first toggle puts bob on every
    // issue, the second on none.
    session.press_keys(b"  ");
    apply(&mut session);

    assert_eq!(
        calls(&mut session, "glab issue update", 1),
        ["glab issue update 7 -R test-owner/test-repo --assignee=!bob"]
    );
}

#[test]
fn a_failed_row_leaves_the_others_changed_and_is_marked_again() {
    let mut session = three_marked_issues(&[("TEST_GLAB_FAIL_MATCH", "issue update 8")]);
    open_picker(&mut session, "3 issues", "@other-user");
    toggle(&mut session, "other");
    let listed = session.get_cli_calls().matches("glab issue list").count();
    apply(&mut session);

    assert_eq!(calls(&mut session, "glab issue update", 3).len(), 3);
    session
        .wait_for_screen_contains("Assignees of 1 of 3 issues not changed", 5000)
        .expect("one error counts the failed rows");
    session
        .wait_for_cli_call_count("glab issue list", listed + 1, 5000)
        .expect("the list is fetched again");
    // Only the failed issue is marked again, so the picker opens on it alone.
    open_picker(&mut session, "#8", "@other-user");
}

/// The list fetch after the failed call fails too, so the row the second
/// picker opens on is the one the first left behind.
#[test]
fn a_failed_change_can_be_sent_again_without_a_refetch() {
    let mut session = issues_tab(
        false,
        &[
            ("TEST_GLAB_ISSUES", "assigned_issues.json"),
            ("TEST_GLAB_FAIL_MATCH", "issue list"),
            ("TEST_GLAB_FAIL_NTH", "2"),
            ("TEST_GLAB_FAIL_MATCH_2", "issue update 7"),
        ],
        "Assigned to test-user",
    );
    open_picker(&mut session, "#7", "@other-user");
    toggle(&mut session, "other");
    apply(&mut session);
    session
        .wait_for_screen_contains("refresh failed", 10000)
        .expect("the list cannot be fetched again");

    open_picker(&mut session, "#7", "@other-user");
    toggle(&mut session, "other");
    apply(&mut session);

    assert_eq!(
        calls(&mut session, "glab issue update", 2),
        ["glab issue update 7 -R test-owner/test-repo --assignee=+other-user"; 2]
    );
}

/// Marks both rows #5, one in each project of the group.
#[test]
fn rows_of_two_projects_fetch_both_member_lists_and_change_both() {
    let mut session = TestSession::launch_with_args(
        Sandbox::new(false).unwrap(),
        40,
        140,
        &["-g", "test-group"],
        &[],
    );
    session
        .wait_for_screen_contains("Beta crash", 30000)
        .expect("both issues listed");
    session.press_keys(b" j ");
    open_picker(&mut session, "2 issues", "@other-user");
    let recorded = session.get_cli_calls();
    for project in ["alpha", "beta"] {
        let endpoint = format!("/projects/test-group%2F{project}/members/all");
        assert!(recorded.contains(&endpoint), "calls:\n{recorded}");
    }
    toggle(&mut session, "other");
    apply(&mut session);

    assert_eq!(
        calls(&mut session, "glab issue update", 2),
        ["alpha", "beta"].map(|project| format!(
            "glab issue update 5 -R test-group/{project} --assignee=+other-user"
        ))
    );
}

/// Two projects of the group each list issue #5.
#[test]
fn assigning_in_group_scope_changes_the_highlighted_rows_project() {
    let mut session = TestSession::launch_with_args(
        Sandbox::new(false).unwrap(),
        40,
        140,
        &["-g", "test-group"],
        &[],
    );
    session
        .wait_for_screen_contains("Beta crash", 30000)
        .expect("both issues listed");
    session.press_keys(b"j");
    open_picker(&mut session, "test-group/beta#5", "@other-user");
    toggle(&mut session, "other");
    apply(&mut session);

    assert_eq!(
        calls(&mut session, "glab issue update", 1),
        ["glab issue update 5 -R test-group/beta --assignee=+other-user"]
    );
}

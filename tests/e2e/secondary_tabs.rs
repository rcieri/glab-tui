//! Smoke coverage for the secondary tabs on GitLab: each tab lists every row
//! of its fixture, narrows to one row under a `/` search, and runs one action
//! against the row the search left selected.
//!
//! The mock `glab` serves `runners.json` for `runner list`, `releases.json`
//! for `release list`, `todos.json` for `todo list`, `milestones.json` for
//! `milestone list`, `branches.json` for the branches endpoint and
//! `environments.json` / `deployments.json` for the environment endpoints.
//! Every tab-list fixture holds at least two rows, so a search that matches one of
//! them is visible on screen. The environments test only checks that the
//! deployments endpoint is called.

use std::time::{Duration, Instant};

use crate::TestSession;

const ASCII_ICONS: &str = "icons = \"ascii\"\n";

/// Launch with ASCII icons (the test emulator gives a multi-byte glyph one
/// cell per byte) and move right `tab_index` tabs from Issues.
fn session_on_tab(tab_index: usize, first_row: &str) -> TestSession {
    let mut session = TestSession::with_config(false, 24, 140, Some(ASCII_ICONS));
    session
        .wait_for_screen_contains("Issues", 30000)
        .expect("app should reach the Issues tab");
    session.press_keys(&b"l".repeat(tab_index));
    session
        .wait_for_screen_contains(first_row, 15000)
        .expect("the tab should list its fixture rows");
    session
}

/// Applies `query` as the list search and waits for the filtered list.
fn search(session: &mut TestSession, query: &str) {
    session.press_keys(b"/");
    session.press_keys(query.as_bytes());
    session.press_keys(b"\r");
    session
        .wait_for_screen_contains("FILTERED", 5000)
        .expect("Enter should keep the search as a filter");
    session.settle(300);
}

/// The screen above the Terminal pane, whose command log echoes arguments such
/// as milestone titles back onto the screen.
fn list_pane(session: &TestSession) -> String {
    session
        .emulator
        .get_text()
        .lines()
        .take_while(|row| !row.contains(" Terminal "))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Polls the list pane until `ready` holds: one row reaching the screen does
/// not mean the rest of the frame has, since a redraw can span several reads.
fn wait_for_list_pane(session: &mut TestSession, what: &str, ready: impl Fn(&str) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let pane = list_pane(session);
        if ready(&pane) {
            return;
        }
        assert!(Instant::now() < deadline, "{what}:\n{pane}");
        session.settle(100);
    }
}

fn assert_lists(session: &mut TestSession, rows: &[&str]) {
    wait_for_list_pane(session, &format!("{rows:?} should be listed"), |pane| {
        rows.iter().all(|row| pane.contains(row))
    });
}

fn assert_hides(session: &TestSession, row: &str) {
    let pane = list_pane(session);
    assert!(
        !pane.contains(row),
        "{row:?} should be filtered out:\n{pane}"
    );
}

/// Moves the focus of an open confirmation dialog to Submit and activates it.
fn confirm_dialog(session: &mut TestSession, title: &str) {
    session
        .wait_for_screen_contains(title, 5000)
        .expect("the action should ask for confirmation");
    session.press_keys(b"h\r");
}

#[test]
fn runners_tab_lists_filters_and_pauses_the_matching_runner() {
    let mut session = session_on_tab(4, "Shared Runner 1");
    assert_lists(
        &mut session,
        &["#9876", "Shared Runner 1", "#9877", "Docker Runner 2"],
    );

    search(&mut session, "Docker");
    assert_hides(&session, "Shared Runner 1");

    session.press_keys(b"p");
    session
        .wait_for_cli_call(
            "glab runner update 9877 --pause -R test-owner/test-repo",
            5000,
        )
        .expect("p should pause the runner the search selected");
}

#[test]
fn runners_tab_opens_the_highlighted_runner_in_the_browser() {
    let mut session = session_on_tab(4, "Shared Runner 1");

    session.press_keys(b"o");
    session
        .wait_for_cli_call(
            "browser https://gitlab.com/test-owner/test-repo/-/runners/9876",
            5000,
        )
        .expect("o should open the highlighted runner through the browser mock");
}

#[test]
fn releases_tab_lists_filters_and_deletes_the_matching_release() {
    let mut session = session_on_tab(5, "Second release");
    assert_lists(
        &mut session,
        &["v1.1.0", "Second release", "v1.0.0", "First release"],
    );

    search(&mut session, "First");
    assert_hides(&session, "Second release");

    session.press_keys(b"d");
    confirm_dialog(&mut session, "Delete Release v1.0.0");
    session
        .wait_for_cli_call(
            "glab release delete v1.0.0 -R test-owner/test-repo -y",
            5000,
        )
        .expect("confirming should delete the release the search selected");
}

#[test]
fn todos_tab_lists_filters_and_marks_the_matching_todo_done() {
    let mut session = session_on_tab(6, "Ship worktree eight");
    assert_lists(
        &mut session,
        &["Ship worktree eight", "Foreign seven", "Review pagination"],
    );

    search(&mut session, "Review");
    assert_hides(&session, "Ship worktree eight");

    session.press_keys(b"\r");
    session
        .wait_for_cli_call("glab todo done 3", 5000)
        .expect("Enter should mark the todo the search selected as done");
    session
        .wait_for_screen_contains(" MRs ", 5000)
        .expect("a merge request todo should open the MRs tab");
}

/// Listing and filtering without the close step, which the next test adds.
#[test]
fn milestones_tab_lists_and_filters_milestones() {
    let mut session = session_on_tab(7, "v1.0 Milestone");
    assert_lists(&mut session, &["v1.0 Milestone", "v2.0 Roadmap"]);

    search(&mut session, "Roadmap");
    assert_hides(&session, "v1.0 Milestone");
}

/// The fixture gives each milestone an `id` other than its `iid`: GitLab's
/// `glab milestone edit` and `delete` take the id.
#[test]
fn milestones_tab_lists_filters_and_closes_the_matching_milestone() {
    let mut session = session_on_tab(7, "v1.0 Milestone");
    assert_lists(&mut session, &["v1.0 Milestone", "v2.0 Roadmap"]);

    search(&mut session, "Roadmap");
    assert_hides(&session, "v1.0 Milestone");

    session.press_keys(b"c");
    confirm_dialog(&mut session, "Close Milestone #2");
    session
        .wait_for_cli_call(
            "glab milestone edit 102 --state close -R test-owner/test-repo",
            5000,
        )
        .expect("confirming should close the milestone the search selected");
}

#[test]
fn milestones_tab_reopens_the_selected_milestone() {
    let mut session = session_on_tab(7, "v1.0 Milestone");
    search(&mut session, "Roadmap");
    assert_hides(&session, "v1.0 Milestone");

    session.press_keys(b"r");
    confirm_dialog(&mut session, "Reopen Milestone #2");
    session
        .wait_for_cli_call(
            "glab milestone edit 102 --state activate -R test-owner/test-repo",
            5000,
        )
        .expect("confirming should reopen the selected milestone");
}

#[test]
fn milestones_tab_edits_the_selected_milestone() {
    let mut session = session_on_tab(7, "v1.0 Milestone");
    search(&mut session, "Roadmap");
    assert_hides(&session, "v1.0 Milestone");

    session.press_keys(b"e");
    session
        .wait_for_screen_contains("Edit Milestone %2", 5000)
        .expect("e should open the milestone edit form");
    // An unchanged form submits nothing, so append to the title first. The
    // form opens on the read-only ID row above it.
    session.press_keys(b"j\r");
    session.press_keys(b"-rc");
    session.press_keys(b"\x18"); // Ctrl+X submits the form
    session
        .wait_for_cli_call(
            "glab milestone edit 102 -R test-owner/test-repo --title v2.0 Roadmap-rc \
             --description Next release --start-date 2026-08-01 --due-date 2026-08-31\n",
            5000,
        )
        .expect("submitting should edit the selected milestone");
}

#[test]
fn milestones_tab_deletes_the_selected_milestone() {
    let mut session = session_on_tab(7, "v1.0 Milestone");
    search(&mut session, "Roadmap");
    assert_hides(&session, "v1.0 Milestone");

    session.press_keys(b"d");
    confirm_dialog(&mut session, "Delete Milestone #2");
    session
        .wait_for_cli_call("glab milestone delete 102 -R test-owner/test-repo\n", 5000)
        .expect("confirming should delete the selected milestone");
}

#[test]
fn milestones_tab_opens_the_selected_milestone_in_the_browser() {
    let mut session = session_on_tab(7, "v1.0 Milestone");
    search(&mut session, "Roadmap");
    assert_hides(&session, "v1.0 Milestone");

    session.press_keys(b"o");
    session
        .wait_for_cli_call(
            "browser https://gitlab.com/test-owner/test-repo/-/milestones/2\n",
            5000,
        )
        .expect("the milestone page should open in the browser");
}

#[test]
fn milestones_tab_drills_down_into_issues_and_mrs() {
    let mut session = session_on_tab(7, "v1.0 Milestone");

    session.press_keys(b"\r");
    session
        .wait_for_screen_contains("Description", 5000)
        .expect("Enter should open milestone drill-down on the Milestone card with Description");

    session.press_keys(b"l");
    session
        .wait_for_screen_contains("# Issues:", 5000)
        .expect("l should move right to the Issues card and table");

    session.press_keys(b"\t");
    session
        .wait_for_screen_contains("! Merge Requests:", 5000)
        .expect("Tab should switch milestone drill-down to Merge Requests");

    session.press_keys(b"\x1b");
    session
        .wait_for_screen_contains("v2.0 Roadmap", 5000)
        .expect("Esc should return to the Milestones table");
}

#[test]
fn milestones_tab_drill_down_actions_target_the_open_milestone() {
    let mut session = session_on_tab(7, "v1.0 Milestone");

    session.press_keys(b"\r");
    session
        .wait_for_screen_contains("Description", 5000)
        .expect("Enter should open drill-down on Milestone #1");

    // Move to the Issues card and press End so any hidden cursor movement
    // on the Milestones table would shift away from Milestone #1.
    session.press_keys(b"l");
    session
        .wait_for_screen_contains("# Issues", 5000)
        .expect("l should move to the Issues card");
    session.send_input(b"\x1b[F");
    session.settle(150);

    session.press_keys(b"e");
    session
        .wait_for_screen_contains("Edit Milestone %1", 5000)
        .expect("e inside drill-down should edit the open milestone");
    session.press_keys(b"\x1b");
    session
        .wait_for_screen_without("Edit Milestone %1", 5000)
        .expect("Esc should close edit menu");

    session.press_keys(b"c");
    session
        .wait_for_screen_contains("Close Milestone #1", 5000)
        .expect("c inside drill-down should target the open milestone");
    session.press_keys(b"\x1b");
    session
        .wait_for_screen_without("Close Milestone #1", 5000)
        .expect("Esc should close confirmation");

    session.press_keys(b"r");
    session
        .wait_for_screen_contains("Reopen Milestone #1", 5000)
        .expect("r inside drill-down should target the open milestone");
    session.press_keys(b"\x1b");
    session
        .wait_for_screen_without("Reopen Milestone #1", 5000)
        .expect("Esc should close confirmation");

    session.press_keys(b"d");
    session
        .wait_for_screen_contains("Delete Milestone #1", 5000)
        .expect("d inside drill-down should target the open milestone");
    session.press_keys(b"\x1b");
    session
        .wait_for_screen_without("Delete Milestone #1", 5000)
        .expect("Esc should close confirmation");

    session.press_keys(b"o");
    session
        .wait_for_cli_call(
            "browser https://gitlab.com/test-owner/test-repo/-/milestones/1\n",
            5000,
        )
        .expect("o inside drill-down should open the open milestone in the browser");
}

#[test]
fn milestones_tab_deleting_open_milestone_closes_drill_down() {
    let mut session = session_on_tab(7, "v1.0 Milestone");

    session.press_keys(b"\r");
    session
        .wait_for_screen_contains("Description", 5000)
        .expect("Enter should open drill-down on Milestone #1");

    session.press_keys(b"d");
    confirm_dialog(&mut session, "Delete Milestone #1");
    session
        .wait_for_cli_call("glab milestone delete 101 -R test-owner/test-repo\n", 5000)
        .expect("confirming should delete the open milestone");
    wait_for_list_pane(
        &mut session,
        "deleting the open milestone should close drill-down and return to the list",
        |pane| pane.contains("v2.0 Roadmap") && !pane.contains("Description"),
    );
}

#[test]
fn branches_tab_lists_filters_and_deletes_the_matching_branch() {
    let mut session = session_on_tab(8, "feature/pagination");
    wait_for_list_pane(
        &mut session,
        "the default branch should be listed as default and protected",
        |pane| {
            pane.lines()
                .any(|row| row.contains("main") && row.contains("YES"))
        },
    );

    search(&mut session, "feature");
    let pane = list_pane(&session);
    assert!(
        !pane.lines().any(|row| row.contains("YES")),
        "the default branch should be filtered out:\n{pane}"
    );

    session.press_keys(b"d");
    confirm_dialog(&mut session, "Delete Branch 'feature/pagination'");
    session
        .wait_for_cli_call(
            "glab api -X DELETE /projects/test-owner%2Ftest-repo/repository/branches/feature%2Fpagination\n",
            5000,
        )
        .expect("confirming should delete the branch the search selected");
}

#[test]
fn environments_tab_lists_filters_and_fetches_the_matching_deployments() {
    let mut session = session_on_tab(9, "production");
    assert_lists(
        &mut session,
        &["production", "AVAILABLE", "staging", "STOPPED"],
    );

    search(&mut session, "prod");
    assert_hides(&session, "staging");

    session.press_keys(b"\r");
    session
        .wait_for_cli_call(
            "glab api /projects/test-owner%2Ftest-repo/deployments?per_page=100&order_by=id&sort=desc&environment=production",
            5000,
        )
        .expect("Enter should fetch the deployments of the environment the search selected");
}

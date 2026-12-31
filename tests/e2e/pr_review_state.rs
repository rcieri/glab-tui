//! End-to-end coverage for the review, merge and check state of GitHub PRs,
//! which comes from a GraphQL query separate from the `gh pr list` row listing.
//!
//! The mock `gh` serves `tests/fixtures/gh_prs.json` for `pr list` and
//! answers the state query (`api graphql` asking for
//! `latestOpinionatedReviews`) for exactly the `pr_<n>` aliases it was sent.

use std::time::{Duration, Instant};

use crate::{Sandbox, TestSession};

const PR_TITLES: [&str; 4] = [
    "Stack top",
    "Stack bottom",
    "Lone change",
    "Rewrite the monorepo build",
];
const STATE_COLUMNS_CONFIG: &str =
    "[mrs]\ncolumns = [\"ID\", \"Title\", \"Approval\", \"Mergeable\", \"Workflow\", \"Action\"]\n";

fn session_on_prs_tab(extra_env: &[(&str, &str)]) -> TestSession {
    let sandbox = Sandbox::new(true).unwrap();
    let conf_dir = sandbox.config_dir.join("glab-tui");
    std::fs::create_dir_all(&conf_dir).unwrap();
    std::fs::write(conf_dir.join("config.toml"), STATE_COLUMNS_CONFIG).unwrap();
    let mut session = TestSession::launch(sandbox, 40, 160, extra_env);
    session
        .wait_for_screen_contains("Issues", 30000)
        .expect("app should reach the Issues tab");
    session.send_input(b"l");
    session
}

/// The screen row listing the PR titled `title`.
fn row_of(session: &TestSession, title: &str) -> String {
    let screen = session.emulator.get_text();
    screen
        .lines()
        .find(|line| line.contains(title))
        .unwrap_or_else(|| panic!("no row for {title:?} on screen:\n{screen}"))
        .to_string()
}

/// Feeds pending output to the emulator until the row listing the PR titled
/// `title` contains `cell`, returning that row.
fn wait_for_row_with(session: &mut TestSession, title: &str, cell: &str) -> String {
    let deadline = Instant::now() + Duration::from_millis(15000);
    loop {
        let bytes = session.pty.read_output();
        if !bytes.is_empty() {
            session.emulator.write_bytes(&bytes);
        }
        let screen = session.emulator.get_text();
        if let Some(row) = screen
            .lines()
            .find(|row| row.contains(title) && row.contains(cell))
        {
            return row.to_string();
        }
        assert!(
            Instant::now() < deadline,
            "the row of {title:?} never showed {cell:?}:\n{screen}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn prs_still_list_when_their_review_state_cannot_be_fetched() {
    // GitHub times out computing the reviews: every call asking for them
    // fails, and only the state query asks for them.
    let mut session = session_on_prs_tab(&[("TEST_GH_FAIL_MATCH", "latestReviews")]);
    for title in PR_TITLES {
        session
            .wait_for_screen_contains(title, 15000)
            .unwrap_or_else(|e| panic!("PR {title:?} should be listed: {e}"));
    }
    session
        .wait_for_cli_call("latestOpinionatedReviews", 15000)
        .expect("the state query should be sent");
    // The state query is the only failing call, so this is its log entry in
    // the terminal pane below the list.
    session
        .wait_for_screen_contains("FAILED", 15000)
        .expect("the failed state query is logged");

    for title in PR_TITLES {
        let row = row_of(&session, title);
        assert_eq!(
            row.matches('—').count(),
            4,
            "Approval, Mergeable, Workflow and Action of {title:?} stay unknown: {row:?}"
        );
    }
    let screen = session.emulator.get_text();
    for notice in ["Failed", "Offline", "offline cache"] {
        assert!(
            !screen.contains(notice),
            "a failed state query raises no toast and no stale badge, but {notice:?} is shown:\n{screen}"
        );
    }
}

#[test]
fn approval_and_mergeable_columns_show_the_state_query_reply() {
    let mut session = session_on_prs_tab(&[]);

    // A frame can reach the emulator in pieces, so each cell is waited for.
    wait_for_row_with(&mut session, "Stack bottom", "APPROVED");
    wait_for_row_with(&mut session, "Stack bottom", "CLEAN");

    // bob's change request on #11 outweighs alice's approval.
    let changes = wait_for_row_with(&mut session, "Stack top", "CHANGES");
    assert!(
        !changes.contains("APPROVED"),
        "#11 is not approved: {changes:?}"
    );

    wait_for_row_with(&mut session, "Lone change", "CONFLICT");

    // The review and merge state comes from the state query alone.
    let calls = session.get_cli_calls();
    let line = calls
        .lines()
        .find(|line| line.starts_with("gh pr list "))
        .unwrap();
    let mut args = line.split_whitespace();
    args.by_ref().find(|arg| *arg == "--json");
    let fields: Vec<&str> = args.next().unwrap().split(',').collect();
    for review_field in [
        "reviewDecision",
        "reviews",
        "latestReviews",
        "mergeable",
        "mergeStateStatus",
    ] {
        assert!(
            !fields.contains(&review_field),
            "`pr list` asks for {review_field}: {line}"
        );
    }
    for kept in ["body", "closingIssuesReferences", "reviewRequests"] {
        assert!(
            fields.contains(&kept),
            "`pr list` still asks for {kept}: {line}"
        );
    }
}

#[test]
fn action_column_shows_the_check_status_of_the_state_query_reply() {
    let mut session = session_on_prs_tab(&[]);

    wait_for_row_with(&mut session, "Stack bottom", "SUCCESS");
    wait_for_row_with(&mut session, "Stack top", "FAILED");
    wait_for_row_with(&mut session, "Lone change", "PENDING");
}

#[test]
fn a_pr_fetched_on_its_own_shows_its_review_state() {
    let mut session = session_on_prs_tab(&[]);
    session
        .wait_for_screen_contains("CONFLICT", 15000)
        .expect("the PR list should load with its state");

    // Jump to #13, which the list does not hold, so it is fetched by itself.
    session.press_keys(b"g");
    session
        .wait_for_screen_contains("Jump to Issue/MR", 5000)
        .expect("g opens the jump selector");
    // `/` starts typing the id, Enter ends typing, Enter jumps.
    session.press_keys(b"/!13\r\r");
    session
        .wait_for_screen_contains("Jumped change", 15000)
        .expect("the jump fetches #13 and lists it");
    session
        .wait_for_cli_call("pr_13: pullRequest(number: 13)", 15000)
        .expect("#13's state is asked for on its own");
    wait_for_row_with(&mut session, "Jumped change", "APPROVED");
}

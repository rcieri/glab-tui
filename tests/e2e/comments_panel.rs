//! End-to-end coverage for the comments panel (`C` on an issue or MR/PR).
//!
//! GitLab MRs read `mr_notes_with_resolved.json` through `mr note list`:
//! three open threads (an anchored one with a reply, a general comment, an
//! outdated one) and a resolved thread that must be listed last. GitLab issues
//! read `issue_discussions.json` through the discussions API. On GitHub the
//! PR panel shows the review threads, the conversation comments and the
//! review summary of `gh_pr_comments.json`, `gh_review_threads.json` and
//! `gh_pr_conversation.json`, and the issue panel `gh_issue_comments.json`.
//! Every post, reply and resolve is asserted by the exact call it makes.

use crate::TestSession;
use crate::review_threads::wait_for_row;
use std::time::{Duration, Instant};

const MR_TITLE: &str = "Feature: Add pagination support";
const ISSUE_TITLE: &str = "Worktree for seven";
const GITLAB_NOTES: (&str, &str) = ("TEST_GLAB_MR_NOTES", "mr_notes_with_resolved.json");
/// Diff row of the anchored thread in `mr_diff.txt`.
const ANCHORED_CODE: &str = "anchored_call();";
/// Marker the diff pane draws in front of the cursor row.
const CURSOR_MARKER: &str = "❯";
/// The terminal handoff probes keyboard-enhancement support on the way out
/// and back, and the emulator never answers: each probe waits out
/// crossterm's 2 s timeout.
const EDITOR_HANDOFF_MS: u64 = 20_000;

fn gitlab_mr_panel(envs: &[(&str, &str)]) -> TestSession {
    let mut session = TestSession::with_envs(false, 40, 140, envs);
    session
        .wait_for_screen_contains("Issues", 30000)
        .expect("app should reach the Issues tab");
    session.send_input(b"l");
    session
        .wait_for_screen_contains(MR_TITLE, 15000)
        .expect("MRs tab should list the fixture MR");
    session.send_input(b"C");
    session
}

fn gitlab_issue_panel(envs: &[(&str, &str)]) -> TestSession {
    let mut session = TestSession::with_envs(false, 40, 140, envs);
    session
        .wait_for_screen_contains(ISSUE_TITLE, 30000)
        .expect("Issues tab should list the fixture issue");
    session.send_input(b"C");
    session
}

fn github_pr_panel(rows: u16) -> TestSession {
    let mut session = TestSession::new(true, rows, 140);
    session
        .wait_for_screen_contains("Issues", 30000)
        .expect("app should reach the Issues tab");
    session.send_input(b"l");
    session
        .wait_for_screen_contains("Stack top", 15000)
        .expect("PRs tab should list the fixture PR");
    session.send_input(b"C");
    session
}

fn github_issue_panel() -> TestSession {
    let mut session = TestSession::new(true, 40, 140);
    session
        .wait_for_screen_contains("Bug: Crash on startup", 30000)
        .expect("Issues tab should list the fixture issue");
    session.send_input(b"C");
    session
}

/// Index of the screen row that holds `text`.
fn row_of(screen: &str, text: &str) -> usize {
    screen
        .lines()
        .position(|row| row.contains(text))
        .unwrap_or_else(|| panic!("{text:?} is not on the screen:\n{screen}"))
}

/// The JSON body of the newest request sent with `--input -`. The mock logs
/// a call before it records the body, so it is awaited.
fn last_request_body(session: &mut TestSession) -> serde_json::Value {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(body) = session.sandbox.request_bodies().last() {
            return serde_json::from_str(body).expect("the request body is JSON");
        }
        assert!(Instant::now() < deadline, "no request body was recorded");
        session.settle(20);
    }
}

/// Types `text` into the open input row and sends it.
fn type_and_send(session: &mut TestSession, text: &str) {
    session.press_keys(text.as_bytes());
    session.send_input(b"\r");
}

#[test]
fn test_gitlab_mr_panel_lists_open_threads_first_and_resolved_ones_last() {
    let mut session = gitlab_mr_panel(&[GITLAB_NOTES]);

    session
        .wait_for_screen_contains("Comments 5 · 2 unresolved", 15000)
        .expect("system notes are dropped, and the general comment is not unresolved");
    session
        .wait_for_screen_contains("Renamed per review.", 5000)
        .expect("the resolved thread is listed too");
    let screen = session.emulator.get_text();
    let order = [
        "Anchored question on this call.",
        "General remark without a line.",
        "Outdated remark on a rebased line.",
        "Renamed per review.",
    ]
    .map(|body| row_of(&screen, body));
    assert!(
        order.windows(2).all(|pair| pair[0] < pair[1]),
        "open threads oldest first, the resolved one last: {order:?}\n{screen}"
    );
    assert!(
        !screen.contains("added 1 commit"),
        "system notes must not be listed"
    );
    assert!(
        session.get_cli_calls().contains("mr note list 2"),
        "the panel reads the notes without fetching the diff:\n{}",
        session.get_cli_calls()
    );
    assert!(
        !session.get_cli_calls().contains("mr diff"),
        "no diff is fetched:\n{}",
        session.get_cli_calls()
    );
}

#[test]
fn test_gitlab_mr_reply_posts_into_the_thread_and_refetches_the_panel() {
    let mut session = gitlab_mr_panel(&[GITLAB_NOTES]);
    session
        .wait_for_screen_contains("Comments 5 · 2 unresolved", 15000)
        .expect("the panel should list the threads");

    session.send_input(b"r");
    session
        .wait_for_screen_contains("reply to @reviewer-user …", 5000)
        .expect("r opens the input row for the selected thread");
    type_and_send(&mut session, "Done");

    session
        .wait_for_cli_call(
            "glab mr note create 2 -R test-owner/test-repo --reply disc-anchored -m Done",
            10000,
        )
        .expect("the reply goes into the selected thread");
    session
        .wait_for_cli_call_count("mr note list 2", 2, 10000)
        .expect("a post refetches the panel");
}

#[test]
fn test_gitlab_mr_refused_reply_stays_in_the_input_row() {
    let mut session = gitlab_mr_panel(&[GITLAB_NOTES, ("TEST_GLAB_FAIL_MATCH", "mr note create")]);
    session
        .wait_for_screen_contains("Comments 5 · 2 unresolved", 15000)
        .expect("the panel should list the threads");

    session.send_input(b"r");
    session
        .wait_for_screen_contains("reply to @reviewer-user …", 5000)
        .expect("r opens the input row for the selected thread");
    type_and_send(&mut session, "Done");

    session
        .wait_for_screen_contains("404 Not Found", 10000)
        .expect("the refused post is reported");
    session
        .wait_for_screen_contains("› Done", 5000)
        .expect("the reply stays in the input row to retry");
}

#[test]
fn test_gitlab_mr_new_comment_is_a_general_note() {
    let mut session = gitlab_mr_panel(&[GITLAB_NOTES]);
    session
        .wait_for_screen_contains("Comments 5 · 2 unresolved", 15000)
        .expect("the panel should list the threads");

    session.send_input(b"n");
    type_and_send(&mut session, "Nice");

    session
        .wait_for_cli_call(
            "glab api -X POST --input - projects/test-owner%2Ftest-repo/merge_requests/2/notes",
            10000,
        )
        .expect("n posts a new general comment");
    assert_eq!(
        last_request_body(&mut session),
        serde_json::json!({ "body": "Nice" })
    );
}

#[test]
fn test_gitlab_mr_x_resolves_an_open_thread_and_reopens_a_resolved_one() {
    let mut session = gitlab_mr_panel(&[GITLAB_NOTES]);
    session
        .wait_for_screen_contains("Comments 5 · 2 unresolved", 15000)
        .expect("the panel should list the threads");

    session.press_keys(b"x");
    session
        .wait_for_cli_call(
            "glab mr note resolve 2 disc-anchored -R test-owner/test-repo",
            10000,
        )
        .expect("x resolves the selected thread");

    // The resolved thread is the fourth one.
    session.press_keys(b"jjjx");
    session
        .wait_for_cli_call(
            "glab mr note reopen 2 disc-resolved -R test-owner/test-repo",
            10000,
        )
        .expect("x reopens a resolved thread");
}

#[test]
fn test_gitlab_mr_u_hides_the_resolved_threads() {
    let mut session = gitlab_mr_panel(&[GITLAB_NOTES]);
    session
        .wait_for_screen_contains("Renamed per review.", 15000)
        .expect("the resolved thread is listed first");

    session.send_input(b"u");

    session
        .wait_for_screen_without("Renamed per review.", 5000)
        .expect("u hides resolved threads");
    session
        .wait_for_screen_contains("1 hidden", 5000)
        .expect("the title counts what is hidden");
}

#[test]
fn test_gitlab_mr_enter_opens_the_diff_at_the_threads_line() {
    let mut session = gitlab_mr_panel(&[GITLAB_NOTES]);
    session
        .wait_for_screen_contains("Comments 5 · 2 unresolved", 15000)
        .expect("the panel should list the threads");

    session.send_input(b"\r");

    session
        .wait_for_screen_contains("Merge Request Diff #2", 15000)
        .expect("Enter on an anchored thread opens the diff");
    let row = wait_for_row(
        &mut session,
        |row| row.contains(CURSOR_MARKER) && row.contains(ANCHORED_CODE),
        5000,
    )
    .expect("the diff cursor lands on the anchored line");
    assert!(
        row.contains(" 3 "),
        "cursor row should be new line 3: {row}"
    );
    assert!(
        !session.emulator.get_text().contains("Comments 5"),
        "the panel closes once the diff is shown"
    );
}

#[test]
fn test_gitlab_mr_enter_on_a_general_comment_keeps_the_panel() {
    let mut session = gitlab_mr_panel(&[GITLAB_NOTES]);
    session
        .wait_for_screen_contains("Comments 5 · 2 unresolved", 15000)
        .expect("the panel should list the threads");

    session.press_keys(b"j\r");

    session
        .wait_for_screen_contains(
            "General comments are not attached to a line in the diff.",
            5000,
        )
        .expect("a general comment has no diff line");
    assert!(session.emulator.get_text().contains("Comments 5"));
    assert!(!session.get_cli_calls().contains("mr diff"));
}

#[test]
fn test_gitlab_mr_e_writes_the_reply_in_the_editor_and_posts_it() {
    let mut session = gitlab_mr_panel(&[GITLAB_NOTES, ("EDITOR", "printf 'Edited reply' >")]);
    session
        .wait_for_screen_contains("Comments 5 · 2 unresolved", 15000)
        .expect("the panel should list the threads");

    session.send_input(b"e");

    session
        .wait_for_cli_call(
            "glab mr note create 2 -R test-owner/test-repo --reply disc-anchored -m Edited reply",
            EDITOR_HANDOFF_MS,
        )
        .expect("the editor's text is posted as the reply");
}

#[test]
fn test_failed_comments_fetch_is_reported_in_the_panel_and_a_toast() {
    let mut session = gitlab_mr_panel(&[("TEST_GLAB_FAIL_MATCH", "mr note list")]);

    session
        .wait_for_screen_contains("Failed to load comments", 15000)
        .expect("a failed first fetch is reported");
    session
        .wait_for_screen_contains("Full details in the terminal log below", 5000)
        .expect("the failure also raises a toast pointing at the terminal log");
    assert!(
        session
            .emulator
            .get_text()
            .matches("Failed to load comments")
            .count()
            >= 2,
        "once in the panel and once as the toast:\n{}",
        session.emulator.get_text()
    );
}

#[test]
fn test_gitlab_issue_panel_lists_discussions_and_replies_through_the_api() {
    let mut session = gitlab_issue_panel(&[]);

    session
        .wait_for_screen_contains("Comments 3 · 0 unresolved", 15000)
        .expect("the issue's notes are listed, without the system note");
    // A frame reaches the terminal top rows first, so wait for the last thread.
    session
        .wait_for_screen_contains("Linked the fix to the next milestone.", 5000)
        .expect("every discussion is listed");
    let screen = session.emulator.get_text();
    assert!(
        row_of(&screen, "Can we reproduce this on main?")
            < row_of(&screen, "Linked the fix to the next milestone."),
        "oldest first:\n{screen}"
    );
    assert!(
        screen.contains("Reproduced, bisecting now."),
        "the selected thread shows its reply"
    );
    assert!(
        session.get_cli_calls().contains(
            "glab api --paginate projects/test-owner%2Ftest-repo/issues/7/discussions?per_page=100"
        ),
        "{}",
        session.get_cli_calls()
    );

    session.send_input(b"r");
    type_and_send(&mut session, "Yes");

    session
        .wait_for_cli_call(
            "glab api -X POST --input - projects/test-owner%2Ftest-repo/issues/7/discussions/disc-issue-1/notes",
            10000,
        )
        .expect("a reply goes into the discussion");
    assert_eq!(
        last_request_body(&mut session),
        serde_json::json!({ "body": "Yes" })
    );
}

#[test]
fn test_gitlab_issue_panel_lists_discussions_after_a_short_first_page() {
    let mut session = gitlab_issue_panel(&[("TEST_GLAB_ISSUE_DISCUSSION_PAGES", "1")]);

    session
        .wait_for_screen_contains("Comments 102 · 0 unresolved", 15000)
        .expect("99 notes from the short first page and 3 from the second");
    assert!(
        session.get_cli_calls().contains(
            "glab api --paginate projects/test-owner%2Ftest-repo/issues/7/discussions?per_page=100"
        ),
        "{}",
        session.get_cli_calls()
    );
}

#[test]
fn test_gitlab_issue_new_comment_is_a_note() {
    let mut session = gitlab_issue_panel(&[]);
    session
        .wait_for_screen_contains("Comments 3 · 0 unresolved", 15000)
        .expect("the panel should list the notes");

    session.send_input(b"n");
    type_and_send(&mut session, "Nice");

    session
        .wait_for_cli_call(
            "glab api -X POST --input - projects/test-owner%2Ftest-repo/issues/7/notes",
            10000,
        )
        .expect("n posts a new comment on the issue");
    assert_eq!(
        last_request_body(&mut session),
        serde_json::json!({ "body": "Nice" })
    );
}

#[test]
fn test_issue_threads_cannot_be_resolved_and_have_no_diff() {
    let mut session = gitlab_issue_panel(&[]);
    session
        .wait_for_screen_contains("Comments 3 · 0 unresolved", 15000)
        .expect("the panel should list the notes");

    session.press_keys(b"x");
    session
        .wait_for_screen_contains(
            "This thread is a plain comment and cannot be resolved.",
            5000,
        )
        .expect("a plain comment has no resolved state");

    session.press_keys(b"\r");
    session
        .wait_for_screen_contains("An issue has no diff to open.", 5000)
        .expect("an issue has no diff");
}

#[test]
fn test_github_pr_panel_lists_review_threads_conversation_and_summary() {
    let mut session = github_pr_panel(60);

    session
        .wait_for_screen_contains("Comments 10 · 3 unresolved", 15000)
        .expect("review threads, conversation comments and the review summary are listed");
    session
        .wait_for_screen_contains("Why drop the old fetch?", 5000)
        .expect("the resolved thread is listed too");
    let screen = session.emulator.get_text();
    let order = [
        "Could you add a changelog entry?",
        "Open thread on the second page.",
        "Why drop the old fetch?",
    ]
    .map(|body| row_of(&screen, body));
    assert!(
        order.windows(2).all(|pair| pair[0] < pair[1]),
        "open threads before the resolved one: {order:?}\n{screen}"
    );
    assert!(screen.contains("Please split the fetch helper"));
}

#[test]
fn test_github_pr_reply_to_a_conversation_comment_is_a_new_comment() {
    let mut session = github_pr_panel(40);
    session
        .wait_for_screen_contains("Comments 10 · 3 unresolved", 15000)
        .expect("the panel should list the threads");

    // The oldest thread is the first conversation comment, which takes no replies.
    session.send_input(b"r");
    type_and_send(&mut session, "Done");

    session
        .wait_for_cli_call(
            "gh api -X POST --input - /repos/test-owner/test-repo/issues/11/comments",
            10000,
        )
        .expect("a reply on a conversation comment is a new PR comment");
    assert_eq!(
        last_request_body(&mut session),
        serde_json::json!({ "body": "Done" })
    );
}

#[test]
fn test_github_pr_reply_to_a_review_thread_answers_its_first_comment() {
    let mut session = github_pr_panel(40);
    session
        .wait_for_screen_contains("Comments 10 · 3 unresolved", 15000)
        .expect("the panel should list the threads");

    // The second thread is the inline one opened by comment 201.
    session.press_keys(b"jr");
    type_and_send(&mut session, "Done");

    session
        .wait_for_cli_call(
            "gh api -X POST --input - /repos/test-owner/test-repo/pulls/11/comments",
            10000,
        )
        .expect("a reply goes into the review thread");
    assert_eq!(
        last_request_body(&mut session),
        serde_json::json!({ "body": "Done", "in_reply_to": 201 })
    );
}

#[test]
fn test_github_pr_new_comment_is_a_conversation_comment() {
    let mut session = github_pr_panel(40);
    session
        .wait_for_screen_contains("Comments 10 · 3 unresolved", 15000)
        .expect("the panel should list the threads");

    session.send_input(b"n");
    type_and_send(&mut session, "Nice");

    session
        .wait_for_cli_call(
            "gh api -X POST --input - /repos/test-owner/test-repo/issues/11/comments",
            10000,
        )
        .expect("n posts a conversation comment");
    assert_eq!(
        last_request_body(&mut session),
        serde_json::json!({ "body": "Nice" })
    );
}

#[test]
fn test_github_pr_resolve_shows_the_backends_error() {
    let mut session = github_pr_panel(40);
    session
        .wait_for_screen_contains("Comments 10 · 3 unresolved", 15000)
        .expect("the panel should list the threads");

    session.press_keys(b"jx");

    session
        .wait_for_screen_contains("Resolving review threads isn't supported on GitHub", 10000)
        .expect("the error of set_thread_resolved is shown");
}

#[test]
fn test_github_pr_enter_opens_the_diff_at_the_threads_line() {
    let mut session = github_pr_panel(40);
    session
        .wait_for_screen_contains("Comments 10 · 3 unresolved", 15000)
        .expect("the panel should list the threads");

    session.press_keys(b"j\r");

    session
        .wait_for_screen_contains("Pull Request Diff #11", 15000)
        .expect("Enter on an inline thread opens the diff");
    wait_for_row(
        &mut session,
        |row| row.contains(CURSOR_MARKER) && row.contains(ANCHORED_CODE),
        5000,
    )
    .expect("the diff cursor lands on the anchored line");
}

#[test]
fn test_github_issue_panel_lists_comments_and_posts_replies_as_comments() {
    let mut session = github_issue_panel();

    session
        .wait_for_screen_contains("Comments 2 · 0 unresolved", 15000)
        .expect("the issue's comments are listed");
    session
        .wait_for_screen_contains("Reproduced, bisecting now.", 5000)
        .expect("each comment is its own thread");
    assert!(
        session.get_cli_calls().contains(
            "gh api --paginate /repos/test-owner/test-repo/issues/7/comments?per_page=100"
        ),
        "{}",
        session.get_cli_calls()
    );

    session.send_input(b"r");
    type_and_send(&mut session, "Done");

    session
        .wait_for_cli_call(
            "gh api -X POST --input - /repos/test-owner/test-repo/issues/7/comments",
            10000,
        )
        .expect("a reply on a GitHub issue is a new comment");
    assert_eq!(
        last_request_body(&mut session),
        serde_json::json!({ "body": "Done" })
    );
    session
        .wait_for_cli_call_count("issues/7/comments?per_page=100", 2, 10000)
        .expect("a post refetches the panel");
}
